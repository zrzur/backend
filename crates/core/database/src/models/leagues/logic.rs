//! Leagues (proposal 0030): points when a tournament finishes, tables,
//! closing seasons, the badges of a team

use std::collections::{HashMap, HashSet};

use iso8601_timestamp::Timestamp;
use revolt_config::config;
use revolt_models::v0::{
    LeagueBadge, LeaguePrizeHook, LeaguePrizeStatus, LeagueResult, LeagueRow, LeagueSeason,
    LeagueSeasonView, LeagueState, LeagueTeam, Tournament, TournamentMatch, TournamentParticipant,
    TournamentParticipantStatus,
};
use revolt_result::Result;

use super::rank;
use crate::Database;

/// Leagues need teams too
pub async fn leagues_on() -> bool {
    let config = config().await;
    config.features.leagues.enabled && config.features.teams.enabled
}

/// A season with its state; a season whose end has passed is closed first
pub async fn league_season_view(db: &Database, season: LeagueSeason) -> Result<LeagueSeasonView> {
    let season = close_league_if_due(db, season, false).await?;
    let state = rank::season_state(&season, Timestamp::now_utc());
    Ok(LeagueSeasonView { season, state })
}

/// Close a season whose end has passed (or now, with `force`): its table is
/// frozen and the prize lines are noted. Nothing is paid. Only the first
/// close writes; others read what it wrote.
pub async fn close_league_if_due(
    db: &Database,
    season: LeagueSeason,
    force: bool,
) -> Result<LeagueSeason> {
    if season.closed_at.is_some() {
        return Ok(season);
    }
    let now = Timestamp::now_utc();
    if !force && now < season.ends_at {
        return Ok(season);
    }
    let rows = league_table(db, &season).await?;
    let hooks: Vec<LeaguePrizeHook> = rows
        .iter()
        .filter_map(|row| {
            let prize = season
                .prizes
                .iter()
                .find(|p| p.from <= row.rank && row.rank <= p.to)?;
            Some(LeaguePrizeHook {
                team: row.team.id.clone(),
                place: row.rank,
                wings: prize.wings,
                status: LeaguePrizeStatus::NotAwarded,
            })
        })
        .collect();
    db.close_league_season(&season.id, now, &rows, &hooks)
        .await?;
    db.fetch_league_season(&season.id).await
}

/// The table of a season: frozen once closed, otherwise from its results
pub async fn league_table(db: &Database, season: &LeagueSeason) -> Result<Vec<LeagueRow>> {
    if let Some(table) = &season.final_table {
        return Ok(table.clone());
    }
    let results = db.fetch_league_results(&season.id).await?;
    let teams = league_teams(db, results.iter().map(|r| r.team.as_str())).await;
    Ok(rank::table(season, &results, &teams))
}

/// The teams of these ids that still exist
pub async fn league_teams<'a>(
    db: &Database,
    ids: impl Iterator<Item = &'a str>,
) -> HashMap<String, LeagueTeam> {
    let mut teams = HashMap::new();
    let ids: HashSet<&str> = ids.collect();
    for id in ids {
        if let Ok(team) = db.fetch_team(id).await {
            teams.insert(
                team.id.clone(),
                LeagueTeam {
                    id: team.id,
                    name: team.name,
                    tag: team.tag,
                    logo: team.logo.map(Into::into),
                    crest: team.crest,
                },
            );
        }
    }
    teams
}

/// A tournament reached Finished: every team that played gets points in
/// every open season of the tournament's game and region whose dates hold
/// its end. Runs once (from the step to Finished); a second run writes the
/// same rows. A failure is logged and never undoes the finish.
pub async fn award_league_points(
    db: &Database,
    tournament: &Tournament,
    entries: &[TournamentParticipant],
    matches: &[TournamentMatch],
) {
    if !leagues_on().await || !tournament.public {
        return;
    }
    let (Some(game), Some(ended)) = (&tournament.game_ref, tournament.ended_at) else {
        return;
    };
    let mut played: Vec<&TournamentParticipant> = entries
        .iter()
        .filter(|p| p.seed.is_some())
        .filter(|p| {
            !matches!(
                p.status,
                TournamentParticipantStatus::Disqualified | TournamentParticipantStatus::Withdrawn
            )
        })
        .collect();
    played.sort_by_key(|p| p.seed.unwrap_or(u32::MAX));
    let teams: Vec<&&TournamentParticipant> = played.iter().filter(|p| p.team.is_some()).collect();
    let count = teams.len() as u32;
    if count == 0 {
        return;
    }

    let seasons = match db.fetch_league_seasons(Some(&game.id), None).await {
        Ok(seasons) => seasons,
        Err(error) => {
            log::warn!("league seasons for {}: {error:?}", tournament.id);
            return;
        }
    };
    let seasons: Vec<LeagueSeason> = seasons
        .into_iter()
        .filter(|s| s.closed_at.is_none())
        .filter(|s| s.starts_at <= ended && ended < s.ends_at)
        .filter(|s| rank::region_counts(&s.region, &tournament.region))
        .filter(|s| count >= s.min_entries)
        .collect();
    if seasons.is_empty() {
        return;
    }

    let ids: Vec<String> = played.iter().map(|p| p.id.clone()).collect();
    let places = rank::placements(
        &tournament.format,
        tournament.champion.as_deref(),
        &ids,
        matches,
    );
    let full_entries = config().await.features.leagues.full_points_entries;
    for season in &seasons {
        for entry in &teams {
            let Some(team) = &entry.team else { continue };
            let placement = places.get(&entry.id).copied().unwrap_or(ids.len() as u32);
            let result = LeagueResult {
                id: format!("{}:{}:{team}", season.id, tournament.id),
                season: season.id.clone(),
                team: team.clone(),
                tournament: tournament.id.clone(),
                tournament_name: tournament.name.clone(),
                server: tournament.server.clone(),
                placement,
                entries: count,
                points: rank::points_for(placement, count, &season.points, full_entries),
                at: ended,
            };
            if let Err(error) = db.save_league_result(&result).await {
                log::warn!("league points of {team} for {}: {error:?}", tournament.id);
            }
        }
    }
}

/// The league marks of a team: its rank in each active season it has
/// points in, and its top-3 finishes in closed seasons
pub async fn league_badges(db: &Database, team: &str) -> Result<Vec<LeagueBadge>> {
    let results = db.fetch_team_league_results(team).await?;
    let seasons: HashSet<&str> = results.iter().map(|r| r.season.as_str()).collect();
    let mut badges = vec![];
    for id in seasons {
        let Ok(season) = db.fetch_league_season(id).await else {
            continue;
        };
        let view = league_season_view(db, season).await?;
        let rows = league_table(db, &view.season).await?;
        let Some(row) = rows.iter().find(|row| row.team.id == team) else {
            continue;
        };
        if view.state == LeagueState::Closed && row.rank > 3 {
            continue;
        }
        badges.push(LeagueBadge {
            season: view.season.id.clone(),
            name: view.season.name.clone(),
            game: view.season.game.clone(),
            region: view.season.region,
            state: view.state,
            rank: row.rank,
            points: row.points,
        });
    }
    // active first, then the best rank, then the newest
    badges.sort_by(|a, b| {
        (a.state != LeagueState::Active)
            .cmp(&(b.state != LeagueState::Active))
            .then(a.rank.cmp(&b.rank))
            .then(b.season.cmp(&a.season))
    });
    Ok(badges)
}
