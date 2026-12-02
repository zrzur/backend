//! `POST /staff/desk/notify`: the desk's bot asks the platform to tell a
//! person about a decision on an official server, from Zrzur's official
//! accounts and in the person's language. The bot never writes the
//! message: the platform renders it from its own texts
//! ([`crate::util::official`]) and takes from the bot only facts it checks.
//!
//! - **Press mode** (`server.*` and `team.message`): the bot hands back the
//!   press in Haris HQ that led to it, which passes the desk's own checks
//!   ([`super::actor::press`]): genuine, single use and recent, in the
//!   desk's places, by a person holding an active staff grant now. No desk
//!   session or step-up: the server action itself is already done. Each
//!   kind belongs to an area ([`may_send`]): `server.*` is Trust & Safety's
//!   (`platform.reports.resolve`); `team.message`, free text from the
//!   official Zrzur account, is the owner's and Leadership's alone. Anyone
//!   else's press is Denied `staff.notify.<kind>` and `NotPrivileged`. The
//!   staff `reason`, `title` and `text` are cleaned, and the presser and
//!   the person told are recorded (`staff.notify.<kind>`).
//! - **Auto mode** (`auto.*`): no press and no free text but the person's
//!   own removed message, quoted back to them only (in a code block, at
//!   most 300 characters, under the platform's own words), so no staff or
//!   bot words reach the person; there is no presser. `why` is a code of
//!   [`official::AUTO_WHY`]; the person must be a member of the server, or
//!   have been removed or banned from it in the last 10 minutes; at most 5
//!   a person an hour.
//!
//! The server must carry the official flag (`flags & 1`); `"all"` (press
//! mode only) stands for the four official Zrzur servers. Answers 204.

use std::time::{Duration, SystemTime};

use revolt_database::{
    AuditLogQuery, AuditOutcome, AuditRecord, Channel, Database, RatelimitClaim, RatelimitEvent,
    RatelimitEventType, Server, StaffGrant, StaffPermission, User, record_platform_audit,
    staff_now, util::team_texts::plain,
};
use revolt_result::{Error, Result, create_error};
use rocket::{State, serde::json::Json};
use serde::Deserialize;
use ulid::Ulid;

use super::actor::{DataDeskInteraction, Expect, press};
use crate::util::official::{self, NoticeFacts};

const PATH: &str = "/staff/desk/notify";
/// The literal that stands for the four official Zrzur servers
const ALL_SERVERS: &str = "all";
/// Server flag of an official server (run by the Zrzur team)
const OFFICIAL_FLAG: i32 = 1;
/// Longest staff reason
const REASON_MAX: usize = 500;
/// Longest removed message quoted back
const MESSAGE_MAX: usize = 300;
/// Longest message of the team, and its heading
const TEAM_TEXT_MAX: usize = 1500;
const TITLE_MAX: usize = 100;
/// Longest timeout or ban the notice can name: ten years
const LONGEST_SECONDS: i64 = 10 * 366 * 24 * 60 * 60;
const HOUR: Duration = Duration::from_secs(60 * 60);
/// Notices a staff member's presses may send in an hour
const PRESSER_AN_HOUR: usize = 30;
/// Notices after a press one person may receive in an hour
const RECEIVED_AN_HOUR: usize = 20;
/// Automatic notices one person may receive in an hour
const AUTO_AN_HOUR: usize = 5;
/// How long after a removal or ban the person may still be told
const JUST_LEFT: Duration = Duration::from_secs(10 * 60);
/// The team rank that may speak for Zrzur (`team.message`), with the owner
const LEADERSHIP: &str = "leadership";

/// What the bot sends. `kind` is the message's key (`server.warn`,
/// `auto.removed`, `team.message`, ...), `user` the person told, `server`
/// an official server's id (or `"all"`). `duration_seconds` and `until`
/// (milliseconds since 1970, UTC) give a timeout's or ban's length; either
/// is enough. `room` and `better_room` name a channel of the server, by id
/// or by name.
#[derive(Deserialize, Debug, Clone, Default)]
pub struct DataNotify {
    pub interaction_id: Option<String>,
    pub token: Option<String>,
    pub kind: String,
    pub user: String,
    pub server: String,
    pub reason: Option<String>,
    pub duration_seconds: Option<i64>,
    pub until: Option<i64>,
    pub room: Option<String>,
    pub better_room: Option<String>,
    pub text: Option<String>,
    pub why: Option<String>,
    pub invite: Option<String>,
    pub title: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Press,
    Auto,
}

fn mode_of(kind: &str) -> Option<Mode> {
    if official::SERVER_KINDS.contains(&kind) || kind == official::TEAM_MESSAGE {
        Some(Mode::Press)
    } else if official::AUTO_KINDS.contains(&kind) {
        Some(Mode::Auto)
    } else {
        None
    }
}

