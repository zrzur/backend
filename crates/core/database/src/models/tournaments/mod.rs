//! Tournaments (proposal 0006): the rules shared by the API and crond.
//!
//! Who may do what: organisers hold Manage Tournaments (Manage Server
//! implies it) and are not timed out; referees are named on the tournament
//! (organisers referee too); a captain acts for their team (the person
//! itself when solo). Every organiser and referee decision is written to
//! `tournament_log`.
//!
//! Writes that race (two captains reporting, a referee and crond) go through
//! `updated_at`: a write lands only if nobody wrote since the read, and the
//! loser of the race reads again and retries. Moving a bracket on writes the
//! decided match first, then the matches it feeds; the sides of a fed match
//! always follow the results of the matches feeding it (`bracket::refeed`),
//! so a crash or a lost race halfway is mended by the next change. Entries
//! carry a `revision` and are written the same way.

pub mod bracket;
pub mod calendar;
pub mod notices;
mod ops;
pub mod veto;

use std::collections::{HashMap, HashSet};

use iso8601_timestamp::{Duration, Timestamp};
use rand::seq::SliceRandom;
use revolt_config::{config, PerkLimits};
use revolt_models::v0::{
    self, Tournament, TournamentBracket, TournamentDecision, TournamentFormat,
    TournamentLogAction, TournamentLogEntry, TournamentMatch, TournamentMatchStatus,
    TournamentParticipant, TournamentParticipantStatus as PS, TournamentResult, TournamentSlot,
    TournamentStanding, TournamentStatus, TournamentTransition,
    TournamentCommentaryClosedReason,
};
use revolt_permissions::{calculate_server_permissions, ChannelPermission, OverrideField};
use revolt_result::{Error, Result};
use ulid::Ulid;

use crate::events::client::EventV1;
use crate::util::permissions::DatabasePermissionQuery;
use crate::{
    server_limits, Category, Channel, Database, Member, PartialMember, PartialServer, Server,
    SystemMessage, User,
};

pub use bracket::BestOf;
pub use notices::*;
pub use ops::*;

/// Invitations a team may have open at once
pub const MAX_TEAM_INVITED: usize = 10;
/// A match room stays this long after its match was decided
pub const ROOM_HOURS: i64 = 1;
/// A match both sides started that has had no result for this long goes to
/// a referee, so it is not shown as played (LIVE) for ever (owner, 2026-12-08)
pub const STALE_RUNNING_HOURS: i64 = 3;
/// Entries read at once
pub const PAGE: i64 = 100;
/// Slow mode of the commentary room's chat (seconds)
pub const COMMENTARY_SLOWMODE: u64 = 5;

const TALK: i64 = ChannelPermission::ViewChannel as i64
    | ChannelPermission::ReadMessageHistory as i64
    | ChannelPermission::SendMessage as i64
    | ChannelPermission::SendEmbeds as i64
    | ChannelPermission::UploadFiles as i64
    | ChannelPermission::React as i64
    | ChannelPermission::Connect as i64
    | ChannelPermission::Speak as i64
    | ChannelPermission::Listen as i64
    | ChannelPermission::Video as i64;

/// Everyone in the commentary room: listen and write, never speak or show
const LISTEN: i64 = ChannelPermission::ViewChannel as i64
    | ChannelPermission::ReadMessageHistory as i64
    | ChannelPermission::SendMessage as i64
    | ChannelPermission::React as i64
    | ChannelPermission::Connect as i64
    | ChannelPermission::Listen as i64;
const NO_VOICE: i64 = ChannelPermission::Speak as i64 | ChannelPermission::Video as i64;

/// The config name of a format (the key `tournament_formats` lists them)
pub fn format_name(format: TournamentFormat) -> &'static str {
    match format {
        TournamentFormat::SingleElimination => "SingleElimination",
        TournamentFormat::DoubleElimination => "DoubleElimination",
        TournamentFormat::RoundRobin => "RoundRobin",
        TournamentFormat::GroupsKnockout => "GroupsKnockout",
    }
}

/// Whether the server's limits allow a format
pub fn allows_format(limits: &PerkLimits, format: TournamentFormat) -> bool {
    limits.allows("tournament_formats", format_name(format))
}

/// What a commentator may do on top of listening: speak, and share their
/// screen when the server's limits allow it
fn commentator_rights(limits: &PerkLimits) -> OverrideField {
    let mut a = LISTEN | ChannelPermission::Speak as i64;
    if limits.flag("tournament_commentary_screen") {
        a |= ChannelPermission::Video as i64;
    }
    OverrideField { a, d: 0 }
}

pub fn conflict(reason: &str) -> Error {
    create_error!(TournamentConflict {
        reason: reason.to_string()
    })
}

pub fn invalid(field: &str, reason: &str) -> Error {
    create_error!(TournamentInvalid {
        field: field.to_string(),
        reason: reason.to_string()
    })
}

pub fn ineligible(reason: &str) -> Error {
    create_error!(TournamentIneligible {
        reason: reason.to_string(),
        user: None
    })
}

/// A rostered player of a Zrzur team may not play: the same refusal, naming
/// them
pub fn ineligible_player(error: Error, user: &str) -> Error {
    match error.error_type {
        revolt_result::ErrorType::TournamentIneligible { reason, .. } => {
            create_error!(TournamentIneligible {
                reason,
                user: Some(user.to_string())
            })
        }
        _ => error,
    }
}

/// Bracket order: groups and league, winners, losers, grand final; then
/// round and place
fn bracket_rank(bracket: &TournamentBracket) -> (u32, u32) {
    match bracket {
        TournamentBracket::League => (0, 0),
        TournamentBracket::Group { index } => (0, *index),
        TournamentBracket::Winners => (1, 0),
        TournamentBracket::Losers => (2, 0),
        TournamentBracket::GrandFinal => (3, 0),
    }
}

pub fn sort_matches(matches: &mut [TournamentMatch]) {
    matches.sort_by(|a, b| {
        (bracket_rank(&a.bracket), a.round, a.position, &a.id).cmp(&(
            bracket_rank(&b.bracket),
            b.round,
            b.position,
            &b.id,
        ))
    });
}

/// A time in whole milliseconds (what MongoDB keeps of it)
pub fn whole_ms(time: Timestamp) -> Timestamp {
    let ms = time.duration_since(Timestamp::UNIX_EPOCH).whole_milliseconds() as i64;
    Timestamp::UNIX_EPOCH + Duration::milliseconds(ms)
}

/// A new `updated_at`: now, but always after the one before, so a write
/// based on an old copy can never match. In whole milliseconds: MongoDB
/// keeps no more, and a stamp it would round could not be matched again.
pub fn next_stamp(previous: Timestamp) -> Timestamp {
    let now = whole_ms(Timestamp::now_utc());
    let after = whole_ms(previous) + Duration::milliseconds(1);
    if now > after {
        now
    } else {
        after
    }
}

/// Tournaments are on for this instance
pub async fn tournaments_feature_on() -> bool {
    config().await.features.tournaments.enabled
}

/// Tournaments are on in this server
pub fn tournaments_on(server: &Server) -> bool {
    server.tournaments.as_ref().is_some_and(|t| t.enabled)
}

/// Holds Manage Tournaments (Manage Server implies it) and is not timed out
pub async fn can_manage_tournaments(
    db: &Database,
    user: &User,
    server: &Server,
    member: &Member,
) -> bool {
    if member.in_timeout() {
        return false;
    }
    let mut query = DatabasePermissionQuery::new(db, user)
        .server(server)
        .member(member);
    let permissions = calculate_server_permissions(&mut query).await;
    permissions.has_channel_permission(ChannelPermission::ManageTournaments)
        || permissions.has_channel_permission(ChannelPermission::ManageServer)
}

pub fn is_named_referee(tournament: &Tournament, user: &str) -> bool {
    tournament.referees.iter().any(|id| id == user)
}

pub fn is_commentator(tournament: &Tournament, user: &str) -> bool {
    tournament
        .commentary
        .as_ref()
        .is_some_and(|c| c.commentators.iter().any(|id| id == user))
}

/// What is for the server's members stays there: no account ids, channels,
/// roles or registration questions for people outside the server (public
/// pages, Discover cards, profiles, and non-members reading the server's
/// tournament routes)
pub fn strip_tournament_private(tournament: &mut Tournament) {
    tournament.referees.clear();
    tournament.announce_channel = None;
    tournament.participant_role = None;
    tournament.champion_role = None;
    tournament.room_category = None;
    tournament.commentary_channel = None;
    tournament.questions.clear();
    tournament.creator = String::new();
    tournament.mvp = None;
    if let Some(c) = &mut tournament.commentary {
        c.commentators.clear();
    }
}

/// Write an entry of the tournament's log. `actor` empty: Zrzur on schedule.
pub async fn log_tournament(
    db: &Database,
    tournament: &str,
    actor: &str,
    action: TournamentLogAction,
    target: Option<String>,
    reason: Option<String>,
) {
    let entry = TournamentLogEntry {
        id: Ulid::new().to_string(),
        tournament: tournament.to_string(),
        actor: actor.to_string(),
        action,
        target,
        reason,
        at: Timestamp::now_utc(),
    };
    if let Err(error) = db.insert_tournament_log(&entry).await {
        log::error!("tournament log {}: {error:?}", entry.tournament);
    }
}

/// A picture of a source as clients get it: through this server's proxy
/// (an address on the proxy already stays), none without a proxy
pub fn proxied_picture(url: &str, hosts: &crate::util::activity::Hosts) -> Option<String> {
    if hosts.january.is_empty() {
        return None;
    }
    if url.starts_with(&format!("{}/", hosts.january)) {
        return Some(url.to_string());
    }
    Some(format!(
        "{}/proxy?url={}",
        hosts.january,
        crate::util::activity::encode_query(url)
    ))
}

/// A tournament as clients get it: the game's pictures are stored as the
/// source's addresses and sent through the proxy as it is configured now,
/// so a new proxy host never breaks old tournaments
pub fn present_tournament(tournament: &mut Tournament, hosts: &crate::util::activity::Hosts) {
    if let Some(game) = &mut tournament.game_ref {
        game.cover = game.cover.take().and_then(|url| proxied_picture(&url, hosts));
        game.icon = game.icon.take().and_then(|url| proxied_picture(&url, hosts));
    }
}

/// [present_tournament] with the configured proxy
pub async fn presented(mut tournament: Tournament) -> Tournament {
    if tournament.game_ref.is_some() {
        let hosts = crate::util::activity::Hosts::from_config().await;
        present_tournament(&mut tournament, &hosts);
    }
    tournament
}

/// Tell the server's members (drafts stay with the organisers)
pub async fn publish_tournament(tournament: &Tournament) {
    if tournament.status != TournamentStatus::Draft {
        EventV1::TournamentUpdate(presented(tournament.clone()).await)
            .p(tournament.server.clone())
            .await;
    }
}

pub async fn publish_participant(participant: &TournamentParticipant) {
    // everyone in the server gets it: the answers and invitations stay out
    let mut participant = participant.clone();
    participant.answers.clear();
    participant.invited.clear();
    participant.invited_substitutes.clear();
    EventV1::TournamentParticipantUpdate {
        server: participant.server.clone(),
        participant: participant.clone(),
    }
    .p(participant.server.clone())
    .await;
}

pub async fn publish_match(server: &str, m: &TournamentMatch) {
    // everyone in the server gets it: the sides' reports stay out
    let mut m = m.clone();
    m.reports = Default::default();
    EventV1::TournamentMatchUpdate {
        server: server.to_string(),
        r#match: m,
    }
    .p(server.to_string())
    .await;
}

/// Write a tournament read at `updated_at`; false when somebody wrote it
/// meanwhile. Tells the members on success.
pub async fn save_tournament(db: &Database, tournament: &mut Tournament) -> Result<bool> {
    let previous = tournament.updated_at;
    tournament.updated_at = next_stamp(previous);
    if db.update_tournament(tournament, previous).await? {
        publish_tournament(tournament).await;
        Ok(true)
    } else {
        tournament.updated_at = previous;
        Ok(false)
    }
}

/// Change a tournament with retries: `change` runs on a fresh copy each
/// time and may refuse. Returns the saved tournament.
pub async fn change_tournament(
    db: &Database,
    id: &str,
    mut change: impl FnMut(&mut Tournament) -> Result<()>,
) -> Result<Tournament> {
    for _ in 0..8 {
        let mut tournament = db.fetch_tournament(id).await?;
        change(&mut tournament)?;
        if save_tournament(db, &mut tournament).await? {
            return Ok(tournament);
        }
    }
    Err(conflict("busy"))
}

/// `change_tournament` without telling the members (bookkeeping fields)
async fn change_tournament_quietly(
    db: &Database,
    id: &str,
    mut change: impl FnMut(&mut Tournament) -> Result<()>,
) -> Result<Tournament> {
    for _ in 0..8 {
        let mut tournament = db.fetch_tournament(id).await?;
        change(&mut tournament)?;
        let previous = tournament.updated_at;
        tournament.updated_at = next_stamp(previous);
        if db.update_tournament(&tournament, previous).await? {
            return Ok(tournament);
        }
    }
    Err(conflict("busy"))
}

/// Post a system message in the tournament's announcement channel
pub async fn announce(db: &Database, tournament: &Tournament, message: SystemMessage) {
    let Some(channel) = &tournament.announce_channel else {
        return;
    };
    let Ok(found) = db.fetch_channel(channel).await else {
        return;
    };
    if found.server() != Some(tournament.server.as_str()) {
        return;
    }
    let mut message = message.into_message(channel.clone());
    if let Err(error) = message
        .send_without_notifications(db, None, None, false, false, false)
        .await
    {
        log::warn!("tournament announcement {}: {error:?}", tournament.id);
    }
}

/// Give or take a role from people (members of the server only; a role the
/// server no longer has is skipped)
pub async fn set_role(
    db: &Database,
    server: &str,
    role: &Option<String>,
    users: &[String],
    give: bool,
) {
    let Some(role) = role else { return };
    let Ok(found) = db.fetch_server(server).await else {
        return;
    };
    if !found.roles.contains_key(role) {
        return;
    }
    for user in users {
        let Ok(mut member) = db.fetch_member(server, user).await else {
            continue;
        };
        let has = member.roles.contains(role);
        if has == give {
            continue;
        }
        let mut roles = member.roles.clone();
        if give {
            roles.push(role.clone());
        } else {
            roles.retain(|r| r != role);
        }
        if let Err(error) = member
            .update(
                db,
                PartialMember {
                    roles: Some(roles),
                    ..Default::default()
                },
                vec![],
            )
            .await
        {
            log::warn!("tournament role {role} for {user}: {error:?}");
        }
    }
}

/// The limits of a tournament's server
pub async fn limits_of(db: &Database, server: &str) -> PerkLimits {
    match db.fetch_server(server).await {
        Ok(server) => server_limits(&server).await.1,
        Err(_) => PerkLimits::default(),
    }
}

/// Entries with a place and on the waitlist
pub async fn counts(db: &Database, tournament: &str) -> Result<(usize, usize)> {
    Ok((
        db.count_tournament_participants(tournament, &[PS::Registered, PS::CheckedIn])
            .await?,
        db.count_tournament_participants(tournament, &[PS::Waitlisted])
            .await?,
    ))
}

/// Where an entry goes once it may play (complete, approved when needed):
/// a place while there are places, else the waitlist, else refused
pub async fn place_entry(
    db: &Database,
    tournament: &Tournament,
    participant: &mut TournamentParticipant,
) -> Result<()> {
    let complete = participant.members.len() as u32 >= tournament.team_size;
    let approved = participant.approved || !tournament.eligibility.approval_required;
    if !complete || !approved {
        participant.status = PS::Pending;
        return Ok(());
    }
    if participant.status.has_place() || participant.status == PS::Waitlisted {
        return Ok(());
    }
    let (placed, waiting) = counts(db, &tournament.id).await?;
    if (placed as u32) < tournament.max_participants {
        participant.status = PS::Registered;
        participant.waitlist_at = None;
    } else {
        let limits = limits_of(db, &tournament.server).await;
        if waiting as u64 >= limits.count("tournament_waitlist") {
            return Err(conflict("full"));
        }
        participant.status = PS::Waitlisted;
        participant.waitlist_at = Some(Timestamp::now_utc());
    }
    Ok(())
}

/// After a write that may have overfilled the places (two at once), the
/// newest entries over the limit go to the waitlist
pub async fn trim_places(db: &Database, tournament: &Tournament) -> Result<()> {
    let placed = db
        .fetch_tournament_participants(&tournament.id, &[PS::Registered], None, 2000)
        .await?;
    let checked = db
        .count_tournament_participants(&tournament.id, &[PS::CheckedIn])
        .await?;
    let total = placed.len() + checked;
    let max = tournament.max_participants as usize;
    if total <= max {
        return Ok(());
    }
    let mut moved = vec![];
    for participant in placed.into_iter().rev().take(total - max) {
        let Ok(participant) = change_participant(db, &participant.id, |p| {
            if p.status != PS::Registered {
                return Err(conflict("status"));
            }
            p.status = PS::Waitlisted;
            p.waitlist_at = Some(Timestamp::now_utc());
            Ok(())
        })
        .await
        else {
            continue;
        };
        set_role(
            db,
            &tournament.server,
            &tournament.participant_role,
            &participant.members,
            false,
        )
        .await;
        publish_participant(&participant).await;
        moved.push(participant);
    }
    tell(
        db,
        tournament,
        SystemMessage::TournamentWaitlisted {
            id: tournament.id.clone(),
            name: tournament.name.clone(),
        },
        members_of(&moved),
    )
    .await;
    Ok(())
}

