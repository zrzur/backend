//! Tournaments on Discover: public tournaments of servers that have
//! tournaments on, and the summary line (starting today in UTC, open for
//! registration, live now). Public: no session is needed.

use iso8601_timestamp::{Duration, Timestamp};
use revolt_database::{
    server_limits, tournaments_feature_on, tournaments_on, Database, PublicTournamentQuery, User,
};
use revolt_models::v0::{self, TournamentParticipantStatus, TournamentRegion, TournamentStatus};
use revolt_result::{create_error, Result};
use rocket::{serde::json::Json, State};

const PAGE: usize = 50;

fn bad(field: &str) -> revolt_result::Error {
    revolt_database::invalid(field, "unknown")
}

/// The public bracket page may sit in caches this long: a shared link is
/// opened by many at once and should not load the servers each time
pub const PUBLIC_CACHE_CONTROL: &str = "public, max-age=60";

/// The public bracket page with `Cache-Control: public, max-age=60`
pub struct PublicPage(pub v0::PublicTournament);

impl<'r> rocket::response::Responder<'r, 'static> for PublicPage {
    fn respond_to(self, req: &'r rocket::Request<'_>) -> rocket::response::Result<'static> {
        rocket::Response::build_from(rocket::response::Responder::respond_to(Json(self.0), req)?)
            .raw_header("Cache-Control", PUBLIC_CACHE_CONTROL)
            .ok()
    }
}