fn invalid(what: &str) -> Error {
    create_error!(FailedValidation {
        error: format!("notify: {what}")
    })
}

/// Whether a press by someone holding `grant` (and the team ranks `ranks`)
/// may be turned into the notice `kind`: a decision on an official server
/// needs Trust & Safety's `platform.reports.resolve`; the team's own words
/// from the official Zrzur account (`team.message`) need the Owner grant or
/// the Leadership rank.
pub(super) fn may_send(kind: &str, grant: &StaffGrant, ranks: &[String], now: i64) -> bool {
    if kind == official::TEAM_MESSAGE {
        grant.is_owner(now)
            || (grant.is_active(now) && ranks.iter().any(|rank| rank == LEADERSHIP))
    } else {
        grant.effective(now).contains(&StaffPermission::ReportsResolve)
    }
}

/// A field the bot sent, trimmed; `None` when absent or empty
fn given(value: &Option<String>) -> Option<&str> {
    value.as_deref().map(str::trim).filter(|v| !v.is_empty())
}

/// # Desk: tell a person about a server decision
///
/// From Zrzur Safety (`server.*`, `auto.*`) or Zrzur (`team.message`), in
/// the person's language. 404 when the desk is off or the caller is not
/// its bot.
#[post("/desk/notify", data = "<data>")]
pub async fn notify(
    db: &State<Database>,
    user: User,
    data: Json<DataNotify>,
) -> Result<rocket_empty::EmptyResponse> {
    let data = data.into_inner();
    // only the desk's bot, only while the desk is on
    super::settings(&user).await?;
    let Some(mode) = mode_of(&data.kind) else {
        return Err(invalid("kind"));
    };
    match mode {
        Mode::Press => press_mode(db, &user, &data).await?,
        Mode::Auto => auto_mode(db, &user, &data).await?,
    }
    Ok(rocket_empty::EmptyResponse)
}

/// The person told: a person (not a bot, not an official account)
async fn target(db: &Database, id: &str) -> Result<User> {
    let target = db
        .fetch_user(id.trim())
        .await
        .map_err(|_| create_error!(NotFound))?;
    if target.bot.is_some() || target.official {
        return Err(create_error!(InvalidOperation));
    }
    Ok(target)
}

/// The official server named, or `None` for `"all"` (only where `all` is
/// allowed). Any server without the official flag is refused.
async fn official_server(db: &Database, id: &str, all: bool) -> Result<Option<Server>> {
    let id = id.trim();
    if id == ALL_SERVERS {
        return if all {
            Ok(None)
        } else {
            Err(create_error!(InvalidOperation))
        };
    }
    let server = db
        .fetch_server(id)
        .await
        .map_err(|_| create_error!(NotFound))?;
    if (server.flags.unwrap_or_default() & OFFICIAL_FLAG) == 0 {
        return Err(create_error!(InvalidOperation));
    }
    Ok(Some(server))
}

/// The length and end of a timeout or ban, from either field; both must
/// make sense (in the future, at most ten years)
fn timing(data: &DataNotify, now: i64) -> Result<(Option<i64>, Option<i64>)> {
    let seconds = match (data.duration_seconds, data.until) {
        (Some(seconds), _) => Some(seconds),
        (None, Some(until)) => Some((until - now) / 1000),
        (None, None) => None,
    };
    if seconds.is_some_and(|seconds| !(1..=LONGEST_SECONDS).contains(&seconds)) {
        return Err(invalid("duration_seconds"));
    }
    let until = data
        .until
        .or_else(|| seconds.map(|seconds| now + seconds * 1000));
    if until.is_some_and(|until| until <= now || until > now + LONGEST_SECONDS * 1000) {
        return Err(invalid("until"));
    }
    Ok((seconds, until))
}

/// Count one `kind` for `id` if it had fewer than `max` in the last hour
/// (counted and checked in one step, so two at once can't both pass): the
/// event's id, to give back if the notice is not sent; else
/// `Err(RateLimited)`
async fn paced(db: &Database, id: &str, kind: RatelimitEventType, max: usize) -> Result<String> {
    match RatelimitEvent::claim(db, id, kind, &[(HOUR, max)]).await? {
        RatelimitClaim::Counted(event) => Ok(event),
        RatelimitClaim::Over { resets_at, .. } => {
            let wait = resets_at
                .map(|at| (at - staff_now()).max(0) as u64)
                .unwrap_or(HOUR.as_millis() as u64);
            Err(create_error!(RateLimited {
                retry_after: wait,
                global: false,
            }))
        }
    }
}

