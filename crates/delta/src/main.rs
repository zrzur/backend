#[macro_use]
extern crate rocket;
#[macro_use]
extern crate revolt_rocket_okapi;
#[macro_use]
extern crate serde_json;

pub mod routes;
pub mod util;

#[cfg(test)]
mod isolation;

use revolt_config::config;
use revolt_database::AMQP;
use revolt_ratelimits::rocket as ratelimiter;
use rocket::{Build, Rocket};
use revolt_config::{CorsOrigins, LOCAL_ORIGIN_PATTERNS, PREFLIGHT_MAX_AGE_SECS};
use rocket_cors::{AllowedOrigins, CorsOptions};
use rocket_prometheus::PrometheusMetrics;
use std::net::Ipv4Addr;
use std::str::FromStr;

use revolt_database::voice::VoiceClient;
use rocket::data::ToByteUnit;

/// The shared list (S-02) in the form the CORS library here takes
fn allowed_origins(origins: &CorsOrigins) -> AllowedOrigins {
    let local: &[&str] = if origins.local {
        &LOCAL_ORIGIN_PATTERNS
    } else {
        &[]
    };
    AllowedOrigins::some(&origins.exact, local)
}

pub async fn web() -> Rocket<Build> {
    // Get settings
    let config = config().await;

    // Ensure environment variables are present
    config.preflight_checks();
    // encryption at rest (0024) needs usable keys before anything is read
    if let Err(problem) = revolt_database::util::sealed::from_config(&config.crypto) {
        panic!("refusing to start: the [crypto] settings are not usable: {problem}");
    }
    // ZRZUR_DELTA_PORT that is no port falls back to 14702: say so
    if let Ok(port) = std::env::var("ZRZUR_DELTA_PORT") {
        if port.parse::<u16>().is_err() {
            log::warn!("ZRZUR_DELTA_PORT={port:?} is not a port; delta listens on 14702");
        }
    }

    // Setup database
    let db = revolt_database::DatabaseInfo::Auto.connect().await.unwrap();
    db.migrate_database().await.unwrap();
    revolt_database::seed_official_accounts(&db).await;
    // a changed `[api.users] founder_id` is written to the audit log once.
    // With a founder set, no start without that record: a changed founder
    // must never be live without its trace (security review F9).
    if let Err(error) = revolt_database::note_founder_config(&db, config.api.users.founder()).await {
        log::error!("founder_id audit record failed: {error:?}");
        if config.api.users.founder().is_some() {
            log::error!("founder_id is set and its audit record could not be written: delta does not start");
            std::process::exit(1);
        }
    }

    // Configure CORS
    let cors = CorsOptions {
        allowed_origins: allowed_origins(&CorsOrigins::from_settings(
            &config.hosts.app,
            &config.api.security.staff_origins,
        )),
        allowed_methods: [
            "Get", "Put", "Post", "Delete", "Options", "Head", "Trace", "Connect", "Patch",
        ]
        .iter()
        .map(|s| FromStr::from_str(s).unwrap())
        .collect(),
        expose_headers: revolt_ratelimits::ratelimiter::EXPOSED_HEADERS
        .iter()
        .map(|s| s.to_string())
        .collect(),
        max_age: Some(PREFLIGHT_MAX_AGE_SECS),
        ..Default::default()
    }
    .to_cors()
    .expect("Failed to create CORS.");

    // Configure Swagger
    let swagger = revolt_rocket_okapi::swagger_ui::make_swagger_ui(
        &revolt_rocket_okapi::swagger_ui::SwaggerUIConfig {
            url: "/openapi.json".to_owned(),
            ..Default::default()
        },
    )
    .into();

    // Voice handler
    let voice_client = VoiceClient::new(config.api.livekit.nodes.clone());
    // Configure Rabbit

    let amqp = AMQP::new_auto().await;

    // Launch background task workers
    revolt_database::tasks::start_workers(db.clone(), amqp.clone());
    // linked accounts: Twitch names, Battle.net copies (services' terms)
    tokio::spawn(util::linked_upkeep::run(db.clone()));
    // activities: are the proofs of their domains still there
    tokio::spawn(util::activity_upkeep::run(db.clone()));
    // rich presence: Steam "now playing" for people who share it
    tokio::spawn(util::steam_now_playing::run(db.clone()));
    // scheduled messages: sent through the normal send path when due
    tokio::spawn(util::scheduled_messages::run(db.clone(), amqp.clone()));

    // Configure Rocket
    let rocket = rocket::build();
    let prometheus = PrometheusMetrics::new();

    // Ratelimits
    let ratelimits = ratelimiter::RatelimitStorage::new(util::ratelimits::DeltaRatelimits {
        auth_limit: config.api.security.ratelimits.auth,
    });

    routes::mount(config, rocket)
        .attach(prometheus.clone())
        .attach(routes::StaffMetrics)
        .mount("/metrics", prometheus)
        // LiveKit posts webhooks to /{node} (local config: /worldwide).
        .mount("/", rocket::routes![revolt_voice_ingress::api::ingress])
        .mount("/", rocket_cors::catch_all_options_routes())
        .mount("/", ratelimiter::routes())
        .register("/", util::catchers::catchers())
        .mount("/swagger/", swagger)
        .manage(db)
        .manage(amqp)
        .manage(cors.clone())
        .manage(voice_client)
        .manage(ratelimits)
        .manage(routes::safety::PublicReportGuard::from_env())
        .attach(ratelimiter::RatelimitFairing)
        .attach(util::webhooks::WebhookLimitHeaders)
        .attach(cors)
        // the answer depends on the Origin: a cache must keep them apart
        .attach(rocket::fairing::AdHoc::on_response("Vary: Origin", |_, res| {
            Box::pin(async move {
                if !res.headers().get("Vary").any(|v| v.to_ascii_lowercase().contains("origin")) {
                    res.adjoin_raw_header("Vary", "Origin");
                }
            })
        }))
        .configure(rocket::Config {
            limits: rocket::data::Limits::default()
                .limit("string", 5.megabytes())
                // webhook uploads; the real per-file cap is checked by the route
                .limit("file", 25.megabytes())
                .limit("data-form", 130.megabytes()),
            address: Ipv4Addr::new(0, 0, 0, 0).into(),
            // a second local stack runs beside the dev one on its own port
            port: std::env::var("ZRZUR_DELTA_PORT")
                .ok()
                .and_then(|port| port.parse().ok())
                .unwrap_or(14702),
            // the client address is chosen by `revolt_database::util::ip`,
            // which believes a forwarding header only from our own proxy
            ip_header: None,
            ..Default::default()
        })
}

