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
//! loser of the race reads again and retries. Moving a bracket on writes
//! the matches a result feeds before the match itself: a crash halfway
//! leaves the match open to be decided again (placing the same winner in
//! the same slot twice changes nothing), never a result whose winner did
//! not move on.

pub mod bracket;
pub mod calendar;
mod ops;
pub mod veto;

use std::collections::{HashMap, HashSet};

use iso8601_timestamp::{Duration, Timestamp};
use rand::seq::SliceRandom;
use revolt_config::{config, PerkLimits};
use revolt_models::v0::{
    self, MessageAuthor, Tournament, TournamentBracket, TournamentDecision, TournamentFormat,
    TournamentLogAction, TournamentLogEntry, TournamentMatch, TournamentMatchStatus,
    TournamentParticipant, TournamentParticipantStatus as PS, TournamentResult, TournamentSlot,
    TournamentStanding, TournamentStatus, TournamentTransition,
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
pub use ops::*;

/// Invitations a team may have open at once
pub const MAX_TEAM_INVITED: usize = 10;
/// A match room stays this long after its match was decided
pub const ROOM_HOURS: i64 = 1;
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
        reason: reason.to_string()
    })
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

/// A new `updated_at`: now, but always after the one before, so a write
/// based on an old copy can never match
pub fn next_stamp(previous: Timestamp) -> Timestamp {
    let now = Timestamp::now_utc();
    if now > previous {
        now
    } else {
        previous + Duration::milliseconds(1)
    }
}

