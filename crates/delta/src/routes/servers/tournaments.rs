//! Tournaments (proposal 0006).
//!
//! Every route answers `TournamentsDisabled` while the instance switch
//! (`features.tournaments`) or the server's own switch
//! (`servers.tournaments.enabled`) is off. Members see the server's
//! tournaments (drafts only its organisers); people outside the server see
//! a public tournament that is not a draft, and may register when it is not
//! for members only. Anything else answers NotFound.
//!
//! Organisers hold Manage Tournaments (Manage Server implies it) and are not
//! timed out. Referees are named on the tournament; organisers referee too.
//! A captain acts for their team; solo, the person is their own captain.
//! What a server may do depends on its Wings level (proposal 0007): over a
//! limit the answer is `LevelRequired` when a higher level allows it.

use std::collections::HashSet;

use iso8601_timestamp::{Duration, Timestamp};
use revolt_config::{config, PerkLimits};
use revolt_database::util::reference::Reference;
use revolt_database::{
    allows_format, can_manage_tournaments, change_participant, change_tournament, conflict, counts,
    ensure_commentary_room, ineligible, ineligible_player, invalid, is_commentator, is_named_referee,
    log_tournament, place_entry, progress, promote_waitlist, publish_match, publish_participant,
    remove_commentary_room, rooms_needed, save_participant, save_tournament, score_fits,
    server_limits, set_role, store_entry, strip_tournament_private, sync_commentators,
    tournament_standings,
    tournaments_feature_on, tournaments_on, transition, trim_places, Database, File, Member,
    Server, User, MAX_TEAM_INVITED,
};
use revolt_models::v0::{
    self, Tournament, TournamentBestOf, TournamentDecision, TournamentFormat, TournamentLogAction,
    TournamentMatch, TournamentMatchStatus, TournamentParticipant,
    TournamentParticipantStatus as PS, TournamentReport, TournamentResult, TournamentSlot,
    TournamentStatus,
};
use revolt_result::{create_error, Error, Result};
use rocket::serde::json::Json;
use rocket::State;
use rocket_empty::EmptyResponse;
use ulid::Ulid;
use validator::Validate;

use crate::routes::teams::requests::refuse_blocked;

/// Start times may be this far in the past (clocks differ a little)
const GRACE_MINUTES: i64 = 5;
/// A tournament starts at most this far ahead
const MAX_DAYS_AHEAD: i64 = 365;
/// Lists answer at most this many at once
const PAGE: i64 = 50;

fn disabled() -> Error {
    create_error!(TournamentsDisabled)
}

fn missing_permission() -> Error {
    create_error!(MissingPermission {
        permission: "ManageTournaments".to_string()
    })
}

fn validated<T: Validate>(data: &T) -> Result<()> {
    data.validate()
        .map_err(|error| revolt_database::util::validation::validation_failed(&error))
}

/// Over a limit: `LevelRequired` when a level allows it, else `otherwise`
async fn over_limit(
    feature: &str,
    allowed: impl Fn(&PerkLimits) -> bool,
    otherwise: Error,
) -> Error {
    match config().await.features.billing.level_allowing(&allowed) {
        Some(level) if level > 0 => create_error!(LevelRequired {
            level,
            feature: feature.to_string()
        }),
        _ => otherwise,
    }
}

/// The server, with tournaments on, and your membership if any
async fn server_of(
    db: &Database,
    user: &User,
    target: &Reference<'_>,
) -> Result<(Server, Option<Member>)> {
    if !tournaments_feature_on().await {
        return Err(disabled());
    }
    let server = target
        .as_server(db)
        .await
        .map_err(|_| create_error!(NotFound))?;
    let member = db.fetch_member(&server.id, &user.id).await.ok();
    if !tournaments_on(&server) {
        // say nothing about a server you are not in
        return Err(if member.is_some() {
            disabled()
        } else {
            create_error!(NotFound)
        });
    }
    Ok((server, member))
}

/// A tournament and who you are there
struct Access {
    server: Server,
    member: Option<Member>,
    tournament: Tournament,
    organiser: bool,
}

impl Access {
    /// Organisers, and named referees who are still members of the server
    fn referee(&self, user: &User) -> bool {
        self.organiser
            || (self.member.is_some() && is_named_referee(&self.tournament, &user.id))
    }

    fn require_organiser(&self) -> Result<()> {
        if self.organiser {
            Ok(())
        } else {
            Err(missing_permission())
        }
    }

    fn require_referee(&self, user: &User) -> Result<()> {
        if self.referee(user) && self.current_member() {
            Ok(())
        } else {
            Err(missing_permission())
        }
    }

    /// A member of the server who is not timed out
    fn current_member(&self) -> bool {
        self.member.as_ref().is_some_and(|m| !m.in_timeout())
    }
}

/// A tournament as somebody outside the server sees it: what is for the
/// members stays out. The questions stay while outsiders may register,
/// they have to answer them.
fn for_outsider(tournament: &mut Tournament) {
    let questions = if tournament.eligibility.members_only {
        vec![]
    } else {
        std::mem::take(&mut tournament.questions)
    };
    strip_tournament_private(tournament);
    tournament.questions = questions;
}

async fn organiser(db: &Database, user: &User, server: &Server, member: &Option<Member>) -> bool {
    match member {
        Some(member) => can_manage_tournaments(db, user, server, member).await,
        None => false,
    }
}

async fn access(db: &Database, user: &User, target: &Reference<'_>, id: &str) -> Result<Access> {
    let (server, member) = server_of(db, user, target).await?;
    let tournament = db
        .fetch_tournament(id)
        .await
        .map_err(|_| create_error!(NotFound))?;
    if tournament.server != server.id {
        return Err(create_error!(NotFound));
    }
    let organiser = organiser(db, user, &server, &member).await;
    let visible = if member.is_some() {
        tournament.status != TournamentStatus::Draft || organiser
    } else {
        tournament.public && tournament.status != TournamentStatus::Draft
    };
    if !visible {
        return Err(create_error!(NotFound));
    }
    Ok(Access {
        server,
        member,
        tournament,
        organiser,
    })
}

async fn view(db: &Database, user: &User, a: &Access) -> Result<v0::TournamentView> {
    let (registered, waitlisted) = counts(db, &a.tournament.id).await?;
    let entry = db
        .fetch_tournament_entry_of(&a.tournament.id, &user.id, true)
        .await?
        .map(|entry| shown(entry, a, user));
    let mut tournament = revolt_database::presented(a.tournament.clone()).await;
    if a.member.is_none() {
        for_outsider(&mut tournament);
    }
    Ok(v0::TournamentView {
        tournament,
        registered: registered as u32,
        waitlisted: waitlisted as u32,
        entry,
        organiser: a.organiser,
        referee: a.referee(user),
    })
}

/// An entry as this person may see it: answers for the captain, organisers
/// and referees; invitations for the entry's people and the referees
fn shown(mut p: TournamentParticipant, a: &Access, user: &User) -> TournamentParticipant {
    let referee = a.referee(user);
    if !referee && p.captain != user.id {
        p.answers.clear();
    }
    if !referee && !p.members.contains(&user.id) {
        p.invited.retain(|u| u == &user.id);
    }
    // who was asked to be a substitute: the captain, organisers, referees
    // and the person asked
    if !referee && p.captain != user.id {
        p.invited_substitutes.retain(|u| u == &user.id);
    }
    p
}

fn valid_best_of(n: u32) -> bool {
    matches!(n, 1 | 3 | 5 | 7)
}

/// A text channel of this server
fn check_channel(server: &Server, channel: &Option<String>, field: &str) -> Result<()> {
    match channel {
        Some(id) if !server.channels.contains(id) => Err(invalid(field, "unknown_channel")),
        _ => Ok(()),
    }
}

fn check_role(server: &Server, role: &Option<String>, field: &str) -> Result<()> {
    match role {
        Some(id) if !server.roles.contains_key(id) => Err(invalid(field, "unknown_role")),
        _ => Ok(()),
    }
}

/// Whoever gives a role must rank above it (the owner always does)
fn may_give_role(
    server: &Server,
    user: &User,
    member: &Option<Member>,
    role: &Option<String>,
) -> Result<()> {
    let Some(role) = role else { return Ok(()) };
    if revolt_database::may_give_tournament_role(server, &user.id, member.as_ref(), role) {
        Ok(())
    } else {
        Err(create_error!(NotElevated))
    }
}

/// Roles set on a tournament are handed out later by whoever takes the
/// step (approving, starting, deciding the final): they must still rank
/// above the role then, as when it was set (`NotElevated` otherwise)
fn may_hand_out(a: &Access, user: &User, role: &Option<String>) -> Result<()> {
    may_give_role(&a.server, user, &a.member, role)
}

/// When this change of the bracket ends the tournament (`out`: an entry
/// going out of play with it), it crowns the champion: the champion role
/// then needs a rank above it. Any other step needs no such rank.
async fn check_champion_role(
    db: &Database,
    a: &Access,
    user: &User,
    out: Option<&str>,
    change: impl FnOnce(&mut Vec<TournamentMatch>) -> Result<()>,
) -> Result<()> {
    if a.tournament.champion_role.is_none() || a.tournament.status != TournamentStatus::Running {
        return Ok(());
    }
    let matches = db.fetch_tournament_matches(&a.tournament.id).await?;
    let mut gone = revolt_database::out_of_play(db, &a.tournament.id).await?;
    gone.extend(out.map(str::to_string));
    if revolt_database::change_ends_tournament(a.tournament.format, &matches, &gone, change) {
        may_hand_out(a, user, &a.tournament.champion_role)
    } else {
        Ok(())
    }
}

/// A referee's result for this match: decided if open, changed if decided
/// (the result it had comes back)
fn set_result(
    all: &mut [TournamentMatch],
    id: &str,
    result: TournamentResult,
) -> Result<Option<TournamentResult>> {
    let current = all
        .iter()
        .find(|x| x.id == id)
        .ok_or_else(|| create_error!(NotFound))?;
    if current.is_open() {
        revolt_database::decide_with(all, id, result)?;
        Ok(None)
    } else {
        let before = current.result.clone();
        revolt_database::override_result(all, id, result)?;
        Ok(before)
    }
}

/// Whether this person plays for one of the match's sides
async fn own_match(db: &Database, m: &TournamentMatch, user: &str) -> bool {
    for side in [&m.a, &m.b].into_iter().flatten() {
        if let Ok(p) = db.fetch_tournament_participant(side).await {
            if p.members.contains(&user.to_string()) {
                return true;
            }
        }
    }
    false
}

async fn check_members(db: &Database, server: &str, users: &[String], field: &str) -> Result<()> {
    let unique: HashSet<&String> = users.iter().collect();
    if unique.len() != users.len() {
        return Err(invalid(field, "duplicate"));
    }
    for user in users {
        if db.fetch_member(server, user).await.is_err() {
            return Err(invalid(field, "not_a_member"));
        }
    }
    Ok(())
}