/// Write an entry read at its revision (refused with `busy` when somebody
/// wrote it meanwhile); the copy moves to the new revision
pub async fn save_participant(db: &Database, participant: &mut TournamentParticipant) -> Result<()> {
    db.update_tournament_participant(participant).await?;
    participant.revision = participant.revision.wrapping_add(1);
    Ok(())
}

/// Change an entry with retries: `change` runs on a fresh copy each time
/// and may refuse. Returns the saved entry.
pub async fn change_participant(
    db: &Database,
    id: &str,
    mut change: impl FnMut(&mut TournamentParticipant) -> Result<()>,
) -> Result<TournamentParticipant> {
    for _ in 0..8 {
        let mut p = db.fetch_tournament_participant(id).await?;
        change(&mut p)?;
        match save_participant(db, &mut p).await {
            Ok(()) => return Ok(p),
            Err(error) if is_conflict(&error, "busy") => continue,
            Err(error) => return Err(error),
        }
    }
    Err(conflict("busy"))
}

/// A `TournamentConflict` with this reason
pub fn is_conflict(error: &Error, reason: &str) -> bool {
    matches!(
        &error.error_type,
        revolt_result::ErrorType::TournamentConflict { reason: r } if r == reason
    )
}

/// Write an entry, tell the members, and give or take the participant role
pub async fn store_entry(
    db: &Database,
    tournament: &Tournament,
    participant: &mut TournamentParticipant,
    had_place: bool,
) -> Result<()> {
    save_participant(db, participant).await?;
    publish_participant(participant).await;
    let has_place = participant.status.has_place();
    if has_place != had_place {
        set_role(
            db,
            &tournament.server,
            &tournament.participant_role,
            &participant.members,
            has_place,
        )
        .await;
    }
    Ok(())
}

/// Fill free places from the waitlist, first come first served (before the
/// start). During check-in the promoted still have to check in.
pub async fn promote_waitlist(db: &Database, tournament: &Tournament, actor: &str) -> Result<()> {
    if !matches!(
        tournament.status,
        TournamentStatus::Registration | TournamentStatus::CheckIn
    ) {
        return Ok(());
    }
    let (placed, _) = counts(db, &tournament.id).await?;
    let free = (tournament.max_participants as usize).saturating_sub(placed);
    if free == 0 {
        return Ok(());
    }
    let mut waiting = db
        .fetch_tournament_participants(&tournament.id, &[PS::Waitlisted], None, 2000)
        .await?;
    waiting.sort_by(|a, b| (a.waitlist_at, &a.id).cmp(&(b.waitlist_at, &b.id)));
    let mut promoted = vec![];
    for mut participant in waiting.into_iter().take(free) {
        participant.status = if participant.checked_in_at.is_some()
            && tournament.status == TournamentStatus::CheckIn
        {
            PS::CheckedIn
        } else {
            PS::Registered
        };
        participant.waitlist_at = None;
        if store_entry(db, tournament, &mut participant, false).await.is_err() {
            // changed meanwhile (withdrawn, left): the next one moves up
            continue;
        }
        log_tournament(
            db,
            &tournament.id,
            actor,
            TournamentLogAction::Promote,
            Some(participant.id.clone()),
            None,
        )
        .await;
        promoted.push(participant);
    }
    tell(
        db,
        tournament,
        SystemMessage::TournamentPromoted {
            id: tournament.id.clone(),
            name: tournament.name.clone(),
        },
        members_of(&promoted),
    )
    .await;
    Ok(())
}

/// Every participant of a tournament (up to the largest field)
pub async fn all_participants(
    db: &Database,
    tournament: &str,
) -> Result<Vec<TournamentParticipant>> {
    let mut all = vec![];
    let mut after: Option<String> = None;
    loop {
        let page = db
            .fetch_tournament_participants(tournament, &[], after.as_deref(), 1000)
            .await?;
        let done = page.len() < 1000;
        after = page.last().map(|p| p.id.clone());
        all.extend(page);
        if done {
            return Ok(all);
        }
    }
}

/// Delete every tournament of a server with its entries, matches, log and
/// votes (the server is being deleted; its rooms are its channels)
pub async fn delete_tournaments_of_server(db: &Database, server: &str) -> Result<()> {
    loop {
        let page = db
            .fetch_tournaments_of_server(server, None, None, 100)
            .await?;
        if page.is_empty() {
            return Ok(());
        }
        for tournament in page {
            db.delete_tournament(&tournament.id).await?;
            EventV1::TournamentDelete {
                id: tournament.id.clone(),
                server: server.to_string(),
            }
            .p(server.to_string())
            .await;
        }
    }
}

/// Take a step by hand or on schedule (`actor` empty)
pub async fn transition(
    db: &Database,
    id: &str,
    to: TournamentTransition,
    actor: &str,
) -> Result<Tournament> {
    let tournament = db.fetch_tournament(id).await?;
    match to {
        TournamentTransition::Open => {
            let tournament = change_tournament(db, id, |t| {
                if t.status != TournamentStatus::Draft {
                    return Err(conflict("status"));
                }
                t.status = TournamentStatus::Registration;
                Ok(())
            })
            .await?;
            log_tournament(db, id, actor, TournamentLogAction::Open, None, None).await;
            announce(
                db,
                &tournament,
                SystemMessage::TournamentRegistrationOpen {
                    id: tournament.id.clone(),
                    name: tournament.name.clone(),
                },
            )
            .await;
            Ok(tournament)
        }
        TournamentTransition::Checkin => {
            let tournament = change_tournament(db, id, |t| {
                if t.status != TournamentStatus::Registration {
                    return Err(conflict("status"));
                }
                if t.checkin_minutes == 0 {
                    return Err(conflict("no_checkin"));
                }
                t.status = TournamentStatus::CheckIn;
                Ok(())
            })
            .await?;
            log_tournament(db, id, actor, TournamentLogAction::CheckIn, None, None).await;
            checkin_opened(db, &tournament).await;
            Ok(tournament)
        }
        TournamentTransition::Start => start(db, tournament, actor).await,
        TournamentTransition::Finish => {
            if tournament.status != TournamentStatus::Running {
                return Err(conflict("status"));
            }
            let matches = db.fetch_tournament_matches(id).await?;
            if !bracket::all_done(&matches) {
                return Err(conflict("matches_open"));
            }
            finish(db, id, &matches, actor).await
        }
        TournamentTransition::Cancel => cancel(db, id, actor, None).await,
    }
}

/// Who is asked to check in: the entries with a place, and those on the
/// waitlist (checked in, they are ready to move up)
fn to_check_in(p: &TournamentParticipant) -> bool {
    matches!(p.status, PS::Registered | PS::Waitlisted)
}

/// The check-in opened: everyone who has to check in is told (mentioned in
/// the announcement channel, so it pushes)
async fn checkin_opened(db: &Database, t: &Tournament) {
    let Ok(all) = all_participants(db, &t.id).await else {
        return;
    };
    tell(
        db,
        t,
        SystemMessage::TournamentCheckinOpen {
            id: t.id.clone(),
            name: t.name.clone(),
            closes_at: t.starts_at,
        },
        members_of(all.iter().filter(|p| to_check_in(p))),
    )
    .await;
}

/// Minutes before the check-in closes that who has not checked in yet is
/// reminded (once; only when the check-in is longer than that)
pub const CHECKIN_REMINDER_MINUTES: i64 = 10;

/// The reminder before the check-in closes, once (`checkin_reminded` is
/// claimed first, so two crond passes never send it twice; a new start time
/// clears it). True when it went out.
async fn remind_checkin(db: &Database, id: &str) -> bool {
    let Ok(t) = change_tournament(db, id, |t| {
        if t.status != TournamentStatus::CheckIn || t.checkin_reminded {
            return Err(conflict("status"));
        }
        t.checkin_reminded = true;
        Ok(())
    })
    .await
    else {
        return false;
    };
    let Ok(all) = all_participants(db, &t.id).await else {
        return true;
    };
    tell(
        db,
        &t,
        SystemMessage::TournamentCheckinReminder {
            id: t.id.clone(),
            name: t.name.clone(),
            closes_at: t.starts_at,
        },
        members_of(
            all.iter()
                .filter(|p| to_check_in(p) && p.checked_in_at.is_none()),
        ),
    )
    .await;
    true
}

/// Call a tournament off: open matches close without a result (crond has
/// nothing left to do with them), rooms go, the participant role is taken
/// back, and everyone entered is told
pub async fn cancel(
    db: &Database,
    id: &str,
    actor: &str,
    reason: Option<String>,
) -> Result<Tournament> {
    let tournament = change_tournament(db, id, |t| {
        if !t.status.is_open() {
            return Err(conflict("status"));
        }
        t.status = TournamentStatus::Cancelled;
        t.ended_at = Some(Timestamp::now_utc());
        Ok(())
    })
    .await?;
    log_tournament(db, id, actor, TournamentLogAction::Cancel, None, reason.clone()).await;
    end_broadcast(db, id, TournamentCommentaryClosedReason::TournamentOver).await;
    for m in db.fetch_tournament_matches(id).await.unwrap_or_default() {
        let mut current = m;
        if current.is_open() {
            for _ in 0..8 {
                let previous = current.updated_at;
                current.status = TournamentMatchStatus::Done;
                current.result = None;
                current.updated_at = next_stamp(previous);
                match db.update_tournament_match(&current, previous).await {
                    Ok(true) => {
                        publish_match(&tournament.server, &current).await;
                        break;
                    }
                    Ok(false) => match db.fetch_tournament_match(&current.id).await {
                        Ok(fresh) if fresh.is_open() => current = fresh,
                        Ok(fresh) => {
                            current = fresh;
                            break;
                        }
                        Err(_) => break,
                    },
                    Err(error) => {
                        log::warn!("closing match {} of {id}: {error:?}", current.id);
                        break;
                    }
                }
            }
        }
        if current.text_channel.is_some() || current.voice_channel.is_some() {
            remove_rooms(db, &tournament.server, current).await;
        }
    }
    if let Ok(all) = all_participants(db, id).await {
        tell(
            db,
            &tournament,
            SystemMessage::TournamentCancelled {
                id: tournament.id.clone(),
                name: tournament.name.clone(),
                reason: reason.clone(),
            },
            members_of(all.iter().filter(|p| {
                matches!(
                    p.status,
                    PS::Pending | PS::Registered | PS::CheckedIn | PS::Waitlisted
                )
            })),
        )
        .await;
        if tournament.participant_role.is_some() {
            let people: Vec<String> = all.into_iter().flat_map(|p| p.members).collect();
            set_role(db, &tournament.server, &tournament.participant_role, &people, false).await;
        }
    }
    Ok(tournament)
}

/// Seeds: the organiser's order when they set one, then the rest drawn at
/// random (all drawn when the tournament draws its seeds)
fn seeded(
    tournament: &Tournament,
    mut players: Vec<TournamentParticipant>,
) -> Vec<TournamentParticipant> {
    let mut rng = rand::thread_rng();
    players.shuffle(&mut rng);
    if tournament.manual_seeding {
        // stable: the seeded in their order, the others stay shuffled after
        players.sort_by_key(|p| p.seed.unwrap_or(u32::MAX));
    }
    players
}

/// Entries needed to start
fn needed(tournament: &Tournament) -> usize {
    match (&tournament.format, &tournament.groups) {
        (TournamentFormat::GroupsKnockout, Some(groups)) => (groups.count as usize * 2).max(2),
        _ => 2,
    }
}

/// Who plays, who missed the check-in (only when there was one) and who
/// moves up from the waitlist
fn line_up(
    tournament: &Tournament,
    everyone: Vec<TournamentParticipant>,
    checkin: bool,
) -> (
    Vec<TournamentParticipant>,
    Vec<TournamentParticipant>,
    Vec<TournamentParticipant>,
) {
    let mut players: Vec<TournamentParticipant> = vec![];
    let mut missed: Vec<TournamentParticipant> = vec![];
    let mut waiting: Vec<TournamentParticipant> = vec![];
    for p in everyone {
        match p.status {
            PS::CheckedIn => players.push(p),
            PS::Registered if checkin => missed.push(p),
            PS::Registered => players.push(p),
            PS::Waitlisted if !checkin || p.checked_in_at.is_some() => waiting.push(p),
            _ => {}
        }
    }
    waiting.sort_by(|a, b| (a.waitlist_at, &a.id).cmp(&(b.waitlist_at, &b.id)));
    let free = (tournament.max_participants as usize).saturating_sub(players.len());
    let promoted = waiting.into_iter().take(free).collect();
    (players, missed, promoted)
}

/// Running: drop who missed the check-in (when there was one), fill from
/// the waitlist, draw the bracket and open the first round. A tournament
/// plays as it was made: a level lost since does not stop it (0007,
/// "finish as they started"). A start that stopped halfway (running, no
/// bracket yet) is taken up again.
async fn start(db: &Database, tournament: Tournament, actor: &str) -> Result<Tournament> {
    if tournament.status == TournamentStatus::Running {
        if db.fetch_tournament_matches(&tournament.id).await?.is_empty() {
            return draw(db, tournament, actor, None).await;
        }
        return Err(conflict("status"));
    }
    if !matches!(
        tournament.status,
        TournamentStatus::Registration | TournamentStatus::CheckIn
    ) {
        return Err(conflict("status"));
    }
    // a first look: a tournament without enough entries does not start
    let checkin = tournament.status == TournamentStatus::CheckIn;
    let everyone = all_participants(db, &tournament.id).await?;
    let (players, _, promoted) = line_up(&tournament, everyone, checkin);
    if players.len() + promoted.len() < needed(&tournament) {
        return Err(conflict("not_enough_participants"));
    }

    // only one start wins; who plays is read after it
    let mut was_checkin = checkin;
    let tournament = change_tournament(db, &tournament.id, |t| {
        if !matches!(
            t.status,
            TournamentStatus::Registration | TournamentStatus::CheckIn
        ) {
            return Err(conflict("status"));
        }
        was_checkin = t.status == TournamentStatus::CheckIn;
        t.status = TournamentStatus::Running;
        // started early by hand: the tournament starts now (calendars and
        // round windows follow), and registration is over
        let now = Timestamp::now_utc();
        if now < t.starts_at {
            t.starts_at = now;
        }
        if now < t.registration_closes_at {
            t.registration_closes_at = now;
        }
        Ok(())
    })
    .await?;
    log_tournament(
        db,
        &tournament.id,
        actor,
        TournamentLogAction::Start,
        None,
        None,
    )
    .await;
    draw(db, tournament, actor, Some(was_checkin)).await
}

