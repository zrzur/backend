use revolt_result::Result;

use crate::{Bot, FieldsBot, PartialBot};

#[cfg(feature = "mongodb")]
mod mongodb;
mod reference;

#[async_trait]
pub trait AbstractBots: Sync + Send {
    /// Insert new bot into the database
    async fn insert_bot(&self, bot: &Bot) -> Result<()>;

    /// Fetch a bot by its id
    async fn fetch_bot(&self, id: &str) -> Result<Bot>;

    /// Fetch a bot by its token
    async fn fetch_bot_by_token(&self, token: &str) -> Result<Bot>;

    /// Fetch bots owned by a user
    async fn fetch_bots_by_user(&self, user_id: &str) -> Result<Vec<Bot>>;

    /// Fetch public bots listed on Discover, newest first
    async fn fetch_discoverable_bots(&self, limit: i64) -> Result<Vec<Bot>>;

    /// Ids of the bots Trust & Safety verified
    async fn fetch_verified_bot_ids(&self) -> Result<Vec<String>>;

    /// Bots that have this server as their official server
    async fn fetch_bots_by_official_server(&self, server_id: &str) -> Result<Vec<Bot>>;

    /// Forget `server_id` as the official server of every bot (it was deleted)
    async fn clear_official_server(&self, server_id: &str) -> Result<()>;

    /// Get the number of bots owned by a user
    async fn get_number_of_bots_by_user(&self, user_id: &str) -> Result<usize>;

    /// Update bot with new information
    async fn update_bot(
        &self,
        id: &str,
        partial: &PartialBot,
        remove: Vec<FieldsBot>,
    ) -> Result<()>;

    /// Delete a bot from the database
    async fn delete_bot(&self, id: &str) -> Result<()>;
}