/// Everything about a tournament's settings that must hold together, and
/// the server's limits. Editing (`old`: the tournament before), only what
/// changes is held to today's limits: a tournament made under a level lost
/// since keeps what it has (0007, "finish as they started").
async fn check_settings(
    db: &Database,
    server: &Server,
    t: &Tournament,
    limits: &PerkLimits,
    old: Option<&Tournament>,
) -> Result<()> {
    if t.name.trim().is_empty() {
        return Err(invalid("name", "empty"));
    }
    if t.game.name.trim().is_empty() {
        return Err(invalid("game_name", "empty"));
    }
    if !(t.registration_opens_at <= t.registration_closes_at
        && t.registration_closes_at <= t.starts_at)
    {
        return Err(invalid("registration_closes_at", "order"));
    }
    if t.checkin_minutes != 0 && !(5..=180).contains(&t.checkin_minutes) {
        return Err(invalid("checkin_minutes", "out_of_range"));
    }
    if !valid_best_of(t.best_of.default) || t.best_of.r#final.is_some_and(|n| !valid_best_of(n)) {
        return Err(invalid("best_of", "out_of_range"));
    }
    match (&t.format, &t.groups) {
        (TournamentFormat::GroupsKnockout, Some(groups)) => {
            if !(2..=32).contains(&groups.count) || !(1..=4).contains(&groups.advance) {
                return Err(invalid("groups", "out_of_range"));
            }
            if groups.count * 2 > t.max_participants {
                return Err(invalid("groups", "too_many"));
            }
        }
        (TournamentFormat::GroupsKnockout, None) => return Err(invalid("groups", "empty")),
        (_, Some(_)) => return Err(invalid("groups", "unknown")),
        _ => {}
    }
    if !(2..=1024).contains(&t.max_participants) {
        return Err(invalid("max_participants", "out_of_range"));
    }
    if !(1..=10).contains(&t.team_size) {
        return Err(invalid("team_size", "out_of_range"));
    }
    if !(5..=60).contains(&t.no_show_minutes) {
        return Err(invalid("no_show_minutes", "out_of_range"));
    }
    if t.rules.chars().count() > 4000 {
        return Err(invalid("rules", "too_long"));
    }
    if t.prize.as_ref().is_some_and(|p| p.chars().count() > 200) {
        return Err(invalid("prize", "too_long"));
    }
    check_questions(&t.questions)?;
    if t.repeat_weekly && !old.is_some_and(|o| o.repeat_weekly) && !limits.flag("tournament_repeat") {
        return Err(over_limit(
            "tournament_repeat",
            |l| l.flag("tournament_repeat"),
            invalid("repeat_weekly", "unknown"),
        )
        .await);
    }
    if let Some(days) = t.round_days {
        if !(1..=14).contains(&days) {
            return Err(invalid("round_days", "out_of_range"));
        }
        if !matches!(
            t.format,
            TournamentFormat::RoundRobin | TournamentFormat::GroupsKnockout
        ) {
            return Err(invalid("round_days", "unknown"));
        }
    }
    if let Some(veto) = &t.veto {
        let longest = t.best_of.default.max(t.best_of.r#final.unwrap_or(0));
        if !revolt_database::veto::fits(veto, longest) {
            return Err(invalid("veto", "out_of_range"));
        }
    }
    if t.rules_acceptance && t.rules.trim().is_empty() {
        return Err(invalid("rules_acceptance", "empty"));
    }
    if t.eligibility.min_account_age_days > 3650 {
        return Err(invalid("min_account_age_days", "out_of_range"));
    }
    check_channel(server, &t.announce_channel, "announce_channel")?;
    check_role(server, &t.participant_role, "participant_role")?;
    check_role(server, &t.champion_role, "champion_role")?;

    // the server's level
    let format = t.format;
    if old.is_none_or(|o| o.format != format) && !allows_format(limits, format) {
        return Err(over_limit(
            "tournament_formats",
            |l| allows_format(l, format),
            invalid("format", "unknown"),
        )
        .await);
    }
    let size = t.max_participants;
    if old.is_none_or(|o| o.max_participants != size)
        && size as u64 > limits.count("tournament_participants")
    {
        return Err(over_limit(
            "tournament_participants",
            |l| l.count("tournament_participants") >= size as u64,
            invalid("max_participants", "out_of_range"),
        )
        .await);
    }
    let team = t.team_size;
    if old.is_none_or(|o| o.team_size != team) && team as u64 > limits.count("tournament_team_size")
    {
        return Err(over_limit(
            "tournament_team_size",
            |l| l.count("tournament_team_size") >= team as u64,
            invalid("team_size", "out_of_range"),
        )
        .await);
    }
    let referees = t.referees.len();
    if old.is_none_or(|o| o.referees.len() < referees)
        && referees > limits.size("tournament_referees")
    {
        return Err(over_limit(
            "tournament_referees",
            |l| l.size("tournament_referees") >= referees,
            invalid("referees", "too_many"),
        )
        .await);
    }
    if old.is_none_or(|o| o.referees != t.referees) {
        check_members(db, &server.id, &t.referees, "referees").await?;
    }
    // match rooms: both rooms of every first-round match must fit in the
    // server's channels (`channel_budget`)
    if limits.flag("tournament_match_rooms") && old.is_none_or(|o| o.max_participants != size) {
        let limit = config().await.features.limits.global.server_channels;
        if server.channels.len() + rooms_needed(size) > limit {
            return Err(invalid("max_participants", "channel_budget"));
        }
    }
    if let Some(commentary) = &t.commentary {
        let was = old.and_then(|o| o.commentary.as_ref());
        if commentary.enabled
            && !was.is_some_and(|c| c.enabled)
            && !limits.flag("tournament_commentary")
        {
            return Err(over_limit(
                "tournament_commentary",
                |l| l.flag("tournament_commentary"),
                invalid("commentary", "unknown"),
            )
            .await);
        }
        let n = commentary.commentators.len();
        // switched off, it may name nobody
        if (commentary.enabled && n == 0) || n > 2 {
            return Err(invalid("commentators", "out_of_range"));
        }
        if !was.is_some_and(|c| c.commentators.len() >= n)
            && n > limits.size("tournament_commentators")
        {
            return Err(over_limit(
                "tournament_commentators",
                |l| l.size("tournament_commentators") >= n,
                invalid("commentators", "too_many"),
            )
            .await);
        }
        if !was.is_some_and(|c| c.commentators == commentary.commentators) {
            check_members(db, &server.id, &commentary.commentators, "commentators").await?;
        }
    }
    Ok(())
}

/// Up to 5 questions, ids of their own, short labels
fn check_questions(questions: &[v0::TournamentQuestion]) -> Result<()> {
    if questions.len() > 5 {
        return Err(invalid("questions", "too_many"));
    }
    let mut ids = HashSet::new();
    for q in questions {
        let id = q.id.trim();
        let label = q.label.trim().chars().count();
        if id.is_empty() || id.chars().count() > 32 || !ids.insert(id.to_string()) {
            return Err(invalid("questions", "id"));
        }
        if label == 0 || label > 48 {
            return Err(invalid("questions", "label"));
        }
    }
    Ok(())
}

/// The answers fit the questions: known ones, each once, 1 to 100
/// characters, every required one there
fn check_answers(
    questions: &[v0::TournamentQuestion],
    answers: Vec<v0::TournamentAnswer>,
) -> Result<Vec<v0::TournamentAnswer>> {
    let mut seen = HashSet::new();
    let mut kept = vec![];
    for answer in answers {
        let value = answer.value.trim().to_string();
        if !questions.iter().any(|q| q.id == answer.question)
            || !seen.insert(answer.question.clone())
        {
            return Err(invalid("answers", "unknown"));
        }
        if value.chars().count() > 100 {
            return Err(invalid("answers", "too_long"));
        }
        if !value.is_empty() {
            kept.push(v0::TournamentAnswer {
                question: answer.question,
                value,
            });
        }
    }
    for q in questions.iter().filter(|q| q.required) {
        if !kept.iter().any(|a| a.question == q.id) {
            return Err(invalid("answers", "required"));
        }
    }
    // in the order of the questions
    kept.sort_by_key(|a| questions.iter().position(|q| q.id == a.question));
    Ok(kept)
}

fn clean(text: Option<String>) -> Option<String> {
    text.map(|t| t.trim().to_string()).filter(|t| !t.is_empty())
}

/// # List Tournaments
///
/// The server's tournaments, newest first (drafts only for organisers).
#[openapi(tag = "Tournaments")]
#[get("/<target>/tournaments?<options..>")]
pub async fn list(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
    options: v0::OptionsTournamentList,
) -> Result<Json<Vec<Tournament>>> {
    let (server, member) = server_of(db, &user, &target).await?;
    let status = match &options.status {
        Some(text) => {
            Some(TournamentStatus::parse(text).ok_or_else(|| invalid("status", "unknown"))?)
        }
        None => None,
    };
    let organiser = organiser(db, &user, &server, &member).await;
    let hosts = revolt_database::util::activity::Hosts::from_config().await;
    let list = db
        .fetch_tournaments_of_server(&server.id, status, options.before.as_deref(), options.limit.unwrap_or(PAGE).clamp(1, PAGE))
        .await?
        .into_iter()
        .filter(|t| {
            if member.is_some() {
                t.status != TournamentStatus::Draft || organiser
            } else {
                t.public && t.status != TournamentStatus::Draft
            }
        })
        .map(|mut t| {
            revolt_database::present_tournament(&mut t, &hosts);
            if member.is_none() {
                for_outsider(&mut t);
            }
            t
        })
        .collect();
    Ok(Json(list))
}

/// # Create Tournament
///
/// A new tournament, as a draft. Needs Manage Tournaments. The
/// announcement channel, the roles, the referees and the Discover listing
/// start from the server's tournament settings.
#[openapi(tag = "Tournaments")]
#[post("/<target>/tournaments", data = "<data>")]
pub async fn create(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
    data: Json<v0::DataCreateTournament>,
) -> Result<Json<v0::TournamentView>> {
    let data = data.into_inner();
    validated(&data)?;
    let (server, member) = server_of(db, &user, &target).await?;
    if !organiser(db, &user, &server, &member).await {
        return Err(missing_permission());
    }
    let (_, limits) = server_limits(&server).await;
    let open = db.count_open_tournaments(&server.id).await?;
    if open >= limits.size("tournaments_active") {
        return Err(over_limit(
            "tournaments_active",
            |l| l.size("tournaments_active") > open,
            create_error!(TooManyTournaments {
                max: limits.size("tournaments_active")
            }),
        )
        .await);
    }
    let now = Timestamp::now_utc();
    if data.starts_at < now - Duration::minutes(GRACE_MINUTES)
        || data.starts_at > now + Duration::days(MAX_DAYS_AHEAD)
    {
        return Err(invalid("starts_at", "out_of_range"));
    }
    let defaults = server.tournaments.clone().unwrap_or_default();
    // the game from the catalogue, copied as it is now
    let game_ref = match &data.game_ref {
        Some(picked) => Some(crate::util::games::snapshot(picked).await?),
        None => None,
    };
    let id = Ulid::new().to_string();
    let announce_given = data.announce_channel.is_some();
    let mut tournament = Tournament {
        id: id.clone(),
        server: server.id.clone(),
        creator: user.id.clone(),
        name: data.name.trim().to_string(),
        game: v0::TournamentGame {
            name: data.game_name.trim().to_string(),
            icon: None,
        },
        game_ref,
        format: data.format,
        team_size: data.team_size,
        max_participants: data.max_participants,
        registration_opens_at: data.registration_opens_at,
        registration_closes_at: data.registration_closes_at,
        starts_at: data.starts_at,
        checkin_minutes: data.checkin_minutes,
        best_of: data.best_of,
        groups: data.groups,
        rules: data.rules.trim().to_string(),
        region: data.region,
        prize: clean(data.prize),
        eligibility: data.eligibility,
        public: data.public.unwrap_or(defaults.public_by_default),
        announce_channel: data.announce_channel.or(defaults.announce_channel.clone()),
        referees: match data.referees {
            Some(referees) => referees,
            None => defaults
                .referees
                .iter()
                .take(limits.size("tournament_referees"))
                .cloned()
                .collect(),
        },
        participant_role: data.participant_role.or(defaults.participant_role.clone()),
        champion_role: data.champion_role.or(defaults.champion_role.clone()),
        status: TournamentStatus::Draft,
        champion: None,
        no_show_minutes: data.no_show_minutes,
        checkin_reminded: false,
        manual_seeding: false,
        room_category: None,
        commentary: data.commentary,
        commentary_channel: None,
        ended_at: None,
        questions: data.questions,
        rules_acceptance: data.rules_acceptance,
        veto: data.veto,
        round_days: data.round_days,
        repeat_weekly: data.repeat_weekly,
        copied_from: None,
        next_edition: None,
        mvp: None,
        mvp_closed: false,
        archived: false,
        final_standings: vec![],
        created_at: now,
        updated_at: now,
    };
    if let Some(c) = &mut tournament.commentary {
        c.on_air_since = None;
        c.closed_at = None;
        c.closed_reason = None;
        c.closes_at = None;
        c.counted_until = None;
        c.closing_notified = false;
    }
    // a default the server no longer has is left out
    if tournament
        .announce_channel
        .as_ref()
        .is_some_and(|c| !server.channels.contains(c))
        && !announce_given
    {
        tournament.announce_channel = None;
    }
    for role in [
        &mut tournament.participant_role,
        &mut tournament.champion_role,
    ] {
        if role.as_ref().is_some_and(|r| !server.roles.contains_key(r)) {
            *role = None;
        }
    }
    check_settings(db, &server, &tournament, &limits, None).await?;
    super::server_edit::check_log_channel(
        db,
        &user,
        &server,
        tournament.announce_channel.as_deref(),
        defaults.announce_channel.as_deref(),
    )
    .await?;
    may_give_role(&server, &user, &member, &tournament.participant_role)?;
    may_give_role(&server, &user, &member, &tournament.champion_role)?;
    if let Some(icon) = &data.game_icon {
        tournament.game.icon = Some(
            File::use_tournament_icon(db, icon, &id, &user.id)
                .await?
                .into(),
        );
    }
    db.insert_tournament(&tournament).await?;
    // two made at once: the one over the limit is taken back
    if db.count_open_tournaments(&server.id).await? > limits.size("tournaments_active") {
        db.delete_tournament(&id).await?;
        return Err(create_error!(TooManyTournaments {
            max: limits.size("tournaments_active")
        }));
    }
    log_tournament(db, &id, &user.id, TournamentLogAction::Create, None, None).await;
    let a = Access {
        server,
        member,
        tournament,
        organiser: true,
    };
    Ok(Json(view(db, &user, &a).await?))
}