/// The draw of a running tournament: entries, seeds, the bracket. Safe to
/// run again until the bracket is stored (`checkin` None: there was a
/// check-in if anybody checked in).
async fn draw(
    db: &Database,
    tournament: Tournament,
    actor: &str,
    checkin: Option<bool>,
) -> Result<Tournament> {
    let everyone = all_participants(db, &tournament.id).await?;
    let checkin =
        checkin.unwrap_or_else(|| everyone.iter().any(|p| p.status == PS::CheckedIn));
    let (mut players, missed, promoted) = line_up(&tournament, everyone, checkin);
    if players.len() + promoted.len() < 2 {
        // entries left between the first look and the start
        cancel(
            db,
            &tournament.id,
            actor,
            Some("not_enough_participants".into()),
        )
        .await?;
        return Err(conflict("not_enough_participants"));
    }

    let mut dropped = vec![];
    for p in missed {
        if let Ok(p) = change_participant(db, &p.id, |p| {
            if p.status != PS::Registered {
                return Err(conflict("status"));
            }
            p.status = PS::Withdrawn;
            Ok(())
        })
        .await
        {
            publish_participant(&p).await;
            set_role(
                db,
                &tournament.server,
                &tournament.participant_role,
                &p.members,
                false,
            )
            .await;
            dropped.push(p);
        }
    }
    tell(
        db,
        &tournament,
        SystemMessage::TournamentCheckinMissed {
            id: tournament.id.clone(),
            name: tournament.name.clone(),
        },
        members_of(&dropped),
    )
    .await;
    let mut moved_up = vec![];
    for p in promoted {
        match change_participant(db, &p.id, |p| {
            if p.status != PS::Waitlisted {
                return Err(conflict("status"));
            }
            p.status = PS::Registered;
            p.waitlist_at = None;
            Ok(())
        })
        .await
        {
            Ok(p) => {
                publish_participant(&p).await;
                set_role(
                    db,
                    &tournament.server,
                    &tournament.participant_role,
                    &p.members,
                    true,
                )
                .await;
                log_tournament(
                    db,
                    &tournament.id,
                    actor,
                    TournamentLogAction::Promote,
                    Some(p.id.clone()),
                    None,
                )
                .await;
                moved_up.push(p.clone());
                players.push(p);
            }
            Err(_) => continue,
        }
    }
    tell(
        db,
        &tournament,
        SystemMessage::TournamentPromoted {
            id: tournament.id.clone(),
            name: tournament.name.clone(),
        },
        members_of(&moved_up),
    )
    .await;

    let players = seeded(&tournament, players);
    let ids: Vec<String> = players.iter().map(|p| p.id.clone()).collect();
    let best_of = BestOf {
        default: tournament.best_of.default,
        last: tournament
            .best_of
            .r#final
            .unwrap_or(tournament.best_of.default),
    };
    let now = whole_ms(Timestamp::now_utc());
    let mut new_id = || Ulid::new().to_string();
    let mut group_of: HashMap<String, u32> = HashMap::new();
    let mut matches = match tournament.format {
        TournamentFormat::SingleElimination => {
            bracket::single_elimination(&tournament.id, &ids, best_of, &mut new_id, now)
        }
        TournamentFormat::DoubleElimination => {
            bracket::double_elimination(&tournament.id, &ids, best_of, &mut new_id, now)
        }
        TournamentFormat::RoundRobin => bracket::round_robin(
            &tournament.id,
            &ids,
            TournamentBracket::League,
            best_of.default,
            &mut new_id,
            now,
        ),
        TournamentFormat::GroupsKnockout => {
            // fewer entries than planned (some left at the start): fewer
            // groups, two at least in each
            let count = tournament.groups.as_ref().map(|g| g.count).unwrap_or(2) as usize;
            let count = count.min(ids.len() / 2).max(1);
            let (groups, matches) = bracket::group_stage(
                &tournament.id,
                &ids,
                count,
                best_of.default,
                &mut new_id,
                now,
            );
            for (index, group) in groups.iter().enumerate() {
                for p in group {
                    group_of.insert(p.clone(), index as u32);
                }
            }
            matches
        }
    };
    for (seed, p) in players.into_iter().enumerate() {
        let group = group_of.get(&p.id).copied();
        if let Ok(p) = change_participant(db, &p.id, |p| {
            p.seed = Some(seed as u32 + 1);
            p.group = group;
            Ok(())
        })
        .await
        {
            publish_participant(&p).await;
        }
    }

    let before = matches.clone();
    bracket::settle(&mut matches, &HashSet::new(), now);
    if let Err(error) = db.insert_tournament_matches(&matches).await {
        // nothing of a half-stored bracket stays: the start can run again
        let _ = db.delete_tournament_matches(&tournament.id).await;
        return Err(error);
    }
    for m in &matches {
        publish_match(&tournament.server, m).await;
    }
    announce(
        db,
        &tournament,
        SystemMessage::TournamentStarted {
            id: tournament.id.clone(),
            name: tournament.name.clone(),
        },
    )
    .await;
    ensure_commentary_room(db, &tournament.id).await;
    after_changes(db, &tournament.id, &before, &matches).await?;
    db.fetch_tournament(&tournament.id).await
}

/// The champion is crowned: status, role, announcement
async fn finish(
    db: &Database,
    id: &str,
    matches: &[TournamentMatch],
    actor: &str,
) -> Result<Tournament> {
    let current = db.fetch_tournament(id).await?;
    let champion = match current.format {
        TournamentFormat::RoundRobin => {
            // who was disqualified or withdrew is never the champion
            let players: Vec<String> = all_participants(db, id)
                .await?
                .into_iter()
                .filter(|p| p.seed.is_some() && !matches!(p.status, PS::Disqualified | PS::Withdrawn))
                .map(|p| (p.seed.unwrap_or(u32::MAX), p.id))
                .collect::<std::collections::BTreeMap<_, _>>()
                .into_values()
                .collect();
            let refs: Vec<&TournamentMatch> = matches.iter().collect();
            bracket::standings(&refs, &players)
                .first()
                .map(|row| row.participant.clone())
        }
        _ => bracket::elimination_champion(matches),
    };
    crown(db, id, champion, actor).await
}

/// Finish with this champion (none: nobody won)
async fn crown(
    db: &Database,
    id: &str,
    champion: Option<String>,
    actor: &str,
) -> Result<Tournament> {
    let tournament = change_tournament(db, id, |t| {
        if t.status != TournamentStatus::Running {
            return Err(conflict("status"));
        }
        t.status = TournamentStatus::Finished;
        t.champion = champion.clone();
        t.ended_at = Some(Timestamp::now_utc());
        Ok(())
    })
    .await?;
    log_tournament(
        db,
        id,
        actor,
        TournamentLogAction::Finish,
        champion.clone(),
        None,
    )
    .await;

    // everyone still standing who did not win is out now
    for p in all_participants(db, id).await? {
        if p.status.has_place() && Some(&p.id) != champion.as_ref() {
            eliminate(db, &p.id).await;
        }
    }
    if let Some(champion) = &champion {
        if let Ok(winner) = db.fetch_tournament_participant(champion).await {
            set_role(
                db,
                &tournament.server,
                &tournament.champion_role,
                &winner.members,
                true,
            )
            .await;
            announce(
                db,
                &tournament,
                SystemMessage::TournamentChampion {
                    id: tournament.id.clone(),
                    name: tournament.name.clone(),
                    champion: winner.id.clone(),
                    champion_name: winner.name.clone(),
                },
            )
            .await;
        }
    }
    record_teams(db, &tournament).await;
    Ok(tournament)
}

/// Matches won and lost by an entry (byes are not matches)
pub fn team_score(matches: &[TournamentMatch], entry: &str) -> (u32, u32) {
    let (mut won, mut lost) = (0, 0);
    for m in matches {
        let Some(result) = &m.result else { continue };
        if result.decided == TournamentDecision::Bye || m.a.is_none() || m.b.is_none() {
            continue;
        }
        if m.a.as_deref() != Some(entry) && m.b.as_deref() != Some(entry) {
            continue;
        }
        if result.winner == entry {
            won += 1;
        } else {
            lost += 1;
        }
    }
    (won, lost)
}

/// Every Zrzur team that played (proposal 0008) gets the tournament in its
/// record, the champion its trophy too. Runs once: only the step to
/// Finished calls it. A failure is logged, never undoes the finish.
async fn record_teams(db: &Database, tournament: &Tournament) {
    let entries = match all_participants(db, &tournament.id).await {
        Ok(entries) => entries,
        Err(error) => {
            log::warn!("team records of {}: {error:?}", tournament.id);
            return;
        }
    };
    let all = entries.clone();
    let entries: Vec<TournamentParticipant> = entries
        .into_iter()
        .filter(|p| p.team.is_some() && p.seed.is_some())
        .collect();
    if entries.is_empty() {
        return;
    }
    let matches = db.fetch_tournament_matches(&tournament.id).await.unwrap_or_default();
    // league points (proposal 0030), from the same finish
    crate::award_league_points(db, tournament, &all, &matches).await;
    let server_name = db
        .fetch_server(&tournament.server)
        .await
        .map(|s| s.name)
        .unwrap_or_default();
    for entry in entries {
        let Some(team) = &entry.team else { continue };
        let (won, lost) = team_score(&matches, &entry.id);
        let trophy = (tournament.champion.as_deref() == Some(entry.id.as_str())).then(|| {
            v0::TeamTrophy {
                tournament: tournament.id.clone(),
                tournament_name: tournament.name.clone(),
                server: tournament.server.clone(),
                server_name: server_name.clone(),
                placed: 1,
                at: tournament.ended_at.unwrap_or_else(Timestamp::now_utc),
            }
        });
        if let Err(error) = crate::record_team_result(db, team, won, lost, trophy).await {
            log::warn!("team record of {team} for {}: {error:?}", tournament.id);
        }
    }
}

/// An entry still in play is out (its status only; a write at the same
/// time is read again)
pub async fn eliminate(db: &Database, id: &str) {
    match change_participant(db, id, |p| {
        if !p.status.has_place() {
            return Err(conflict("status"));
        }
        p.status = PS::Eliminated;
        Ok(())
    })
    .await
    {
        Ok(p) => publish_participant(&p).await,
        Err(error) if is_conflict(&error, "status") => {}
        Err(error) => log::warn!("eliminating {id}: {error:?}"),
    }
}

/// Entries out of play (disqualified, withdrawn)
pub async fn out_of_play(db: &Database, tournament: &str) -> Result<HashSet<String>> {
    Ok(db
        .fetch_tournament_participants(tournament, &[PS::Disqualified, PS::Withdrawn], None, 5000)
        .await?
        .into_iter()
        .map(|p| p.id)
        .collect())
}

/// Whether this change of the bracket ends the tournament, as `progress`
/// and `after_changes` find it: after the change everything that can move
/// on moves on (`out`: the entries out of play) and every match is
/// decided. The end of the groups is not the end (the knockout follows).
/// A change that is refused ends nothing (`progress` refuses it as well).
pub fn change_ends_tournament(
    format: TournamentFormat,
    matches: &[TournamentMatch],
    out: &HashSet<String>,
    change: impl FnOnce(&mut Vec<TournamentMatch>) -> Result<()>,
) -> bool {
    let mut after = matches.to_vec();
    if change(&mut after).is_err() {
        return false;
    }
    bracket::settle(&mut after, out, Timestamp::now_utc());
    if !bracket::all_done(&after) {
        return false;
    }
    !(format == TournamentFormat::GroupsKnockout
        && !after
            .iter()
            .any(|m| m.bracket == TournamentBracket::Winners))
}

/// Change the bracket: `change` runs on a fresh copy of every match and
/// may refuse; then everything that can move on moves on, the changed
/// matches are written (the decided ones first) and their effects follow
/// (rooms, announcements, eliminations, the champion). Retries when
/// somebody else moved the bracket meanwhile.
pub async fn progress(
    db: &Database,
    tournament: &Tournament,
    mut change: impl FnMut(&mut Vec<TournamentMatch>) -> Result<()>,
) -> Result<Vec<TournamentMatch>> {
    for _ in 0..8 {
        let before = db.fetch_tournament_matches(&tournament.id).await?;
        let mut matches = before.clone();
        change(&mut matches)?;
        let out = out_of_play(db, &tournament.id).await?;
        bracket::settle(&mut matches, &out, Timestamp::now_utc());

        let old: HashMap<&String, &TournamentMatch> = before.iter().map(|m| (&m.id, m)).collect();
        let mut changed: Vec<&TournamentMatch> = matches
            .iter()
            .filter(|m| old.get(&m.id).is_none_or(|o| *o != *m))
            .collect();
        // the decided ones first, then the matches they feed: a write lost
        // halfway leaves fed slots behind, which `settle` mends from the
        // results next time (see `bracket::refeed`)
        changed.sort_by_key(|m| m.is_open());
        let mut lost_race = false;
        for m in changed {
            let previous = old.get(&m.id).map(|o| o.updated_at).unwrap_or(m.updated_at);
            let mut write = m.clone();
            write.updated_at = next_stamp(previous);
            if !db.update_tournament_match(&write, previous).await? {
                lost_race = true;
                break;
            }
        }
        if lost_race {
            continue;
        }
        let matches = db.fetch_tournament_matches(&tournament.id).await?;
        after_changes(db, &tournament.id, &before, &matches).await?;
        return Ok(matches);
    }
    Err(conflict("busy"))
}

/// What follows a change of the bracket
fn after_changes<'a>(
    db: &'a Database,
    id: &'a str,
    before: &'a [TournamentMatch],
    after: &'a [TournamentMatch],
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<()>> + Send + 'a>> {
    Box::pin(async move {
        let tournament = db.fetch_tournament(id).await?;
        let old: HashMap<&String, &TournamentMatch> = before.iter().map(|m| (&m.id, m)).collect();
        let names: HashMap<String, TournamentParticipant> = all_participants(db, id)
            .await?
            .into_iter()
            .map(|p| (p.id.clone(), p))
            .collect();
        let limits = limits_of(db, &tournament.server).await;
        let mut to_open: Vec<TournamentMatch> = vec![];

        for m in after {
            let was = old.get(&m.id);
            if was.is_some_and(|w| *w == m) {
                continue;
            }
            publish_match(&tournament.server, m).await;
            let was_status = was.map(|w| w.status);
            // newly ready: a room and a call for both sides
            if m.status == TournamentMatchStatus::Ready
                && was_status != Some(TournamentMatchStatus::Ready)
            {
                to_open.push(m.clone());
            }
            // newly decided: the result, and who is out
            if m.status == TournamentMatchStatus::Done
                && was_status != Some(TournamentMatchStatus::Done)
            {
                if let Some(result) = &m.result {
                    let loser = [&m.a, &m.b]
                        .into_iter()
                        .flatten()
                        .find(|p| **p != result.winner)
                        .cloned();
                    if let Some(loser) = &loser {
                        if result.decided != TournamentDecision::Bye {
                            if let (Some(w), Some(l)) =
                                (names.get(&result.winner), names.get(loser))
                            {
                                let (sw, sl) = if m.a.as_ref() == Some(&result.winner) {
                                    (result.score_a, result.score_b)
                                } else {
                                    (result.score_b, result.score_a)
                                };
                                announce(
                                    db,
                                    &tournament,
                                    SystemMessage::TournamentMatchResult {
                                        id: tournament.id.clone(),
                                        name: tournament.name.clone(),
                                        match_id: m.id.clone(),
                                        winner_name: w.name.clone(),
                                        loser_name: l.name.clone(),
                                        score_winner: sw,
                                        score_loser: sl,
                                    },
                                )
                                .await;
                            }
                        }
                        if bracket::loss_eliminates(m) {
                            if names.get(loser).is_some_and(|p| p.status.has_place()) {
                                eliminate(db, loser).await;
                            }
                        }
                    }
                }
            }
        }

        // both sides of a newly ready match are called (`call_match`): in
        // a room of its own when the level has rooms (no more than
        // MAX_MATCH_ROOMS matches have rooms at once; one over that waits
        // uncalled until crond finds a room free), else in the announcement
        // channel. A few are called here, more in the background, so a
        // start does not wait for them.
        let rooms = limits.flag("tournament_match_rooms");
        if rooms {
            let mut free = MAX_MATCH_ROOMS
                .saturating_sub(after.iter().filter(|m| m.text_channel.is_some()).count());
            to_open.retain(|m| {
                if m.text_channel.is_some() {
                    return true;
                }
                if free == 0 {
                    return false;
                }
                free -= 1;
                true
            });
        }
        if to_open.len() <= 4 {
            for m in &to_open {
                call_match(db, &tournament, m, &names, rooms).await;
            }
        } else {
            let (db, tournament, names) = (db.clone(), tournament.clone(), names.clone());
            tokio::spawn(async move {
                for m in &to_open {
                    call_match(&db, &tournament, m, &names, rooms).await;
                }
            });
        }

        if tournament.status != TournamentStatus::Running || !bracket::all_done(after) {
            return Ok(());
        }
        // groups over: the knockout follows
        if tournament.format == TournamentFormat::GroupsKnockout
            && !after
                .iter()
                .any(|m| m.bracket == TournamentBracket::Winners)
        {
            return start_knockout(db, &tournament, after, &names).await;
        }
        match finish(db, id, after, "").await {
            Ok(_) => Ok(()),
            // finished by a write at the same time
            Err(error) if is_conflict(&error, "status") => Ok(()),
            Err(error) => Err(error),
        }
    })
}

/// Standings of the league, or of each group
pub fn tournament_standings(
    tournament: &Tournament,
    matches: &[TournamentMatch],
    participants: &[TournamentParticipant],
) -> Vec<Vec<TournamentStanding>> {
    // an archived tournament has no matches left: its final tables stay
    if tournament.archived {
        return tournament.final_standings.clone();
    }
    let mut seeded: Vec<&TournamentParticipant> =
        participants.iter().filter(|p| p.seed.is_some()).collect();
    seeded.sort_by_key(|p| p.seed);
    match tournament.format {
        TournamentFormat::RoundRobin => {
            let ids: Vec<String> = seeded.iter().map(|p| p.id.clone()).collect();
            let refs: Vec<&TournamentMatch> = matches.iter().collect();
            vec![bracket::standings(&refs, &ids)]
        }
        TournamentFormat::GroupsKnockout => {
            let count = tournament.groups.as_ref().map(|g| g.count).unwrap_or(0);
            (0..count)
                .map(|index| {
                    let ids: Vec<String> = seeded
                        .iter()
                        .filter(|p| p.group == Some(index))
                        .map(|p| p.id.clone())
                        .collect();
                    let refs: Vec<&TournamentMatch> = matches
                        .iter()
                        .filter(|m| m.bracket == TournamentBracket::Group { index })
                        .collect();
                    bracket::standings(&refs, &ids)
                })
                .collect()
        }
        _ => vec![],
    }
}

