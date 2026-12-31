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
use revolt_database::{print_away, print_to_come, printed, proofs_seen, voice::end_app_sessions, Bot, Database, ProofsSeen, DNS_RECORD_PREFIX, WEBSITE_PATH};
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
    if !settings.features.room_activities.apps_on() {
        return Ok(());
    }
    crate::routes::bots::room_app_links::forget(db, None, now).await?;
    let bots = db.fetch_published_room_apps(APPS).await?;
    look_at_proofs(db, key, &settings.hosts.api, &bots, now).await;
    look_at_pages(db, &settings.features.room_activities, &bots, now).await
}

/// The pages of these activities, against what they looked like before
pub async fn look_at_pages(db: &Database, features: &FeaturesRoomActivities, bots: &[Bot], now: i64) -> Result<()> {
    for bot in bots {
        let look = look_at_page(features, bot).await;
        let before = db.fetch_room_app_print(&bot.id).await?;
        let record = match look {
            Look::Page(parts) => printed(before, &bot.id, parts, now),
            // the team hears of it when it goes on
            Look::Away => print_away(before, &bot.id, now),
            Look::NotAsked => continue,
        };
        db.save_room_app_print(&record).await?;
    }
    Ok(())
}

/// The team published this version: what its page looks like now is what every
/// later look is compared with. Nobody waits for it, and until it is there the
/// record says that the first look is missing.
pub async fn approved(db: &Database, bot: &Bot) {
    let now = revolt_database::safety_now();
    let noted = async {
        let before = db.fetch_room_app_print(&bot.id).await?;
        db.save_room_app_print(&print_to_come(before, &bot.id, now)).await
    };
    if let Err(error) = noted.await {
        log::error!("the first look at {} was not noted: {error:?}", bot.id);
    }
    let (db, bot) = (db.clone(), bot.clone());
    tokio::spawn(async move {
        // the daily round goes on where this ends
        for wait in [0, 60, 10 * 60] {
            tokio::time::sleep(Duration::from_secs(wait)).await;
            match first_look(&db, &bot, now).await {
                Ok(false) => {}
                Ok(true) => return,
                Err(error) => log::warn!("the first look at {} failed: {error:?}", bot.id),
            }
        }
    });
}

/// Whether there is nothing more to do for the version published at `at`
async fn first_look(db: &Database, bot: &Bot, at: i64) -> Result<bool> {
    let look = look_at_page(&config().await.features.room_activities, bot).await;
    let now = revolt_database::safety_now();
    let before = db.fetch_room_app_print(&bot.id).await?;
    // looked at meanwhile, published again, or gone
    let Some(before) = before.filter(|before| before.parts.is_empty() && before.at == at) else { return Ok(true) };
    match look {
        Look::Page(parts) => db.save_room_app_print(&printed(Some(before), &bot.id, parts, now)).await.map(|_| true),
        Look::Away => db.save_room_app_print(&print_away(Some(before), &bot.id, now)).await.map(|_| false),
        Look::NotAsked => Ok(false),
    }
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

/// What came of a look at a page
#[derive(Clone)]
pub enum Look {
    Page(Print),
    /// Its server gave no start page
    Away,
    /// Our own service did not answer: that says nothing about the page
    NotAsked,
}

/// Tests: what the pages of these bots look like
#[cfg(test)]
pub static TEST_LOOKS: LazyLock<std::sync::Mutex<HashMap<String, Look>>> = LazyLock::new(Default::default);

/// Asked through the service that forwards: only it speaks to these servers
async fn look_at_page(features: &FeaturesRoomActivities, bot: &Bot) -> Look {
    #[cfg(test)]
    if let Some(look) = TEST_LOOKS.lock().unwrap().get(&bot.id) {
        return look.clone();
    }
    let Some(app) = &bot.room_app else { return Look::NotAsked };
    let ways = app.mappings.iter().map(|way| (way.prefix.clone(), way.target.clone())).collect();
    let ask = AskPrint { app: bot.id.clone(), ways, expires: revolt_database::voice::room_clock() / 1000 + 60 };
    let address = features.address.replace("{app}", &bot.id.to_ascii_lowercase());
    static CLIENT: LazyLock<reqwest::Client> =
        LazyLock::new(|| reqwest::Client::builder().timeout(Duration::from_secs(120)).build().expect("client"));
    let r = CLIENT.post(format!("{}/.zrzur/print", address.trim_end_matches('/'))).body(seal_ask_print(&features.key, &ask)).send().await;
    match r {
        Ok(r) if r.status().is_success() => r.json().await.map_or(Look::NotAsked, Look::Page),
        Ok(r) if r.status() == reqwest::StatusCode::FAILED_DEPENDENCY => Look::Away,
        // the API runs without it, but no changed page would ever be noticed
        Ok(r) => {
            log::warn!("the activities service answered {} to the API: pages are not compared today", r.status());
            Look::NotAsked
        }
        Err(error) => {
            log::warn!("the API does not reach features.room_activities.address from where it runs, so pages are not compared: {}", error.without_url());
            Look::NotAsked
        }
    }
}

/// The proved hosts it forwards to
fn used(app: &RoomApp) -> Vec<String> {
    let bare = RoomApp { verified_hosts: vec![], ..app.clone() };
    let used = revolt_database::unproved_hosts(&bare);
    app.verified_hosts.iter().map(|host| host.host.clone()).filter(|host| used.contains(host)).collect()
}
