//! League seasons (proposal 0030) in the admin console: open, change, close
//! early or delete a season (`platform.operations.manage`). Every change
//! needs a reason and is written to the platform audit log first. Prize
//! lines are placeholders: closing a season notes who they would go to and
//! pays nothing.

use iso8601_timestamp::{Duration, Timestamp};
use revolt_database::{Database, StaffPermission, close_league_if_due, league_season_view, rank};
use revolt_models::v0;
use revolt_result::{Result, ValidationProblem, create_error, failed_validation};
use rocket::{State, serde::json::Json};
use serde::Serialize;

use super::form::{may, Form};
use super::audited::audited;
use super::{StaffContext, reason};
use crate::routes::leagues::leagues_enabled;
use crate::util::games;

#[derive(Serialize)]
pub struct LeagueDeleted {
    pub id: String,
    pub deleted: bool,
}

fn problem(field: &str, rule: &str) -> revolt_result::Error {
    failed_validation(vec![ValidationProblem::new(field, rule)])
}

fn check_name(name: &str) -> Result<String> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 48 {
        return Err(failed_validation(vec![ValidationProblem::length(
            "name", 1, 48,
        )]));
    }
    Ok(name.to_string())
}

/// The numbers of a season make sense
fn check_rules(season: &v0::LeagueSeason) -> Result<()> {
    let p = &season.points;
    if p.first > 1000
        || p.first < p.second
        || p.second < p.top4
        || p.top4 < p.top8
        || p.top8 < p.played
    {
        return Err(problem("points", "order"));
    }
    if !(1..=20).contains(&season.best_results) {
        return Err(problem("best_results", "range"));
    }
    if !(1..=20).contains(&season.per_server) {
        return Err(problem("per_server", "range"));
    }
    if !(2..=256).contains(&season.min_entries) {
        return Err(problem("min_entries", "range"));
    }
    if season.prizes.len() > 10 {
        return Err(failed_validation(vec![ValidationProblem::count(
            "prizes", 10,
        )]));
    }
    for prize in &season.prizes {
        if prize.from == 0 || prize.to < prize.from || prize.to > 1000 {
            return Err(problem("prizes", "places"));
        }
        if prize
            .note
            .as_ref()
            .is_some_and(|note| note.chars().count() > 100)
        {
            return Err(problem("prizes", "note"));
        }
    }
    Ok(())
}

/// A season lasts 7 to 365 days
fn check_length(starts_at: Timestamp, ends_at: Timestamp) -> Result<()> {
    if ends_at < starts_at + Duration::days(7) || ends_at > starts_at + Duration::days(365) {
        return Err(problem("ends_at", "length"));
    }
    Ok(())
}

/// Seasons of one game and region do not overlap
async fn check_overlap(db: &Database, season: &v0::LeagueSeason) -> Result<()> {
    let region = format!("{:?}", season.region);
    let others = db
        .fetch_league_seasons(Some(&season.game.id), Some(&region))
        .await?;
    if others.iter().any(|other| {
        other.id != season.id
            && other
                .closed_at
                .is_none_or(|closed| closed > season.starts_at)
            && other.starts_at < season.ends_at
            && season.starts_at < other.ends_at
    }) {
        return Err(problem("starts_at", "overlap"));
    }
    Ok(())
}

/// # Open a season
#[post("/leagues", data = "<data>")]
pub async fn create(
    db: &State<Database>,
    staff: StaffContext,
    data: Form<v0::DataCreateLeagueSeason, may::Operations>,
) -> Result<Json<v0::LeagueSeasonView>> {
    leagues_enabled().await?;
    staff.require(db, StaffPermission::OperationsManage).await?;
    let data = data.into_inner();
    let why = reason(&data.reason)?;
    let name = check_name(&data.name)?;
    if !(data.game.starts_with("igdb:") || data.game.starts_with("steam:")) {
        return Err(create_error!(GameNotFound));
    }
    let game = games::get(&data.game).await?;
    let now = Timestamp::now_utc();
    if data.starts_at < now - Duration::days(1) {
        return Err(problem("starts_at", "past"));
    }
    check_length(data.starts_at, data.ends_at)?;

    let defaults = &revolt_config::config().await.features.leagues;
    let mut record = staff.record(
        "staff.league.create",
        Some(StaffPermission::OperationsManage),
    );
    let season = v0::LeagueSeason {
        id: ulid::Ulid::new().to_string(),
        name,
        game: v0::LeagueGame {
            id: game.id,
            name: game.name,
            cover: game.cover,
        },
        region: data.region,
        starts_at: data.starts_at,
        ends_at: data.ends_at,
        points: data.points.unwrap_or(v0::LeaguePoints {
            first: defaults.points_first,
            second: defaults.points_second,
            top4: defaults.points_top4,
            top8: defaults.points_top8,
            played: defaults.points_played,
        }),
        best_results: data.best_results.unwrap_or(defaults.best_results),
        per_server: data.per_server.unwrap_or(defaults.per_server),
        min_entries: data.min_entries.unwrap_or(defaults.min_entries),
        prizes: data.prizes.unwrap_or_default(),
        closed_at: None,
        final_table: None,
        prize_hooks: None,
        created_by: record.actor_id.clone(),
        created_at: now,
        updated_at: now,
    };
    check_rules(&season)?;
    check_overlap(db, &season).await?;

    record.target_kind = Some("league".to_string());
    record.target_id = Some(season.id.clone());
    record.reason = Some(why);
    record.summary = Some(format!(
        "open {:?} ({}, {:?})",
        season.name, season.game.id, season.region
    ));
    audited(db, record, async { db.insert_league_season(&season).await }).await?;
    Ok(Json(league_season_view(db, season).await?))
}