async fn start_knockout(
    db: &Database,
    tournament: &Tournament,
    groups: &[TournamentMatch],
    participants: &HashMap<String, TournamentParticipant>,
) -> Result<()> {
    let all: Vec<TournamentParticipant> = participants.values().cloned().collect();
    let tables = tournament_standings(tournament, groups, &all);
    let advance = tournament.groups.as_ref().map(|g| g.advance).unwrap_or(1) as usize;
    let out = out_of_play(db, &tournament.id).await?;
    // who is out does not go on; the next of the group does
    let tables: Vec<Vec<TournamentStanding>> = tables
        .into_iter()
        .map(|t| {
            t.into_iter()
                .filter(|row| !out.contains(&row.participant))
                .collect()
        })
        .collect();
    let seeds = bracket::knockout_seeds(&tables, advance);
    let going: HashSet<&String> = seeds.iter().collect();
    for p in participants.values() {
        if p.status.has_place() && !going.contains(&p.id) {
            eliminate(db, &p.id).await;
        }
    }
    if seeds.len() < 2 {
        // one entry left (or none): it is the champion, no knockout
        return match crown(db, &tournament.id, seeds.first().cloned(), "").await {
            Ok(_) => Ok(()),
            Err(error) if is_conflict(&error, "status") => Ok(()),
            Err(error) => Err(error),
        };
    }
    let best_of = BestOf {
        default: tournament.best_of.default,
        last: tournament
            .best_of
            .r#final
            .unwrap_or(tournament.best_of.default),
    };
    let now = Timestamp::now_utc();
    let mut new_id = || Ulid::new().to_string();
    let knockout = bracket::single_elimination(&tournament.id, &seeds, best_of, &mut new_id, now);
    // made only once: the first knockout match has an id derived from the
    // tournament (nothing links to a first-round match, so renaming it is
    // safe), and whoever finds it there already stops
    let mut knockout = knockout;
    if let Some(first) = knockout.first_mut() {
        first.id = format!("{}-ko", tournament.id);
    }
    if db
        .fetch_tournament_match(&format!("{}-ko", tournament.id))
        .await
        .is_ok()
    {
        return Ok(());
    }
    let mut settled = knockout.clone();
    bracket::settle(&mut settled, &out, now);
    if let Err(error) = db.insert_tournament_matches(&settled).await {
        // made at the same time by another write: that one goes on
        if db
            .fetch_tournament_match(&format!("{}-ko", tournament.id))
            .await
            .is_ok()
        {
            return Ok(());
        }
        return Err(error);
    }
    let before: Vec<TournamentMatch> = groups.to_vec();
    let mut after = groups.to_vec();
    after.extend(settled);
    after_changes(db, &tournament.id, &before, &after).await
}

/// Room names: W1-3, L2-1, GF, G2-R1-3, R3-2
fn room_name(m: &TournamentMatch) -> String {
    let place = m.position + 1;
    match &m.bracket {
        TournamentBracket::Winners => format!("w{}-{place}", m.round),
        TournamentBracket::Losers => format!("l{}-{place}", m.round),
        TournamentBracket::GrandFinal => "grand-final".to_string(),
        TournamentBracket::Group { index } => format!("g{}-r{}-{place}", index + 1, m.round),
        TournamentBracket::League => format!("r{}-{place}", m.round),
    }
}

/// Matches of a tournament with rooms at once; a match that becomes ready
/// while as many have rooms is played without (its sides meet elsewhere)
pub const MAX_MATCH_ROOMS: usize = 32;

/// Channels a tournament's rooms may need at once: both rooms of every
/// first-round match (up to `MAX_MATCH_ROOMS`), and the commentary room
pub fn rooms_needed(max_participants: u32) -> usize {
    2 * (max_participants as usize).div_ceil(2).min(MAX_MATCH_ROOMS) + 1
}

/// Tell the server's members its channel list and categories changed
async fn publish_server_layout(db: &Database, server: &str) -> Result<Server> {
    let server = db.fetch_server(server).await?;
    EventV1::ServerUpdate {
        id: server.id.clone(),
        data: PartialServer {
            channels: Some(server.channels.clone()),
            categories: server.categories.clone(),
            ..Default::default()
        }
        .into(),
        clear: vec![],
    }
    .p(server.id.clone())
    .await;
    Ok(server)
}

/// The tournament's category ("🏆 <name>"), made the first time a room
/// needs it. The tournament claims it first (one write wins), so two rooms
/// made at once never make two categories; the server gets it in one write.
async fn room_category(db: &Database, tournament_id: &str) -> Result<(Server, String)> {
    // a category claimed but not on the server yet is on its way (another
    // room is making it): wait for it before claiming a new one. One that
    // stays missing was deleted and is made again.
    let mut waited = 0;
    for _ in 0..40 {
        let tournament = db.fetch_tournament(tournament_id).await?;
        let server = db.fetch_server(&tournament.server).await?;
        let known = |id: &String| {
            server
                .categories
                .as_ref()
                .is_some_and(|c| c.iter().any(|c| &c.id == id))
        };
        if let Some(id) = tournament.room_category.as_ref().filter(|id| known(*id)) {
            return Ok((server, id.clone()));
        }
        if tournament.room_category.is_some() && waited < 20 {
            waited += 1;
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            continue;
        }
        let previous = tournament.room_category.clone();
        let fresh = Ulid::new().to_string();
        let claimed = change_tournament(db, tournament_id, |t| {
            if t.room_category != previous {
                return Err(conflict("claimed"));
            }
            t.room_category = Some(fresh.clone());
            Ok(())
        })
        .await;
        match claimed {
            Ok(_) => {
                let title: String = format!("🏆 {}", tournament.name).chars().take(32).collect();
                db.add_server_category(
                    &server.id,
                    &Category {
                        id: fresh.clone(),
                        title,
                        channels: vec![],
                        description: None,
                        default_permissions: None,
                        role_permissions: HashMap::new(),
                    },
                )
                .await?;
                let server = publish_server_layout(db, &server.id).await?;
                return Ok((server, fresh));
            }
            // another room is making it: wait until the server has it
            Err(error) if is_conflict(&error, "claimed") => {}
            Err(error) => return Err(error),
        }
    }
    Err(conflict("busy"))
}

/// A private channel of the server in the tournament's category; the
/// server's channel list and the category get it in one write each
async fn make_channel(
    db: &Database,
    tournament_id: &str,
    name: String,
    voice: bool,
    default_permissions: OverrideField,
    member_permissions: HashMap<String, OverrideField>,
    slowmode: Option<u64>,
) -> Result<Channel> {
    let (server, category) = room_category(db, tournament_id).await?;
    let limit = config().await.features.limits.global.server_channels;
    if server.channels.len() >= limit {
        return Err(create_error!(TooManyChannels { max: limit }));
    }
    let id = Ulid::new().to_string();
    let mut channel = Channel::build_server_channel(
        &server.id,
        id.clone(),
        v0::DataCreateServerChannel {
            channel_type: if voice {
                v0::LegacyServerChannelType::Voice
            } else {
                v0::LegacyServerChannelType::Text
            },
            name,
            description: None,
            nsfw: Some(false),
            voice: None,
            announcement: None,
            category: None,
            private: Some(true),
        },
        Some(default_permissions),
        false,
    );
    if let Channel::TextChannel {
        member_permissions: members,
        slowmode: slow,
        ..
    } = &mut channel
    {
        *members = member_permissions;
        *slow = slowmode;
    }
    db.insert_channel(&channel).await?;
    if let Err(error) = db.add_server_channel(&server.id, &id, &category).await {
        let _ = db.delete_channel(&channel).await;
        return Err(error);
    }
    EventV1::ChannelCreate(channel.clone().into())
        .p(server.id.clone())
        .await;
    publish_server_layout(db, &server.id).await?;
    Ok(channel)
}

/// The people of a match's sides
fn side_members(m: &TournamentMatch, names: &HashMap<String, TournamentParticipant>) -> Vec<String> {
    members_of(
        [&m.a, &m.b]
            .into_iter()
            .flatten()
            .filter_map(|p| names.get(p)),
    )
}

/// The "match ready" message of a match
fn ready_notice(tournament: &Tournament, m: &TournamentMatch) -> SystemMessage {
    SystemMessage::TournamentMatchReady {
        id: tournament.id.clone(),
        name: tournament.name.clone(),
        match_id: m.id.clone(),
    }
}

/// When the no-show wait of a match may count from: when its sides were
/// called. A match called before `called_at` existed (it has a room) counts
/// from when it became ready, as it did then.
pub fn called_from(m: &TournamentMatch) -> Option<Timestamp> {
    m.called_at
        .or_else(|| m.text_channel.as_ref().and(m.ready_at))
}

/// Claim the call of a ready match nobody called yet: `called_at` is set
/// now (two calls at once: one wins). None when it is not ready any more
/// or was called meanwhile.
async fn claim_call(db: &Database, server: &str, id: &str) -> Option<TournamentMatch> {
    for _ in 0..8 {
        let mut current = db.fetch_tournament_match(id).await.ok()?;
        if current.status != TournamentMatchStatus::Ready || current.called_at.is_some() {
            return None;
        }
        let previous = current.updated_at;
        current.called_at = Some(whole_ms(Timestamp::now_utc()));
        current.updated_at = next_stamp(previous);
        match db.update_tournament_match(&current, previous).await {
            Ok(true) => {
                publish_match(server, &current).await;
                return Some(current);
            }
            Ok(false) => continue,
            Err(_) => return None,
        }
    }
    None
}

/// The call did not go out: the match is uncalled again, so its no-show
/// wait does not run (crond tries again)
async fn unclaim_call(db: &Database, server: &str, id: &str, claimed: Option<Timestamp>) {
    for _ in 0..8 {
        let Ok(mut current) = db.fetch_tournament_match(id).await else {
            return;
        };
        if current.called_at != claimed {
            return;
        }
        let previous = current.updated_at;
        current.called_at = None;
        current.updated_at = next_stamp(previous);
        match db.update_tournament_match(&current, previous).await {
            Ok(true) => {
                publish_match(server, &current).await;
                return;
            }
            Ok(false) => continue,
            Err(_) => return,
        }
    }
}

/// Call both sides of a ready match, once. Where (the least surprising
/// rule, owner's request 2026-12-08: a match is never decided by a call
/// nobody got):
/// - in its own room (a private text channel) when the server's level has
///   match rooms (`with_room`), made now when it has none;
/// - else, or when the room could not be made, in the tournament's
///   announcement channel, mentioning both sides;
/// - with neither, nobody is called: `called_at` stays empty, so the
///   no-show wait never starts and nobody loses for not coming (the sides
///   can still play and report, a referee can still decide). crond tries
///   again on each pass, so a channel set later still calls them.
///
/// The no-show wait counts from `called_at`, when the call went out.
async fn call_match(
    db: &Database,
    tournament: &Tournament,
    m: &TournamentMatch,
    names: &HashMap<String, TournamentParticipant>,
    with_room: bool,
) {
    let Some(claimed) = claim_call(db, &tournament.server, &m.id).await else {
        return;
    };
    let players = side_members(&claimed, names);
    if with_room {
        if let Some(room) = match_room(db, tournament, &claimed, names).await {
            if post_notice(db, tournament, &room, ready_notice(tournament, &claimed), players.clone())
                .await
            {
                return;
            }
        }
    }
    if let Some(channel) = announce_room(db, tournament).await {
        if post_notice(db, tournament, &channel, ready_notice(tournament, &claimed), players).await {
            return;
        }
    }
    unclaim_call(db, &tournament.server, &m.id, claimed.called_at).await;
}

/// Ready matches nobody called yet are called once they can be: a match
/// room came free (no more than `MAX_MATCH_ROOMS` at once), a room that
/// failed is tried again, an announcement channel was set (crond, each
/// pass)
pub async fn call_waiting(db: &Database, tournament: &Tournament) -> Result<usize> {
    let matches = db.fetch_tournament_matches(&tournament.id).await?;
    let waiting: Vec<&TournamentMatch> = matches
        .iter()
        .filter(|m| m.status == TournamentMatchStatus::Ready && called_from(m).is_none())
        .collect();
    if waiting.is_empty() {
        return Ok(0);
    }
    let names: HashMap<String, TournamentParticipant> = all_participants(db, &tournament.id)
        .await?
        .into_iter()
        .map(|p| (p.id.clone(), p))
        .collect();
    let rooms = limits_of(db, &tournament.server)
        .await
        .flag("tournament_match_rooms");
    let mut free = MAX_MATCH_ROOMS
        .saturating_sub(matches.iter().filter(|m| m.text_channel.is_some()).count());
    let mut called = 0;
    for m in waiting {
        if rooms && m.text_channel.is_none() {
            if free == 0 {
                // waits for a room
                continue;
            }
            free -= 1;
        }
        call_match(db, tournament, m, &names, rooms).await;
        if db
            .fetch_tournament_match(&m.id)
            .await
            .is_ok_and(|x| x.called_at.is_some())
        {
            called += 1;
        }
    }
    Ok(called)
}

/// The room of a match: the one it has, else a private text and voice
/// channel made now for both sides, the referees and the organiser who made
/// it. None when it could not be made.
async fn match_room(
    db: &Database,
    tournament: &Tournament,
    m: &TournamentMatch,
    names: &HashMap<String, TournamentParticipant>,
) -> Option<Channel> {
    if let Some(room) = &m.text_channel {
        if let Ok(room) = db.fetch_channel(room).await {
            return Some(room);
        }
    }
    let mut people: Vec<String> = side_members(m, names);
    people.extend(tournament.referees.iter().cloned());
    people.push(tournament.creator.clone());
    people.sort();
    people.dedup();
    let allow: HashMap<String, OverrideField> = people
        .into_iter()
        .map(|id| (id, OverrideField { a: TALK, d: 0 }))
        .collect();
    let hidden = OverrideField {
        a: 0,
        d: ChannelPermission::ViewChannel as i64,
    };
    let name = room_name(m);
    let text = match make_channel(
        db,
        &tournament.id,
        name.clone(),
        false,
        hidden,
        allow.clone(),
        None,
    )
    .await
    {
        Ok(channel) => channel,
        Err(error) => {
            log::warn!("match room for {}: {error:?}", m.id);
            return None;
        }
    };
    let voice = make_channel(db, &tournament.id, name, true, hidden, allow, None)
        .await
        .ok();
    let (text_id, voice_id) = (
        text.id().to_string(),
        voice.as_ref().map(|v| v.id().to_string()),
    );
    // note the rooms on the match (it may have moved on meanwhile)
    for _ in 0..8 {
        let Ok(mut current) = db.fetch_tournament_match(&m.id).await else {
            break;
        };
        let previous = current.updated_at;
        current.text_channel = Some(text_id.clone());
        current.voice_channel = voice_id.clone();
        current.updated_at = next_stamp(previous);
        match db.update_tournament_match(&current, previous).await {
            Ok(true) => {
                publish_match(&tournament.server, &current).await;
                break;
            }
            Ok(false) => continue,
            Err(_) => break,
        }
    }
    Some(text)
}

/// Where the people of a match are told something: its room, else the
/// tournament's announcement channel
async fn match_channel(db: &Database, tournament: &Tournament, m: &TournamentMatch) -> Option<Channel> {
    if let Some(room) = &m.text_channel {
        if let Ok(room) = db.fetch_channel(room).await {
            return Some(room);
        }
    }
    announce_room(db, tournament).await
}

/// A notice about a match (in its room, else the announcement channel)
/// that mentions these people
async fn match_notice(
    db: &Database,
    tournament: &Tournament,
    m: &TournamentMatch,
    notice: SystemMessage,
    people: Vec<String>,
) {
    if let Some(channel) = match_channel(db, tournament, m).await {
        post_notice(db, tournament, &channel, notice, people).await;
    }
}

/// The people of these entries of a match, read now
async fn people_of(db: &Database, sides: Vec<Option<String>>) -> Vec<String> {
    let mut people = vec![];
    for side in sides.into_iter().flatten() {
        if let Ok(p) = db.fetch_tournament_participant(&side).await {
            people.extend(p.members);
        }
    }
    people
}

/// A match went to the referees: they are told where it is played (the
/// referees named, else the organiser who made the tournament)
pub async fn match_disputed(db: &Database, tournament: &Tournament, m: &TournamentMatch, reason: &str) {
    let referees = if tournament.referees.is_empty() {
        vec![tournament.creator.clone()]
    } else {
        tournament.referees.clone()
    };
    match_notice(
        db,
        tournament,
        m,
        SystemMessage::TournamentMatchDisputed {
            id: tournament.id.clone(),
            name: tournament.name.clone(),
            match_id: m.id.clone(),
            reason: reason.to_string(),
        },
        referees,
    )
    .await;
}