impl revolt_rocket_okapi::response::OpenApiResponderInner for PublicPage {
    fn responses(
        r#gen: &mut revolt_rocket_okapi::r#gen::OpenApiGenerator,
    ) -> std::result::Result<
        revolt_rocket_okapi::revolt_okapi::openapi3::Responses,
        revolt_rocket_okapi::OpenApiError,
    > {
        <Json<v0::PublicTournament> as revolt_rocket_okapi::response::OpenApiResponderInner>::responses(r#gen)
    }
}

/// What is for the server's members stays there: no account ids, channels,
/// roles or registration questions on a public page or card
fn strip_private(tournament: &mut v0::Tournament) {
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

/// # List Discover tournaments
///
/// Public tournaments, soonest start first; featured ones (the server's
/// level includes it) lead each page. `next` continues after the page in
/// start order.
#[openapi(tag = "Discover")]
#[get("/tournaments?<options..>")]
pub async fn list_tournaments(
    db: &State<Database>,
    user: Option<User>,
    options: v0::OptionsDiscoverTournaments,
) -> Result<Json<v0::DiscoverTournamentPage>> {
    if !tournaments_feature_on().await {
        return Err(create_error!(TournamentsDisabled));
    }
    let statuses = match &options.status {
        Some(text) => match TournamentStatus::parse(text) {
            Some(
                status @ (TournamentStatus::Registration
                | TournamentStatus::CheckIn
                | TournamentStatus::Running
                | TournamentStatus::Finished),
            ) => vec![status],
            _ => return Err(bad("status")),
        },
        None => vec![
            TournamentStatus::Registration,
            TournamentStatus::CheckIn,
            TournamentStatus::Running,
        ],
    };
    let region = match &options.region {
        Some(text) => Some(TournamentRegion::parse(text).ok_or_else(|| bad("region"))?),
        None => None,
    };
    let game = options
        .game
        .as_ref()
        .map(|g| g.trim().chars().take(48).collect::<String>())
        .filter(|g| !g.is_empty());
    let after = match &options.after {
        Some(id) => {
            let found = db.fetch_tournament(id).await.map_err(|_| bad("after"))?;
            Some((found.starts_at, found.id))
        }
        None => None,
    };
    let mature = match &user {
        Some(user) => revolt_database::util::age::may_open_mature(db, user)
            .await
            .unwrap_or(false),
        None => false,
    };
    let page = options
        .limit
        .map(|limit| limit.clamp(1, PAGE as i64) as usize)
        .unwrap_or(PAGE);
    let found = db
        .fetch_public_tournaments(&PublicTournamentQuery {
            game,
            region,
            statuses,
            after,
            limit: (page * 2) as i64,
        })
        .await?;
    let fetched = found.len();
    // their servers in one read
    let mut server_ids: Vec<String> = found.iter().map(|t| t.server.clone()).collect();
    server_ids.sort();
    server_ids.dedup();
    let servers: std::collections::HashMap<String, revolt_database::Server> = db
        .fetch_servers(&server_ids)
        .await?
        .into_iter()
        .map(|s| (s.id.clone(), s))
        .collect();
    // which of them have a match in play now (LIVE only then)
    let playing: std::collections::HashSet<String> = if found
        .iter()
        .any(|t| t.status == TournamentStatus::Running)
    {
        db.fetch_tournament_ids_in_play().await?.into_iter().collect()
    } else {
        Default::default()
    };
    let mut cards = vec![];
    // the last tournament looked at, in start order: the next page starts
    // after it whatever was shown
    let mut last: Option<String> = None;
    let mut full = false;
    for tournament in found {
        if cards.len() >= page {
            full = true;
            break;
        }
        last = Some(tournament.id.clone());
        let Some(server) = servers.get(&tournament.server) else {
            continue;
        };
        if !tournaments_on(server) || (server.nsfw && !mature) {
            continue;
        }
        let featured = server_limits(server).await.1.flag("tournament_featured");
        let registered = db
            .count_tournament_participants(
                &tournament.id,
                &[
                    TournamentParticipantStatus::Registered,
                    TournamentParticipantStatus::CheckedIn,
                ],
            )
            .await? as u32;
        let mut tournament = tournament;
        strip_private(&mut tournament);
        revolt_database::present_tournament(
            &mut tournament,
            &revolt_database::util::activity::Hosts::from_config().await,
        );
        let in_play = playing.contains(&tournament.id);
        cards.push(v0::DiscoverTournament {
            in_play,
            tournament,
            server_name: server.name.clone(),
            server_icon: server.icon.clone().map(Into::into),
            registered,
            featured,
        });
    }
    // stable: featured first, the order by start stays within each part
    cards.sort_by_key(|card| !card.featured);
    let more = full || fetched >= page * 2;
    Ok(Json(v0::DiscoverTournamentPage {
        tournaments: cards,
        next: if more { last } else { None },
    }))
}

/// # Discover tournaments summary
///
/// How many public tournaments are still to start today (UTC), are open
/// for registration and are being played now.
#[openapi(tag = "Discover")]
#[get("/tournaments/summary")]
pub async fn tournaments_summary(
    db: &State<Database>,
) -> Result<Json<v0::DiscoverTournamentSummary>> {
    if !tournaments_feature_on().await {
        return Err(create_error!(TournamentsDisabled));
    }
    let (from, to) = today_utc(Timestamp::now_utc());
    Ok(Json(v0::DiscoverTournamentSummary {
        // still to start today: one already running or over is not
        // "starting" any more (an early start moves `starts_at` to today)
        starting_today: db
            .count_public_tournaments(
                &[TournamentStatus::Registration, TournamentStatus::CheckIn],
                Some((from, to)),
            )
            .await? as u32,
        // check-in does not close registration: what still takes entries
        open_registration: db.count_open_registration(Timestamp::now_utc()).await? as u32,
        // LIVE means a match in play, not only the Running status
        live_now: db.count_public_tournaments_in_play().await? as u32,
    }))
}

/// A public tournament anyone may look at: listed, past its draft, its
/// server with tournaments on (and not age-restricted for this viewer)
async fn public_one(
    db: &Database,
    user: &Option<User>,
    id: &str,
) -> Result<(v0::Tournament, revolt_database::Server)> {
    if !tournaments_feature_on().await {
        return Err(create_error!(TournamentsDisabled));
    }
    let tournament = db
        .fetch_tournament(id)
        .await
        .map_err(|_| create_error!(NotFound))?;
    if !tournament.public || tournament.status == TournamentStatus::Draft {
        return Err(create_error!(NotFound));
    }
    let server = db
        .fetch_server(&tournament.server)
        .await
        .map_err(|_| create_error!(NotFound))?;
    let mature = match user {
        Some(user) => revolt_database::util::age::may_open_mature(db, user)
            .await
            .unwrap_or(false),
        None => false,
    };
    if !tournaments_on(&server) || (server.nsfw && !mature) {
        return Err(create_error!(NotFound));
    }
    Ok((tournament, server))
}

/// # Public bracket
///
/// The read-only bracket page of a public tournament, for sharing: no
/// session needed. Entries show by name only; reports, evidence and match
/// rooms stay out.
#[openapi(tag = "Discover")]
#[get("/tournaments/<id>")]
pub async fn public_bracket(
    db: &State<Database>,
    user: Option<User>,
    id: &str,
) -> Result<PublicPage> {
    let (mut tournament, server) = public_one(db, &user, id).await?;
    let mut matches = db.fetch_tournament_matches(id).await?;
    let participants = revolt_database::all_participants(db, id).await?;
    let standings = revolt_database::tournament_standings(&tournament, &matches, &participants);
    for m in &mut matches {
        m.reports = Default::default();
        m.text_channel = None;
        m.voice_channel = None;
        m.proposal = None;
    }
    strip_private(&mut tournament);
    revolt_database::present_tournament(
        &mut tournament,
        &revolt_database::util::activity::Hosts::from_config().await,
    );
    // the waitlist is a count, not entries: "5 of 4" would mislead
    let waitlisted = participants
        .iter()
        .filter(|p| p.status == TournamentParticipantStatus::Waitlisted)
        .count() as u32;
    let entries = participants
        .into_iter()
        .filter(|p| {
            !matches!(
                p.status,
                TournamentParticipantStatus::Pending
                    | TournamentParticipantStatus::Withdrawn
                    | TournamentParticipantStatus::Waitlisted
            )
        })
        .map(|p| v0::PublicTournamentEntry {
            id: p.id,
            name: p.name,
            status: p.status,
            seed: p.seed,
            group: p.group,
        })
        .collect();
    Ok(PublicPage(v0::PublicTournament {
        tournament,
        server_name: server.name.clone(),
        server_icon: server.icon.clone().map(Into::into),
        entries,
        waitlisted,
        matches,
        standings,
    }))
}

/// # Public tournament calendar
///
/// The tournament as an iCalendar file, for a public tournament.
#[openapi(skip)]
#[get("/tournaments/<id>/calendar.ics")]
pub async fn public_calendar(
    db: &State<Database>,
    user: Option<User>,
    id: &str,
) -> Result<(rocket::http::ContentType, String)> {
    use revolt_database::calendar::{calendar, tournament_event};
    let (tournament, _) = public_one(db, &user, id).await?;
    let link = format!(
        "{}/t/{}",
        revolt_config::config().await.hosts.app,
        tournament.id
    );
    Ok((
        rocket::http::ContentType::new("text", "calendar").with_params(("charset", "utf-8")),
        calendar(
            &[tournament_event(&tournament, &link)],
            Timestamp::now_utc(),
        ),
    ))
}

/// Midnight to midnight (UTC) of the day `now` is in
pub fn today_utc(now: Timestamp) -> (Timestamp, Timestamp) {
    let seconds = revolt_database::unix_seconds(now);
    let start = seconds - seconds.rem_euclid(86_400);
    let from = revolt_database::from_unix_seconds(start);
    (from, from + Duration::days(1))
}
