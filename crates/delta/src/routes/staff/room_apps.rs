//! Activities of bots in the admin console (proposal 0067): nobody publishes
//! one alone, and a bad one is off at once.
//!
//! - `platform.servers.read` or `platform.reviews.bots`: the list and one of
//!   them
//! - `platform.reviews.bots`: open one that waits, publish it (with every
//!   point of `CHECKS` ticked), or send it back with a note
//! - `platform.reviews.bots` or `platform.reports.resolve`: stop one (it ends
//!   in every room)
//! - `platform.reports.resolve`: lift that again
//!
//! Nobody decides about their own. Every change is in the platform audit log;
//! the owner is never told who it was.

use revolt_database::{
    decide_room_app, look_of, room_app_refused, room_app_waits, stop_room_app, voice::{end_app_sessions, take_up_review}, Bot, Database, StaffPermission,
};
use revolt_models::v0::{RoomApp, RoomAppState};
use revolt_result::{create_error, Result};
use rocket::{serde::json::Json, State};
use serde::{Deserialize, Serialize};

use super::form::{may, Form};
use super::{audited::audited, reason, StaffContext};

const PAGE: i64 = 50;

/// Also used to say what an activity came back for.
///
/// What a reviewer looks at and the server cannot see for itself; publishing
/// takes all of them. The panel has the words for each.
/// - `sign_in`: people sign in only through Zrzur
/// - `description`: it is what its page says
/// - `age`: the age fits what is in it
/// - `links`: terms, privacy and support open and are its own
/// - `permissions`: everything it asks for has a good reason
pub const CHECKS: [&str; 5] = ["sign_in", "description", "age", "links", "permissions"];

