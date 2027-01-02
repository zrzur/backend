use futures::StreamExt;
use iso8601_timestamp::Timestamp;
use mongodb::options::{FindOptions, ReplaceOptions};
use revolt_result::Result;

use crate::{DiscordMemberRoles, DiscordMove, DiscordRoleMap, MongoDb};

use super::AbstractDiscordMoves;

static MOVES: &str = "discord_moves";
static MAPS: &str = "discord_role_maps";
static MEMBERS: &str = "discord_member_roles";

impl MongoDb {
    async fn find_discord<T>(
        &self,
        col: &'static str,
        filter: mongodb::bson::Document,
        options: Option<FindOptions>,
    ) -> Result<Vec<T>>
    where
        T: serde::de::DeserializeOwned + Send + Sync + Unpin,
    {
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

    async fn replace_discord<T>(&self, col: &'static str, id: &str, item: &T) -> Result<()>
    where
        T: serde::Serialize + Send + Sync,
    {
        self.col::<T>(col)
            .replace_one(doc! { "_id": id }, item)
            .with_options(ReplaceOptions::builder().upsert(true).build())
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("replace_one", col))
    }
}

/// States of a move that is not finished
const OPEN: [&str; 6] = [
    "awaiting_bot",
    "queued",
    "reading",
    "preview_ready",
    "building",
    "announcing",
];

#[async_trait]
impl AbstractDiscordMoves for MongoDb {
    async fn save_discord_move(&self, discord_move: &DiscordMove) -> Result<()> {
        self.replace_discord(MOVES, &discord_move.id, discord_move)
            .await
    }

    async fn fetch_discord_move(&self, id: &str) -> Result<DiscordMove> {
        self.col::<DiscordMove>(MOVES)
            .find_one(doc! { "_id": id })
            .await
            .map_err(|_| create_database_error!("find_one", MOVES))?
            .ok_or_else(|| create_error!(NotFound))
    }

    async fn fetch_discord_moves_of(&self, owner_id: &str, limit: i64) -> Result<Vec<DiscordMove>> {
        self.find_discord(
            MOVES,
            doc! { "owner_id": owner_id },
            Some(
                FindOptions::builder()
                    .sort(doc! { "_id": -1 })
                    .limit(limit)
                    .build(),
            ),
        )
        .await
    }

    async fn fetch_discord_moves_to_sweep(&self) -> Result<Vec<DiscordMove>> {
        self.find_discord(
            MOVES,
            doc! { "$or": [
                { "state": { "$in": OPEN.to_vec() } },
                { "bot_left": false },
                { "source": { "$exists": true } },
            ] },
            None,
        )
        .await
    }

    async fn count_discord_moves_since(&self, owner_id: &str, since: Timestamp) -> Result<usize> {
        // a person starts a handful of moves at most: count the newest ones
        Ok(self
            .fetch_discord_moves_of(owner_id, 50)
            .await?
            .iter()
            .filter(|item| item.created_at >= since)
            .count())
    }

    async fn delete_discord_moves_of(&self, owner_id: &str) -> Result<()> {
        self.col::<DiscordMove>(MOVES)
            .delete_many(doc! { "owner_id": owner_id })
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("delete_many", MOVES))
    }

    async fn save_discord_role_map(&self, map: &DiscordRoleMap) -> Result<()> {
        self.replace_discord(MAPS, &map.server_id, map).await
    }

    async fn fetch_discord_role_map(&self, server_id: &str) -> Result<Option<DiscordRoleMap>> {
        self.col::<DiscordRoleMap>(MAPS)
            .find_one(doc! { "_id": server_id })
            .await
            .map_err(|_| create_database_error!("find_one", MAPS))
    }

    async fn fetch_discord_role_maps_by_guilds(
        &self,
        guild_ids: &[String],
    ) -> Result<Vec<DiscordRoleMap>> {
        self.find_discord(
            MAPS,
            doc! { "guild_id": { "$in": guild_ids.to_vec() } },
            None,
        )
        .await
    }

    async fn delete_discord_role_map(&self, server_id: &str) -> Result<()> {
        self.col::<DiscordRoleMap>(MAPS)
            .delete_one(doc! { "_id": server_id })
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("delete_one", MAPS))
    }

    async fn save_discord_member_roles(&self, roles: &DiscordMemberRoles) -> Result<()> {
        self.replace_discord(MEMBERS, &roles.id, roles).await
    }

    async fn fetch_discord_member_roles(
        &self,
        user_id: &str,
        guild_id: &str,
    ) -> Result<Option<DiscordMemberRoles>> {
        self.col::<DiscordMemberRoles>(MEMBERS)
            .find_one(doc! { "_id": DiscordMemberRoles::key(user_id, guild_id) })
            .await
            .map_err(|_| create_database_error!("find_one", MEMBERS))
    }

    async fn fetch_discord_member_roles_of(
        &self,
        user_id: &str,
    ) -> Result<Vec<DiscordMemberRoles>> {
        self.find_discord(
            MEMBERS,
            doc! { "user_id": user_id },
            Some(
                FindOptions::builder()
                    .sort(doc! { "guild_id": 1 })
                    .limit(50)
                    .build(),
            ),
        )
        .await
    }

    async fn delete_discord_member_roles_of(&self, user_id: &str) -> Result<()> {
        self.col::<DiscordMemberRoles>(MEMBERS)
            .delete_many(doc! { "user_id": user_id })
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("delete_many", MEMBERS))
    }
}