/// One side reported a result: the other side is asked to confirm it (the
/// same report decides the match)
pub async fn result_reported(
    db: &Database,
    tournament: &Tournament,
    m: &TournamentMatch,
    reporter: TournamentSlot,
    report: &v0::TournamentReport,
) {
    let other = match reporter {
        TournamentSlot::A => &m.b,
        TournamentSlot::B => &m.a,
    };
    let people = people_of(db, vec![other.clone()]).await;
    match_notice(
        db,
        tournament,
        m,
        SystemMessage::TournamentResultReported {
            id: tournament.id.clone(),
            name: tournament.name.clone(),
            match_id: m.id.clone(),
            score_a: report.score_a,
            score_b: report.score_b,
        },
        people,
    )
    .await;
}

/// A call again (a reminder): in the match room, else the announcement
/// channel, mentioning these people
async fn call_sides(db: &Database, tournament: &Tournament, m: &TournamentMatch, people: Vec<String>) {
    match_notice(db, tournament, m, ready_notice(tournament, m), people).await;
}

/// Remove the rooms of a match
pub async fn remove_rooms(db: &Database, server: &str, m: TournamentMatch) {
    for channel in [&m.text_channel, &m.voice_channel].into_iter().flatten() {
        if let Ok(found) = db.fetch_channel(channel).await {
            if found.server() == Some(server) {
                if let Err(error) = found.delete(db).await {
                    log::warn!("match room {channel}: {error:?}");
                }
            }
        }
    }
    let mut current = m;
    for _ in 0..8 {
        let previous = current.updated_at;
        current.text_channel = None;
        current.voice_channel = None;
        current.updated_at = next_stamp(previous);
        match db.update_tournament_match(&current, previous).await {
            Ok(true) => {
                publish_match(server, &current).await;
                return;
            }
            Ok(false) => match db.fetch_tournament_match(&current.id).await {
                Ok(fresh) => current = fresh,
                Err(_) => return,
            },
            Err(_) => return,
        }
    }
}

/// The commentary room exists while the tournament runs with commentary on
/// (made again when its channel was deleted). Commentary is a setting of
/// the tournament, checked against the level when it was made: a level lost
/// since does not take the room away. Two at once make one room: the
/// tournament takes the first, the second deletes its channel.
pub async fn ensure_commentary_room(db: &Database, id: &str) {
    let Ok(tournament) = db.fetch_tournament(id).await else {
        return;
    };
    let Some(commentary) = tournament.commentary.clone().filter(|c| c.enabled) else {
        return;
    };
    if tournament.status != TournamentStatus::Running {
        return;
    }
    if let Some(channel) = &tournament.commentary_channel {
        match db.fetch_channel(channel).await {
            Ok(_) => return,
            Err(error) if matches!(error.error_type, revolt_result::ErrorType::NotFound) => {
                // deleted by hand: forget it, then make it again
                let gone = channel.clone();
                if change_tournament(db, id, |t| {
                    if t.commentary_channel.as_ref() != Some(&gone) {
                        return Err(conflict("status"));
                    }
                    t.commentary_channel = None;
                    if let Some(c) = &mut t.commentary {
                        c.on_air_since = None;
                        c.counted_until = None;
                        c.closes_at = None;
                    }
                    Ok(())
                })
                .await
                .is_err()
                {
                    return;
                }
            }
            Err(_) => return,
        }
    }
    let limits = limits_of(db, &tournament.server).await;
    let everyone = OverrideField {
        a: LISTEN,
        d: NO_VOICE,
    };
    let speak: HashMap<String, OverrideField> = commentary
        .commentators
        .iter()
        .map(|id| (id.clone(), commentator_rights(&limits)))
        .collect();
    // no words of one language: the microphone says what the room is
    let name: String = format!("🎙️ {}", tournament.name)
        .chars()
        .take(32)
        .collect();
    match make_channel(
        db,
        id,
        name,
        true,
        everyone,
        speak,
        Some(COMMENTARY_SLOWMODE),
    )
    .await
    {
        Ok(channel) => {
            let channel_id = channel.id().to_string();
            if change_tournament(db, id, |t| {
                if t.commentary_channel.is_some() {
                    return Err(conflict("status"));
                }
                t.commentary_channel = Some(channel_id.clone());
                Ok(())
            })
            .await
            .is_err()
            {
                let _ = channel.delete(db).await;
            }
        }
        Err(error) => log::warn!("commentary room of {id}: {error:?}"),
    }
}

/// Set people's rights on a channel in one write (one copy of the channel
/// for all of them, so each keeps the others' changes)
async fn set_rights(db: &Database, channel: &str, rights: &[(String, OverrideField)]) {
    if rights.is_empty() {
        return;
    }
    let Ok(mut found) = db.fetch_channel(channel).await else {
        return;
    };
    for (user, field) in rights {
        if let Err(error) = found.set_member_permission(db, user, *field).await {
            log::warn!("rights of {user} on {channel}: {error:?}");
        }
    }
}

/// Bring the commentators' rights on the room in line with the list, and
/// the voice server in line with the rights (a commentator taken off stops
/// speaking at once)
pub async fn sync_commentators(db: &Database, tournament: &Tournament, old: &[String]) {
    let Some(channel) = &tournament.commentary_channel else {
        return;
    };
    let now: Vec<String> = tournament
        .commentary
        .as_ref()
        .map(|c| c.commentators.clone())
        .unwrap_or_default();
    let rights = commentator_rights(&limits_of(db, &tournament.server).await);
    let mut changes: Vec<(String, OverrideField)> = old
        .iter()
        .filter(|u| !now.contains(u))
        .map(|u| (u.clone(), OverrideField { a: 0, d: 0 }))
        .collect();
    changes.extend(
        now.iter()
            .filter(|u| !old.contains(u))
            .map(|u| (u.clone(), rights)),
    );
    if changes.is_empty() {
        return;
    }
    set_rights(db, channel, &changes).await;
    refresh_voice(db, channel, &tournament.server).await;
}

/// What a person joining a commentary room learns
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CommentaryJoin {
    /// A commentator: the screen share quality (720 or 1080)
    pub screen_quality: Option<u32>,
    /// A commentator: the screen share's highest bitrate (bps)
    pub screen_max_bitrate: Option<u32>,
    /// Anyone in a commentary room: whether to take the screen share
    pub video: Option<bool>,
    /// A commentator joining a room that is not on air: the tournament
    /// whose broadcast starts once the join went through
    /// (`commentary_joined`)
    pub start: Option<String>,
}

/// Listeners and screen viewers in every commentary room now
#[derive(Debug, Clone, Copy, Default)]
pub struct CommentaryCounts {
    pub listeners: usize,
    pub viewers: usize,
}

/// Highest screen share bitrate (bps) for a quality
pub fn screen_bitrate(quality: u32) -> u32 {
    if quality >= 1080 {
        3_000_000
    } else {
        1_500_000
    }
}

/// Joining a voice channel: when it is a commentary room, listeners are
/// let in up to the server's `tournament_listeners` and the instance's
/// `max_listeners_total`, and get the screen share while the instance has
/// fewer than `max_screen_viewers_total` viewers (`counts`: what is in every
/// commentary room now; None: counted here, and a seat is held for the
/// joining listener so people joining at once do not all take the last
/// one). Commentators, organisers and referees always get in, with video,
/// and are never counted. `others` is who is in the room now, without the
/// person joining. Nothing changes here: a commentator's broadcast starts
/// in `commentary_joined`, once the join went through.
pub async fn check_commentary_listener(
    db: &Database,
    channel: &str,
    user: &User,
    others: &[String],
    counts: Option<CommentaryCounts>,
) -> Result<CommentaryJoin> {
    let Some(tournament) = db.fetch_tournament_by_commentary_channel(channel).await? else {
        return Ok(CommentaryJoin::default());
    };
    let staff = |id: &str| {
        is_commentator(&tournament, id)
            || is_named_referee(&tournament, id)
            || tournament.creator == id
    };
    let limits = limits_of(db, &tournament.server).await;
    let with_video = CommentaryJoin {
        video: Some(true),
        ..Default::default()
    };
    if is_commentator(&tournament, &user.id) {
        let commentary = tournament.commentary.as_ref();
        if commentary.is_some_and(|c| c.closed_at.is_some()) {
            // closed: in as a listener until it is opened
            return Ok(with_video);
        }
        let quality = screen_quality(&limits);
        return Ok(CommentaryJoin {
            screen_quality: Some(quality),
            screen_max_bitrate: Some(screen_bitrate(quality)),
            video: Some(true),
            start: commentary
                .is_some_and(|c| c.on_air_since.is_none())
                .then(|| tournament.id.clone()),
        });
    }
    if staff(&user.id) {
        return Ok(with_video);
    }
    let server = db.fetch_server(&tournament.server).await.ok();
    let organiser = |id: String| {
        let server = server.clone();
        async move {
            let Some(server) = server else { return false };
            let (Ok(person), Ok(member)) = (
                db.fetch_user(&id).await,
                db.fetch_member(&server.id, &id).await,
            ) else {
                return false;
            };
            can_manage_tournaments(db, &person, &server, &member).await
        }
    };
    if organiser(user.id.clone()).await {
        return Ok(with_video);
    }
    let measured = counts.is_none();
    // who is in the room or on the way in (a seat held a few seconds ago)
    let mut present: Vec<String> = others.to_vec();
    if measured {
        for id in hold_seat(channel, &user.id).await {
            if id != user.id && !present.contains(&id) {
                present.push(id);
            }
        }
    }
    let max = limits.size("tournament_listeners");
    let mut listeners: Vec<String> = present.into_iter().filter(|id| !staff(id)).collect();
    if listeners.len() >= max {
        // organisers in the room are not listeners either (looked up only
        // when it matters)
        let mut kept = vec![];
        for id in listeners {
            if !organiser(id.clone()).await {
                kept.push(id);
            }
        }
        listeners = kept;
    }
    if listeners.len() >= max {
        release_seat(channel, &user.id, measured).await;
        return Err(create_error!(CommentaryRoomFull {
            max,
            instance: false
        }));
    }
    let caps = config().await.features.tournaments;
    let counts = match counts {
        Some(counts) => counts,
        None if caps.max_listeners_total > 0 || caps.max_screen_viewers_total > 0 => {
            commentary_counts(db, &user.id).await
        }
        None => CommentaryCounts::default(),
    };
    if caps.max_listeners_total > 0 && counts.listeners >= caps.max_listeners_total {
        release_seat(channel, &user.id, measured).await;
        return Err(create_error!(CommentaryRoomFull {
            max: caps.max_listeners_total,
            instance: true
        }));
    }
    let video =
        caps.max_screen_viewers_total == 0 || counts.viewers < caps.max_screen_viewers_total;
    if measured {
        note_viewer(channel, &user.id, video).await;
    }
    Ok(CommentaryJoin {
        video: Some(video),
        ..Default::default()
    })
}

/// After a join went through: a commentator joining a room that is not on
/// air starts the broadcast when the server has time left today and the
/// instance has room; otherwise the room closes until it is opened
pub async fn commentary_joined(db: &Database, join: &CommentaryJoin) {
    let Some(id) = &join.start else { return };
    let now = Timestamp::now_utc();
    match go_on_air(db, id, now).await {
        Ok(_) => {}
        Err(error) if is_conflict(&error, "daily_limit") => {
            let _ = close_commentary(db, id, now, TournamentCommentaryClosedReason::DailyLimit).await;
        }
        Err(error) if is_conflict(&error, "instance_busy") => {
            let _ =
                close_commentary(db, id, now, TournamentCommentaryClosedReason::InstanceBusy).await;
        }
        Err(error) => log::warn!("commentary of {id}: {error:?}"),
    }
}

/// Hold a seat in a commentary room for a listener joining now; the seats
/// held by others in the last seconds (they count until LiveKit reports
/// them in the room)
#[allow(unused_variables)]
async fn hold_seat(channel: &str, user: &str) -> Vec<String> {
    #[cfg(feature = "voice")]
    match crate::voice::hold_commentary_seat(channel, user).await {
        Ok(held) => return held,
        Err(error) => log::warn!("commentary seat in {channel}: {error:?}"),
    }
    vec![]
}

/// Give a held seat back (the join was refused)
#[allow(unused_variables)]
async fn release_seat(channel: &str, user: &str, held: bool) {
    #[cfg(feature = "voice")]
    if held {
        let _ = crate::voice::release_commentary_seat(channel, user).await;
    }
}

/// Remember whether a listener was given the screen share (counted as a
/// viewer only then)
#[allow(unused_variables)]
async fn note_viewer(channel: &str, user: &str, video: bool) {
    #[cfg(feature = "voice")]
    if let Err(error) = crate::voice::set_commentary_viewer(channel, user, video).await {
        log::warn!("commentary viewer in {channel}: {error:?}");
    }
}

/// Listeners and screen viewers in every commentary room on air now, without
/// `except` (someone rejoining)
#[allow(unused_variables)]
pub async fn commentary_counts(db: &Database, except: &str) -> CommentaryCounts {
    let mut counts = CommentaryCounts::default();
    #[cfg(feature = "voice")]
    if let Ok(on_air) = db.fetch_tournaments_on_air().await {
        for t in on_air {
            let (Some(room), Some(c)) = (&t.commentary_channel, &t.commentary) else {
                continue;
            };
            let listener = |id: &String| {
                id.as_str() != except
                    && !c.commentators.contains(id)
                    && !t.referees.contains(id)
                    && t.creator != *id
            };
            let seat = crate::voice::UserVoiceChannel {
                id: room.clone(),
                server_id: Some(t.server.clone()),
            };
            // only people let in as listeners are noted as such (never
            // organisers), and only while they are in the room
            if let Ok(present) = crate::voice::get_commentary_listeners(&seat).await {
                counts.listeners += present.iter().filter(|id| listener(id)).count();
            }
            if let Ok(viewers) = crate::voice::get_commentary_viewers(&seat).await {
                counts.viewers += viewers.iter().filter(|id| listener(id)).count();
            }
        }
    }
    counts
}

/// Minutes before the time limit that the closing notice goes out
pub const COMMENTARY_NOTICE_MINUTES: i64 = 10;

/// Screen share quality of a server's commentators: 1080 (1080p/60) or 720
/// (720p/30)
pub fn screen_quality(limits: &PerkLimits) -> u32 {
    if limits.count("tournament_screen_quality") >= 1080 {
        1080
    } else {
        720
    }
}

/// The video size a commentator may publish in their tournament's
/// commentary room (voice-ingress lets it through); None for anyone else
pub async fn commentary_video(db: &Database, channel: &str, user: &str) -> Option<[u32; 2]> {
    let tournament = db
        .fetch_tournament_by_commentary_channel(channel)
        .await
        .ok()??;
    if !is_commentator(&tournament, user) {
        return None;
    }
    Some(match screen_quality(&limits_of(db, &tournament.server).await) {
        1080 => [1920, 1080],
        _ => [1280, 720],
    })
}

/// `YYYY-MM-DD` of a time (UTC)
pub fn utc_day(time: Timestamp) -> String {
    serde_json::to_value(time)
        .ok()
        .and_then(|v| v.as_str().map(|s| s.chars().take(10).collect()))
        .unwrap_or_default()
}

/// The start of the UTC day a time is in
fn day_start(time: Timestamp) -> Timestamp {
    Timestamp::parse(&format!("{}T00:00:00Z", utc_day(time))).unwrap_or(time)
}

/// Seconds a server's commentary may still be on air today (None: no
/// limit). Counts what crond has counted so far.
pub async fn air_seconds_left(
    db: &Database,
    server: &str,
    limits: &PerkLimits,
    now: Timestamp,
) -> Result<Option<i64>> {
    let hours = limits.count("tournament_commentary_hours");
    if hours == 0 {
        return Ok(None);
    }
    let used = db.fetch_commentary_seconds(server, &utc_day(now)).await? as i64;
    Ok(Some(hours as i64 * 3600 - used))
}

/// Count a broadcast's time on air up to `now` into its server's days.
/// Moving `counted_until` is a compare-and-set on the tournament, so two
/// crond instances never count the same seconds twice.
async fn count_air_time(db: &Database, id: &str, now: Timestamp) -> Result<()> {
    let mut from = None;
    // stored quietly: nothing the clients show changes (`closes_at` is
    // published when it moves)
    let saved = change_tournament_quietly(db, id, |t| {
        let Some(c) = &mut t.commentary else {
            return Err(conflict("status"));
        };
        let Some(since) = c.on_air_since else {
            return Err(conflict("status"));
        };
        let start = c.counted_until.unwrap_or(since);
        if start >= now {
            return Err(conflict("counted"));
        }
        from = Some(start);
        c.counted_until = Some(now);
        Ok(())
    })
    .await?;
    let Some(mut from) = from else {
        return Ok(());
    };
    while from < now {
        let end = (day_start(from) + Duration::days(1)).min(now);
        let seconds = end.duration_since(from).whole_seconds().max(0) as u64;
        db.add_commentary_seconds(&saved.server, &utc_day(from), seconds)
            .await?;
        from = end;
    }
    Ok(())
}

