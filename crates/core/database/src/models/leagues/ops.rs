use iso8601_timestamp::Timestamp;
use revolt_models::v0::{LeaguePrizeHook, LeagueResult, LeagueRow, LeagueSeason};
use revolt_result::Result;

#[cfg(feature = "mongodb")]
mod mongodb;
mod reference;

#[async_trait]
pub trait AbstractLeagues: Sync + Send {
    async fn insert_league_season(&self, season: &LeagueSeason) -> Result<()>;

    async fn fetch_league_season(&self, id: &str) -> Result<LeagueSeason>;

    /// Seasons, newest start first; `game` and `region` narrow the list
    async fn fetch_league_seasons(
        &self,
        game: Option<&str>,
        region: Option<&str>,
    ) -> Result<Vec<LeagueSeason>>;

    /// Write a changed season (not its close)
    async fn save_league_season(&self, season: &LeagueSeason) -> Result<()>;

    /// Close a season once: returns whether this call closed it
    async fn close_league_season(
        &self,
        id: &str,
        at: Timestamp,
        table: &[LeagueRow],
        hooks: &[LeaguePrizeHook],
    ) -> Result<bool>;

    async fn delete_league_season(&self, id: &str) -> Result<()>;

    /// Write a result (a second write of the same id replaces it)
    async fn save_league_result(&self, result: &LeagueResult) -> Result<()>;

    async fn fetch_league_results(&self, season: &str) -> Result<Vec<LeagueResult>>;

    async fn fetch_team_league_results(&self, team: &str) -> Result<Vec<LeagueResult>>;
}
