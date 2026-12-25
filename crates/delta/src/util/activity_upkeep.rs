//! Once a day: is the proof of every host of a published activity still there?
//!
//! A domain can run out and be bought by somebody else, who would then get
//! the people of an activity we published. The owner hears of a missing proof
//! at once and has seven days; then the activity pauses until the host is
//! proved again. A name server that is down for a few days changes nothing.

use std::{collections::HashMap, sync::LazyLock, time::Duration};

use redis_kiss::get_connection;
use revolt_activity_ticket::{host_proof, seal_ask_print, AskPrint, Print};
use revolt_config::{config, FeaturesRoomActivities};
use revolt_database::{printed, proofs_seen, voice::end_app_sessions, Bot, Database, ProofsSeen, DNS_RECORD_PREFIX, WEBSITE_PATH};
use revolt_models::v0::RoomApp;
use revolt_result::Result;

use super::{official, ownership_probe};

const DAY_MS: i64 = 24 * 60 * 60 * 1000;
/// Looked at in one round at most
const APPS: i64 = 5000;

pub async fn run(db: Database) {
    // let the server settle first
    tokio::time::sleep(Duration::from_secs(10 * 60)).await;
    loop {
        if first_today().await {
            if let Err(error) = run_once(&db, revolt_database::safety_now()).await {
                log::warn!("activities upkeep failed: {error:?}");
            }
        }
        tokio::time::sleep(Duration::from_secs(60 * 60)).await;
    }
}

/// Several API processes run side by side: one of them, once a day
async fn first_today() -> bool {
    let Ok(conn) = get_connection().await else { return false };
    let taken: redis_kiss::redis::RedisResult<Option<String>> = redis_kiss::redis::cmd("SET")
        .arg("room_apps:proofs_looked_at")
        .arg(1)
        .arg("NX")
        .arg("PX")
        .arg(DAY_MS - 10 * 60 * 1000)
        .query_async(&mut conn.into_inner())
        .await;
    matches!(taken, Ok(Some(_)))
}

/// One round, at time `now`
pub async fn run_once(db: &Database, now: i64) -> Result<()> {
    let settings = config().await;
    let key = &settings.features.room_activities.key;
    if !settings.features.room_activities.apps || key.is_empty() {
        return Ok(());
    }
    let bots = db.fetch_published_room_apps(APPS).await?;
    look_at_proofs(db, key, &settings.hosts.api, &bots, now).await;
    for bot in bots {
        // a server that is down today is no news
        if let Some(parts) = print(&settings.features.room_activities, &bot).await {
            let before = db.fetch_room_app_print(&bot.id).await?;
            db.save_room_app_print(&printed(before, &bot.id, parts, now)).await?;
        }
    }
    Ok(())
}

/// Whether each proof is there
type There = HashMap<String, bool>;

/// The proofs of these activities. One that is not found counts against the
/// developer, also if their own name server gave no answer; only while our
/// resolver answers nothing at all is nobody's proof missing. `own` is the
/// address of our API: a name no developer has a hand in.
pub async fn look_at_proofs(db: &Database, key: &str, own: &str, bots: &[Bot], now: i64) {
    let (mut seen, mut resolver) = (Vec::with_capacity(bots.len()), false);
    for bot in bots {
        let (there, answered) = proofs_there(key, bot).await;
        resolver |= answered;
        seen.push(there);
    }
    if !resolver && !bots.is_empty() {
        let own = own.split("://").last().unwrap_or(own).split(['/', ':']).next().unwrap_or(own);
        resolver = ownership_probe::ask_txt(own).await.is_some();
        if !resolver {
            log::warn!("our name resolver answers nothing: a proof that was not found counts for nobody today");
        }
    }
    for (bot, mut there) in bots.iter().zip(seen) {
        there.retain(|_, found| *found || resolver);
        // one that fails is looked at again tomorrow
        if let Err(error) = settle(db, bot, &there, now).await {
            log::warn!("the proofs of {} could not be looked at: {error:?}", bot.id);
        }
    }
}

/// Which proofs of this activity are there, and whether a name server gave a
/// clear answer about any of its hosts
async fn proofs_there(key: &str, bot: &Bot) -> (There, bool) {
    let Some(app) = &bot.room_app else { return (There::new(), false) };
    let proof = host_proof(key, &bot.id, &bot.owner);
    let (mut there, mut answered) = (There::new(), false);
    for host in used(app) {
        // either way counts: the owner may have moved from one to the other
        let dns = ownership_probe::ask_txt(&format!("{DNS_RECORD_PREFIX}.{host}")).await;
        answered |= dns.is_some();
        let good = |lines: &[String]| lines.iter().any(|line| line.trim() == proof);
        let found = good(&dns.unwrap_or_default()) || good(&ownership_probe::fetch_website_file(&host, WEBSITE_PATH).await);
        *there.entry(host).or_default() |= found;
    }
    (there, answered)
}

async fn settle(db: &Database, bot: &Bot, there: &There, now: i64) -> Result<()> {
    let Some(app) = &bot.room_app else { return Ok(()) };
    let Some((next, seen)) = proofs_seen(app, |host| there.get(host).copied(), now) else { return Ok(()) };
    // changed meanwhile: tomorrow again
    if !db.save_room_app(&bot.id, Some(app.revision), Some(&next)).await? {
        return Ok(());
    }
    let name = official::bot_name(db, &bot.id).await;
    match seen {
        ProofsSeen::Quiet => {}
        ProofsSeen::Away(hosts) => official::bot(db, &bot.owner, "bot.activity_proof_away", &name, Some(&hosts.join(", "))).await,
        ProofsSeen::Over(hosts) => {
            end_app_sessions(&bot.id).await?;
            official::bot(db, &bot.owner, "bot.activity_proof_over", &name, Some(&hosts.join(", "))).await;
        }
    }
    Ok(())
}

/// Asked through the service that forwards: only it speaks to these servers
async fn print(features: &FeaturesRoomActivities, bot: &Bot) -> Option<Print> {
    let ways = bot.room_app.as_ref()?.mappings.iter().map(|way| (way.prefix.clone(), way.target.clone())).collect();
    let ask = AskPrint { app: bot.id.clone(), ways, expires: revolt_database::voice::room_clock() / 1000 + 60 };
    let address = features.address.replace("{app}", &bot.id.to_ascii_lowercase());
    static CLIENT: LazyLock<reqwest::Client> =
        LazyLock::new(|| reqwest::Client::builder().timeout(Duration::from_secs(120)).build().expect("client"));
    let r = CLIENT.post(format!("{}/.zrzur/print", address.trim_end_matches('/'))).body(seal_ask_print(&features.key, &ask)).send().await.ok()?;
    if !r.status().is_success() {
        return None;
    }
    r.json().await.ok()
}

/// The proved hosts it forwards to
fn used(app: &RoomApp) -> Vec<String> {
    let bare = RoomApp { verified_hosts: vec![], ..app.clone() };
    let used = revolt_database::unproved_hosts(&bare);
    app.verified_hosts.iter().map(|host| host.host.clone()).filter(|host| used.contains(host)).collect()
}