/// Put the commentary room on air now, if the server has time left today
/// and the instance has room (`daily_limit`, `instance_busy`)
async fn go_on_air(db: &Database, id: &str, now: Timestamp) -> Result<Tournament> {
    let tournament = db.fetch_tournament(id).await?;
    let limits = limits_of(db, &tournament.server).await;
    let left = air_seconds_left(db, &tournament.server, &limits, now).await?;
    if left.is_some_and(|left| left <= 0) {
        return Err(conflict("daily_limit"));
    }
    let cap = config().await.features.tournaments.max_live_broadcasts;
    if cap > 0 {
        let live = db
            .fetch_tournaments_on_air()
            .await?
            .into_iter()
            .filter(|t| t.id != id)
            .count();
        if live >= cap {
            return Err(conflict("instance_busy"));
        }
    }
    change_tournament(db, id, |t| {
        let Some(c) = &mut t.commentary else {
            return Err(conflict("commentary_off"));
        };
        if c.on_air_since.is_none() {
            c.on_air_since = Some(now);
            c.counted_until = Some(now);
            c.closes_at = left.map(|left| now + Duration::seconds(left));
            c.closing_notified = false;
        }
        c.closed_at = None;
        c.closed_reason = None;
        Ok(())
    })
    .await
}

/// Bring the voice permissions of everyone in the room in line with the
/// channel (a commentator who lost Speak stops publishing at once)
#[allow(unused_variables)]
async fn refresh_voice(db: &Database, channel: &str, server: &str) {
    #[cfg(feature = "voice")]
    if let (Ok(channel), Ok(server)) = (db.fetch_channel(channel).await, db.fetch_server(server).await) {
        let client = crate::voice::VoiceClient::from_revolt_config().await;
        if let Err(error) =
            crate::voice::sync_voice_permissions(db, &client, &channel, Some(&server), None).await
        {
            log::warn!("commentary room {}: {error:?}", channel.id());
        }
    }
}

/// Open the commentary room: a new broadcast starts now and the
/// commentators get their rights back. Refused with `daily_limit` while the
/// server has no time left today, and with `instance_busy` when the instance
/// has as many rooms on air as it may.
pub async fn open_commentary(db: &Database, id: &str, now: Timestamp) -> Result<Tournament> {
    let before = db.fetch_tournament(id).await?;
    if !before.commentary.as_ref().is_some_and(|c| c.enabled) {
        return Err(conflict("commentary_off"));
    }
    if before.commentary_channel.is_none() {
        return Err(conflict("no_room"));
    }
    let saved = go_on_air(db, id, now).await?;
    if before
        .commentary
        .as_ref()
        .is_some_and(|c| c.closed_at.is_some())
    {
        sync_commentators(db, &saved, &[]).await;
        if let Some(channel) = &saved.commentary_channel {
            refresh_voice(db, channel, &saved.server).await;
        }
    }
    Ok(saved)
}

/// Close the commentary room (the day's time is used up, it could not go on
/// air, an organiser switched it off or the tournament is over): its time
/// is counted, the commentators lose Speak and screen share, and it stays
/// closed until it is opened
pub async fn close_commentary(
    db: &Database,
    id: &str,
    now: Timestamp,
    reason: TournamentCommentaryClosedReason,
) -> Result<Tournament> {
    let _ = count_air_time(db, id, now).await;
    let saved = change_tournament(db, id, |t| {
        let Some(c) = &mut t.commentary else {
            return Err(conflict("commentary_off"));
        };
        if c.closed_at.is_some() {
            // closed already (another crond, or a join at the same time)
            return Err(conflict("status"));
        }
        c.on_air_since = None;
        c.counted_until = None;
        c.closes_at = None;
        c.closed_at = Some(now);
        c.closed_reason = Some(reason);
        c.closing_notified = false;
        Ok(())
    })
    .await?;
    if let Some(channel) = &saved.commentary_channel {
        let off: Vec<(String, OverrideField)> = saved
            .commentary
            .as_ref()
            .map(|c| c.commentators.clone())
            .unwrap_or_default()
            .into_iter()
            .map(|user| (user, OverrideField { a: 0, d: 0 }))
            .collect();
        set_rights(db, channel, &off).await;
        refresh_voice(db, channel, &saved.server).await;
    }
    log_tournament(
        db,
        id,
        "",
        TournamentLogAction::Commentary,
        None,
        Some(
            match reason {
                TournamentCommentaryClosedReason::DailyLimit => "time_limit",
                TournamentCommentaryClosedReason::InstanceBusy => "instance_busy",
                TournamentCommentaryClosedReason::Organiser => "organiser",
                TournamentCommentaryClosedReason::TournamentOver => "tournament_over",
            }
            .into(),
        ),
    )
    .await;
    Ok(saved)
}

/// An organiser switched the commentary off: a broadcast on air closes,
/// and the commentary keeps `closed_at` and `closed_reason: Organiser`
/// (with `enabled: false`) so clients can say why it ended
pub async fn switch_off_commentary(db: &Database, id: &str) {
    end_broadcast(db, id, TournamentCommentaryClosedReason::Organiser).await;
    let now = Timestamp::now_utc();
    let marked = change_tournament(db, id, |t| {
        let Some(c) = &mut t.commentary else {
            return Err(conflict("commentary_off"));
        };
        if c.closed_at.is_some() {
            return Err(conflict("status"));
        }
        c.on_air_since = None;
        c.closes_at = None;
        c.counted_until = None;
        c.closed_at = Some(now);
        c.closed_reason = Some(TournamentCommentaryClosedReason::Organiser);
        Ok(())
    })
    .await;
    if let Err(error) = marked {
        if !is_conflict(&error, "status") && !is_conflict(&error, "commentary_off") {
            log::warn!("commentary of {id}: {error:?}");
        }
    }
}

/// Close the commentary room if it is on air (an organiser switched it off,
/// or the tournament is over), so clients see why it went quiet
pub async fn end_broadcast(db: &Database, id: &str, reason: TournamentCommentaryClosedReason) {
    let Ok(t) = db.fetch_tournament(id).await else {
        return;
    };
    let on_air = t
        .commentary
        .as_ref()
        .is_some_and(|c| c.on_air_since.is_some() && c.closed_at.is_none());
    if on_air && t.commentary_channel.is_some() {
        if let Err(error) = close_commentary(db, id, Timestamp::now_utc(), reason).await {
            log::warn!("commentary of {id}: {error:?}");
        }
    }
}

/// Prune a finished tournament's history: keep the final tables in the
/// document, then remove its matches, log and votes. Entries (team records,
/// trophies) stay.
pub async fn archive_tournament(db: &Database, id: &str) -> Result<Tournament> {
    let tournament = db.fetch_tournament(id).await?;
    if tournament.archived {
        return Ok(tournament);
    }
    let matches = db.fetch_tournament_matches(id).await?;
    let participants = all_participants(db, id).await?;
    let standings = tournament_standings(&tournament, &matches, &participants);
    let saved = change_tournament(db, id, |t| {
        // archived by another crond meanwhile
        if t.archived {
            return Err(conflict("archived"));
        }
        t.archived = true;
        t.final_standings = standings.clone();
        Ok(())
    })
    .await?;
    db.delete_tournament_history(id).await?;
    Ok(saved)
}

/// The shortest history any level keeps (0: every level keeps it all)
async fn shortest_history_days() -> u64 {
    let billing = config().await.features.billing;
    (0..=billing.levels.len().max(3))
        .map(|level| billing.limits_at(level).count("tournament_history_days"))
        .filter(|days| *days > 0)
        .min()
        .unwrap_or(0)
}

/// Remove the commentary room
pub async fn remove_commentary_room(db: &Database, id: &str) {
    // its time on air so far counts into the server's day
    let _ = count_air_time(db, id, Timestamp::now_utc()).await;
    let Ok(tournament) = db.fetch_tournament(id).await else {
        return;
    };
    let Some(channel) = tournament.commentary_channel.clone() else {
        return;
    };
    if let Ok(found) = db.fetch_channel(&channel).await {
        if found.server() == Some(tournament.server.as_str()) {
            let _ = found.delete(db).await;
        }
    }
    let _ = change_tournament(db, id, |t| {
        t.commentary_channel = None;
        if let Some(c) = &mut t.commentary {
            c.on_air_since = None;
            c.counted_until = None;
            c.closes_at = None;
        }
        Ok(())
    })
    .await;
}

/// Decide a match by a result: checks it is still open and has both sides
pub fn decide_with(
    matches: &mut [TournamentMatch],
    id: &str,
    result: TournamentResult,
) -> Result<()> {
    let index = matches
        .iter()
        .position(|m| m.id == id)
        .ok_or_else(|| create_error!(NotFound))?;
    let m = &matches[index];
    if !m.is_open() {
        return Err(conflict("decided"));
    }
    if m.a.is_none() || m.b.is_none() {
        return Err(conflict("status"));
    }
    if m.a.as_ref() != Some(&result.winner) && m.b.as_ref() != Some(&result.winner) {
        return Err(invalid("winner", "not_a_side"));
    }
    bracket::decide(matches, index, Some(result), Timestamp::now_utc());
    Ok(())
}

/// Change the result of a decided match (a referee or organiser corrects
/// it): only while the matches it fed are not decided, under way or
/// reported, and never a bye (else `decided`, as before overrides existed). The new sides move on
/// when the bracket settles (`bracket::refeed`).
pub fn override_result(
    matches: &mut [TournamentMatch],
    id: &str,
    result: TournamentResult,
) -> Result<()> {
    let index = matches
        .iter()
        .position(|m| m.id == id)
        .ok_or_else(|| create_error!(NotFound))?;
    let m = &matches[index];
    let Some(old) = &m.result else {
        return Err(conflict("status"));
    };
    if old.decided == TournamentDecision::Bye {
        return Err(conflict("decided"));
    }
    if m.a.as_ref() != Some(&result.winner) && m.b.as_ref() != Some(&result.winner) {
        return Err(invalid("winner", "not_a_side"));
    }
    for target in [&m.next_win, &m.next_lose].into_iter().flatten() {
        if let Some(next) = matches.iter().find(|x| x.id == target.r#match) {
            if !next.is_open()
                || next.status == TournamentMatchStatus::Running
                || next.reports.a.is_some()
                || next.reports.b.is_some()
            {
                return Err(conflict("decided"));
            }
        }
    }
    // a group's table decided who went on once the knockout is drawn
    if matches!(m.bracket, TournamentBracket::Group { .. })
        && matches.iter().any(|x| x.bracket == TournamentBracket::Winners)
    {
        return Err(conflict("decided"));
    }
    let m = &mut matches[index];
    m.result = Some(result);
    m.updated_at = Timestamp::now_utc();
    Ok(())
}

/// An entry put out by a result that was changed is back in play
pub async fn revive(db: &Database, id: &str) {
    match change_participant(db, id, |p| {
        if p.status != PS::Eliminated {
            return Err(conflict("status"));
        }
        p.status = PS::Registered;
        Ok(())
    })
    .await
    {
        Ok(p) => publish_participant(&p).await,
        Err(error) if is_conflict(&error, "status") => {}
        Err(error) => log::warn!("reviving {id}: {error:?}"),
    }
}

/// The rooms of a match follow its sides again (a changed result moved
/// them): the old rooms go, a ready match gets new ones
pub async fn reopen_rooms(db: &Database, tournament: &Tournament, id: &str) {
    let Ok(m) = db.fetch_tournament_match(id).await else {
        return;
    };
    if m.text_channel.is_some() || m.voice_channel.is_some() {
        remove_rooms(db, &tournament.server, m).await;
    }
    let Ok(m) = db.fetch_tournament_match(id).await else {
        return;
    };
    if m.status != TournamentMatchStatus::Ready {
        return;
    }
    // a call that went to the old rooms went with them
    if m.called_at.is_some() {
        unclaim_call(db, &tournament.server, id, m.called_at).await;
    }
    let rooms = limits_of(db, &tournament.server)
        .await
        .flag("tournament_match_rooms");
    let names: HashMap<String, TournamentParticipant> = all_participants(db, &tournament.id)
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|p| (p.id.clone(), p))
        .collect();
    // the new sides are called (the old call went to the old ones)
    call_match(db, tournament, &m, &names, rooms).await;
}

/// A swap of players: the open rooms of a match let the substitute in and
/// the player out
pub async fn swap_room_access(db: &Database, m: &TournamentMatch, out: &str, coming: &str) {
    for channel in [&m.text_channel, &m.voice_channel].into_iter().flatten() {
        set_rights(
            db,
            channel,
            &[
                (out.to_string(), OverrideField { a: 0, d: 0 }),
                (coming.to_string(), OverrideField { a: TALK, d: 0 }),
            ],
        )
        .await;
    }
}

/// Whether a reported score fits the series: no draw; for series longer
/// than one game the winner has exactly the wins needed
pub fn score_fits(best_of: u32, score_a: u32, score_b: u32) -> bool {
    if score_a == score_b {
        return false;
    }
    if best_of <= 1 {
        return true;
    }
    let need = bracket::wins_needed(best_of);
    score_a.max(score_b) == need && score_a.min(score_b) < need
}

/// What one crond pass did
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct TournamentPassReport {
    pub opened: usize,
    pub checkin: usize,
    pub started: usize,
    pub cancelled: usize,
    pub no_shows: usize,
    pub disputed: usize,
    pub reminders: usize,
    /// Ready matches called late (a room came free, a channel was set)
    pub called: usize,
    /// Reminders before the check-in closes
    pub checkin_reminders: usize,
    pub rooms_removed: usize,
    pub repeated: usize,
    pub mvps: usize,
    pub commentary_notices: usize,
    pub commentary_closed: usize,
    pub archived: usize,
}

/// Whether crond may act for this tournament's server
async fn server_on(db: &Database, cache: &mut HashMap<String, bool>, server: &str) -> bool {
    if let Some(on) = cache.get(server) {
        return *on;
    }
    let on = db
        .fetch_server(server)
        .await
        .map(|s| tournaments_on(&s))
        .unwrap_or(false);
    cache.insert(server.to_string(), on);
    on
}

/// The days a league or group match is played in: its round's days, never
/// before the round opened (a round that opened late gets its days from
/// then). None without `round_days`.
pub fn round_window(t: &Tournament, m: &TournamentMatch) -> Option<(Timestamp, Timestamp)> {
    let days = Duration::days(t.round_days? as i64);
    let round = m.round.max(1) as i32 - 1;
    let from = t.starts_at + days * round;
    let until = from + days;
    let opened = m.ready_at.unwrap_or(from);
    let from = if opened > from { opened } else { from };
    let until = if opened + days > until { opened + days } else { until };
    Some((from, until))
}

/// When the no-show wait of a ready match starts (None: not yet, or its
/// sides were never called): when they were called, or at the agreed time; a league or group match with `round_days` and no agreed time
/// waits for the end of its round's days
fn wait_from(t: &Tournament, m: &TournamentMatch) -> Option<Timestamp> {
    let ready_at = called_from(m)?;
    if let Some(at) = m.scheduled_at {
        return Some(if at > ready_at { at } else { ready_at });
    }
    if matches!(
        m.bracket,
        TournamentBracket::League | TournamentBracket::Group { .. }
    ) {
        if let Some((_, until)) = round_window(t, m) {
            return Some(until);
        }
    }
    Some(ready_at)
}

/// Read a list for crond; a database error is logged and gives nothing (one
/// failure never stops the rest of the pass)
fn listed<T>(what: &str, found: Result<Vec<T>>) -> Vec<T> {
    found.unwrap_or_else(|error| {
        log::warn!("tournament pass, {what}: {error:?}");
        vec![]
    })
}

/// Rows crond reads at once
const PASS_PAGE: i64 = 500;

