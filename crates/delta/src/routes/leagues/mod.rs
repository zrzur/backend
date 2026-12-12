//! Leagues (proposal 0030): seasons of one game in one region, where Zrzur
//! teams earn ranking points from their places in finished public
//! tournaments. Reading is open to anyone signed in; staff open, change and
//! close seasons (`/staff/leagues`). Prizes are placeholders: nothing pays.

use revolt_database::{
    Database, User, league_badges, league_season_view, league_table, leagues_on,
};
use revolt_models::v0;
use revolt_result::{Result, create_error};
use revolt_rocket_okapi::revolt_okapi::openapi3::OpenApi;
use rocket::{Route, State, serde::json::Json};

pub fn routes() -> (Vec<Route>, OpenApi) {
    openapi_get_routes_spec![list, table, team]
}

/// Leagues (and teams) are on for this instance
pub(crate) async fn leagues_enabled() -> Result<()> {
    if leagues_on().await {
        Ok(())
    } else {
        Err(create_error!(LeaguesDisabled))
    }
}

/// # List Seasons
///
/// Seasons, newest first. `game` (catalogue id), `region` (as on
/// tournaments) and `state` (`Upcoming`, `Active`, `Closed`) narrow the
/// list. A season whose end has passed is closed (its table frozen) first.
#[openapi(tag = "Leagues")]
#[get("/?<game>&<region>&<state>")]
pub async fn list(
    db: &State<Database>,
    _user: User,
    game: Option<String>,
    region: Option<String>,
    state: Option<String>,
) -> Result<Json<Vec<v0::LeagueSeasonView>>> {
    leagues_enabled().await?;
    let seasons = db
        .fetch_league_seasons(game.as_deref(), region.as_deref())
        .await?;
    let mut views = vec![];
    for season in seasons.into_iter().take(200) {
        let view = league_season_view(db, season).await?;
        if state
            .as_deref()
            .is_none_or(|state| format!("{:?}", view.state) == state)
        {
            views.push(view);
        }
    }
    Ok(Json(views))
}

/// # Fetch League Table
///
/// A season and a page of its table (`limit` 1–100, default 50). Teams that
/// were disbanded are left out; tied teams share a rank.
#[openapi(tag = "Leagues")]
#[get("/<season>?<limit>&<offset>")]
pub async fn table(
    db: &State<Database>,
    _user: User,
    season: &str,
    limit: Option<u32>,
    offset: Option<u32>,
) -> Result<Json<v0::LeagueTable>> {
    leagues_enabled().await?;
    let season = league_season_view(db, db.fetch_league_season(season).await?).await?;
    let rows = league_table(db, &season.season).await?;
    let total = rows.len() as u32;
    let limit = limit.unwrap_or(50).clamp(1, 100) as usize;
    let offset = offset.unwrap_or(0) as usize;
    Ok(Json(v0::LeagueTable {
        season,
        rows: rows.into_iter().skip(offset).take(limit).collect(),
        total,
    }))
}

/// # Fetch League Team
///
/// One team in a season: its row (if it has points) and every result, with
/// whether it counts.
#[openapi(tag = "Leagues")]
#[get("/<season>/teams/<team>")]
pub async fn team(
    db: &State<Database>,
    _user: User,
    season: &str,
    team: &str,
) -> Result<Json<v0::LeagueTeamDetail>> {
    leagues_enabled().await?;
    let season = league_season_view(db, db.fetch_league_season(season).await?).await?;
    let rows = league_table(db, &season.season).await?;
    let row = rows.into_iter().find(|row| row.team.id == team);
    let results: Vec<v0::LeagueResult> = db
        .fetch_team_league_results(team)
        .await?
        .into_iter()
        .filter(|r| r.season == season.season.id)
        .collect();
    let refs: Vec<&v0::LeagueResult> = results.iter().collect();
    let counted = revolt_database::rank::counted(&season.season, &refs);
    let mut results: Vec<v0::LeagueTeamResult> = results
        .iter()
        .map(|result| v0::LeagueTeamResult {
            counted: counted.contains(&result.id),
            result: result.clone(),
        })
        .collect();
    results.sort_by(|a, b| b.result.at.cmp(&a.result.at));
    Ok(Json(v0::LeagueTeamDetail {
        season,
        row,
        results,
    }))
}

/// # Fetch Team Leagues
///
/// The league marks of a team: its place in each active season it has
/// points in, and its top-3 finishes of closed seasons.
#[openapi(tag = "Leagues")]
#[get("/<target>/leagues")]
pub async fn team_badges(
    db: &State<Database>,
    _user: User,
    target: &str,
) -> Result<Json<Vec<v0::LeagueBadge>>> {
    leagues_enabled().await?;
    db.fetch_team(target).await?;
    Ok(Json(league_badges(db, target).await?))
}