#[launch]
async fn rocket() -> _ {
    // Configure logging and environment
    revolt_config::configure!(api);

    // Start web server
    web().await
}

#[cfg(test)]
mod cors_test {
    use rocket::http::Header;

    use crate::util::test::TestHarness;

    /// A browser asks the API before every call with the session header (a
    /// preflight). Without a lifetime it asks again before nearly every call:
    /// one more round trip each, 0.6 s on a slow mobile line. The answer now
    /// says how long it holds; Chrome keeps it up to 2 h, Firefox 24 h.
    #[rocket::async_test]
    async fn preflight_answer_is_kept_by_the_browser() {
        revolt_config::overwrite_config(|config| {
            config.hosts.app = "https://app.zrzur.com".to_string();
        })
        .await;
        let harness = TestHarness::new().await;
        for path in ["/users/@me", "/channels/01HCHANNEL00000000000000000/messages"] {
            let res = harness
                .client
                .options(path)
                .header(Header::new("origin", "https://app.zrzur.com"))
                .header(Header::new("access-control-request-method", "GET"))
                .header(Header::new("access-control-request-headers", "x-session-token"))
                .dispatch()
                .await;
            assert!(res.status().class().is_success(), "{path}: {}", res.status());
            assert_eq!(
                res.headers().get_one("access-control-max-age"),
                Some("86400"),
                "{path}"
            );
        }
    }

    /// A site that may not call the API learns nothing new from the change
    #[rocket::async_test]
    async fn other_sites_still_get_no_cors_answer() {
        let harness = TestHarness::new().await;
        let res = harness
            .client
            .options("/users/@me")
            .header(Header::new("origin", "https://evil.example"))
            .header(Header::new("access-control-request-method", "GET"))
            .header(Header::new("access-control-request-headers", "x-session-token"))
            .dispatch()
            .await;
        assert_eq!(res.headers().get_one("access-control-allow-origin"), None);
    }
}