/// One pass of crond: open, check-in, start on time; no-shows, reminders;
/// rooms of decided matches and of finished tournaments go after an hour.
/// Lists are read page by page, and an error on one tournament never stops
/// the others.
pub async fn run_tournament_pass(db: &Database, now: Timestamp) -> Result<TournamentPassReport> {
    let mut report = TournamentPassReport::default();
    if !tournaments_feature_on().await {
        return Ok(report);
    }
    let mut on: HashMap<String, bool> = HashMap::new();

    for t in listed("drafts", db.fetch_drafts_to_open(now).await) {
        if server_on(db, &mut on, &t.server).await
            && transition(db, &t.id, TournamentTransition::Open, "")
                .await
                .is_ok()
        {
            report.opened += 1;
        }
    }

    let soon = now + Duration::minutes(180);
    for t in listed(
        "starts",
        db.fetch_tournaments_in(
            &[TournamentStatus::Registration, TournamentStatus::CheckIn],
            soon,
        )
        .await,
    ) {
        if !server_on(db, &mut on, &t.server).await {
            continue;
        }
        if now >= t.starts_at
            && t.status == TournamentStatus::Registration
            && t.checkin_minutes > 0
        {
            // the check-in never opened (crond was away): it opens now and
            // the start moves by its minutes, so nobody misses it
            let minutes = Duration::minutes(t.checkin_minutes as i64);
            if let Ok(fresh) = change_tournament(db, &t.id, |x| {
                if x.status != TournamentStatus::Registration {
                    return Err(conflict("status"));
                }
                x.status = TournamentStatus::CheckIn;
                x.starts_at = now + minutes;
                x.checkin_reminded = false;
                Ok(())
            })
            .await
            {
                log_tournament(
                    db,
                    &t.id,
                    "",
                    TournamentLogAction::CheckIn,
                    None,
                    Some("late".into()),
                )
                .await;
                checkin_opened(db, &fresh).await;
                report.checkin += 1;
            }
        } else if now >= t.starts_at {
            match transition(db, &t.id, TournamentTransition::Start, "").await {
                Ok(_) => report.started += 1,
                Err(error) => {
                    if is_conflict(&error, "not_enough_participants")
                        && cancel(db, &t.id, "", Some("not_enough_participants".into()))
                            .await
                            .is_ok()
                    {
                        report.cancelled += 1;
                    } else {
                        log::warn!("tournament {} did not start: {error:?}", t.id);
                    }
                }
            }
        } else if t.status == TournamentStatus::Registration
            && t.checkin_minutes > 0
            && now >= t.starts_at - Duration::minutes(t.checkin_minutes as i64)
            && transition(db, &t.id, TournamentTransition::Checkin, "")
                .await
                .is_ok()
        {
            report.checkin += 1;
        } else if t.status == TournamentStatus::CheckIn
            && !t.checkin_reminded
            && t.checkin_minutes as i64 > CHECKIN_REMINDER_MINUTES
            && now >= t.starts_at - Duration::minutes(CHECKIN_REMINDER_MINUTES)
            && remind_checkin(db, &t.id).await
        {
            report.checkin_reminders += 1;
        }
    }

    // a start or a knockout that stopped halfway is taken up again, and a
    // commentary room whose channel was deleted made again (every 10 minutes)
    if resume_due(now) {
        for t in listed(
            "running",
            db.fetch_tournaments_in(&[TournamentStatus::Running], now)
                .await,
        ) {
            if !server_on(db, &mut on, &t.server).await {
                continue;
            }
            if let Err(error) = resume(db, &t).await {
                log::warn!("resuming {}: {error:?}", t.id);
            }
        }
    }

    // tournaments read once per pass
    let mut cache: HashMap<String, Option<Tournament>> = HashMap::new();

    // agreed match times: both sides are called 10 minutes before
    let mut after: Option<String> = None;
    loop {
        let page = listed(
            "scheduled matches",
            db.fetch_scheduled_tournament_matches(
                now + Duration::minutes(10),
                after.as_deref(),
                PASS_PAGE,
            )
            .await,
        );
        let last_page = (page.len() as i64) < PASS_PAGE;
        after = page.last().map(|m| m.id.clone());
        for m in page {
            let Some(tournament) = cached(db, &mut cache, &m.tournament).await else {
                continue;
            };
            if tournament.status != TournamentStatus::Running
                || !server_on(db, &mut on, &tournament.server).await
            {
                continue;
            }
            let mut current = m.clone();
            let previous = current.updated_at;
            current.schedule_reminded = true;
            current.updated_at = next_stamp(previous);
            if !matches!(db.update_tournament_match(&current, previous).await, Ok(true)) {
                continue;
            }
            publish_match(&tournament.server, &current).await;
            report.reminders += 1;
            let everyone = people_of(db, vec![current.a.clone(), current.b.clone()]).await;
            call_sides(db, &tournament, &current, everyone).await;
        }
        if last_page {
            break;
        }
    }

    // no-shows and reminders (the shortest wait is 5 minutes, the reminder
    // halfway); a match nobody called yet is called when it can be (its
    // tournament's waiting matches all at once)
    let mut called: HashSet<String> = HashSet::new();
    let mut after: Option<String> = None;
    loop {
        let page = listed(
            "ready matches",
            db.fetch_ready_tournament_matches(
                now - Duration::seconds(150),
                after.as_deref(),
                PASS_PAGE,
            )
            .await,
        );
        let last_page = (page.len() as i64) < PASS_PAGE;
        after = page.last().map(|m| m.id.clone());
        for m in page {
            let Some(tournament) = cached(db, &mut cache, &m.tournament).await else {
                continue;
            };
            if tournament.status != TournamentStatus::Running
                || !server_on(db, &mut on, &tournament.server).await
            {
                continue;
            }
            if called_from(&m).is_none() {
                if called.insert(tournament.id.clone()) {
                    match call_waiting(db, &tournament).await {
                        Ok(n) => report.called += n,
                        Err(error) => log::warn!("calling the matches of {}: {error:?}", tournament.id),
                    }
                }
                continue;
            }
            no_show(db, &tournament, &m, now, &mut report).await;
        }
        if last_page {
            break;
        }
    }

    // played, but no result came in time: a referee decides
    let mut after: Option<String> = None;
    loop {
        let page = listed(
            "stale running matches",
            db.fetch_stale_running_tournament_matches(
                now - Duration::hours(STALE_RUNNING_HOURS),
                after.as_deref(),
                PASS_PAGE,
            )
            .await,
        );
        let last_page = (page.len() as i64) < PASS_PAGE;
        after = page.last().map(|m| m.id.clone());
        for m in page {
            let Some(tournament) = cached(db, &mut cache, &m.tournament).await else {
                continue;
            };
            if tournament.status != TournamentStatus::Running
                || !server_on(db, &mut on, &tournament.server).await
            {
                continue;
            }
            no_result(db, &tournament, &m, &mut report).await;
        }
        if last_page {
            break;
        }
    }

    for m in listed(
        "rooms",
        db.fetch_tournament_matches_with_rooms(now - Duration::hours(ROOM_HOURS))
            .await,
    ) {
        let Some(tournament) = cached(db, &mut cache, &m.tournament).await else {
            continue;
        };
        remove_rooms(db, &tournament.server, m).await;
        report.rooms_removed += 1;
    }
    for t in listed(
        "commentary rooms",
        db.fetch_tournaments_with_commentary_over(now - Duration::hours(ROOM_HOURS))
            .await,
    ) {
        end_broadcast(db, &t.id, TournamentCommentaryClosedReason::TournamentOver).await;
        remove_commentary_room(db, &t.id).await;
        report.rooms_removed += 1;
    }

    for t in listed(
        "MVP votes",
        db.fetch_tournaments_mvp_due(now - Duration::days(MVP_DAYS))
            .await,
    ) {
        if close_mvp(db, &t.id).await.is_ok() {
            report.mvps += 1;
        }
    }

    // a server's rooms are on air `tournament_commentary_hours` a UTC day
    // together (0: no limit): their time is counted, `closes_at` follows the
    // time left, a notice goes out ten minutes before, then they close
    let mut on_air: HashMap<String, Vec<Tournament>> = HashMap::new();
    for t in db.fetch_tournaments_on_air().await.unwrap_or_else(|error| {
        log::warn!("tournaments on air: {error:?}");
        vec![]
    }) {
        if !server_on(db, &mut on, &t.server).await {
            continue;
        }
        if count_air_time(db, &t.id, now).await.is_ok() {
            if let Ok(fresh) = db.fetch_tournament(&t.id).await {
                on_air.entry(fresh.server.clone()).or_default().push(fresh);
                continue;
            }
        }
        on_air.entry(t.server.clone()).or_default().push(t);
    }
    for (server, rooms) in on_air {
        let limits = limits_of(db, &server).await;
        let left = match air_seconds_left(db, &server, &limits, now).await {
            Ok(Some(left)) => left,
            Ok(None) => continue,
            Err(error) => {
                log::warn!("air time of {server}: {error:?}");
                continue;
            }
        };
        if left <= 0 {
            for t in rooms {
                match close_commentary(
                    db,
                    &t.id,
                    now,
                    TournamentCommentaryClosedReason::DailyLimit,
                )
                .await
                {
                    Ok(_) => report.commentary_closed += 1,
                    Err(error) => log::warn!("commentary of {}: {error:?}", t.id),
                }
            }
            continue;
        }
        // the rooms on air share what is left
        let closes_at = now + Duration::seconds(left / rooms.len() as i64);
        let notice = now >= closes_at - Duration::minutes(COMMENTARY_NOTICE_MINUTES);
        for t in rooms {
            let current = t.commentary.as_ref();
            let drift = current
                .and_then(|c| c.closes_at)
                .map(|at| {
                    (at.duration_since(closes_at).whole_seconds()).abs() > 60
                })
                .unwrap_or(true);
            let notify = notice && !current.is_some_and(|c| c.closing_notified);
            if !drift && !notify {
                continue;
            }
            let since = current.and_then(|c| c.on_air_since);
            let saved = change_tournament(db, &t.id, |t| match &mut t.commentary {
                Some(c) if c.on_air_since.is_some() && c.on_air_since == since => {
                    if notify && c.closing_notified {
                        return Err(conflict("status"));
                    }
                    c.closes_at = Some(closes_at);
                    if notify {
                        c.closing_notified = true;
                    }
                    Ok(())
                }
                _ => Err(conflict("status")),
            })
            .await;
            if notify && saved.is_ok() {
                EventV1::TournamentCommentaryClosing {
                    id: t.id.clone(),
                    server: t.server.clone(),
                    closes_at,
                }
                .p(t.server.clone())
                .await;
                report.commentary_notices += 1;
            }
        }
    }

    // finished tournaments keep their history `tournament_history_days`
    // (0: kept); then the matches, log and votes go, once the MVP vote is
    // closed. Looked at once an hour.
    if archive_due(now) {
        let shortest = shortest_history_days().await;
        if shortest > 0 {
            let mut after: Option<String> = None;
            loop {
                let page = listed(
                    "history",
                    db.fetch_tournaments_to_archive(
                        now - Duration::days(shortest as i64),
                        after.as_deref(),
                        200,
                    )
                    .await,
                );
                let done = page.len() < 200;
                after = page.last().map(|t| t.id.clone());
                for t in page {
                    if t.status == TournamentStatus::Finished && !t.mvp_closed {
                        continue;
                    }
                    let days = limits_of(db, &t.server)
                        .await
                        .count("tournament_history_days");
                    let Some(ended) = t.ended_at else { continue };
                    if days == 0 || ended + Duration::days(days as i64) > now {
                        continue;
                    }
                    match archive_tournament(db, &t.id).await {
                        Ok(_) => report.archived += 1,
                        Err(error) => log::warn!("archiving {}: {error:?}", t.id),
                    }
                }
                if done {
                    break;
                }
            }
        }
    }

    let mut after: Option<String> = None;
    loop {
        let page = listed(
            "weekly editions",
            db.fetch_tournaments_to_repeat(after.as_deref(), PASS_PAGE)
                .await,
        );
        let last_page = (page.len() as i64) < PASS_PAGE;
        after = page.last().map(|t| t.id.clone());
        for t in page {
            if !server_on(db, &mut on, &t.server).await {
                continue;
            }
            match repeat(db, &t, now).await {
                Ok(true) => report.repeated += 1,
                Ok(false) => {}
                Err(error) => log::warn!("next edition of {}: {error:?}", t.id),
            }
        }
        if last_page {
            break;
        }
    }
    Ok(report)
}

/// A tournament, read once per pass
async fn cached(
    db: &Database,
    cache: &mut HashMap<String, Option<Tournament>>,
    id: &str,
) -> Option<Tournament> {
    if let Some(t) = cache.get(id) {
        return t.clone();
    }
    let t = db.fetch_tournament(id).await.ok();
    cache.insert(id.to_string(), t.clone());
    t
}

/// A ready match whose side did not come: the side that is ready wins, both
/// absent go to the referees; halfway the late are reminded
/// A running match with no result for `STALE_RUNNING_HOURS`: disputed, so a
/// referee sees it and decides (logged as `NoShow` with `no_result`)
async fn no_result(
    db: &Database,
    tournament: &Tournament,
    m: &TournamentMatch,
    report: &mut TournamentPassReport,
) {
    let mut current = m.clone();
    let previous = current.updated_at;
    current.status = TournamentMatchStatus::Disputed;
    current.updated_at = next_stamp(previous);
    if matches!(db.update_tournament_match(&current, previous).await, Ok(true)) {
        publish_match(&tournament.server, &current).await;
        log_tournament(
            db,
            &tournament.id,
            "",
            TournamentLogAction::NoShow,
            Some(m.id.clone()),
            Some("no_result".into()),
        )
        .await;
        match_disputed(db, tournament, &current, "no_result").await;
        report.disputed += 1;
    }
}

async fn no_show(
    db: &Database,
    tournament: &Tournament,
    m: &TournamentMatch,
    now: Timestamp,
    report: &mut TournamentPassReport,
) {
    let Some(ready_at) = wait_from(tournament, m) else {
        return;
    };
    if ready_at > now {
        return;
    }
    let wait = Duration::minutes(tournament.no_show_minutes as i64);
    if now >= ready_at + wait {
        match (m.ready_a, m.ready_b) {
            (true, false) | (false, true) => {
                let winner = if m.ready_a { m.a.clone() } else { m.b.clone() };
                let Some(winner) = winner else { return };
                let id = m.id.clone();
                let done = progress(db, tournament, |matches| {
                    let Some(current) = matches.iter().find(|x| x.id == id) else {
                        return Err(create_error!(NotFound));
                    };
                    if current.status != TournamentMatchStatus::Ready {
                        return Err(conflict("status"));
                    }
                    let result = bracket::forfeit(current, &winner, TournamentDecision::NoShow);
                    decide_with(matches, &id, result)
                })
                .await;
                if done.is_ok() {
                    report.no_shows += 1;
                    log_tournament(
                        db,
                        &tournament.id,
                        "",
                        TournamentLogAction::NoShow,
                        Some(m.id.clone()),
                        None,
                    )
                    .await;
                }
            }
            _ => {
                // both absent (or both ready, and still not running): a
                // referee decides
                let mut current = m.clone();
                let previous = current.updated_at;
                current.status = TournamentMatchStatus::Disputed;
                current.updated_at = next_stamp(previous);
                if matches!(db.update_tournament_match(&current, previous).await, Ok(true)) {
                    publish_match(&tournament.server, &current).await;
                    log_tournament(
                        db,
                        &tournament.id,
                        "",
                        TournamentLogAction::NoShow,
                        Some(m.id.clone()),
                        Some("both_absent".into()),
                    )
                    .await;
                    match_disputed(db, tournament, &current, "both_absent").await;
                    report.disputed += 1;
                }
            }
        }
    } else if !m.reminded && now >= ready_at + Duration::seconds(wait.whole_seconds() / 2) {
        let mut current = m.clone();
        let previous = current.updated_at;
        current.reminded = true;
        current.updated_at = next_stamp(previous);
        if matches!(db.update_tournament_match(&current, previous).await, Ok(true)) {
            report.reminders += 1;
            let late: Vec<Option<String>> = [
                (current.a.clone(), current.ready_a),
                (current.b.clone(), current.ready_b),
            ]
            .into_iter()
            .filter(|(_, ready)| !ready)
            .map(|(side, _)| side)
            .collect();
            let late = people_of(db, late).await;
            call_sides(db, tournament, &current, late).await;
        }
    }
}

/// Take a running tournament up again where it stopped: a draw that did not
/// finish, a bracket all decided without its knockout or its champion, a
/// commentary room whose channel is gone
async fn resume(db: &Database, t: &Tournament) -> Result<()> {
    let matches = db.fetch_tournament_matches(&t.id).await?;
    if matches.is_empty() {
        start(db, t.clone(), "").await?;
        return Ok(());
    }
    if bracket::all_done(&matches) {
        after_changes(db, &t.id, &matches, &matches).await?;
    }
    ensure_commentary_room(db, &t.id).await;
    Ok(())
}

/// Once every ten minutes (the first pass of each ten minutes of `now`)
fn resume_due(now: Timestamp) -> bool {
    use std::sync::atomic::{AtomicI64, Ordering};
    static LAST: AtomicI64 = AtomicI64::new(i64::MIN);
    let slot = now.duration_since(Timestamp::UNIX_EPOCH).whole_minutes() / 10;
    LAST.swap(slot, Ordering::Relaxed) != slot
}

/// Once an hour (the first pass of each hour of `now`)
fn archive_due(now: Timestamp) -> bool {
    use std::sync::atomic::{AtomicI64, Ordering};
    static LAST: AtomicI64 = AtomicI64::new(i64::MIN);
    let hour = now.duration_since(Timestamp::UNIX_EPOCH).whole_hours();
    LAST.swap(hour, Ordering::Relaxed) != hour
}

/// Days the MVP vote stays open after the final
pub const MVP_DAYS: i64 = 3;