/// # Fetch Tournament
///
/// A tournament, the number of entries and your own entry.
#[openapi(tag = "Tournaments")]
#[get("/<target>/tournaments/<id>")]
pub async fn fetch(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
    id: &str,
) -> Result<Json<v0::TournamentView>> {
    let a = access(db, &user, &target, id).await?;
    Ok(Json(view(db, &user, &a).await?))
}

/// The changes of an edit, on a tournament
fn apply_edit(
    t: &mut Tournament,
    data: &v0::DataEditTournament,
    icon: &Option<v0::File>,
    game_ref: &Option<v0::TournamentGameRef>,
) {
    for field in &data.remove {
        match field {
            v0::FieldsTournament::GameIcon => t.game.icon = None,
            v0::FieldsTournament::GameRef => t.game_ref = None,
            v0::FieldsTournament::Prize => t.prize = None,
            v0::FieldsTournament::AnnounceChannel => t.announce_channel = None,
            v0::FieldsTournament::ParticipantRole => t.participant_role = None,
            v0::FieldsTournament::ChampionRole => t.champion_role = None,
            v0::FieldsTournament::Groups => t.groups = None,
            // switched off: the object stays (enabled false) so clients
            // read why the room closed
            v0::FieldsTournament::Commentary => {
                if let Some(c) = &mut t.commentary {
                    c.enabled = false;
                    c.r#match = None;
                }
            }
            v0::FieldsTournament::Veto => t.veto = None,
            v0::FieldsTournament::RoundDays => t.round_days = None,
        }
    }
    if let Some(v) = &data.name {
        t.name = v.trim().to_string();
    }
    if let Some(v) = &data.game_name {
        t.game.name = v.trim().to_string();
    }
    if icon.is_some() {
        t.game.icon = icon.clone();
    }
    if game_ref.is_some() {
        t.game_ref = game_ref.clone();
    }
    if let Some(v) = data.format {
        t.format = v;
    }
    if let Some(v) = data.team_size {
        t.team_size = v;
    }
    if let Some(v) = data.max_participants {
        t.max_participants = v;
    }
    if let Some(v) = data.registration_opens_at {
        t.registration_opens_at = v;
    }
    if let Some(v) = data.registration_closes_at {
        t.registration_closes_at = v;
    }
    if let Some(v) = data.starts_at {
        t.starts_at = v;
    }
    if let Some(v) = data.checkin_minutes {
        t.checkin_minutes = v;
    }
    if let Some(v) = &data.best_of {
        t.best_of = TournamentBestOf {
            default: v.default,
            r#final: v.r#final,
        };
    }
    if let Some(v) = &data.groups {
        t.groups = Some(v.clone());
    }
    if let Some(v) = &data.rules {
        t.rules = v.trim().to_string();
    }
    if let Some(v) = data.region {
        t.region = v;
    }
    if let Some(v) = &data.prize {
        t.prize = clean(Some(v.clone()));
    }
    if let Some(v) = &data.eligibility {
        t.eligibility = v.clone();
    }
    if let Some(v) = data.public {
        t.public = v;
    }
    if let Some(v) = &data.announce_channel {
        t.announce_channel = Some(v.clone());
    }
    if let Some(v) = &data.participant_role {
        t.participant_role = Some(v.clone());
    }
    if let Some(v) = &data.champion_role {
        t.champion_role = Some(v.clone());
    }
    if let Some(v) = data.no_show_minutes {
        t.no_show_minutes = v;
    }
    if let Some(v) = &data.questions {
        t.questions = v.clone();
    }
    if let Some(v) = data.rules_acceptance {
        t.rules_acceptance = v;
    }
    if let Some(v) = &data.veto {
        t.veto = Some(v.clone());
    }
    if let Some(v) = data.round_days {
        t.round_days = Some(v);
    }
    if let Some(v) = data.repeat_weekly {
        t.repeat_weekly = v;
    }
    if let Some(v) = &data.commentary {
        let mut v = v.clone();
        // the match being commented on stays unless a new one is named
        let live = t.commentary.clone();
        if v.r#match.is_none() {
            v.r#match = live.as_ref().and_then(|c| c.r#match.clone());
        }
        // the broadcast's state is the server's, never the request's
        v.on_air_since = live.as_ref().and_then(|l| l.on_air_since);
        v.closed_at = live.as_ref().and_then(|l| l.closed_at);
        v.closed_reason = live.as_ref().and_then(|l| l.closed_reason);
        v.closes_at = live.as_ref().and_then(|l| l.closes_at);
        v.counted_until = live.as_ref().and_then(|l| l.counted_until);
        v.closing_notified = live.as_ref().is_some_and(|l| l.closing_notified);
        // switched on again after an organiser switched it off: open
        if v.enabled
            && v.closed_reason == Some(v0::TournamentCommentaryClosedReason::Organiser)
        {
            v.closed_at = None;
            v.closed_reason = None;
        }
        t.commentary = Some(v);
    }
}

/// # Edit Tournament
///
/// Change a tournament that is not over. Times, format, sizes, check-in,
/// series lengths and groups change only before it runs.
#[openapi(tag = "Tournaments")]
#[patch("/<target>/tournaments/<id>", data = "<data>")]
pub async fn edit(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
    id: &str,
    data: Json<v0::DataEditTournament>,
) -> Result<Json<v0::TournamentView>> {
    let data = data.into_inner();
    validated(&data)?;
    let a = access(db, &user, &target, id).await?;
    a.require_organiser()?;
    if !a.tournament.status.is_open() {
        return Err(conflict("status"));
    }
    let before_run = matches!(
        a.tournament.status,
        TournamentStatus::Draft | TournamentStatus::Registration | TournamentStatus::CheckIn
    );
    let structural = data.format.is_some()
        || data.team_size.is_some()
        || data.max_participants.is_some()
        || data.registration_opens_at.is_some()
        || data.registration_closes_at.is_some()
        || data.starts_at.is_some()
        || data.checkin_minutes.is_some()
        || data.best_of.is_some()
        || data.groups.is_some()
        || data.questions.is_some()
        || data.veto.is_some()
        || data.round_days.is_some()
        || data.remove.contains(&v0::FieldsTournament::RoundDays)
        || data.remove.contains(&v0::FieldsTournament::Veto)
        || data.remove.contains(&v0::FieldsTournament::Groups);
    if structural && !before_run {
        return Err(conflict("status"));
    }
    // the team size of entries already made stays
    if data.team_size.is_some_and(|n| n != a.tournament.team_size)
        && db
            .count_tournament_participants(
                id,
                &[PS::Pending, PS::Registered, PS::Waitlisted, PS::CheckedIn],
            )
            .await?
            > 0
    {
        return Err(conflict("has_entries"));
    }
    if let Some(starts_at) = data.starts_at {
        let now = Timestamp::now_utc();
        if starts_at < now - Duration::minutes(GRACE_MINUTES)
            || starts_at > now + Duration::days(MAX_DAYS_AHEAD)
        {
            return Err(invalid("starts_at", "out_of_range"));
        }
    }
    may_give_role(&a.server, &user, &a.member, &data.participant_role)?;
    may_give_role(&a.server, &user, &a.member, &data.champion_role)?;
    super::server_edit::check_log_channel(
        db,
        &user,
        &a.server,
        data.announce_channel.as_deref(),
        a.tournament.announce_channel.as_deref(),
    )
    .await?;
    let icon = match &data.game_icon {
        Some(icon) => Some(
            File::use_tournament_icon(db, icon, id, &user.id)
                .await?
                .into(),
        ),
        None => None,
    };
    // the game from the catalogue, copied as it is now (the same game
    // picked again keeps its copy)
    let game_ref = match &data.game_ref {
        Some(picked)
            if a.tournament.game_ref.as_ref().is_some_and(|g| g.id == picked.id && g.source == picked.source) =>
        {
            a.tournament.game_ref.clone()
        }
        Some(picked) => Some(crate::util::games::snapshot(picked).await?),
        None => None,
    };
    let (_, limits) = server_limits(&a.server).await;
    // written onto a fresh copy each time: what others changed meanwhile
    // (referees, the match being commented on, the broadcast) stays
    let mut done: Option<(Tournament, Vec<String>, Tournament)> = None;
    for _ in 0..8 {
        let mut t = db.fetch_tournament(id).await?;
        if !t.status.is_open() {
            return Err(conflict("status"));
        }
        if structural
            && !matches!(
                t.status,
                TournamentStatus::Draft | TournamentStatus::Registration | TournamentStatus::CheckIn
            )
        {
            return Err(conflict("status"));
        }
        let before = t.clone();
        apply_edit(&mut t, &data, &icon, &game_ref);
        if t.starts_at != before.starts_at {
            // the reminder before the check-in closes follows the new time
            t.checkin_reminded = false;
        }
        check_settings(db, &a.server, &t, &limits, Some(&before)).await?;
        if save_tournament(db, &mut t).await? {
            let old_commentators = before
                .commentary
                .as_ref()
                .map(|c| c.commentators.clone())
                .unwrap_or_default();
            done = Some((t, old_commentators, before));
            break;
        }
    }
    let (saved, old_commentators, before) = done.ok_or_else(|| conflict("busy"))?;
    log_tournament(db, id, &user.id, TournamentLogAction::Edit, None, None).await;
    // a new time before the start: everyone entered is told
    if matches!(
        saved.status,
        TournamentStatus::Registration | TournamentStatus::CheckIn
    ) && (saved.starts_at != before.starts_at || saved.checkin_minutes != before.checkin_minutes)
    {
        let entered = revolt_database::all_participants(db, id).await?;
        revolt_database::tell(
            db,
            &saved,
            revolt_database::SystemMessage::TournamentRescheduled {
                id: saved.id.clone(),
                name: saved.name.clone(),
                starts_at: saved.starts_at,
                checkin_minutes: saved.checkin_minutes,
            },
            revolt_database::members_of(entered.iter().filter(|p| {
                matches!(
                    p.status,
                    PS::Pending | PS::Registered | PS::CheckedIn | PS::Waitlisted
                )
            })),
        )
        .await;
    }
    if data.commentary.is_some() || data.remove.contains(&v0::FieldsTournament::Commentary) {
        log_tournament(
            db,
            id,
            &user.id,
            TournamentLogAction::Commentary,
            None,
            None,
        )
        .await;
        let on = saved.commentary.as_ref().is_some_and(|c| c.enabled);
        let was_on = a.tournament.commentary.as_ref().is_some_and(|c| c.enabled);
        if on {
            ensure_commentary_room(db, id).await;
            sync_commentators(db, &saved, &old_commentators).await;
        } else {
            if was_on {
                revolt_database::switch_off_commentary(db, id).await;
            }
            if saved.commentary_channel.is_some() {
                remove_commentary_room(db, id).await;
            }
        }
    }
    if data.max_participants.is_some() {
        let current = db.fetch_tournament(id).await?;
        trim_places(db, &current).await?;
        promote_waitlist(db, &current, &user.id).await?;
    }
    let a = Access {
        tournament: db.fetch_tournament(id).await?,
        ..a
    };
    Ok(Json(view(db, &user, &a).await?))
}

/// # Change Tournament State
///
/// Take a step by hand: `open`, `checkin`, `start`, `finish`, `cancel`.
#[openapi(tag = "Tournaments")]
#[post("/<target>/tournaments/<id>/state", data = "<data>")]
pub async fn state(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
    id: &str,
    data: Json<v0::DataTournamentState>,
) -> Result<Json<v0::TournamentView>> {
    let a = access(db, &user, &target, id).await?;
    a.require_organiser()?;
    let to = data.into_inner().to;
    // starting hands the participant role to who moves up from the
    // waitlist, finishing the champion role to the winner
    match to {
        v0::TournamentTransition::Start => {
            may_hand_out(&a, &user, &a.tournament.participant_role)?
        }
        v0::TournamentTransition::Finish => {
            may_hand_out(&a, &user, &a.tournament.champion_role)?
        }
        _ => {}
    }
    let tournament = transition(db, id, to, &user.id).await?;
    let a = Access { tournament, ..a };
    Ok(Json(view(db, &user, &a).await?))
}