/// # Change a season
///
/// Before it starts: everything. Once it has started: the name and the end
/// (still in the future). A closed season does not change.
#[patch("/leagues/<id>", data = "<data>")]
pub async fn edit(
    db: &State<Database>,
    staff: StaffContext,
    id: &str,
    data: Form<v0::DataEditLeagueSeason, may::Operations>,
) -> Result<Json<v0::LeagueSeasonView>> {
    leagues_enabled().await?;
    staff.require(db, StaffPermission::OperationsManage).await?;
    let data = data.into_inner();
    let why = reason(&data.reason)?;
    let before = close_league_if_due(db, db.fetch_league_season(id).await?, false).await?;
    let now = Timestamp::now_utc();
    let state = rank::season_state(&before, now);
    if state == v0::LeagueState::Closed {
        return Err(create_error!(InvalidOperation));
    }
    let started = state == v0::LeagueState::Active;
    if started
        && (data.starts_at.is_some()
            || data.points.is_some()
            || data.best_results.is_some()
            || data.per_server.is_some()
            || data.min_entries.is_some()
            || data.prizes.is_some())
    {
        return Err(problem("season", "started"));
    }

    let mut season = before.clone();
    if let Some(name) = &data.name {
        season.name = check_name(name)?;
    }
    if let Some(starts_at) = data.starts_at {
        if starts_at < now - Duration::days(1) {
            return Err(problem("starts_at", "past"));
        }
        season.starts_at = starts_at;
    }
    if let Some(ends_at) = data.ends_at {
        if ends_at <= now {
            return Err(problem("ends_at", "past"));
        }
        season.ends_at = ends_at;
    }
    season.points = data.points.unwrap_or(season.points);
    season.best_results = data.best_results.unwrap_or(season.best_results);
    season.per_server = data.per_server.unwrap_or(season.per_server);
    season.min_entries = data.min_entries.unwrap_or(season.min_entries);
    if let Some(prizes) = data.prizes {
        season.prizes = prizes;
    }
    check_length(season.starts_at, season.ends_at)?;
    check_rules(&season)?;
    check_overlap(db, &season).await?;
    season.updated_at = now;

    let mut record = staff.record("staff.league.edit", Some(StaffPermission::OperationsManage));
    record.target_kind = Some("league".to_string());
    record.target_id = Some(season.id.clone());
    record.reason = Some(why);
    record.summary = Some(format!("edit {:?}", season.name));
    audited(db, record, async { db.save_league_season(&season).await }).await?;
    Ok(Json(league_season_view(db, season).await?))
}

/// # Close a season now
///
/// Freezes the table and notes the prize lines (nothing is paid). Only a
/// season that has started.
#[post("/leagues/<id>/close", data = "<data>")]
pub async fn close(
    db: &State<Database>,
    staff: StaffContext,
    id: &str,
    data: Form<super::DataReason, may::Operations>,
) -> Result<Json<v0::LeagueSeasonView>> {
    leagues_enabled().await?;
    staff.require(db, StaffPermission::OperationsManage).await?;
    let why = reason(&data.reason)?;
    let season = db.fetch_league_season(id).await?;
    if season.closed_at.is_some() || Timestamp::now_utc() < season.starts_at {
        return Err(create_error!(InvalidOperation));
    }
    let mut record = staff.record(
        "staff.league.close",
        Some(StaffPermission::OperationsManage),
    );
    record.target_kind = Some("league".to_string());
    record.target_id = Some(season.id.clone());
    record.reason = Some(why);
    record.summary = Some(format!("close {:?}", season.name));
    let season = audited(db, record, async {
        close_league_if_due(db, season, true).await
    })
    .await?;
    Ok(Json(league_season_view(db, season).await?))
}

/// # Delete a season
///
/// Only while no team has points in it.
#[delete("/leagues/<id>", data = "<data>")]
pub async fn delete(
    db: &State<Database>,
    staff: StaffContext,
    id: &str,
    data: Form<super::DataReason, may::Operations>,
) -> Result<Json<LeagueDeleted>> {
    leagues_enabled().await?;
    staff.require(db, StaffPermission::OperationsManage).await?;
    let why = reason(&data.reason)?;
    let season = db.fetch_league_season(id).await?;
    if !db.fetch_league_results(&season.id).await?.is_empty() {
        return Err(problem("season", "has_points"));
    }
    let mut record = staff.record(
        "staff.league.delete",
        Some(StaffPermission::OperationsManage),
    );
    record.target_kind = Some("league".to_string());
    record.target_id = Some(season.id.clone());
    record.reason = Some(why);
    record.summary = Some(format!("delete {:?}", season.name));
    audited(db, record, async {
        db.delete_league_season(&season.id).await
    })
    .await?;
    Ok(Json(LeagueDeleted {
        id: season.id,
        deleted: true,
    }))
}