/// A server's name as text in a message (no formatting, link or mention)
fn shown_name(server: &Server) -> String {
    plain(&server.name)
}

/// A channel of the server, by id or by name (a leading `#` allowed): its
/// own name, never the bot's words
async fn room(db: &Database, server: &Server, wanted: Option<&str>, field: &str) -> Result<String> {
    let wanted = wanted
        .map(|room| room.trim_start_matches('#').trim())
        .filter(|room| !room.is_empty())
        .ok_or_else(|| invalid(field))?;
    let channels = db.fetch_channels(&server.channels).await?;
    channels
        .iter()
        .find_map(|channel| match channel {
            Channel::TextChannel { id, name, .. } if id == wanted || name == wanted => {
                Some(plain(name))
            }
            _ => None,
        })
        .ok_or_else(|| create_error!(NotFound))
}

/// An invite of this server the bot made, as its link
async fn invite_link(db: &Database, server: &Server, given: Option<&str>) -> Result<String> {
    let given = given.ok_or_else(|| invalid("invite"))?;
    let code = given
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or_default();
    let plain_code = !code.is_empty()
        && code.len() <= 64
        && code
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if !plain_code {
        return Err(invalid("invite"));
    }
    match db.fetch_invite(code).await {
        Ok(revolt_database::Invite::Server { code, server: of, .. }) if of == server.id => {
            Ok(format!("https://zrzur.cc/{code}"))
        }
        _ => Err(create_error!(NotFound)),
    }
}