/// # Set Tournament Referees
///
/// Replace the referees (members of the server; as many as the server's
/// level allows).
#[openapi(tag = "Tournaments")]
#[put("/<target>/tournaments/<id>/referees", data = "<data>")]
pub async fn referees(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
    id: &str,
    data: Json<v0::DataTournamentReferees>,
) -> Result<Json<Tournament>> {
    let a = access(db, &user, &target, id).await?;
    a.require_organiser()?;
    let referees = data.into_inner().referees;
    let (_, limits) = server_limits(&a.server).await;
    let n = referees.len();
    if n > 20 {
        return Err(invalid("referees", "too_many"));
    }
    if n > limits.size("tournament_referees") {
        return Err(over_limit(
            "tournament_referees",
            |l| l.size("tournament_referees") >= n,
            invalid("referees", "too_many"),
        )
        .await);
    }
    check_members(db, &a.server.id, &referees, "referees").await?;
    let saved = change_tournament(db, id, |t| {
        t.referees = referees.clone();
        Ok(())
    })
    .await?;
    log_tournament(db, id, &user.id, TournamentLogAction::Referees, None, None).await;
    Ok(Json(revolt_database::presented(saved).await))
}

/// The person's age, ban and membership allow them to play here
async fn check_eligible(db: &Database, a: &Access, user: &User) -> Result<()> {
    if user.bot.is_some() {
        return Err(ineligible("bot"));
    }
    let member = db.fetch_member(&a.server.id, &user.id).await.ok();
    if a.tournament.eligibility.members_only && member.is_none() {
        return Err(ineligible("members_only"));
    }
    if db.fetch_ban(&a.server.id, &user.id).await.is_ok() {
        return Err(ineligible("banned"));
    }
    let days = a.tournament.eligibility.min_account_age_days as i64;
    if days > 0 {
        let created = Ulid::from_string(&user.id)
            .map(|id| id.timestamp_ms() as i64)
            .unwrap_or(i64::MAX);
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        if now - created < days * 24 * 3600 * 1000 {
            return Err(ineligible("account_age"));
        }
    }
    Ok(())
}

/// Registration is open from the opening until `registration_closes_at`,
/// during the check-in too (an entry made then checks in like the others)
fn registration_open(t: &Tournament) -> Result<()> {
    if !matches!(
        t.status,
        TournamentStatus::Registration | TournamentStatus::CheckIn
    ) || Timestamp::now_utc() > t.registration_closes_at
    {
        return Err(ineligible("closed"));
    }
    Ok(())
}

/// More entries wait than the waitlist holds (two took its last place at
/// once)
async fn waitlist_overfull(db: &Database, a: &Access) -> Result<bool> {
    let (_, waiting) = counts(db, &a.tournament.id).await?;
    let (_, limits) = server_limits(&a.server).await;
    Ok(waiting as u64 > limits.count("tournament_waitlist"))
}

/// # Register for Tournament
///
/// Register alone, or (team tournaments) as the captain of a new team
/// with `team_name`, or a Zrzur team with `team`, `roster` and `subs` (its
/// captain or a co-captain, playing in the roster; the other players and
/// substitutes accept like a team invitation). With approval the entry waits for an organiser; a
/// team waits until it is complete; when every place is taken it waits on
/// the waitlist.
#[openapi(tag = "Tournaments")]
#[post("/<target>/tournaments/<id>/register", data = "<data>")]
pub async fn register(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
    id: &str,
    data: Json<v0::DataTournamentRegister>,
) -> Result<Json<TournamentParticipant>> {
    let data = data.into_inner();
    validated(&data)?;
    let a = access(db, &user, &target, id).await?;
    registration_open(&a.tournament)?;
    check_eligible(db, &a, &user).await?;
    if taken(db, id, &user.id).await? {
        return Err(conflict("already_registered"));
    }
    if a.tournament.rules_acceptance && !data.accept_rules {
        return Err(invalid("accept_rules", "required"));
    }
    let answers = check_answers(&a.tournament.questions, data.answers)?;
    let zrzur_team = match &data.team {
        Some(team) => Some(check_team_entry(db, &a, &user, team, &data.roster, &data.subs).await?),
        None if !data.roster.is_empty() || !data.subs.is_empty() => {
            return Err(invalid("team", "required"))
        }
        None => None,
    };
    let name = if let Some(team) = &zrzur_team {
        team.name.clone()
    } else if a.tournament.team_size > 1 {
        clean(data.team_name).ok_or_else(|| invalid("team_name", "empty"))?
    } else {
        user.display_name
            .clone()
            .unwrap_or_else(|| user.username.clone())
    };
    // a Zrzur team's other players and substitutes accept like any team
    // invitation (each with their own rules acceptance)
    let (invited, invited_substitutes) = if zrzur_team.is_some() {
        (
            data.roster.iter().filter(|u| *u != &user.id).cloned().collect(),
            data.subs.clone(),
        )
    } else {
        (vec![], vec![])
    };
    let mut participant = TournamentParticipant {
        id: Ulid::new().to_string(),
        tournament: id.to_string(),
        server: a.server.id.clone(),
        name,
        team: zrzur_team.as_ref().map(|t| t.id.clone()),
        team_tag: zrzur_team.as_ref().map(|t| t.tag.clone()),
        team_logo: zrzur_team
            .as_ref()
            .and_then(|t| t.logo.clone())
            .map(|logo| logo.into()),
        captain: user.id.clone(),
        members: vec![user.id.clone()],
        invited,
        status: PS::Pending,
        approved: false,
        waitlist_at: None,
        checked_in_at: None,
        seed: None,
        group: None,
        dq_reason: None,
        answers,
        rules_accepted_at: a.tournament.rules_acceptance.then(Timestamp::now_utc),
        rules_accepted_by: if a.tournament.rules_acceptance {
            vec![user.id.clone()]
        } else {
            vec![]
        },
        substitutes: vec![],
        invited_substitutes,
        revision: 0,
        created_at: Timestamp::now_utc(),
    };
    place_entry(db, &a.tournament, &mut participant).await?;
    // an invitation elsewhere in this tournament lapses
    if let Some(other) = db.fetch_tournament_entry_of(id, &user.id, true).await? {
        let me = user.id.clone();
        if let Ok(other) = change_participant(db, &other.id, |p| {
            p.invited.retain(|u| u != &me);
            Ok(())
        })
        .await
        {
            publish_participant(&other).await;
        }
    }
    db.insert_tournament_participant(&participant).await?;
    // the last waitlist place taken twice at once: the later one goes
    if participant.status == PS::Waitlisted && waitlist_overfull(db, &a).await? {
        db.delete_tournament_participant(&participant.id).await?;
        return Err(conflict("full"));
    }
    publish_participant(&participant).await;
    if participant.status.has_place() {
        set_role(
            db,
            &a.server.id,
            &a.tournament.participant_role,
            &participant.members,
            true,
        )
        .await;
        trim_places(db, &a.tournament).await?;
    }
    Ok(Json(
        db.fetch_tournament_participant(&participant.id).await?,
    ))
}

/// Registering a Zrzur team (proposal 0008): the caller leads it and plays
/// in the roster; `team_size` players and up to 2 substitutes, all its
/// members, each able to play here and in no other entry; one entry per
/// team
async fn check_team_entry(
    db: &Database,
    a: &Access,
    user: &User,
    team: &str,
    roster: &[String],
    subs: &[String],
) -> Result<revolt_database::Team> {
    crate::routes::teams::teams_on().await?;
    if a.tournament.team_size < 2 {
        return Err(invalid("team", "solo"));
    }
    let team = revolt_database::check_team_roster(db, team, &user.id, roster, subs).await?;
    if roster.len() != a.tournament.team_size as usize {
        return Err(invalid("roster", "size"));
    }
    if subs.len() > MAX_SUBSTITUTES {
        return Err(invalid("subs", "too_many"));
    }
    if !roster.contains(&user.id) {
        return Err(invalid("roster", "without_you"));
    }
    for player in roster.iter().chain(subs.iter()) {
        if player == &user.id {
            continue;
        }
        let person = db
            .fetch_user(player)
            .await
            .map_err(|_| invalid("roster", "unknown"))?;
        check_eligible(db, a, &person)
            .await
            .map_err(|error| ineligible_player(error, player))?;
        if taken(db, &a.tournament.id, player).await? {
            return Err(conflict("already_registered"));
        }
    }
    if revolt_database::all_participants(db, &a.tournament.id)
        .await?
        .iter()
        .any(|p| p.team.as_deref() == Some(team.id.as_str()) && p.status != PS::Withdrawn)
    {
        return Err(conflict("team_registered"));
    }
    Ok(team)
}

/// The entry you captain (solo: your own)
async fn captained(db: &Database, id: &str, user: &User) -> Result<TournamentParticipant> {
    let entry = db
        .fetch_tournament_entry_of(id, &user.id, false)
        .await?
        .ok_or_else(|| conflict("not_registered"))?;
    if entry.captain != user.id {
        return Err(conflict("not_captain"));
    }
    Ok(entry)
}

/// # Withdraw from Tournament
///
/// The captain withdraws the entry. Before the start it is removed (and the
/// first on the waitlist moves up); while it runs, the entry forfeits.
#[openapi(tag = "Tournaments")]
#[delete("/<target>/tournaments/<id>/register")]
pub async fn withdraw(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
    id: &str,
) -> Result<EmptyResponse> {
    let a = access(db, &user, &target, id).await?;
    let mut entry = captained(db, id, &user).await?;
    match a.tournament.status {
        TournamentStatus::Draft | TournamentStatus::Registration | TournamentStatus::CheckIn => {
            db.delete_tournament_participant(&entry.id).await?;
            entry.status = PS::Withdrawn;
            publish_participant(&entry).await;
            set_role(
                db,
                &a.server.id,
                &a.tournament.participant_role,
                &entry.members,
                false,
            )
            .await;
            promote_waitlist(db, &a.tournament, "").await?;
        }
        TournamentStatus::Running => {
            // waiting, never placed: gone without touching the bracket
            if matches!(entry.status, PS::Pending | PS::Waitlisted) {
                entry.status = PS::Withdrawn;
                entry.waitlist_at = None;
                store_entry(db, &a.tournament, &mut entry, false).await?;
                return Ok(EmptyResponse);
            }
            if !entry.status.has_place() {
                return Err(conflict("status"));
            }
            entry.status = PS::Withdrawn;
            store_entry(db, &a.tournament, &mut entry, true).await?;
            progress(db, &a.tournament, |_| Ok(())).await?;
        }
        _ => return Err(conflict("status")),
    }
    Ok(EmptyResponse)
}

/// An entry of this tournament
async fn entry_of(db: &Database, a: &Access, participant: &str) -> Result<TournamentParticipant> {
    let p = db
        .fetch_tournament_participant(participant)
        .await
        .map_err(|_| create_error!(NotFound))?;
    if p.tournament != a.tournament.id {
        return Err(create_error!(NotFound));
    }
    Ok(p)
}

/// # Invite to Team
///
/// The captain invites someone to the team.
#[openapi(tag = "Tournaments")]
#[post(
    "/<target>/tournaments/<id>/teams/<participant>/invite",
    data = "<data>"
)]
pub async fn invite(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
    id: &str,
    participant: &str,
    data: Json<v0::DataTournamentInvite>,
) -> Result<Json<TournamentParticipant>> {
    let a = access(db, &user, &target, id).await?;
    registration_open(&a.tournament)?;
    let mut team = entry_of(db, &a, participant).await?;
    if team.captain != user.id {
        return Err(conflict("not_captain"));
    }
    let invited = data.into_inner().user;
    let target_user = db
        .fetch_user(&invited)
        .await
        .map_err(|_| invalid("user", "unknown"))?;
    if target_user.bot.is_some() {
        return Err(invalid("user", "unknown"));
    }
    if a.tournament.eligibility.members_only
        && db.fetch_member(&a.server.id, &invited).await.is_err()
    {
        return Err(invalid("user", "not_a_member"));
    }
    refuse_blocked(&user, &invited)?;
    if taken(db, id, &invited).await? {
        return Err(conflict("already_registered"));
    }
    if team.invited.contains(&invited) {
        return Ok(Json(team));
    }
    if team.members.len() >= a.tournament.team_size as usize {
        return Err(conflict("team_full"));
    }
    if team.invited.len() >= invites_allowed(a.tournament.team_size as usize, team.members.len()) {
        return Err(conflict("too_many_invites"));
    }
    team.invited.push(invited);
    save_participant(db, &mut team).await?;
    publish_participant(&team).await;
    // the invited person gets a push of their own (as a Zrzur team's
    // invitation does), one per tournament however often they are invited;
    // a click opens the tournament
    if revolt_database::first_invite_push(id, &target_user.id).await {
        revolt_database::push_to(
            &target_user,
            &a.tournament,
            a.tournament.name.clone(),
            revolt_database::invite_push_text(target_user.locale.as_deref(), &team.name),
        )
        .await;
    }
    Ok(Json(team))
}