/// Tournaments are on for this instance
pub async fn tournaments_feature_on() -> bool {
    config().await.features.tournaments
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

/// Tell the server's members (drafts stay with the organisers)
pub async fn publish_tournament(tournament: &Tournament) {
    if tournament.status != TournamentStatus::Draft {
        EventV1::TournamentUpdate(tournament.clone())
            .p(tournament.server.clone())
            .await;
    }
}

pub async fn publish_participant(participant: &TournamentParticipant) {
    // everyone in the server gets it: the answers stay out
    let mut participant = participant.clone();
    participant.answers.clear();
    EventV1::TournamentParticipantUpdate {
        server: participant.server.clone(),
        participant: participant.clone(),
    }
    .p(participant.server.clone())
    .await;
}

pub async fn publish_match(server: &str, m: &TournamentMatch) {
    EventV1::TournamentMatchUpdate {
        server: server.to_string(),
        r#match: m.clone(),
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
    for mut participant in placed.into_iter().rev().take(total - max) {
        participant.status = PS::Waitlisted;
        participant.waitlist_at = Some(Timestamp::now_utc());
        db.update_tournament_participant(&participant).await?;
        set_role(
            db,
            &tournament.server,
            &tournament.participant_role,
            &participant.members,
            false,
        )
        .await;
        publish_participant(&participant).await;
    }
    Ok(())
}

/// Write an entry, tell the members, and give or take the participant role
pub async fn store_entry(
    db: &Database,
    tournament: &Tournament,
    participant: &TournamentParticipant,
    had_place: bool,
) -> Result<()> {
    db.update_tournament_participant(participant).await?;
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
    for mut participant in waiting.into_iter().take(free) {
        participant.status = if participant.checked_in_at.is_some()
            && tournament.status == TournamentStatus::CheckIn
        {
            PS::CheckedIn
        } else {
            PS::Registered
        };
        participant.waitlist_at = None;
        store_entry(db, tournament, &participant, false).await?;
        log_tournament(
            db,
            &tournament.id,
            actor,
            TournamentLogAction::Promote,
            Some(participant.id.clone()),
            None,
        )
        .await;
    }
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

/// Call a tournament off: open matches stay as they are, rooms go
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
    log_tournament(db, id, actor, TournamentLogAction::Cancel, None, reason).await;
    for m in db.fetch_tournament_matches(id).await? {
        if m.text_channel.is_some() || m.voice_channel.is_some() {
            remove_rooms(db, &tournament.server, m).await;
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

/// Running: drop who missed the check-in, fill from the waitlist, draw the
/// bracket and open the first round
async fn start(db: &Database, tournament: Tournament, actor: &str) -> Result<Tournament> {
    if !matches!(
        tournament.status,
        TournamentStatus::Registration | TournamentStatus::CheckIn
    ) {
        return Err(conflict("status"));
    }
    let limits = limits_of(db, &tournament.server).await;
    if !allows_format(&limits, tournament.format) {
        return Err(crate::level_required("tournament_formats", |l| {
            allows_format(l, tournament.format)
        })
        .await);
    }
    let everyone = all_participants(db, &tournament.id).await?;
    let checkin = tournament.checkin_minutes > 0;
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
    let promoted: Vec<TournamentParticipant> = waiting.into_iter().take(free).collect();

    let needed = match (&tournament.format, &tournament.groups) {
        (TournamentFormat::GroupsKnockout, Some(groups)) => (groups.count as usize * 2).max(2),
        _ => 2,
    };
    if players.len() + promoted.len() < needed {
        return Err(conflict("not_enough_participants"));
    }

    // only one start wins
    let mut tournament = change_tournament(db, &tournament.id, |t| {
        if !matches!(
            t.status,
            TournamentStatus::Registration | TournamentStatus::CheckIn
        ) {
            return Err(conflict("status"));
        }
        t.status = TournamentStatus::Running;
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

    for mut p in missed {
        p.status = PS::Withdrawn;
        store_entry(db, &tournament, &p, true).await?;
    }
    for mut p in promoted {
        p.status = PS::Registered;
        p.waitlist_at = None;
        store_entry(db, &tournament, &p, false).await?;
        log_tournament(
            db,
            &tournament.id,
            actor,
            TournamentLogAction::Promote,
            Some(p.id.clone()),
            None,
        )
        .await;
        players.push(p);
    }

    let players = seeded(&tournament, players);
    let ids: Vec<String> = players.iter().map(|p| p.id.clone()).collect();
    let best_of = BestOf {
        default: tournament.best_of.default,
        last: tournament
            .best_of
            .r#final
            .unwrap_or(tournament.best_of.default),
    };
    let now = Timestamp::now_utc();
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
            let count = tournament.groups.as_ref().map(|g| g.count).unwrap_or(2) as usize;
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
    for (seed, mut p) in players.into_iter().enumerate() {
        p.seed = Some(seed as u32 + 1);
        p.group = group_of.get(&p.id).copied();
        db.update_tournament_participant(&p).await?;
        publish_participant(&p).await;
    }

    let before = matches.clone();
    let (decided, _) = bracket::settle(&mut matches, &HashSet::new(), now);
    let _ = decided;
    db.insert_tournament_matches(&matches).await?;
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
    tournament = db.fetch_tournament(&tournament.id).await?;
    Ok(tournament)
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
            let players: Vec<String> = all_participants(db, id)
                .await?
                .into_iter()
                .filter(|p| p.seed.is_some())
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
    for mut p in all_participants(db, id).await? {
        if p.status.has_place() && Some(&p.id) != champion.as_ref() {
            p.status = PS::Eliminated;
            db.update_tournament_participant(&p).await?;
            publish_participant(&p).await;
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
    Ok(tournament)
}

/// Entries out of play (disqualified, withdrawn)
async fn out_of_play(db: &Database, tournament: &str) -> Result<HashSet<String>> {
    Ok(db
        .fetch_tournament_participants(tournament, &[PS::Disqualified, PS::Withdrawn], None, 5000)
        .await?
        .into_iter()
        .map(|p| p.id)
        .collect())
}

/// Change the bracket: `change` runs on a fresh copy of every match and
/// may refuse; then everything that can move on moves on, the changed
/// matches are written (the fed ones first) and their effects follow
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
        // the fed matches first, decided ones last
        changed.sort_by_key(|m| !m.is_open());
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
                if limits.flag("tournament_match_rooms") {
                    open_rooms(db, &tournament, m, &names).await;
                }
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
                            if let Some(p) = names.get(loser) {
                                if p.status.has_place() {
                                    let mut p = p.clone();
                                    p.status = PS::Eliminated;
                                    db.update_tournament_participant(&p).await?;
                                    publish_participant(&p).await;
                                }
                            }
                        }
                    }
                }
            }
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
            Err(error)
                if matches!(
                    &error.error_type,
                    revolt_result::ErrorType::TournamentConflict { reason } if reason == "status"
                ) =>
            {
                Ok(())
            }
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
            let mut p = p.clone();
            p.status = PS::Eliminated;
            db.update_tournament_participant(&p).await?;
            publish_participant(&p).await;
        }
    }
    if seeds.len() < 2 {
        finish(db, &tournament.id, groups, "").await?;
        return Ok(());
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
    db.insert_tournament_matches(&settled).await?;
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

/// The tournament's category ("🏆 <name>"), made the first time a room
/// needs it
async fn room_category(db: &Database, tournament_id: &str) -> Result<(Server, String)> {
    let tournament = db.fetch_tournament(tournament_id).await?;
    let mut server = db.fetch_server(&tournament.server).await?;
    if let Some(id) = &tournament.room_category {
        if server
            .categories
            .as_ref()
            .is_some_and(|c| c.iter().any(|c| &c.id == id))
        {
            return Ok((server, id.clone()));
        }
    }
    let id = Ulid::new().to_string();
    let title: String = format!("🏆 {}", tournament.name).chars().take(32).collect();
    let mut categories = server.categories.clone().unwrap_or_default();
    categories.push(Category {
        id: id.clone(),
        title,
        channels: vec![],
        description: None,
        default_permissions: None,
        role_permissions: HashMap::new(),
    });
    server
        .update(
            db,
            PartialServer {
                categories: Some(categories),
                ..Default::default()
            },
            vec![],
        )
        .await?;
    let category = id.clone();
    change_tournament(db, tournament_id, |t| {
        t.room_category = Some(category.clone());
        Ok(())
    })
    .await?;
    Ok((server, id))
}

/// A private channel of the server in the tournament's category
async fn make_channel(
    db: &Database,
    tournament_id: &str,
    name: String,
    voice: bool,
    default_permissions: OverrideField,
    member_permissions: HashMap<String, OverrideField>,
    slowmode: Option<u64>,
) -> Result<Channel> {
    let (mut server, category) = room_category(db, tournament_id).await?;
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
    let mut categories = server.categories.clone().unwrap_or_default();
    if let Some(entry) = categories.iter_mut().find(|c| c.id == category) {
        entry.channels.push(id.clone());
    }
    server
        .update(
            db,
            PartialServer {
                channels: Some([server.channels.clone(), vec![id.clone()]].concat()),
                categories: Some(categories),
                ..Default::default()
            },
            vec![],
        )
        .await?;
    EventV1::ChannelCreate(channel.clone().into())
        .p(server.id.clone())
        .await;
    Ok(channel)
}

/// Rooms of a ready match: a private text and voice channel for both
/// sides, the referees and the organiser who made it, and a call that
/// mentions both sides
async fn open_rooms(
    db: &Database,
    tournament: &Tournament,
    m: &TournamentMatch,
    names: &HashMap<String, TournamentParticipant>,
) {
    if m.text_channel.is_some() {
        return;
    }
    let mut people: Vec<String> = [&m.a, &m.b]
        .into_iter()
        .flatten()
        .filter_map(|p| names.get(p))
        .flat_map(|p| p.members.clone())
        .collect();
    let players = people.clone();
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
            return;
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
    call_sides(db, tournament, m, &text, players).await;
}

/// A message in the match room that mentions these people
async fn call_sides(
    db: &Database,
    tournament: &Tournament,
    m: &TournamentMatch,
    room: &Channel,
    people: Vec<String>,
) {
    let mut message = SystemMessage::TournamentMatchReady {
        id: tournament.id.clone(),
        name: tournament.name.clone(),
        match_id: m.id.clone(),
    }
    .into_message(room.id().to_string());
    if !people.is_empty() {
        message.mentions = Some(people);
    }
    if let Err(error) = message
        .send(
            db,
            None,
            MessageAuthor::System {
                username: "Zrzur",
                avatar: None,
            },
            None,
            None,
            room,
            false,
        )
        .await
    {
        log::warn!("match call {}: {error:?}", m.id);
    }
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
pub async fn ensure_commentary_room(db: &Database, id: &str) {
    let Ok(tournament) = db.fetch_tournament(id).await else {
        return;
    };
    let Some(commentary) = tournament.commentary.clone().filter(|c| c.enabled) else {
        return;
    };
    if tournament.status != TournamentStatus::Running || tournament.commentary_channel.is_some() {
        return;
    }
    let limits = limits_of(db, &tournament.server).await;
    if !limits.flag("tournament_commentary") {
        return;
    }
    let everyone = OverrideField {
        a: LISTEN,
        d: NO_VOICE,
    };
    let speak: HashMap<String, OverrideField> = commentary
        .commentators
        .iter()
        .map(|id| (id.clone(), commentator_rights(&limits)))
        .collect();
    let name: String = format!("🎙 {} — Commentary", tournament.name)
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

/// Bring the commentators' rights on the room in line with the list
pub async fn sync_commentators(db: &Database, tournament: &Tournament, old: &[String]) {
    let Some(channel) = &tournament.commentary_channel else {
        return;
    };
    let Ok(found) = db.fetch_channel(channel).await else {
        return;
    };
    let now: Vec<String> = tournament
        .commentary
        .as_ref()
        .map(|c| c.commentators.clone())
        .unwrap_or_default();
    for user in old.iter().filter(|u| !now.contains(u)) {
        let _ = found
            .clone()
            .set_member_permission(db, user, OverrideField { a: 0, d: 0 })
            .await;
    }
    let rights = commentator_rights(&limits_of(db, &tournament.server).await);
    for user in now.iter().filter(|u| !old.contains(u)) {
        let _ = found.clone().set_member_permission(db, user, rights).await;
    }
}

/// Joining a voice channel: when it is a commentary room, listeners are
/// let in up to the server's `tournament_listeners`; commentators,
/// organisers and referees always get in. `others` is who is in the room
/// now, without the person joining.
pub async fn check_commentary_listener(
    db: &Database,
    channel: &str,
    user: &User,
    others: &[String],
) -> Result<()> {
    let Some(tournament) = db.fetch_tournament_by_commentary_channel(channel).await? else {
        return Ok(());
    };
    let staff = |id: &str| {
        is_commentator(&tournament, id)
            || is_named_referee(&tournament, id)
            || tournament.creator == id
    };
    if staff(&user.id) {
        return Ok(());
    }
    if let (Ok(server), Ok(member)) = (
        db.fetch_server(&tournament.server).await,
        db.fetch_member(&tournament.server, &user.id).await,
    ) {
        if can_manage_tournaments(db, user, &server, &member).await {
            return Ok(());
        }
    }
    let max = limits_of(db, &tournament.server)
        .await
        .size("tournament_listeners");
    let listeners = others.iter().filter(|id| !staff(id)).count();
    if listeners >= max {
        return Err(create_error!(CommentaryRoomFull { max }));
    }
    Ok(())
}

/// Remove the commentary room
pub async fn remove_commentary_room(db: &Database, id: &str) {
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
    pub rooms_removed: usize,
    pub repeated: usize,
    pub mvps: usize,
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

/// One pass of crond: open, check-in, start on time; no-shows, reminders;
/// rooms of decided matches and of finished tournaments go after an hour
pub async fn run_tournament_pass(db: &Database, now: Timestamp) -> Result<TournamentPassReport> {
    let mut report = TournamentPassReport::default();
    if !tournaments_feature_on().await {
        return Ok(report);
    }
    let mut on: HashMap<String, bool> = HashMap::new();

    for t in db.fetch_drafts_to_open(now).await? {
        if server_on(db, &mut on, &t.server).await
            && transition(db, &t.id, TournamentTransition::Open, "")
                .await
                .is_ok()
        {
            report.opened += 1;
        }
    }

    let soon = now + Duration::minutes(180);
    for t in db
        .fetch_tournaments_in(
            &[TournamentStatus::Registration, TournamentStatus::CheckIn],
            soon,
        )
        .await?
    {
        if !server_on(db, &mut on, &t.server).await {
            continue;
        }
        if now >= t.starts_at {
            match transition(db, &t.id, TournamentTransition::Start, "").await {
                Ok(_) => report.started += 1,
                Err(error) => {
                    if matches!(
                        &error.error_type,
                        revolt_result::ErrorType::TournamentConflict { reason } if reason == "not_enough_participants"
                    ) && cancel(db, &t.id, "", Some("not_enough_participants".into()))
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
        }
    }

    // agreed match times: both sides are called 10 minutes before
    for m in db
        .fetch_scheduled_tournament_matches(now + Duration::minutes(10))
        .await?
    {
        let Ok(tournament) = db.fetch_tournament(&m.tournament).await else {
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
        if db.update_tournament_match(&current, previous).await? {
            publish_match(&tournament.server, &current).await;
            report.reminders += 1;
            if let Some(room) = &current.text_channel {
                if let Ok(room) = db.fetch_channel(room).await {
                    let mut everyone = vec![];
                    for side in [&current.a, &current.b].into_iter().flatten() {
                        if let Ok(p) = db.fetch_tournament_participant(side).await {
                            everyone.extend(p.members);
                        }
                    }
                    call_sides(db, &tournament, &current, &room, everyone).await;
                }
            }
        }
    }

    // no-shows and reminders (the shortest wait is 5 minutes, the reminder
    // halfway)
    let mut cache: HashMap<String, Option<Tournament>> = HashMap::new();
    for m in db
        .fetch_ready_tournament_matches(now - Duration::seconds(150))
        .await?
    {
        let tournament = match cache.get(&m.tournament) {
            Some(t) => t.clone(),
            None => {
                let t = db.fetch_tournament(&m.tournament).await.ok();
                cache.insert(m.tournament.clone(), t.clone());
                t
            }
        };
        let Some(tournament) = tournament else {
            continue;
        };
        if tournament.status != TournamentStatus::Running
            || !server_on(db, &mut on, &tournament.server).await
        {
            continue;
        }
        let Some(ready_at) = m.ready_at else { continue };
        // an agreed time later than Ready: the wait counts from there
        let ready_at = match m.scheduled_at {
            Some(at) if at > ready_at => at,
            _ => ready_at,
        };
        if ready_at > now {
            continue;
        }
        let wait = Duration::minutes(tournament.no_show_minutes as i64);
        if now >= ready_at + wait {
            match (m.ready_a, m.ready_b) {
                (true, false) | (false, true) => {
                    let winner = if m.ready_a { m.a.clone() } else { m.b.clone() };
                    let Some(winner) = winner else { continue };
                    let id = m.id.clone();
                    let done = progress(db, &tournament, |matches| {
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
                    // both absent (or both ready, and still not running):
                    // a referee decides
                    let mut current = m.clone();
                    let previous = current.updated_at;
                    current.status = TournamentMatchStatus::Disputed;
                    current.updated_at = next_stamp(previous);
                    if db.update_tournament_match(&current, previous).await? {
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
                        report.disputed += 1;
                    }
                }
            }
        } else if !m.reminded && now >= ready_at + Duration::seconds(wait.whole_seconds() / 2) {
            let mut current = m.clone();
            let previous = current.updated_at;
            current.reminded = true;
            current.updated_at = next_stamp(previous);
            if db.update_tournament_match(&current, previous).await? {
                report.reminders += 1;
                if let Some(room) = &current.text_channel {
                    if let Ok(room) = db.fetch_channel(room).await {
                        let mut late = vec![];
                        for (side, ready) in
                            [(&current.a, current.ready_a), (&current.b, current.ready_b)]
                        {
                            if let (Some(side), false) = (side, ready) {
                                if let Ok(p) = db.fetch_tournament_participant(side).await {
                                    late.extend(p.members);
                                }
                            }
                        }
                        call_sides(db, &tournament, &current, &room, late).await;
                    }
                }
            }
        }
    }

    for m in db
        .fetch_tournament_matches_with_rooms(now - Duration::hours(ROOM_HOURS))
        .await?
    {
        let server = match db.fetch_tournament(&m.tournament).await {
            Ok(t) => t.server,
            Err(_) => continue,
        };
        remove_rooms(db, &server, m).await;
        report.rooms_removed += 1;
    }
    for t in db
        .fetch_tournaments_with_commentary_over(now - Duration::hours(ROOM_HOURS))
        .await?
    {
        remove_commentary_room(db, &t.id).await;
        report.rooms_removed += 1;
    }

    for t in db
        .fetch_tournaments_mvp_due(now - Duration::days(MVP_DAYS))
        .await?
    {
        if close_mvp(db, &t.id).await.is_ok() {
            report.mvps += 1;
        }
    }

    for t in db.fetch_tournaments_to_repeat().await? {
        if !server_on(db, &mut on, &t.server).await {
            continue;
        }
        match repeat(db, &t, now).await {
            Ok(true) => report.repeated += 1,
            Ok(false) => {}
            Err(error) => log::warn!("next edition of {}: {error:?}", t.id),
        }
    }
    Ok(report)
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
    copy.champion = None;
    copy.room_category = None;
    copy.commentary_channel = None;
    if let Some(commentary) = &mut copy.commentary {
        commentary.r#match = None;
    }
    copy.ended_at = None;
    copy.copied_from = Some(t.id.clone());
    copy.next_edition = None;
    copy.mvp = None;
    copy.mvp_closed = false;
    copy.created_at = now;
    copy.updated_at = now;
    copy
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
    if !limits.flag("tournament_repeat")
        || db.count_open_tournaments(&t.server).await? >= limits.size("tournaments_active")
    {
        return Ok(false);
    }
    let edition = new_edition(t, weeks_ahead(t.starts_at, now), &t.creator, now);
    db.insert_tournament(&edition).await?;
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