/// `server.*` and `team.message`: a staff member's press, checked like any
/// desk press, then the notice, recorded with the presser and the person
async fn press_mode(db: &Database, caller: &User, data: &DataNotify) -> Result<()> {
    // no press, no notice
    let (Some(interaction_id), Some(token)) = (given(&data.interaction_id), given(&data.token))
    else {
        return Err(create_error!(NotPrivileged));
    };
    let pressed = press(
        db,
        caller,
        &DataDeskInteraction {
            interaction_id: interaction_id.to_string(),
            token: token.to_string(),
        },
        Expect::AnyPress,
        PATH,
    )
    .await?;
    let presser = pressed.interaction.user_id.clone();
    let kind = data.kind.as_str();

    // the kind's own area: a grant of another area never speaks for it
    let ranks = if kind == official::TEAM_MESSAGE {
        db.fetch_staff_ranks(&presser)
            .await?
            .map(|ranks| ranks.ranks)
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    if !may_send(kind, &pressed.grant, &ranks, pressed.now) {
        let record = pressed.record(
            &format!("staff.notify.{kind}"),
            &format!("desk: {kind} outside the presser's area"),
        );
        record_platform_audit(db, record, AuditOutcome::Denied).await?;
        return Err(create_error!(NotPrivileged));
    }

    let target = target(db, &data.user).await?;
    let server = official_server(db, &data.server, true).await?;
    let mut facts = NoticeFacts {
        server: server.as_ref().map(shown_name),
        reason: given(&data.reason)
            .map(|reason| official::staff_text(reason, REASON_MAX))
            .unwrap_or_default(),
        ..Default::default()
    };
    let needs_reason = matches!(
        kind,
        "server.warn" | "server.timeout" | "server.kick" | "server.ban" | "server.ban_permanent"
    );
    if needs_reason && facts.reason.is_empty() {
        return Err(invalid("reason"));
    }
    if matches!(kind, "server.timeout" | "server.ban") {
        let (seconds, until) = timing(data, staff_now())?;
        let (Some(seconds), Some(until)) = (seconds, until) else {
            return Err(invalid("duration_seconds"));
        };
        facts.duration_seconds = Some(seconds);
        facts.until = Some(until);
    }
    if kind == "server.invite" {
        // an invite is to one server
        let Some(server) = &server else {
            return Err(create_error!(InvalidOperation));
        };
        facts.invite = invite_link(db, server, given(&data.invite)).await?;
    }
    if kind == official::TEAM_MESSAGE {
        facts.title = given(&data.title)
            .map(|title| official::staff_text(title, TITLE_MAX).replace('\n', " "))
            .filter(|title| !title.is_empty())
            .ok_or_else(|| invalid("title"))?;
        facts.text = given(&data.text)
            .map(|text| official::staff_text(text, TEAM_TEXT_MAX))
            .filter(|text| !text.is_empty())
            .ok_or_else(|| invalid("text"))?;
    }

    // a press cannot be turned into a flood: per presser, per person
    let by_presser = paced(db, &presser, RatelimitEventType::OfficialNotice, PRESSER_AN_HOUR).await?;
    let to_person = match paced(
        db,
        &target.id,
        RatelimitEventType::OfficialNoticeReceived,
        RECEIVED_AN_HOUR,
    )
    .await
    {
        Ok(event) => event,
        Err(error) => {
            let _ = RatelimitEvent::release(db, &by_presser).await;
            return Err(error);
        }
    };

    // recorded before it is sent (the audit fails closed)
    let mut record = pressed.record(
        &format!("staff.notify.{kind}"),
        &format!(
            "desk: {kind} in {}",
            server.as_ref().map(|s| s.id.as_str()).unwrap_or(ALL_SERVERS)
        ),
    );
    record.target_kind = Some("user".to_string());
    record.target_id = Some(target.id.clone());
    let written = if kind == official::TEAM_MESSAGE {
        format!("{}: {}", facts.title, facts.text)
    } else {
        facts.reason.clone()
    };
    record.reason = Some(written).filter(|written| !written.is_empty());
    if let Err(error) = record_platform_audit(db, record, AuditOutcome::Success).await {
        // not recorded, not sent: nothing counts
        let _ = RatelimitEvent::release(db, &by_presser).await;
        let _ = RatelimitEvent::release(db, &to_person).await;
        return Err(error);
    }

    official::desk_notice(db, &target.id, kind, &facts).await
}

/// Whether the person was removed or banned from the server in the last
/// 10 minutes (from the server's audit log)
async fn just_left(db: &Database, server: &Server, user: &str) -> Result<bool> {
    let since = Ulid::from_datetime(SystemTime::now() - JUST_LEFT).to_string();
    let recent = db
        .get_server_audit_logs(
            &server.id,
            AuditLogQuery {
                user: None,
                target: Some(user.to_string()),
                r#type: Some(vec!["MemberKick".to_string(), "BanCreate".to_string()]),
                before: None,
                after: Some(since),
                limit: 1,
            },
        )
        .await?;
    Ok(!recent.is_empty())
}

/// `auto.*`: no press and no staff words; the reason is a code, the person
/// is (or just was) a member, at most 5 an hour
async fn auto_mode(db: &Database, caller: &User, data: &DataNotify) -> Result<()> {
    // nothing but the person's own message is free text here
    for (field, value) in [
        ("reason", &data.reason),
        ("title", &data.title),
        ("invite", &data.invite),
    ] {
        if given(value).is_some() {
            return Err(invalid(field));
        }
    }
    let kind = data.kind.as_str();
    let why = given(&data.why);
    let why_ok = match why {
        Some(why) => official::AUTO_WHY.contains(&why),
        // only a message in the wrong room needs no reason code
        None => kind == "auto.wrong_room",
    };
    if !why_ok {
        return Err(invalid("why"));
    }

    let target = target(db, &data.user).await?;
    let Some(server) = official_server(db, &data.server, false).await? else {
        return Err(create_error!(InvalidOperation));
    };
    let member = db.fetch_member(&server.id, &target.id).await.is_ok();
    if !member && !just_left(db, &server, &target.id).await? {
        return Err(create_error!(NotFound));
    }

    let mut facts = NoticeFacts {
        server: Some(shown_name(&server)),
        why: why.map(str::to_string),
        room: room(db, &server, given(&data.room), "room").await?,
        ..Default::default()
    };
    match kind {
        "auto.removed" => {
            facts.text = official::quoted_message(given(&data.text).unwrap_or_default(), MESSAGE_MAX);
        }
        "auto.removed_timeout" => {
            let (seconds, _) = timing(data, staff_now())?;
            facts.duration_seconds = Some(seconds.ok_or_else(|| invalid("duration_seconds"))?);
        }
        _ => {
            facts.better_room = room(db, &server, given(&data.better_room), "better_room").await?;
            facts.text = given(&data.text)
                .map(|text| official::quoted_message(text, MESSAGE_MAX))
                .filter(|text| !text.is_empty())
                .ok_or_else(|| invalid("text"))?;
        }
    }

    let counted = paced(db, &target.id, RatelimitEventType::OfficialAutoNotice, AUTO_AN_HOUR).await?;
    let record = AuditRecord {
        actor_id: caller.id.clone(),
        action: format!("staff.notify.{kind}"),
        target_kind: Some("user".to_string()),
        target_id: Some(target.id.clone()),
        summary: Some(format!(
            "desk: {kind} in {} ({})",
            server.id,
            why.unwrap_or("-")
        )),
        ..Default::default()
    };
    if let Err(error) = record_platform_audit(db, record, AuditOutcome::Success).await {
        // not recorded, not sent: nothing counts
        let _ = RatelimitEvent::release(db, &counted).await;
        return Err(error);
    }

    official::desk_notice(db, &target.id, kind, &facts).await
}