/// Pending invitations a team may have: the free places and two spare (for
/// someone who does not answer), at most `MAX_TEAM_INVITED`
pub fn invites_allowed(team_size: usize, members: usize) -> usize {
    team_size.saturating_sub(members).saturating_add(2).min(MAX_TEAM_INVITED)
}

/// # Withdraw Team Invitation
///
/// The captain withdraws a pending invitation, or the invited person
/// declines it.
#[openapi(tag = "Tournaments")]
#[delete("/<target>/tournaments/<id>/teams/<participant>/invites/<invited>")]
pub async fn withdraw_invite(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
    id: &str,
    participant: &str,
    invited: &str,
) -> Result<EmptyResponse> {
    let a = access(db, &user, &target, id).await?;
    let team = entry_of(db, &a, participant).await?;
    if team.captain != user.id && user.id != invited {
        return Err(conflict("not_captain"));
    }
    let team = change_participant(db, &team.id, |t| {
        if !t.invited.iter().any(|u| u == invited) {
            return Err(create_error!(NotFound));
        }
        t.invited.retain(|u| u != invited);
        Ok(())
    })
    .await?;
    publish_participant(&team).await;
    Ok(EmptyResponse)
}

/// # Accept Team Invitation
///
/// Join the team you were invited to. A complete team takes a place (or
/// waits for approval, or on the waitlist).
#[openapi(tag = "Tournaments")]
#[post("/<target>/tournaments/<id>/teams/<participant>/accept", data = "<data>")]
pub async fn accept(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
    id: &str,
    participant: &str,
    data: Option<Json<v0::DataTournamentAccept>>,
) -> Result<Json<TournamentParticipant>> {
    let data = data.map(|json| json.into_inner()).unwrap_or_default();
    let a = access(db, &user, &target, id).await?;
    let mut team = entry_of(db, &a, participant).await?;
    if team.invited_substitutes.contains(&user.id) {
        return accept_substitute(db, &a, &user, team, data.accept_rules).await;
    }
    registration_open(&a.tournament)?;
    if !team.invited.contains(&user.id) {
        return Err(conflict("not_invited"));
    }
    // every member accepts the rules for themselves
    if a.tournament.rules_acceptance && !data.accept_rules {
        return Err(invalid("accept_rules", "required"));
    }
    check_eligible(db, &a, &user).await?;
    if taken(db, id, &user.id).await? {
        return Err(conflict("already_registered"));
    }
    if team.members.len() >= a.tournament.team_size as usize {
        return Err(conflict("team_full"));
    }
    let had_place = team.status.has_place();
    team.invited.retain(|u| u != &user.id);
    team.members.push(user.id.clone());
    if a.tournament.rules_acceptance && !team.rules_accepted_by.contains(&user.id) {
        team.rules_accepted_by.push(user.id.clone());
    }
    place_entry(db, &a.tournament, &mut team).await?;
    store_entry(db, &a.tournament, &mut team, had_place).await?;
    if team.status.has_place() {
        set_role(
            db,
            &a.server.id,
            &a.tournament.participant_role,
            &[user.id.clone()],
            true,
        )
        .await;
        trim_places(db, &a.tournament).await?;
    }
    Ok(Json(shown(
        db.fetch_tournament_participant(&team.id).await?,
        &a,
        &user,
    )))
}

/// Accepting to be a team's substitute: the same eligibility and rules as
/// any member
async fn accept_substitute(
    db: &Database,
    a: &Access,
    user: &User,
    team: TournamentParticipant,
    accept_rules: bool,
) -> Result<Json<TournamentParticipant>> {
    if !a.tournament.status.is_open() {
        return Err(conflict("status"));
    }
    if a.tournament.rules_acceptance && !accept_rules {
        return Err(invalid("accept_rules", "required"));
    }
    check_eligible(db, a, user).await?;
    // in the tournament otherwise (not counting this invitation)
    if db.fetch_tournament_entry_of(&a.tournament.id, &user.id, false).await?.is_some()
        || db.count_tournament_places_of(&a.tournament.id, &user.id).await? > 1
    {
        return Err(conflict("already_registered"));
    }
    let me = user.id.clone();
    let rules = a.tournament.rules_acceptance;
    let team = change_participant(db, &team.id, |t| {
        if !t.invited_substitutes.contains(&me) {
            return Err(conflict("not_invited"));
        }
        if t.substitutes.len() >= MAX_SUBSTITUTES {
            return Err(conflict("team_full"));
        }
        t.invited_substitutes.retain(|u| u != &me);
        t.substitutes.push(me.clone());
        if rules && !t.rules_accepted_by.contains(&me) {
            t.rules_accepted_by.push(me.clone());
        }
        Ok(())
    })
    .await?;
    publish_participant(&team).await;
    log_tournament(
        db,
        &a.tournament.id,
        &user.id,
        TournamentLogAction::Substitute,
        Some(team.id.clone()),
        Some(format!("joined {}", user.id)),
    )
    .await;
    Ok(Json(shown(team, a, user)))
}

/// # Leave Team
///
/// Leave a team (not as its captain: the captain withdraws it), or turn an
/// invitation down. A team that is no longer complete gives up its place.
#[openapi(tag = "Tournaments")]
#[post("/<target>/tournaments/<id>/teams/<participant>/leave")]
pub async fn leave(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
    id: &str,
    participant: &str,
) -> Result<EmptyResponse> {
    let a = access(db, &user, &target, id).await?;
    let mut team = entry_of(db, &a, participant).await?;
    if team.invited.contains(&user.id) || team.invited_substitutes.contains(&user.id) {
        let me = user.id.clone();
        let team = change_participant(db, &team.id, |t| {
            t.invited.retain(|u| u != &me);
            t.invited_substitutes.retain(|u| u != &me);
            Ok(())
        })
        .await?;
        publish_participant(&team).await;
        return Ok(EmptyResponse);
    }
    if !team.members.contains(&user.id) {
        return Err(conflict("not_registered"));
    }
    if team.captain == user.id {
        return Err(conflict("captain"));
    }
    if !matches!(
        a.tournament.status,
        TournamentStatus::Draft | TournamentStatus::Registration | TournamentStatus::CheckIn
    ) {
        return Err(conflict("status"));
    }
    let had_place = team.status.has_place();
    team.members.retain(|u| u != &user.id);
    set_role(
        db,
        &a.server.id,
        &a.tournament.participant_role,
        &[user.id.clone()],
        false,
    )
    .await;
    if (team.members.len() as u32) < a.tournament.team_size
        && matches!(team.status, PS::Registered | PS::CheckedIn | PS::Waitlisted)
    {
        team.status = PS::Pending;
        team.waitlist_at = None;
        team.checked_in_at = None;
    }
    store_entry(db, &a.tournament, &mut team, had_place).await?;
    if had_place && !team.status.has_place() {
        promote_waitlist(db, &a.tournament, "").await?;
    }
    Ok(EmptyResponse)
}

/// # Check In
///
/// The captain confirms the entry is there (during check-in). On the
/// waitlist it marks the entry ready to move up.
#[openapi(tag = "Tournaments")]
#[post("/<target>/tournaments/<id>/checkin")]
pub async fn checkin(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
    id: &str,
) -> Result<Json<TournamentParticipant>> {
    let a = access(db, &user, &target, id).await?;
    if a.tournament.status != TournamentStatus::CheckIn {
        return Err(conflict("status"));
    }
    let mut entry = captained(db, id, &user).await?;
    match entry.status {
        PS::Registered => entry.status = PS::CheckedIn,
        PS::Waitlisted | PS::CheckedIn => {}
        _ => return Err(conflict("status")),
    }
    if entry.checked_in_at.is_none() {
        entry.checked_in_at = Some(Timestamp::now_utc());
    }
    let had_place = entry.status.has_place();
    store_entry(db, &a.tournament, &mut entry, had_place).await?;
    Ok(Json(entry))
}

/// # List Tournament Participants
///
/// Entries by id; `status` narrows them (organisers see pending ones too).
#[openapi(tag = "Tournaments")]
#[get("/<target>/tournaments/<id>/participants?<options..>")]
pub async fn participants(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
    id: &str,
    options: v0::OptionsTournamentParticipants,
) -> Result<Json<Vec<TournamentParticipant>>> {
    let a = access(db, &user, &target, id).await?;
    let statuses = match &options.status {
        Some(text) => vec![PS::parse(text).ok_or_else(|| invalid("status", "unknown"))?],
        None => vec![],
    };
    let list = db
        .fetch_tournament_participants(id, &statuses, options.after.as_deref(), options.limit.unwrap_or(PAGE * 2).clamp(1, PAGE * 2))
        .await?
        .into_iter()
        // pending entries and invitations are for the organisers and the entry
        .filter(|p| a.referee(&user) || p.status != PS::Pending || p.members.contains(&user.id))
        .map(|p| shown(p, &a, &user))
        .collect();
    Ok(Json(list))
}

/// # Approve Participant
///
/// An organiser approves an entry (tournaments with approval).
#[openapi(tag = "Tournaments")]
#[post("/<target>/tournaments/<id>/participants/<participant>/approve")]
pub async fn approve(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
    id: &str,
    participant: &str,
) -> Result<Json<TournamentParticipant>> {
    let a = access(db, &user, &target, id).await?;
    a.require_organiser()?;
    if !matches!(
        a.tournament.status,
        TournamentStatus::Draft | TournamentStatus::Registration | TournamentStatus::CheckIn
    ) {
        return Err(conflict("status"));
    }
    let mut entry = entry_of(db, &a, participant).await?;
    if entry.status != PS::Pending {
        return Err(conflict("status"));
    }
    // approving hands out the participant role
    may_hand_out(&a, &user, &a.tournament.participant_role)?;
    entry.approved = true;
    place_entry(db, &a.tournament, &mut entry).await?;
    store_entry(db, &a.tournament, &mut entry, false).await?;
    trim_places(db, &a.tournament).await?;
    // the last waitlist place taken twice at once: this one waits again
    if entry.status == PS::Waitlisted && waitlist_overfull(db, &a).await? {
        entry.status = PS::Pending;
        entry.waitlist_at = None;
        store_entry(db, &a.tournament, &mut entry, false).await?;
        return Err(conflict("full"));
    }
    log_tournament(
        db,
        id,
        &user.id,
        TournamentLogAction::Approve,
        Some(entry.id.clone()),
        None,
    )
    .await;
    Ok(Json(db.fetch_tournament_participant(&entry.id).await?))
}

/// # Reject Participant
///
/// An organiser removes an entry before the start (optionally with a
/// reason, kept in the log).
#[openapi(tag = "Tournaments")]
#[post(
    "/<target>/tournaments/<id>/participants/<participant>/reject",
    data = "<data>"
)]
pub async fn reject(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
    id: &str,
    participant: &str,
    data: Option<Json<v0::DataTournamentReject>>,
) -> Result<EmptyResponse> {
    let data = data.map(|d| d.into_inner()).unwrap_or_default();
    validated(&data)?;
    let a = access(db, &user, &target, id).await?;
    a.require_organiser()?;
    if !matches!(
        a.tournament.status,
        TournamentStatus::Draft | TournamentStatus::Registration | TournamentStatus::CheckIn
    ) {
        return Err(conflict("status"));
    }
    let mut entry = entry_of(db, &a, participant).await?;
    db.delete_tournament_participant(&entry.id).await?;
    let had_place = entry.status.has_place();
    entry.status = PS::Withdrawn;
    publish_participant(&entry).await;
    if had_place {
        set_role(
            db,
            &a.server.id,
            &a.tournament.participant_role,
            &entry.members,
            false,
        )
        .await;
        promote_waitlist(db, &a.tournament, &user.id).await?;
    }
    log_tournament(
        db,
        id,
        &user.id,
        TournamentLogAction::Reject,
        Some(entry.id.clone()),
        data.reason,
    )
    .await;
    Ok(EmptyResponse)
}