/// Votes per person, most first (ties: who reached the count first)
pub fn count_votes(votes: &[v0::TournamentVote]) -> Vec<v0::TournamentVoteCount> {
    let mut sorted: Vec<&v0::TournamentVote> = votes.iter().collect();
    sorted.sort_by(|a, b| a.at.cmp(&b.at).then(a.id.cmp(&b.id)));
    // (user, votes, when the last vote came)
    let mut counts: Vec<(String, u32, usize)> = vec![];
    for (i, vote) in sorted.iter().enumerate() {
        match counts.iter_mut().find(|c| c.0 == vote.candidate) {
            Some(c) => {
                c.1 += 1;
                c.2 = i;
            }
            None => counts.push((vote.candidate.clone(), 1, i)),
        }
    }
    counts.sort_by(|a, b| b.1.cmp(&a.1).then(a.2.cmp(&b.2)));
    counts
        .into_iter()
        .map(|(user, votes, _)| v0::TournamentVoteCount { user, votes })
        .collect()
}

/// Close the MVP vote: the most voted person (none without votes)
async fn close_mvp(db: &Database, id: &str) -> Result<Tournament> {
    let votes = db.fetch_tournament_votes(id).await?;
    let winner = count_votes(&votes).first().map(|c| c.user.clone());
    let t = change_tournament(db, id, |t| {
        if t.mvp_closed {
            return Err(conflict("status"));
        }
        t.mvp_closed = true;
        t.mvp = winner.clone();
        Ok(())
    })
    .await?;
    log_tournament(db, id, "", TournamentLogAction::Mvp, winner, None).await;
    Ok(t)
}

/// A copy of a tournament as a new draft, its times moved by `shift`
pub fn new_edition(t: &Tournament, shift: Duration, creator: &str, now: Timestamp) -> Tournament {
    let mut copy = t.clone();
    copy.id = Ulid::new().to_string();
    copy.creator = creator.to_string();
    copy.registration_opens_at = t.registration_opens_at + shift;
    copy.registration_closes_at = t.registration_closes_at + shift;
    copy.starts_at = t.starts_at + shift;
    copy.status = TournamentStatus::Draft;
    copy.checkin_reminded = false;
    copy.champion = None;
    copy.room_category = None;
    copy.commentary_channel = None;
    if let Some(commentary) = &mut copy.commentary {
        commentary.r#match = None;
        commentary.on_air_since = None;
        commentary.closed_at = None;
        commentary.closed_reason = None;
        commentary.closes_at = None;
        commentary.counted_until = None;
        commentary.closing_notified = false;
    }
    copy.ended_at = None;
    copy.copied_from = Some(t.id.clone());
    copy.next_edition = None;
    copy.mvp = None;
    copy.mvp_closed = false;
    copy.archived = false;
    copy.final_standings = vec![];
    copy.created_at = now;
    copy.updated_at = now;
    copy
}

/// Whether `user` may give this role of the server: the owner always, a
/// member only while ranking above it (`member`: their membership)
pub fn may_give_tournament_role(
    server: &Server,
    user: &str,
    member: Option<&Member>,
    role: &str,
) -> bool {
    if server.owner == user {
        return true;
    }
    let Some(member) = member else {
        return false;
    };
    let rank = member.get_ranking(server);
    server.roles.get(role).is_some_and(|found| found.rank > rank)
}

/// A new edition (run again, the weekly repeat) keeps only the roles the
/// one making it could set: those the server still has and `user` ranks
/// above. Nobody who is no longer a member (`member` None) sets any.
pub fn drop_roles_out_of_reach(
    copy: &mut Tournament,
    server: &Server,
    user: &str,
    member: Option<&Member>,
) {
    for role in [&mut copy.participant_role, &mut copy.champion_role] {
        let keep = role.as_deref().is_some_and(|id| {
            member.is_some()
                && server.roles.contains_key(id)
                && may_give_tournament_role(server, user, member, id)
        });
        if !keep {
            *role = None;
        }
    }
}

/// The membership the weekly repeat acts with: its creator's, none when
/// the account is gone or no longer a member
async fn repeat_actor(db: &Database, server: &str, user: &str) -> Result<Option<Member>> {
    match db.fetch_user(user).await {
        Ok(found)
            if found.flags.unwrap_or_default()
                & (v0::UserFlags::Deleted as i32 | v0::UserFlags::Banned as i32)
                == 0 => {}
        Ok(_) => return Ok(None),
        Err(error) if matches!(error.error_type, revolt_result::ErrorType::NotFound) => {
            return Ok(None)
        }
        Err(error) => return Err(error),
    }
    match db.fetch_member(server, user).await {
        Ok(member) => Ok(Some(member)),
        Err(error) if matches!(error.error_type, revolt_result::ErrorType::NotFound) => Ok(None),
        Err(error) => Err(error),
    }
}

/// Whole weeks to move a tournament so it starts after `now` (at least one)
pub fn weeks_ahead(starts_at: Timestamp, now: Timestamp) -> Duration {
    let mut weeks = 1;
    while starts_at + Duration::days(7 * weeks) <= now {
        weeks += 1;
    }
    Duration::days(7 * weeks)
}

/// Make the next edition of a weekly tournament, once. Not while the
/// server lacks the level or has as many tournaments as it may.
async fn repeat(db: &Database, t: &Tournament, now: Timestamp) -> Result<bool> {
    let server = db.fetch_server(&t.server).await?;
    let (_, limits) = server_limits(&server).await;
    if !limits.flag("tournament_repeat") {
        // the level that allowed it is gone: it stops repeating (crond
        // does not look at it again)
        change_tournament(db, &t.id, |x| {
            x.repeat_weekly = false;
            Ok(())
        })
        .await?;
        log_tournament(
            db,
            &t.id,
            "",
            TournamentLogAction::Edit,
            None,
            Some("repeat_weekly_level".into()),
        )
        .await;
        return Ok(false);
    }
    let max = limits.size("tournaments_active");
    if db.count_open_tournaments(&t.server).await? >= max {
        // tried again next pass (the lists are read page by page, so
        // these never hold the others back)
        return Ok(false);
    }
    let mut edition = new_edition(t, weeks_ahead(t.starts_at, now), &t.creator, now);
    // the edition is made in its creator's name: the roles they could not
    // set today are left out, as "run again" does
    let actor = repeat_actor(db, &t.server, &t.creator).await?;
    drop_roles_out_of_reach(&mut edition, &server, &t.creator, actor.as_ref());
    db.insert_tournament(&edition).await?;
    // made at the same time as another tournament: the one over goes
    if db.count_open_tournaments(&t.server).await? > max {
        db.delete_tournament(&edition.id).await?;
        return Ok(false);
    }
    let mut original = t.clone();
    let previous = original.updated_at;
    original.next_edition = Some(edition.id.clone());
    original.updated_at = next_stamp(previous);
    if !db.update_tournament(&original, previous).await? {
        // somebody else made it
        db.delete_tournament(&edition.id).await?;
        return Ok(false);
    }
    log_tournament(
        db,
        &edition.id,
        "",
        TournamentLogAction::Clone,
        Some(t.id.clone()),
        Some("repeat_weekly".into()),
    )
    .await;
    publish_tournament(&edition).await;
    Ok(true)
}

/// An account is deleted: the answers of the entries it captains go, and
/// its MVP votes keep counting without its name (see DECISIONS: what a
/// deleted account leaves in tournaments)
pub async fn forget_tournament_user(db: &Database, user: &str) -> Result<()> {
    let mut after: Option<String> = None;
    loop {
        let page = db
            .fetch_tournament_entries_of_user(user, after.as_deref(), 100)
            .await?;
        let done = page.len() < 100;
        after = page.last().map(|p| p.id.clone());
        for entry in page {
            if entry.captain == user && !entry.answers.is_empty() {
                change_participant(db, &entry.id, |p| {
                    p.answers.clear();
                    Ok(())
                })
                .await?;
            }
        }
        if done {
            break;
        }
    }
    db.anonymise_tournament_votes_of(user).await
}

/// Cancel every tournament of a server that is not over (tournaments were
/// switched off)
pub async fn cancel_all_of_server(db: &Database, server: &str, actor: &str) -> Result<usize> {
    let mut done = 0;
    for status in [
        TournamentStatus::Draft,
        TournamentStatus::Registration,
        TournamentStatus::CheckIn,
        TournamentStatus::Running,
    ] {
        for t in db
            .fetch_tournaments_of_server(server, Some(status), None, 1000)
            .await?
        {
            if cancel(db, &t.id, actor, Some("tournaments_turned_off".into()))
                .await
                .is_ok()
            {
                done += 1;
            }
        }
    }
    Ok(done)
}

/// Make sure the slots of a match the user reports are filled
pub fn side_of(m: &TournamentMatch, participant: &str) -> Option<TournamentSlot> {
    m.slot_of(participant)
}

#[cfg(test)]
mod stamp_tests {
    use iso8601_timestamp::{Duration, Timestamp};

    use super::{next_stamp, whole_ms};

    /// A stamp is whole milliseconds (what MongoDB keeps), after the one
    /// before even when that one is ahead of the clock or not whole
    #[test]
    fn stamps_are_whole_milliseconds_and_always_move_on() {
        let now = Timestamp::now_utc();
        let stamp = next_stamp(now - Duration::hours(1));
        assert_eq!(stamp, whole_ms(stamp));
        assert!(stamp >= whole_ms(now));

        let ahead = whole_ms(now) + Duration::hours(1);
        assert_eq!(next_stamp(ahead), ahead + Duration::milliseconds(1));

        // a stamp with microseconds: the next is still after it
        let odd = ahead + Duration::microseconds(1500);
        let next = next_stamp(odd);
        assert!(next > odd);
        assert_eq!(next, whole_ms(next));
    }
}

#[cfg(test)]
mod storage_tests {
    use iso8601_timestamp::{Duration, Timestamp};
    use lapin::{options::ExchangeDeclareOptions, types::FieldTable, ExchangeKind};
    use revolt_models::v0::{Tournament, TournamentStatus};

    use crate::{next_stamp, Database};

    fn tournament(id: &str, at: Timestamp) -> Tournament {
        serde_json::from_value(serde_json::json!({
            "_id": id,
            "server": "server",
            "creator": "creator",
            "name": "Cup",
            "game": { "name": "Chess" },
            "format": "SingleElimination",
            "team_size": 1,
            "max_participants": 8,
            "registration_opens_at": at,
            "registration_closes_at": at,
            "starts_at": at,
            "checkin_minutes": 0,
            "best_of": { "default": 1 },
            "region": "All",
            "status": "Finished",
            "no_show_minutes": 10,
            "commentary_channel": "room",
            "ended_at": at,
            "created_at": at,
            "updated_at": at,
        }))
        .expect("a tournament")
    }

    /// The optimistic write and the time filters match what is stored, on
    /// MongoDB as on the reference database (TEST_DB)
    #[tokio::test]
    async fn writes_and_time_filters_match_the_stored_document() {
        database_test!(|db| async move {
            let db: Database = db;
            let at = Timestamp::now_utc() - Duration::hours(2);
            let mut t = tournament("T1", at);
            db.insert_tournament(&t).await.unwrap();

            let previous = t.updated_at;
            t.name = "Spring Cup".into();
            t.updated_at = next_stamp(previous);
            assert!(db.update_tournament(&t, previous).await.unwrap(), "fresh write");
            // a write from the old copy is refused
            let mut stale = tournament("T1", at);
            stale.updated_at = next_stamp(previous);
            assert!(!db.update_tournament(&stale, previous).await.unwrap());
            assert_eq!(db.fetch_tournament("T1").await.unwrap().name, "Spring Cup");

            // `$lte` on times
            let over = db
                .fetch_tournaments_with_commentary_over(Timestamp::now_utc())
                .await
                .unwrap();
            assert_eq!(over.len(), 1);
            assert!(db
                .fetch_tournaments_with_commentary_over(at - Duration::minutes(1))
                .await
                .unwrap()
                .is_empty());
            assert_eq!(t.status, TournamentStatus::Finished);
        });
    }
}

#[cfg(test)]
mod end_tests {
    use std::collections::HashSet;

    use iso8601_timestamp::Timestamp;
    use revolt_models::v0::{
        TournamentBracket, TournamentDecision, TournamentFormat, TournamentMatch, TournamentResult,
    };

    use super::{bracket, change_ends_tournament, decide_with};

    fn seeds(n: usize) -> Vec<String> {
        (1..=n).map(|i| format!("p{i}")).collect()
    }

    fn ids() -> impl FnMut() -> String {
        let mut n = 0;
        move || {
            n += 1;
            format!("m{n:03}")
        }
    }

    const BO: bracket::BestOf = bracket::BestOf {
        default: 1,
        last: 1,
    };

    /// Side A wins this match
    fn a_wins(all: &mut Vec<TournamentMatch>, id: &str) -> revolt_result::Result<()> {
        let winner = all
            .iter()
            .find(|m| m.id == id)
            .and_then(|m| m.a.clone())
            .unwrap_or_default();
        decide_with(
            all,
            id,
            TournamentResult {
                score_a: 1,
                score_b: 0,
                winner,
                decided: TournamentDecision::Referee,
            },
        )
    }

    /// Side A wins every ready match but the ones `keep` names, until none
    /// is left
    fn play_until(all: &mut Vec<TournamentMatch>, keep: impl Fn(&TournamentMatch) -> bool) {
        let none = HashSet::new();
        loop {
            bracket::settle(all, &none, Timestamp::now_utc());
            let Some(id) = all
                .iter()
                .find(|m| m.is_open() && m.a.is_some() && m.b.is_some() && !keep(m))
                .map(|m| m.id.clone())
            else {
                return;
            };
            a_wins(all, &id).unwrap();
        }
    }

    /// Only the step that leaves no match to play ends a double
    /// elimination: the losers' final does not while the grand final waits
    /// for its winner, the grand final does
    #[test]
    fn only_the_grand_final_ends_a_double_elimination() {
        let mut next = ids();
        let mut all = bracket::double_elimination(
            "t",
            &seeds(4),
            BO,
            &mut next,
            Timestamp::now_utc(),
        );
        let format = TournamentFormat::DoubleElimination;
        let none = HashSet::new();
        // everything but the last match of the losers bracket
        let last_losers = all
            .iter()
            .filter(|m| m.bracket == TournamentBracket::Losers)
            .max_by_key(|m| m.round)
            .map(|m| m.id.clone())
            .unwrap();
        play_until(&mut all, |m| {
            m.id == last_losers || m.bracket == TournamentBracket::GrandFinal
        });
        let open: Vec<&TournamentMatch> = all.iter().filter(|m| m.is_open()).collect();
        assert_eq!(open.len(), 2, "{open:?}");
        assert!(!change_ends_tournament(format, &all, &none, |x| a_wins(
            x,
            &last_losers
        )));
        a_wins(&mut all, &last_losers).unwrap();
        bracket::settle(&mut all, &none, Timestamp::now_utc());
        let grand = all
            .iter()
            .find(|m| m.bracket == TournamentBracket::GrandFinal)
            .map(|m| m.id.clone())
            .unwrap();
        assert!(change_ends_tournament(format, &all, &none, |x| a_wins(
            x, &grand
        )));
        // a change that is refused ends nothing
        assert!(!change_ends_tournament(format, &all, &none, |_| Err(
            super::conflict("status")
        )));
    }

    /// A semi-final whose winner meets an entry already out of play ends
    /// the tournament: the final goes to it at once
    #[test]
    fn a_final_against_someone_out_ends_with_the_semi_final() {
        let mut next = ids();
        let mut all =
            bracket::single_elimination("t", &seeds(4), BO, &mut next, Timestamp::now_utc());
        let format = TournamentFormat::SingleElimination;
        let none = HashSet::new();
        bracket::settle(&mut all, &none, Timestamp::now_utc());
        let semis: Vec<String> = all
            .iter()
            .filter(|m| m.round == 1)
            .map(|m| m.id.clone())
            .collect();
        a_wins(&mut all, &semis[0]).unwrap();
        bracket::settle(&mut all, &none, Timestamp::now_utc());
        let finalist = all
            .iter()
            .find(|m| m.id == semis[0])
            .and_then(|m| m.result.as_ref())
            .map(|r| r.winner.clone())
            .unwrap();
        assert!(!change_ends_tournament(format, &all, &none, |x| a_wins(
            x, &semis[1]
        )));
        let out: HashSet<String> = [finalist].into();
        assert!(change_ends_tournament(format, &all, &out, |x| a_wins(
            x, &semis[1]
        )));
    }

    /// The last group match is not the end: the knockout follows
    #[test]
    fn the_end_of_the_groups_is_not_the_end() {
        let mut next = ids();
        let mut all = bracket::round_robin(
            "t",
            &seeds(2),
            TournamentBracket::Group { index: 0 },
            1,
            &mut next,
            Timestamp::now_utc(),
        );
        let none = HashSet::new();
        bracket::settle(&mut all, &none, Timestamp::now_utc());
        let last = all[0].id.clone();
        assert!(!change_ends_tournament(
            TournamentFormat::GroupsKnockout,
            &all,
            &none,
            |x| a_wins(x, &last)
        ));
        assert!(change_ends_tournament(
            TournamentFormat::RoundRobin,
            &all,
            &none,
            |x| a_wins(x, &last)
        ));
    }
}
