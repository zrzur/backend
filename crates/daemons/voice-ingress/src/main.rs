use std::env;

use revolt_database::DatabaseInfo;
use revolt_database::{voice::VoiceClient, AMQP};
use revolt_result::Result;
use rocket::{build, routes, Config};
use std::net::Ipv4Addr;

#[rocket::main]
async fn main() -> Result<(), rocket::Error> {
    revolt_config::configure!(voice_ingress);

    let amqp = AMQP::new_auto().await;

    let database = DatabaseInfo::Auto.connect().await.unwrap();
    let voice_client = VoiceClient::from_revolt_config().await;

    // Clear seats that LiveKit lost (restarts, missed webhooks), and end
    // rings whose timer a restart of this daemon lost
    let reconcile_client = VoiceClient::from_revolt_config().await;
    if reconcile_client.is_enabled() {
        let reconcile_db = database.clone();
        let reconcile_amqp = amqp.clone();
        // a thread of its own: LiveKit's library asks its rooms with something
        // that may not move to another thread halfway
        let runtime = rocket::tokio::runtime::Handle::current();
        std::thread::spawn(move || {
            runtime.block_on(async move {
                let mut interval = rocket::tokio::time::interval(revolt_voice_ingress::reconcile::INTERVAL);
                // no quick passes to catch up: several looks in a row must be minutes apart
                interval.set_missed_tick_behavior(rocket::tokio::time::MissedTickBehavior::Delay);
                let mut reconciler = revolt_voice_ingress::reconcile::Reconciler::default();
                loop {
                    interval.tick().await;
                    if let Err(error) = reconciler
                        .pass(&reconcile_client, &reconcile_db, &reconcile_amqp)
                        .await
                    {
                        log::warn!("voice reconcile failed: {error:?}");
                    }
                    if let Err(error) =
                        revolt_voice_ingress::reconcile::sweep_rings(&reconcile_amqp).await
                    {
                        log::warn!("ring sweep failed: {error:?}");
                    }
                }
            });
        });
    }

    // Who has to leave a room and could not be taken out yet. Several of these
    // daemons share the work.
    let removal_client = VoiceClient::from_revolt_config().await;
    if removal_client.is_enabled() {
        rocket::tokio::spawn(async move {
            let mut interval = rocket::tokio::time::interval(std::time::Duration::from_secs(1));
            interval.set_missed_tick_behavior(rocket::tokio::time::MissedTickBehavior::Delay);
            loop {
                interval.tick().await;
                if let Err(error) = revolt_database::voice::run_voice_removals(&removal_client).await {
                    log::warn!("voice removals: {error:?}");
                }
            }
        });
    }

    // Seats of activities in chats that ran out. Several of these daemons share the work.
    rocket::tokio::spawn(async move {
        let mut interval = rocket::tokio::time::interval(std::time::Duration::from_secs(5));
        interval.set_missed_tick_behavior(rocket::tokio::time::MissedTickBehavior::Delay);
        loop {
            interval.tick().await;
            let now = revolt_database::voice::room_clock();
            if let Err(error) = revolt_database::voice::sweep_activity_seats(now).await {
                log::warn!("activity seats: {error:?}");
            }
        }
    });

    let _rocket = build()
        .manage(database)
        .manage(voice_client)
        .manage(amqp)
        .mount("/", routes![revolt_voice_ingress::api::ingress])
        .configure(Config {
            port: listen_port(),
            address: Ipv4Addr::new(0, 0, 0, 0).into(),
            ..Default::default()
        })
        .ignite()
        .await?
        .launch()
        .await?;

    Ok(())
}

/// 8500, or ZRZUR_VOICE_INGRESS_PORT (a second voice-ingress beside the dev
/// stack's, e.g. for a branch's own LiveKit); a value that is no port is
/// ignored with a warning
fn listen_port() -> u16 {
    match std::env::var("ZRZUR_VOICE_INGRESS_PORT") {
        Ok(port) => port.parse().unwrap_or_else(|_| {
            log::warn!("ZRZUR_VOICE_INGRESS_PORT={port:?} is not a port; listening on 8500");
            8500
        }),
        Err(_) => 8500,
    }
}