/// # Disqualify Participant
///
/// A referee or organiser disqualifies an entry, with a reason. While the
/// tournament runs, its open match goes to the other side. Never their own
/// entry or the one they are playing against (`own_match`).
#[openapi(tag = "Tournaments")]
#[post(
    "/<target>/tournaments/<id>/participants/<participant>/disqualify",
    data = "<data>"
)]
pub async fn disqualify(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
    id: &str,
    participant: &str,
    data: Json<v0::DataTournamentDisqualify>,
) -> Result<Json<TournamentParticipant>> {
    let data = data.into_inner();
    validated(&data)?;
    let reason = data.reason.trim().to_string();
    if reason.is_empty() {
        return Err(invalid("reason", "empty"));
    }
    let a = access(db, &user, &target, id).await?;
    a.require_referee(&user)?;
    if !a.tournament.status.is_open() {
        return Err(conflict("status"));
    }
    let mut entry = entry_of(db, &a, participant).await?;
    if entry.status.is_out() {
        return Err(conflict("status"));
    }
    // never your own entry, nor the side you are playing against (its open
    // match would go to you)
    if entry.members.contains(&user.id) {
        return Err(conflict("own_match"));
    }
    let involves = |m: &TournamentMatch| {
        m.is_open() && (m.a.as_ref() == Some(&entry.id) || m.b.as_ref() == Some(&entry.id))
    };
    if a.tournament.status == TournamentStatus::Running {
        for m in db.fetch_tournament_matches(id).await? {
            if involves(&m) && own_match(db, &m, &user.id).await {
                return Err(conflict("own_match"));
            }
        }
        // the open match going to the other side may end the tournament
        check_champion_role(db, &a, &user, Some(&entry.id), |_| Ok(())).await?;
    }
    let had_place = entry.status.has_place();
    entry.status = PS::Disqualified;
    entry.dq_reason = Some(reason.clone());
    store_entry(db, &a.tournament, &mut entry, had_place).await?;
    log_tournament(
        db,
        id,
        &user.id,
        TournamentLogAction::Disqualify,
        Some(entry.id.clone()),
        Some(reason),
    )
    .await;
    if a.tournament.status == TournamentStatus::Running {
        progress(db, &a.tournament, |_| Ok(())).await?;
    } else if had_place {
        promote_waitlist(db, &a.tournament, &user.id).await?;
    }
    Ok(Json(entry))
}

/// # Set Tournament Seeds
///
/// The organiser's seeding order (strongest first). Entries left out are
/// drawn at random after them. An empty list goes back to a random draw.
#[openapi(tag = "Tournaments")]
#[put("/<target>/tournaments/<id>/seeds", data = "<data>")]
pub async fn seeds(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
    id: &str,
    data: Json<v0::DataTournamentSeeds>,
) -> Result<EmptyResponse> {
    let a = access(db, &user, &target, id).await?;
    a.require_organiser()?;
    if !matches!(
        a.tournament.status,
        TournamentStatus::Draft | TournamentStatus::Registration | TournamentStatus::CheckIn
    ) {
        return Err(conflict("status"));
    }
    let order = data.into_inner().order;
    if order.len() > 1024 || order.iter().collect::<HashSet<_>>().len() != order.len() {
        return Err(invalid("order", "duplicate"));
    }
    let all = revolt_database::all_participants(db, id).await?;
    let known: HashSet<&String> = all.iter().map(|p| &p.id).collect();
    if order.iter().any(|p| !known.contains(p)) {
        return Err(invalid("order", "unknown"));
    }
    for p in all {
        let seed = order.iter().position(|o| o == &p.id).map(|i| i as u32 + 1);
        if p.seed != seed {
            let p = change_participant(db, &p.id, |p| {
                p.seed = seed;
                Ok(())
            })
            .await?;
            publish_participant(&p).await;
        }
    }
    let manual = !order.is_empty();
    change_tournament(db, id, |t| {
        t.manual_seeding = manual;
        Ok(())
    })
    .await?;
    log_tournament(db, id, &user.id, TournamentLogAction::Seeds, None, None).await;
    Ok(EmptyResponse)
}

/// # List Tournament Matches
///
/// Every match in bracket order, with the standings of the league or of
/// each group.
#[openapi(tag = "Tournaments")]
#[get("/<target>/tournaments/<id>/matches")]
pub async fn matches(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
    id: &str,
) -> Result<Json<v0::TournamentMatches>> {
    let a = access(db, &user, &target, id).await?;
    let referee = a.referee(&user);
    let mut matches = db.fetch_tournament_matches(id).await?;
    let participants = revolt_database::all_participants(db, id).await?;
    let standings = tournament_standings(&a.tournament, &matches, &participants);
    // the other side's report stays between the sides and the referees
    let mine: HashSet<String> = participants
        .iter()
        .filter(|p| p.members.contains(&user.id))
        .map(|p| p.id.clone())
        .collect();
    for m in &mut matches {
        let side = [&m.a, &m.b].into_iter().flatten().any(|p| mine.contains(p));
        if !referee && !side {
            m.reports = Default::default();
        }
        // the match rooms are the server's channels; a time being agreed
        // stays between the sides
        if a.member.is_none() {
            m.text_channel = None;
            m.voice_channel = None;
            if !side {
                m.proposal = None;
            }
        }
    }
    Ok(Json(v0::TournamentMatches { matches, standings }))
}

/// A match of this tournament
async fn match_of(db: &Database, a: &Access, id: &str) -> Result<TournamentMatch> {
    let m = db
        .fetch_tournament_match(id)
        .await
        .map_err(|_| create_error!(NotFound))?;
    if m.tournament != a.tournament.id {
        return Err(create_error!(NotFound));
    }
    Ok(m)
}

/// Your side of a match (`captain`: you must captain it)
async fn your_side(
    db: &Database,
    m: &TournamentMatch,
    user: &User,
    captain: bool,
) -> Result<TournamentSlot> {
    for slot in [TournamentSlot::A, TournamentSlot::B] {
        if let Some(p) = m.side(slot) {
            if let Ok(p) = db.fetch_tournament_participant(p).await {
                if (captain && p.captain == user.id) || (!captain && p.members.contains(&user.id)) {
                    return Ok(slot);
                }
            }
        }
    }
    Err(if captain {
        conflict("not_captain")
    } else {
        create_error!(MissingPermission {
            permission: "TournamentPlayer".to_string()
        })
    })
}

/// Write one match with retries (`change` sees a fresh copy each time)
async fn change_match(
    db: &Database,
    server: &str,
    id: &str,
    mut change: impl FnMut(&mut TournamentMatch) -> Result<()>,
) -> Result<TournamentMatch> {
    for _ in 0..8 {
        let mut m = db.fetch_tournament_match(id).await?;
        let previous = m.updated_at;
        change(&mut m)?;
        m.updated_at = revolt_database::next_stamp(previous);
        if db.update_tournament_match(&m, previous).await? {
            publish_match(server, &m).await;
            return Ok(m);
        }
    }
    Err(conflict("busy"))
}

/// # Ready for Match
///
/// A side says it is there. When both are, the match is running. A side
/// not ready in time loses (no-show).
#[openapi(tag = "Tournaments")]
#[post("/<target>/tournaments/<id>/matches/<m>/ready")]
pub async fn ready(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
    id: &str,
    m: &str,
) -> Result<Json<TournamentMatch>> {
    let a = access(db, &user, &target, id).await?;
    if a.tournament.status != TournamentStatus::Running {
        return Err(conflict("status"));
    }
    let found = match_of(db, &a, m).await?;
    let slot = your_side(db, &found, &user, false).await?;
    let updated = change_match(db, &a.server.id, m, |x| {
        if !matches!(
            x.status,
            TournamentMatchStatus::Ready | TournamentMatchStatus::Running
        ) {
            return Err(conflict("status"));
        }
        match slot {
            TournamentSlot::A => x.ready_a = true,
            TournamentSlot::B => x.ready_b = true,
        }
        if x.ready_a && x.ready_b {
            x.status = TournamentMatchStatus::Running;
        }
        Ok(())
    })
    .await?;
    Ok(Json(updated))
}

/// # Run Tournament Again
///
/// A copy of a tournament (its settings, not its entries or matches) as a
/// new draft, moved to `starts_at` or a week later. Needs Manage
/// Tournaments and room under the server's limit.
#[openapi(tag = "Tournaments")]
#[post("/<target>/tournaments/<id>/clone", data = "<data>")]
pub async fn run_again(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
    id: &str,
    data: Option<Json<v0::DataTournamentClone>>,
) -> Result<Json<v0::TournamentView>> {
    let data = data.map(Json::into_inner).unwrap_or_default();
    let a = access(db, &user, &target, id).await?;
    a.require_organiser()?;
    let (_, limits) = server_limits(&a.server).await;
    let open = db.count_open_tournaments(&a.server.id).await?;
    if open >= limits.size("tournaments_active") {
        return Err(over_limit(
            "tournaments_active",
            |l| l.size("tournaments_active") > open,
            create_error!(TooManyTournaments {
                max: limits.size("tournaments_active")
            }),
        )
        .await);
    }
    let now = Timestamp::now_utc();
    let shift = match data.starts_at {
        Some(starts_at) => {
            if starts_at < now || starts_at > now + Duration::days(MAX_DAYS_AHEAD) {
                return Err(invalid("starts_at", "out_of_range"));
            }
            starts_at.duration_since(a.tournament.starts_at)
        }
        None => revolt_database::weeks_ahead(a.tournament.starts_at, now),
    };
    let mut copy = revolt_database::new_edition(&a.tournament, shift, &user.id, now);
    // roles you could not set yourself are not copied
    revolt_database::drop_roles_out_of_reach(&mut copy, &a.server, &user.id, a.member.as_ref());
    // the copy keeps to today's limits (a level lost since)
    if copy.repeat_weekly && !limits.flag("tournament_repeat") {
        copy.repeat_weekly = false;
    }
    check_settings(db, &a.server, &copy, &limits, None).await?;
    db.insert_tournament(&copy).await?;
    // two made at once: the one over the limit is taken back
    if db.count_open_tournaments(&a.server.id).await? > limits.size("tournaments_active") {
        db.delete_tournament(&copy.id).await?;
        return Err(create_error!(TooManyTournaments {
            max: limits.size("tournaments_active")
        }));
    }
    log_tournament(
        db,
        &copy.id,
        &user.id,
        TournamentLogAction::Clone,
        Some(id.to_string()),
        None,
    )
    .await;
    revolt_database::publish_tournament(&copy).await;
    let view_of = Access {
        server: a.server,
        member: a.member,
        tournament: copy,
        organiser: true,
    };
    Ok(Json(view(db, &user, &view_of).await?))
}

/// Substitutes a team may have
const MAX_SUBSTITUTES: usize = 2;

/// Somebody already in this tournament: in an entry, or a substitute (or
/// asked to be one) of one (counted, nothing loaded)
async fn taken(db: &Database, id: &str, user: &str) -> Result<bool> {
    Ok(db.count_tournament_places_of(id, user).await? > 0)
}

/// # Add Substitute
///
/// The captain asks somebody to be a substitute of the team (up to 2):
/// somebody not in the tournament otherwise. They accept like a team
/// invitation (`POST …/teams/<participant>/accept`, with the rules when the
/// tournament asks), where their eligibility is checked; or turn it down
/// (`…/leave`).
#[openapi(tag = "Tournaments")]
#[post(
    "/<target>/tournaments/<id>/teams/<participant>/substitutes",
    data = "<data>"
)]
pub async fn add_substitute(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
    id: &str,
    participant: &str,
    data: Json<v0::DataTournamentSubstitute>,
) -> Result<Json<TournamentParticipant>> {
    let a = access(db, &user, &target, id).await?;
    if !a.tournament.status.is_open() || a.tournament.team_size < 2 {
        return Err(conflict("status"));
    }
    let team = entry_of(db, &a, participant).await?;
    if team.captain != user.id {
        return Err(conflict("not_captain"));
    }
    let sub = data.into_inner().user;
    let found = db
        .fetch_user(&sub)
        .await
        .map_err(|_| invalid("user", "unknown"))?;
    if found.bot.is_some() {
        return Err(invalid("user", "unknown"));
    }
    if a.tournament.eligibility.members_only && db.fetch_member(&a.server.id, &sub).await.is_err() {
        return Err(invalid("user", "not_a_member"));
    }
    refuse_blocked(&user, &sub)?;
    if taken(db, id, &sub).await? {
        return Err(conflict("already_registered"));
    }
    let team = change_participant(db, &team.id, |t| {
        if t.substitutes.len() + t.invited_substitutes.len() >= MAX_SUBSTITUTES {
            return Err(conflict("team_full"));
        }
        if !t.invited_substitutes.contains(&sub) {
            t.invited_substitutes.push(sub.clone());
        }
        Ok(())
    })
    .await?;
    publish_participant(&team).await;
    log_tournament(
        db,
        id,
        &user.id,
        TournamentLogAction::Substitute,
        Some(team.id.clone()),
        Some(format!("invite {sub}")),
    )
    .await;
    Ok(Json(team))
}

/// # Remove Substitute
///
/// The captain takes a substitute (or an invitation to be one) off the
/// team, or the substitute leaves.
#[openapi(tag = "Tournaments")]
#[delete("/<target>/tournaments/<id>/teams/<participant>/substitutes/<sub>")]
pub async fn remove_substitute(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
    id: &str,
    participant: &str,
    sub: &str,
) -> Result<EmptyResponse> {
    let a = access(db, &user, &target, id).await?;
    let team = entry_of(db, &a, participant).await?;
    if team.captain != user.id && user.id != sub {
        return Err(conflict("not_captain"));
    }
    let team = change_participant(db, &team.id, |t| {
        if !t.substitutes.iter().chain(&t.invited_substitutes).any(|s| s == sub) {
            return Err(create_error!(NotFound));
        }
        t.substitutes.retain(|s| s != sub);
        t.invited_substitutes.retain(|s| s != sub);
        Ok(())
    })
    .await?;
    publish_participant(&team).await;
    log_tournament(
        db,
        id,
        &user.id,
        TournamentLogAction::Substitute,
        Some(team.id.clone()),
        Some(format!("remove {sub}")),
    )
    .await;
    Ok(EmptyResponse)
}

