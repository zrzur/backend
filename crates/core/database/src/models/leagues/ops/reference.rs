use iso8601_timestamp::Timestamp;
use revolt_models::v0::{LeaguePrizeHook, LeagueResult, LeagueRow, LeagueSeason};
use revolt_result::Result;

use crate::ReferenceDb;

use super::AbstractLeagues;

#[async_trait]
impl AbstractLeagues for ReferenceDb {
    async fn insert_league_season(&self, season: &LeagueSeason) -> Result<()> {
        self.league_seasons
            .lock()
            .await
            .insert(season.id.clone(), season.clone());
        Ok(())
    }

    async fn fetch_league_season(&self, id: &str) -> Result<LeagueSeason> {
        self.league_seasons
            .lock()
            .await
            .get(id)
            .cloned()
            .ok_or_else(|| create_error!(NotFound))
    }

    async fn fetch_league_seasons(
        &self,
        game: Option<&str>,
        region: Option<&str>,
    ) -> Result<Vec<LeagueSeason>> {
        let mut list: Vec<LeagueSeason> = self
            .league_seasons
            .lock()
            .await
            .values()
            .filter(|s| game.is_none_or(|game| s.game.id == game))
            .filter(|s| region.is_none_or(|region| format!("{:?}", s.region) == region))
            .cloned()
            .collect();
        list.sort_by(|a, b| b.starts_at.cmp(&a.starts_at).then(a.id.cmp(&b.id)));
        Ok(list)
    }

    async fn save_league_season(&self, season: &LeagueSeason) -> Result<()> {
        let mut seasons = self.league_seasons.lock().await;
        match seasons.get_mut(&season.id) {
            Some(stored) => {
                // the close is written by `close_league_season` only
                let closed = (
                    stored.closed_at,
                    stored.final_table.clone(),
                    stored.prize_hooks.clone(),
                );
                *stored = season.clone();
                (stored.closed_at, stored.final_table, stored.prize_hooks) = closed;
                Ok(())
            }
            None => Err(create_error!(NotFound)),
        }
    }

    async fn close_league_season(
        &self,
        id: &str,
        at: Timestamp,
        table: &[LeagueRow],
        hooks: &[LeaguePrizeHook],
    ) -> Result<bool> {
        let mut seasons = self.league_seasons.lock().await;
        let season = seasons.get_mut(id).ok_or_else(|| create_error!(NotFound))?;
        if season.closed_at.is_some() {
            return Ok(false);
        }
        season.closed_at = Some(at);
        season.final_table = Some(table.to_vec());
        season.prize_hooks = Some(hooks.to_vec());
        Ok(true)
    }

    async fn delete_league_season(&self, id: &str) -> Result<()> {
        self.league_seasons.lock().await.remove(id);
        Ok(())
    }

    async fn save_league_result(&self, result: &LeagueResult) -> Result<()> {
        self.league_results
            .lock()
            .await
            .insert(result.id.clone(), result.clone());
        Ok(())
    }

    async fn fetch_league_results(&self, season: &str) -> Result<Vec<LeagueResult>> {
        Ok(self
            .league_results
            .lock()
            .await
            .values()
            .filter(|r| r.season == season)
            .cloned()
            .collect())
    }

    async fn fetch_team_league_results(&self, team: &str) -> Result<Vec<LeagueResult>> {
        Ok(self
            .league_results
            .lock()
            .await
            .values()
            .filter(|r| r.team == team)
            .cloned()
            .collect())
    }
}
