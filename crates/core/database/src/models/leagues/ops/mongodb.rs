use futures::StreamExt;
use iso8601_timestamp::Timestamp;
use mongodb::options::{FindOptions, ReplaceOptions};
use revolt_models::v0::{LeaguePrizeHook, LeagueResult, LeagueRow, LeagueSeason};
use revolt_result::Result;

use crate::MongoDb;

use super::AbstractLeagues;

static SEASONS: &str = "league_seasons";
static RESULTS: &str = "league_results";

impl MongoDb {
    async fn find_league<T>(
        &self,
        col: &'static str,
        filter: bson::Document,
        sort: Option<bson::Document>,
    ) -> Result<Vec<T>>
    where
        T: serde::de::DeserializeOwned + Send + Sync + Unpin,
    {
        let options = FindOptions::builder().sort(sort).build();
        let mut cursor = self
            .col::<T>(col)
            .find(filter)
            .with_options(options)
            .await
            .map_err(|_| create_database_error!("find", col))?;
        let mut found = vec![];
        while let Some(item) = cursor.next().await {
            found.push(item.map_err(|_| create_database_error!("find", col))?);
        }
        Ok(found)
    }
}

#[async_trait]
impl AbstractLeagues for MongoDb {
    async fn insert_league_season(&self, season: &LeagueSeason) -> Result<()> {
        self.col::<LeagueSeason>(SEASONS)
            .insert_one(season)
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("insert_one", SEASONS))
    }

    async fn fetch_league_season(&self, id: &str) -> Result<LeagueSeason> {
        self.col::<LeagueSeason>(SEASONS)
            .find_one(doc! { "_id": id })
            .await
            .map_err(|_| create_database_error!("find_one", SEASONS))?
            .ok_or_else(|| create_error!(NotFound))
    }

    async fn fetch_league_seasons(
        &self,
        game: Option<&str>,
        region: Option<&str>,
    ) -> Result<Vec<LeagueSeason>> {
        let mut filter = doc! {};
        if let Some(game) = game {
            filter.insert("game.id", game);
        }
        if let Some(region) = region {
            filter.insert("region", region);
        }
        self.find_league(
            SEASONS,
            filter,
            Some(doc! { "starts_at": -1_i32, "_id": 1_i32 }),
        )
        .await
    }

    async fn save_league_season(&self, season: &LeagueSeason) -> Result<()> {
        let mut document = bson::to_document(season)
            .map_err(|_| create_database_error!("to_document", SEASONS))?;
        // the close is written by `close_league_season` only
        for key in ["_id", "closed_at", "final_table", "prize_hooks"] {
            document.remove(key);
        }
        self.col::<LeagueSeason>(SEASONS)
            .update_one(doc! { "_id": &season.id }, doc! { "$set": document })
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("update_one", SEASONS))
    }

    async fn close_league_season(
        &self,
        id: &str,
        at: Timestamp,
        table: &[LeagueRow],
        hooks: &[LeaguePrizeHook],
    ) -> Result<bool> {
        let set = doc! {
            "closed_at": bson::to_bson(&at).map_err(|_| create_database_error!("to_bson", SEASONS))?,
            "final_table": bson::to_bson(table).map_err(|_| create_database_error!("to_bson", SEASONS))?,
            "prize_hooks": bson::to_bson(hooks).map_err(|_| create_database_error!("to_bson", SEASONS))?,
        };
        self.col::<LeagueSeason>(SEASONS)
            .update_one(
                doc! { "_id": id, "closed_at": { "$exists": false } },
                doc! { "$set": set },
            )
            .await
            .map(|result| result.modified_count == 1)
            .map_err(|_| create_database_error!("update_one", SEASONS))
    }

    async fn delete_league_season(&self, id: &str) -> Result<()> {
        self.col::<LeagueSeason>(SEASONS)
            .delete_one(doc! { "_id": id })
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("delete_one", SEASONS))
    }

    async fn save_league_result(&self, result: &LeagueResult) -> Result<()> {
        self.col::<LeagueResult>(RESULTS)
            .replace_one(doc! { "_id": &result.id }, result)
            .with_options(ReplaceOptions::builder().upsert(true).build())
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("replace_one", RESULTS))
    }

    async fn fetch_league_results(&self, season: &str) -> Result<Vec<LeagueResult>> {
        self.find_league(RESULTS, doc! { "season": season }, None)
            .await
    }

    async fn fetch_team_league_results(&self, team: &str) -> Result<Vec<LeagueResult>> {
        self.find_league(RESULTS, doc! { "team": team }, None).await
    }
}