/// # Swap in Substitute
///
/// Between matches the captain swaps a player for a substitute: the
/// substitute plays, the player becomes the substitute. Not while one of
/// the team's matches is being played or reported. The substitute must
/// still be allowed to play (eligibility); they take over the participant
/// role and the open match rooms.
#[openapi(tag = "Tournaments")]
#[post("/<target>/tournaments/<id>/teams/<participant>/swap", data = "<data>")]
pub async fn swap(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
    id: &str,
    participant: &str,
    data: Json<v0::DataTournamentSwap>,
) -> Result<Json<TournamentParticipant>> {
    let a = access(db, &user, &target, id).await?;
    if !a.tournament.status.is_open() {
        return Err(conflict("status"));
    }
    let team = entry_of(db, &a, participant).await?;
    if team.captain != user.id {
        return Err(conflict("not_captain"));
    }
    let data = data.into_inner();
    if data.out == team.captain || !team.members.contains(&data.out) {
        return Err(invalid("out", "not_a_player"));
    }
    if !team.substitutes.contains(&data.r#in) {
        return Err(invalid("in", "not_a_substitute"));
    }
    // still allowed to play (banned, left a members-only server meanwhile)
    let coming = db
        .fetch_user(&data.r#in)
        .await
        .map_err(|_| invalid("in", "not_a_substitute"))?;
    check_eligible(db, &a, &coming).await?;
    let matches = db.fetch_tournament_matches(id).await?;
    let busy = matches.iter().any(|m| {
        (m.a.as_ref() == Some(&team.id) || m.b.as_ref() == Some(&team.id))
            && (m.status == TournamentMatchStatus::Running
                || m.status == TournamentMatchStatus::Disputed
                || (m.is_open() && (m.reports.a.is_some() || m.reports.b.is_some())))
    });
    if busy {
        return Err(conflict("match_in_play"));
    }
    let (coming_in, going_out) = (data.r#in.clone(), data.out.clone());
    let rules = a.tournament.rules_acceptance;
    let team = change_participant(db, &team.id, |t| {
        if !t.members.contains(&going_out) || !t.substitutes.contains(&coming_in) {
            return Err(conflict("status"));
        }
        t.members.retain(|m| m != &going_out);
        t.members.push(coming_in.clone());
        t.substitutes.retain(|s| s != &coming_in);
        t.substitutes.push(going_out.clone());
        // accepted when they agreed to be a substitute
        if rules && !t.rules_accepted_by.contains(&coming_in) {
            t.rules_accepted_by.push(coming_in.clone());
        }
        Ok(())
    })
    .await?;
    publish_participant(&team).await;
    if team.status.has_place() {
        set_role(
            db,
            &a.server.id,
            &a.tournament.participant_role,
            &[coming_in.clone()],
            true,
        )
        .await;
        set_role(
            db,
            &a.server.id,
            &a.tournament.participant_role,
            &[going_out.clone()],
            false,
        )
        .await;
    }
    // the open match rooms follow the team
    for m in matches.iter().filter(|m| {
        m.is_open() && (m.a.as_ref() == Some(&team.id) || m.b.as_ref() == Some(&team.id))
    }) {
        revolt_database::swap_room_access(db, m, &going_out, &coming_in).await;
    }
    log_tournament(
        db,
        id,
        &user.id,
        TournamentLogAction::Substitute,
        Some(team.id.clone()),
        Some(format!("{coming_in} for {going_out}")),
    )
    .await;
    Ok(Json(team))
}

/// Entries that played: they vote and may be voted for
fn played(p: &TournamentParticipant) -> bool {
    matches!(p.status, PS::Registered | PS::CheckedIn | PS::Eliminated)
}

/// # MVP Vote
///
/// Where the vote for the most valuable player stands (after the final).
#[openapi(tag = "Tournaments")]
#[get("/<target>/tournaments/<id>/mvp")]
pub async fn mvp(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
    id: &str,
) -> Result<Json<v0::TournamentMvp>> {
    let a = access(db, &user, &target, id).await?;
    let Some(ended) = a
        .tournament
        .ended_at
        .filter(|_| a.tournament.status == TournamentStatus::Finished)
    else {
        return Err(conflict("status"));
    };
    let votes = db.fetch_tournament_votes(id).await?;
    Ok(Json(v0::TournamentMvp {
        counts: revolt_database::count_votes(&votes),
        mine: votes
            .iter()
            .find(|v| v.voter == user.id)
            .map(|v| v.candidate.clone()),
        closes_at: ended + Duration::days(revolt_database::MVP_DAYS),
        mvp: a.tournament.mvp.clone(),
    }))
}

/// # Vote MVP
///
/// After the final, everyone who played votes once for the most valuable
/// player among the others who played (not for themselves). The vote
/// closes three days after the final; the winner gets a trophy on their
/// profile.
#[openapi(tag = "Tournaments")]
#[post("/<target>/tournaments/<id>/mvp", data = "<data>")]
pub async fn vote_mvp(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
    id: &str,
    data: Json<v0::DataTournamentVote>,
) -> Result<Json<v0::TournamentMvp>> {
    let a = access(db, &user, &target, id).await?;
    let candidate = data.into_inner().user;
    let now = Timestamp::now_utc();
    let open = a.tournament.status == TournamentStatus::Finished
        && !a.tournament.mvp_closed
        && a.tournament
            .ended_at
            .is_some_and(|ended| now < ended + Duration::days(revolt_database::MVP_DAYS));
    if !open {
        return Err(conflict("status"));
    }
    if candidate == user.id {
        return Err(invalid("user", "yourself"));
    }
    let participants = revolt_database::all_participants(db, id).await?;
    let voter_played = participants
        .iter()
        .any(|p| played(p) && p.members.contains(&user.id));
    if !voter_played {
        return Err(create_error!(MissingPermission {
            permission: "TournamentPlayer".to_string()
        }));
    }
    if !participants
        .iter()
        .any(|p| played(p) && p.members.contains(&candidate))
    {
        return Err(invalid("user", "not_a_player"));
    }
    db.insert_tournament_vote(&v0::TournamentVote {
        id: format!("{id}:{}", user.id),
        tournament: id.to_string(),
        voter: user.id.clone(),
        candidate,
        at: now,
    })
    .await?;
    mvp(db, user, target, id).await
}

/// Link to a tournament in the app
async fn app_link(t: &Tournament) -> String {
    format!(
        "{}/server/{}/tournaments/{}",
        config().await.hosts.app,
        t.server,
        t.id
    )
}

/// # Tournament Calendar
///
/// "Add to calendar": an iCalendar file with the tournament and your own
/// scheduled matches, in UTC (calendars show it in the viewer's time zone).
#[openapi(skip)]
#[get("/<target>/tournaments/<id>/calendar.ics")]
pub async fn tournament_calendar(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
    id: &str,
) -> Result<(rocket::http::ContentType, String)> {
    use revolt_database::calendar::{calendar, tournament_event, CalendarEvent};
    let a = access(db, &user, &target, id).await?;
    let link = app_link(&a.tournament).await;
    let mut events = vec![tournament_event(&a.tournament, &link)];
    if let Some(entry) = db.fetch_tournament_entry_of(id, &user.id, false).await? {
        let participants = revolt_database::all_participants(db, id).await?;
        let name_of = |p: &Option<String>| {
            p.as_ref()
                .and_then(|p| participants.iter().find(|x| &x.id == p))
                .map(|x| x.name.clone())
                .unwrap_or_else(|| "?".into())
        };
        for m in db.fetch_tournament_matches(id).await? {
            let (Some(at), true) = (
                m.scheduled_at,
                m.a.as_ref() == Some(&entry.id) || m.b.as_ref() == Some(&entry.id),
            ) else {
                continue;
            };
            events.push(CalendarEvent {
                uid: format!("match-{}@zrzur", m.id),
                title: format!(
                    "{}: {} – {}",
                    a.tournament.name,
                    name_of(&m.a),
                    name_of(&m.b)
                ),
                start: at,
                end: at + Duration::hours(1),
                description: link.clone(),
            });
        }
    }
    Ok((
        rocket::http::ContentType::new("text", "calendar").with_params(("charset", "utf-8")),
        calendar(&events, Timestamp::now_utc()),
    ))
}

/// # Schedule Match
///
/// League and group play. A captain proposes a time inside the round's
/// days (from when the round opened, when that was late); the same time
/// from the other captain agrees it. An organiser or referee sets it at
/// once, at any time. The sides are reminded 10 minutes before, and the
/// no-show wait starts at that time; without one, at the end of the round's
/// days.
#[openapi(tag = "Tournaments")]
#[post("/<target>/tournaments/<id>/matches/<m>/schedule", data = "<data>")]
pub async fn schedule(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
    id: &str,
    m: &str,
    data: Json<v0::DataTournamentSchedule>,
) -> Result<Json<TournamentMatch>> {
    let a = access(db, &user, &target, id).await?;
    if a.tournament.status != TournamentStatus::Running {
        return Err(conflict("status"));
    }
    let found = match_of(db, &a, m).await?;
    if !matches!(
        found.bracket,
        v0::TournamentBracket::League | v0::TournamentBracket::Group { .. }
    ) {
        return Err(invalid("match", "not_league"));
    }
    let at = data.into_inner().at;
    if at < Timestamp::now_utc() {
        return Err(invalid("at", "past"));
    }
    // a referee playing in the match schedules it as a side
    let referee =
        a.referee(&user) && a.current_member() && !own_match(db, &found, &user.id).await;
    if !referee {
        if let Some((from, until)) = revolt_database::round_window(&a.tournament, &found) {
            if at < from || at >= until {
                return Err(invalid("at", "out_of_round"));
            }
        }
    }
    let slot = if referee {
        None
    } else {
        Some(your_side(db, &found, &user, true).await?)
    };
    let updated = change_match(db, &a.server.id, m, |x| {
        if x.status == TournamentMatchStatus::Done || x.result.is_some() {
            return Err(conflict("status"));
        }
        match slot {
            None => {
                x.scheduled_at = Some(at);
                x.proposal = None;
                x.schedule_reminded = false;
            }
            Some(slot) => match &x.proposal {
                Some(p) if p.slot != slot && p.at == at => {
                    x.scheduled_at = Some(at);
                    x.proposal = None;
                    x.schedule_reminded = false;
                }
                _ => x.proposal = Some(v0::TournamentProposal { at, slot }),
            },
        }
        Ok(())
    })
    .await?;
    if updated.scheduled_at == Some(at) && updated.proposal.is_none() {
        log_tournament(
            db,
            id,
            &user.id,
            TournamentLogAction::Schedule,
            Some(m.to_string()),
            serde_json::to_value(at)
                .ok()
                .and_then(|v| v.as_str().map(String::from)),
        )
        .await;
    }
    Ok(Json(updated))
}

/// # Map Veto Step
///
/// The captain whose turn it is bans or picks a map (as the tournament's
/// veto says). The last map left becomes the decider by itself.
#[openapi(tag = "Tournaments")]
#[post("/<target>/tournaments/<id>/matches/<m>/veto", data = "<data>")]
pub async fn veto(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
    id: &str,
    m: &str,
    data: Json<v0::DataTournamentVeto>,
) -> Result<Json<TournamentMatch>> {
    let a = access(db, &user, &target, id).await?;
    if a.tournament.status != TournamentStatus::Running {
        return Err(conflict("status"));
    }
    let Some(settings) = a.tournament.veto.clone() else {
        return Err(conflict("no_veto"));
    };
    let found = match_of(db, &a, m).await?;
    let slot = your_side(db, &found, &user, true).await?;
    let map = data.into_inner().map;
    let mut action = None;
    let updated = change_match(db, &a.server.id, m, |x| {
        if !matches!(
            x.status,
            TournamentMatchStatus::Ready | TournamentMatchStatus::Running
        ) || x.reports.a.is_some()
            || x.reports.b.is_some()
        {
            return Err(conflict("status"));
        }
        use revolt_database::veto::{step, VetoRefusal};
        action = Some(
            step(&settings, x, slot, &map).map_err(|refusal| match refusal {
                VetoRefusal::Over => conflict("veto_over"),
                VetoRefusal::NotYourTurn => conflict("not_your_turn"),
                VetoRefusal::UnknownMap => invalid("map", "unknown"),
            })?,
        );
        Ok(())
    })
    .await?;
    log_tournament(
        db,
        id,
        &user.id,
        TournamentLogAction::Veto,
        Some(m.to_string()),
        Some(format!(
            "{:?} {map}",
            action.unwrap_or(v0::TournamentVetoAction::Ban)
        )),
    )
    .await;
    Ok(Json(updated))
}

/// # Report Match Result
///
/// A captain reports the score (and screenshots). The same score from both
/// sides decides the match; different scores go to the referees.
#[openapi(tag = "Tournaments")]
#[post("/<target>/tournaments/<id>/matches/<m>/report", data = "<data>")]
pub async fn report(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
    id: &str,
    m: &str,
    data: Json<v0::DataTournamentReport>,
) -> Result<Json<TournamentMatch>> {
    let data = data.into_inner();
    validated(&data)?;
    let a = access(db, &user, &target, id).await?;
    if a.tournament.status != TournamentStatus::Running {
        return Err(conflict("status"));
    }
    let found = match_of(db, &a, m).await?;
    if !matches!(
        found.status,
        TournamentMatchStatus::Ready
            | TournamentMatchStatus::Running
            | TournamentMatchStatus::Disputed
    ) {
        return Err(conflict("status"));
    }
    let slot = your_side(db, &found, &user, true).await?;
    if !score_fits(found.best_of, data.score_a, data.score_b) {
        return Err(invalid("score", "score"));
    }
    let mut evidence = vec![];
    for file in &data.evidence {
        evidence.push(
            File::use_tournament_evidence(db, file, m, &user.id)
                .await?
                .id,
        );
    }
    let report = TournamentReport {
        score_a: data.score_a,
        score_b: data.score_b,
        evidence,
        by: user.id.clone(),
        at: Timestamp::now_utc(),
    };
    let match_id = m.to_string();
    // the evidence of the report this one replaces
    let mut replaced: Vec<String> = vec![];
    let matches = progress(db, &a.tournament, |all| {
        let index = all
            .iter()
            .position(|x| x.id == match_id)
            .ok_or_else(|| create_error!(NotFound))?;
        let x = &mut all[index];
        if !matches!(
            x.status,
            TournamentMatchStatus::Ready
                | TournamentMatchStatus::Running
                | TournamentMatchStatus::Disputed
        ) {
            return Err(conflict("status"));
        }
        let previous = match slot {
            TournamentSlot::A => x.reports.a.replace(report.clone()),
            TournamentSlot::B => x.reports.b.replace(report.clone()),
        };
        replaced = previous.map(|r| r.evidence).unwrap_or_default();
        x.updated_at = Timestamp::now_utc();
        if let (Some(ra), Some(rb)) = (&x.reports.a, &x.reports.b) {
            if (ra.score_a, ra.score_b) == (rb.score_a, rb.score_b) {
                let winner = if ra.score_a > ra.score_b {
                    x.a.clone()
                } else {
                    x.b.clone()
                };
                let result = TournamentResult {
                    score_a: ra.score_a,
                    score_b: ra.score_b,
                    winner: winner.ok_or_else(|| conflict("status"))?,
                    decided: TournamentDecision::Agreed,
                };
                return revolt_database::decide_with(all, &match_id, result);
            }
            x.status = TournamentMatchStatus::Disputed;
        }
        Ok(())
    })
    .await?;
    if let Some(after) = matches.iter().find(|x| x.id == m) {
        if after.status == TournamentMatchStatus::Disputed {
            // the reports differ: a referee decides (told once, when it
            // became disputed)
            if found.status != TournamentMatchStatus::Disputed {
                revolt_database::match_disputed(db, &a.tournament, after, "reports_differ").await;
            }
        } else if after.is_open() {
            // the other side confirms with the same report
            revolt_database::result_reported(db, &a.tournament, after, slot, &report).await;
        }
    }
    // evidence no report uses any more is deleted
    replaced.retain(|file| !report.evidence.contains(file));
    if !replaced.is_empty() {
        if let Err(error) = db.mark_attachments_as_deleted(&replaced).await {
            ::log::warn!("tournament evidence {m}: {error:?}");
        }
    }
    matches
        .into_iter()
        .find(|x| x.id == m)
        .map(Json)
        .ok_or_else(|| create_error!(NotFound))
}

/// # Resolve Match
///
/// A referee or organiser sets the result (disputes, no-shows of both
/// sides, or at any time before it is decided), or changes the result of a
/// decided match while the matches it fed are not decided, under way or
/// reported (else `decided`). The score must fit the series and
/// favour the winner. Never for a match of their own (`own_match`). Logged
/// with the reason.
#[openapi(tag = "Tournaments")]
#[post("/<target>/tournaments/<id>/matches/<m>/resolve", data = "<data>")]
pub async fn resolve(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
    id: &str,
    m: &str,
    data: Json<v0::DataTournamentResolve>,
) -> Result<Json<TournamentMatch>> {
    let data = data.into_inner();
    validated(&data)?;
    let a = access(db, &user, &target, id).await?;
    a.require_referee(&user)?;
    if a.tournament.status != TournamentStatus::Running {
        return Err(conflict("status"));
    }
    let found = match_of(db, &a, m).await?;
    if own_match(db, &found, &user.id).await {
        return Err(conflict("own_match"));
    }
    let winner_is_a = if found.a.as_ref() == Some(&data.winner) {
        true
    } else if found.b.as_ref() == Some(&data.winner) {
        false
    } else {
        return Err(invalid("winner", "not_a_side"));
    };
    let (won, lost) = if winner_is_a {
        (data.score_a, data.score_b)
    } else {
        (data.score_b, data.score_a)
    };
    if !score_fits(found.best_of, data.score_a, data.score_b) || won <= lost {
        return Err(invalid("score", "score"));
    }
    let result = TournamentResult {
        score_a: data.score_a,
        score_b: data.score_b,
        winner: data.winner.clone(),
        decided: TournamentDecision::Referee,
    };
    let match_id = m.to_string();
    // the result that ends the tournament crowns the champion
    check_champion_role(db, &a, &user, None, |all| {
        set_result(all, &match_id, result.clone()).map(|_| ())
    })
    .await?;
    let mut changed_from: Option<TournamentResult> = None;
    let matches = progress(db, &a.tournament, |all| {
        changed_from = set_result(all, &match_id, result.clone())?;
        Ok(())
    })
    .await?;
    let decided = matches
        .iter()
        .find(|x| x.id == m)
        .cloned()
        .ok_or_else(|| create_error!(NotFound))?;
    if let Some(old) = &changed_from {
        if old.winner != result.winner {
            // who lost before is back in play, who loses now is out
            if revolt_database::bracket::loss_eliminates(&decided) {
                revolt_database::revive(db, &result.winner).await;
                if let Some(loser) = [&decided.a, &decided.b]
                    .into_iter()
                    .flatten()
                    .find(|p| **p != result.winner)
                {
                    revolt_database::eliminate(db, loser).await;
                }
            }
            // the matches it fed have new sides: their rooms follow
            for next in [&decided.next_win, &decided.next_lose].into_iter().flatten() {
                revolt_database::reopen_rooms(db, &a.tournament, &next.r#match).await;
            }
        }
    }
    log_tournament(
        db,
        id,
        &user.id,
        TournamentLogAction::Resolve,
        Some(m.to_string()),
        Some(match &changed_from {
            Some(_) => format!("changed: {}", data.reason.trim()),
            None => data.reason.trim().to_string(),
        }),
    )
    .await;
    Ok(Json(decided))
}

/// # Set Match Stream
///
/// Where a match is streamed (an https link), or none. A side, a referee or
/// an organiser sets it.
#[openapi(tag = "Tournaments")]
#[post("/<target>/tournaments/<id>/matches/<m>/stream", data = "<data>")]
pub async fn stream(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
    id: &str,
    m: &str,
    data: Json<v0::DataTournamentStream>,
) -> Result<Json<TournamentMatch>> {
    let data = data.into_inner();
    validated(&data)?;
    let a = access(db, &user, &target, id).await?;
    let found = match_of(db, &a, m).await?;
    // a referee playing in the match sets it as a side
    let referee =
        a.referee(&user) && a.current_member() && !own_match(db, &found, &user.id).await;
    if !referee {
        your_side(db, &found, &user, false).await?;
    }
    let url = clean(data.url);
    if let Some(url) = &url {
        let parsed = url::Url::parse(url).map_err(|_| invalid("url", "not_https"))?;
        if parsed.scheme() != "https" || parsed.host_str().is_none() {
            return Err(invalid("url", "not_https"));
        }
    }
    let updated = change_match(db, &a.server.id, m, |x| {
        x.stream_url = url.clone();
        Ok(())
    })
    .await?;
    if referee {
        log_tournament(
            db,
            id,
            &user.id,
            TournamentLogAction::Stream,
            Some(m.to_string()),
            None,
        )
        .await;
    }
    Ok(Json(updated))
}

/// # Point Commentary at Match
///
/// The organiser or a commentator names the match being commented on.
#[openapi(tag = "Tournaments")]
#[post("/<target>/tournaments/<id>/commentary/match", data = "<data>")]
pub async fn commentary_match(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
    id: &str,
    data: Json<v0::DataTournamentCommentaryMatch>,
) -> Result<Json<Tournament>> {
    let a = access(db, &user, &target, id).await?;
    // commentators are current members, not timed out
    if !a.organiser && !(a.current_member() && is_commentator(&a.tournament, &user.id)) {
        return Err(missing_permission());
    }
    if !a.tournament.commentary.as_ref().is_some_and(|c| c.enabled) {
        return Err(conflict("commentary_off"));
    }
    let target_match = data.into_inner().r#match;
    match_of(db, &a, &target_match).await?;
    let saved = change_tournament(db, id, |t| {
        if let Some(c) = &mut t.commentary {
            c.r#match = Some(target_match.clone());
        }
        Ok(())
    })
    .await?;
    log_tournament(
        db,
        id,
        &user.id,
        TournamentLogAction::Commentary,
        Some(target_match),
        None,
    )
    .await;
    Ok(Json(revolt_database::presented(saved).await))
}

/// # Open Commentary
///
/// Put the commentary room on air: after it closed (the server's daily
/// `tournament_commentary_hours` were used up) or before a commentator
/// joined. A new broadcast starts now and the commentators get Speak and
/// screen share back. Organisers, referees and the commentators. Conflict
/// `daily_limit` while the server has no time left today (UTC), and
/// `instance_busy` when the instance has `max_live_broadcasts` on air.
#[openapi(tag = "Tournaments")]
#[post("/<target>/tournaments/<id>/commentary/open")]
pub async fn commentary_open(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
    id: &str,
) -> Result<Json<Tournament>> {
    let a = access(db, &user, &target, id).await?;
    // commentators and referees are current members, not timed out
    if !a.organiser
        && !(a.current_member()
            && (is_commentator(&a.tournament, &user.id)
                || is_named_referee(&a.tournament, &user.id)))
    {
        return Err(missing_permission());
    }
    let saved = revolt_database::open_commentary(db, id, Timestamp::now_utc()).await?;
    log_tournament(
        db,
        id,
        &user.id,
        TournamentLogAction::Commentary,
        None,
        Some("open".into()),
    )
    .await;
    Ok(Json(revolt_database::presented(saved).await))
}

/// # Fetch Tournament Log
///
/// Every organiser and referee decision, newest first (organisers and
/// referees only).
#[openapi(tag = "Tournaments")]
#[get("/<target>/tournaments/<id>/log?<options..>")]
pub async fn log(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
    id: &str,
    options: v0::OptionsTournamentLog,
) -> Result<Json<Vec<v0::TournamentLogEntry>>> {
    let a = access(db, &user, &target, id).await?;
    if !a.referee(&user) {
        return Err(missing_permission());
    }
    Ok(Json(
        db.fetch_tournament_log(id, options.before.as_deref(), options.limit.unwrap_or(PAGE * 2).clamp(1, PAGE * 2))
            .await?,
    ))
}

/// The server's tournament settings, checked (`PATCH /servers/<id>`)
pub async fn check_server_settings(
    db: &Database,
    server: &Server,
    settings: &v0::ServerTournaments,
) -> Result<()> {
    check_channel(
        server,
        &settings.announce_channel,
        "tournaments.announce_channel",
    )?;
    check_role(
        server,
        &settings.participant_role,
        "tournaments.participant_role",
    )?;
    check_role(server, &settings.champion_role, "tournaments.champion_role")?;
    if settings.referees.len() > 20 {
        return Err(invalid("tournaments.referees", "too_many"));
    }
    check_members(db, &server.id, &settings.referees, "tournaments.referees").await
}