/// The ticked points in the order of `points`; one that is not known, or one
/// that is missing where all are needed, is refused
pub(super) fn ticked(points: &[&'static str], checks: &[String], all: bool) -> Result<Vec<&'static str>> {
    let ticks: Vec<_> = points.iter().copied().filter(|c| checks.iter().any(|t| t == c)).collect();
    if checks.iter().any(|t| !points.contains(&t.as_str())) || (all && ticks.len() < points.len()) {
        let need = format!("{} of {}", if all { "all" } else { "any" }, points.join(", "));
        return Err(revolt_result::failed_validation(vec![revolt_result::ValidationProblem::new("checks", &need)]));
    }
    Ok(ticks)
}

/// Who may look: the ones who see servers, and the ones who review bots
pub(super) async fn may_look(db: &Database, staff: &StaffContext) -> Result<()> {
    let reviewer = staff.has(StaffPermission::ReviewsBots) && !staff.has(StaffPermission::ServersRead);
    staff.require(db, if reviewer { StaffPermission::ReviewsBots } else { StaffPermission::ServersRead }).await?;
    on().await
}

/// None of these pages is there while this host has no activities. Asked after
/// the permission.
pub(super) async fn on() -> Result<()> {
    if revolt_config::config().await.features.room_activities.enabled {
        Ok(())
    } else {
        Err(create_error!(FeatureDisabled { feature: "room_activities".to_string() }))
    }
}

#[derive(Serialize)]
pub struct ActivityEntry {
    pub bot_id: String,
    pub name: String,
    pub owner_id: String,
    pub owner_username: Option<String>,
    pub terms_of_service_url: String,
    pub privacy_policy_url: String,
    pub support_url: String,
    /// All of it: addresses, proofs, what it asks for, `revision`
    pub activity: RoomApp,
}

/// The name that waits, or the approved one; what the bot is called now only
/// before it was ever sent in
fn name_of(app: &RoomApp, user: Option<&revolt_database::User>) -> String {
    let look = app.new_look.as_ref().or(app.look.as_ref().filter(|_| app.state != RoomAppState::Testing));
    look.map(|look| look.name.clone()).or_else(|| user.map(|user| look_of(user).name)).unwrap_or_default()
}

async fn entries(db: &Database, bots: Vec<Bot>) -> Result<Vec<ActivityEntry>> {
    let ids: Vec<String> = bots.iter().flat_map(|b| [b.id.clone(), b.owner.clone()]).collect();
    let users = db.fetch_users(&ids).await?;
    let find = |id: &str| users.iter().find(|u| u.id == id);
    Ok(bots
        .into_iter()
        .filter_map(|bot| {
            let user = find(&bot.id);
            Some(ActivityEntry {
                name: name_of(bot.room_app.as_ref()?, user),
                owner_username: find(&bot.owner).map(|u| u.username.clone()),
                activity: bot.room_app?,
                bot_id: bot.id,
                owner_id: bot.owner,
                terms_of_service_url: bot.terms_of_service_url,
                privacy_policy_url: bot.privacy_policy_url,
                support_url: bot.support_url,
            })
        })
        .collect())
}

async fn entry(db: &Database, bot: Bot) -> Result<Json<ActivityEntry>> {
    entries(db, vec![bot]).await?.pop().map(Json).ok_or_else(|| create_error!(NotFound))
}

/// # Activities of bots
///
/// `state` is review (default; with published ones whose new name or picture
/// waits: `activity.new_look`), published, paused, testing, draft or all;
/// 50 at a time, by the bot's id. `activity.stopped` tells a stop by the
/// platform from the owner's own pause.
#[get("/room-apps?<state>&<after>")]
pub async fn list(
    db: &State<Database>,
    staff: StaffContext,
    state: Option<&str>,
    after: Option<&str>,
) -> Result<Json<Vec<ActivityEntry>>> {
    may_look(db, &staff).await?;
    let state = match state {
        None | Some("review") => Some(RoomAppState::Review),
        Some("published") => Some(RoomAppState::Published),
        Some("paused") => Some(RoomAppState::Paused),
        Some("testing") => Some(RoomAppState::Testing),
        Some("draft") => Some(RoomAppState::Draft),
        Some("all") => None,
        _ => return Err(create_error!(InvalidOperation)),
    };
    entries(db, db.fetch_room_apps(state, after, PAGE).await?).await.map(Json)
}

#[derive(Serialize)]
pub struct ActivityChanged {
    pub bot_id: String,
    pub name: String,
    pub changes: Vec<revolt_database::RoomAppPrintChange>,
    /// Published, and its page has not come for two days or more: since when
    #[serde(skip_serializing_if = "Option::is_none")]
    pub away_since: Option<i64>,
    /// Published, and its page has not been seen since then: there is nothing
    /// yet to compare it with
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub no_first_look: bool,
}

/// Longer than this without a page is worth a word
const AWAY_MS: i64 = 2 * 24 * 60 * 60 * 1000;

/// # Published activities whose pages changed
///
/// Once a day the start page and its scripts are compared with the day
/// before; these are other ones since then, in the last 30 days, the newest
/// first. A change is no fault: games are updated. It says where to look.
/// Before them those whose page cannot be looked at.
#[get("/room-apps/changes")]
pub async fn changes(db: &State<Database>, staff: StaffContext) -> Result<Json<Vec<ActivityChanged>>> {
    may_look(db, &staff).await?;
    let now = revolt_database::safety_now();
    let since = now - 30 * 24 * 60 * 60 * 1000;
    let mut prints = db.fetch_room_app_prints_to_check(since, now - AWAY_MS).await?;
    for print in &mut prints {
        print.away_since = print.away_since.filter(|at| *at <= now - AWAY_MS);
        print.changes.retain(|change| change.at >= since);
    }
    prints.sort_by_key(|print| {
        let unseen = print.away_since.is_some() || print.parts.is_empty();
        std::cmp::Reverse((unseen, print.changes.last().map(|change| change.at)))
    });
    prints.truncate(100);
    for print in prints.iter_mut().filter(|print| print.away_since.is_some() || print.parts.is_empty()) {
        // nobody looks at one that is not open to everybody
        let app = crate::routes::channels::room_apps::there(db.fetch_bot(&print.id).await)?.and_then(|bot| bot.room_app);
        if app.is_none_or(|app| app.state != RoomAppState::Published) {
            (print.away_since, print.parts) = (None, vec![Default::default()]);
        }
    }
    prints.retain(|print| print.away_since.is_some() || print.parts.is_empty() || !print.changes.is_empty());
    let ids: Vec<String> = prints.iter().map(|print| print.id.clone()).collect();
    let names: std::collections::HashMap<String, String> = db.fetch_users(&ids).await?.into_iter().map(|user| (user.id, user.username)).collect();
    let shown = prints.into_iter().filter_map(|mut print| {
        print.changes.reverse();
        Some(ActivityChanged {
            name: names.get(&print.id)?.clone(),
            bot_id: print.id,
            changes: print.changes,
            away_since: print.away_since,
            no_first_look: print.parts.is_empty(),
        })
    });
    Ok(Json(shown.collect()))
}

/// # One activity
///
/// Like an entry of the list, in every state.
#[get("/room-apps/<id>")]
pub async fn detail(db: &State<Database>, staff: StaffContext, id: &str) -> Result<Json<ActivityEntry>> {
    may_look(db, &staff).await?;
    entry(db, db.fetch_bot(id).await?).await
}

#[derive(Deserialize)]
pub struct DataDecide {
    pub approve: bool,
    /// The `revision` the reviewer looked at: only that one is published
    pub revision: i64,
    /// Shown to the owner; required to send it back
    pub note: Option<String>,
    /// The points of `CHECKS` the reviewer ticked: all of them to publish
    #[serde(default)]
    pub checks: Vec<String>,
    /// To send it back: the points of `CHECKS` it is about, for the owner to
    /// read in their language beside the note
    #[serde(default)]
    pub points: Vec<String>,
}

/// # Decide about an activity
#[post("/room-apps/<id>", data = "<data>")]
pub async fn decide(
    db: &State<Database>,
    staff: StaffContext,
    id: &str,
    data: Form<DataDecide, may::ReviewBots>,
) -> Result<Json<ActivityEntry>> {
    staff.require(db, StaffPermission::ReviewsBots).await?;
    on().await?;
    let note = match data.note.as_deref().map(str::trim).filter(|n| !n.is_empty()) {
        Some(note) => Some(reason(note)?),
        None if data.approve => None,
        None => {
            return Err(revolt_result::failed_validation(vec![revolt_result::ValidationProblem::new("note", "required")]));
        }
    };
    let ticks = ticked(&CHECKS, &data.checks, data.approve)?;
    let points = if data.approve { vec![] } else { ticked(&CHECKS, &data.points, false)? };
    let mut bot = db.fetch_bot(id).await?;
    if bot.owner == staff.user.id {
        return Err(create_error!(NotPrivileged));
    }
    let old = bot.room_app.clone().ok_or_else(|| create_error!(NotFound))?;
    if old.revision != data.revision {
        return Err(create_error!(OperationFailed));
    }
    if data.approve && !revolt_database::bot_may_receive(db, &bot).await {
        return Err(room_app_refused(&[("bot_off".to_owned(), None)]));
    }
    if data.approve {
        // its owner may have taken one away since it was sent in
        crate::routes::bots::room_app::complete(&old, &bot)?;
    }
    let local = revolt_config::config().await.features.room_activities.local_targets();
    // a note to an approval is for the log only
    let app = decide_room_app(&old, data.approve, note.clone().filter(|_| !data.approve), points.iter().map(|p| p.to_string()).collect(), local)?;
    // only its name and picture were asked about: it goes on
    let live = room_app_waits(&old) == Some(RoomAppState::Published);
    let off = old.state == RoomAppState::Paused;
    let mut record = staff.record("staff.room_app.review", Some(StaffPermission::ReviewsBots));
    record.target_kind = Some("bot".to_string());
    record.target_id = Some(bot.id.clone());
    record.reason = note.clone();
    let what = if data.approve { "approve" } else { "send back" };
    let mut summary = format!("{what} revision={} checks={}", old.revision, ticks.join(","));
    if !points.is_empty() {
        summary.push_str(&format!(" for={}", points.join(",")));
    }
    if live {
        summary += " name and picture only";
    }
    if off {
        summary += " while its owner has it off";
    }
    record.summary = Some(summary);
    audited(db, record, crate::routes::bots::room_app::keep(db, &bot.id, &old, &app)).await?;
    // open pages were a tester's, with the test address
    if !live {
        end_app_sessions(&bot.id).await?;
    }
    bot.room_app = Some(app);
    // in the background: a server that is slow holds up no decision
    if data.approve && !live {
        crate::util::activity_upkeep::approved(db, &bot).await;
    }
    let key = match (data.approve, live) {
        (true, false) if off => "bot.activity_approved_off",
        (true, false) => "bot.activity_published",
        (false, false) => "bot.activity_returned",
        (true, true) => "bot.activity_look_approved",
        (false, true) => "bot.activity_look_returned",
    };
    tell(db, &bot, key, note.as_deref()).await;
    entry(db, bot).await
}

#[derive(Deserialize)]
pub struct DataTakeUp {
    /// The `revision` to look at: only that one opens
    pub revision: i64,
}

/// # Take up an activity for review
///
/// For an hour the reviewer may open this revision in a voice room of a
/// server that has bots' activities on, like a tester, and without being
/// one: with the addresses that would be published. Another revision or a
/// decision ends it.
#[post("/room-apps/<id>/take-up", data = "<data>")]
pub async fn take_up(db: &State<Database>, staff: StaffContext, id: &str, data: Form<DataTakeUp, may::ReviewBots>) -> Result<Json<ActivityEntry>> {
    staff.require(db, StaffPermission::ReviewsBots).await?;
    on().await?;
    let bot = db.fetch_bot(id).await?;
    if bot.owner == staff.user.id {
        return Err(create_error!(NotPrivileged));
    }
    let app = bot.room_app.as_ref().ok_or_else(|| create_error!(NotFound))?;
    if room_app_waits(app) != Some(RoomAppState::Review) || app.revision != data.revision {
        return Err(create_error!(OperationFailed));
    }
    let mut record = staff.record("staff.room_app.take_up", Some(StaffPermission::ReviewsBots));
    record.target_kind = Some("bot".to_string());
    record.target_id = Some(bot.id.clone());
    record.summary = Some(format!("revision={}", app.revision));
    audited(db, record, take_up_review(&staff.user.id, &bot.id, app.revision)).await?;
    entry(db, bot).await
}

async fn tell(db: &Database, bot: &Bot, key: &str, note: Option<&str>) {
    let name = crate::util::official::bot_name(db, &bot.id).await;
    // the team's words arrive as they were written, not as formatting
    let note = note.map(super::desk::view::escape_markdown);
    crate::util::official::bot(db, &bot.owner, key, &name, note.as_deref()).await;
}

#[derive(Deserialize)]
pub struct DataReason {
    /// Shown to the owner when it is stopped
    pub reason: String,
}

/// # Stop an activity
///
/// Nobody can open it any more and it ends in every room at once. Works in
/// every state, also while bots' activities (`apps`) are switched off.
#[post("/room-apps/<id>/stop", data = "<data>")]
pub async fn stop(db: &State<Database>, staff: StaffContext, id: &str, data: Form<DataReason, may::StopActivities>) -> Result<Json<ActivityEntry>> {
    switch(db, &staff, id, &data.reason, true).await
}

/// # Lift the stop of an activity
///
/// It is back where it was before; what its owner changed meanwhile needs a
/// new review.
#[post("/room-apps/<id>/resume", data = "<data>")]
pub async fn resume(db: &State<Database>, staff: StaffContext, id: &str, data: Form<DataReason, may::Reports>) -> Result<Json<ActivityEntry>> {
    switch(db, &staff, id, &data.reason, false).await
}

/// Who may stop one: the ones who close reports, and the ones who review bots,
/// who see first that something is wrong. Lifting it is not a reviewer's.
pub(super) fn stops_with(staff: &StaffContext) -> StaffPermission {
    let reviewer = staff.has(StaffPermission::ReviewsBots) && !staff.has(StaffPermission::ReportsResolve);
    if reviewer { StaffPermission::ReviewsBots } else { StaffPermission::ReportsResolve }
}

async fn switch(db: &Database, staff: &StaffContext, id: &str, why: &str, stop: bool) -> Result<Json<ActivityEntry>> {
    let needs = if stop { stops_with(staff) } else { StaffPermission::ReportsResolve };
    staff.require(db, needs).await?;
    on().await?;
    let why = reason(why)?;
    let mut bot = db.fetch_bot(id).await?;
    if bot.owner == staff.user.id && !stop {
        return Err(create_error!(NotPrivileged));
    }
    let change = |app: Option<&RoomApp>| {
        let app = app.ok_or_else(|| create_error!(NotFound))?;
        Ok::<_, revolt_result::Error>((app.revision, stop_room_app(app, stop, Some(why.clone()).filter(|_| stop))?))
    };
    // refused before it is written down
    change(bot.room_app.as_ref())?;
    let mut record = staff.record(
        if stop { "staff.room_app.stop" } else { "staff.room_app.resume" },
        Some(needs),
    );
    record.target_kind = Some("bot".to_string());
    record.target_id = Some(bot.id.clone());
    record.reason = Some(why.clone());
    record.summary = Some(format!("owner={}", bot.owner));
    let app = audited(db, record, async {
        // an owner who saves again and again does not keep it running
        for _ in 0..10 {
            let (revision, app) = change(db.fetch_bot(id).await?.room_app.as_ref())?;
            if db.save_room_app(id, Some(revision), Some(&app)).await? {
                return Ok(app);
            }
        }
        Err(create_error!(OperationFailed))
    })
    .await?;
    bot.room_app = Some(app);
    if stop {
        end_app_sessions(&bot.id).await?;
    }
    tell(db, &bot, if stop { "bot.activity_stopped" } else { "bot.activity_resumed" }, Some(&why).filter(|_| stop).map(String::as_str)).await;
    entry(db, bot).await
}
