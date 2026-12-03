use revolt_result::Result;

use crate::ReferenceDb;
use crate::{Bot, FieldsBot, PartialBot};

use super::AbstractBots;

#[async_trait]
impl AbstractBots for ReferenceDb {
    /// Insert new bot into the database
    async fn insert_bot(&self, bot: &Bot) -> Result<()> {
        let mut bots = self.bots.lock().await;
        if bots.contains_key(&bot.id) {
            Err(create_database_error!("insert", "bot"))
        } else {
            bots.insert(bot.id.to_string(), {
            // like MongoDB (serde skip): the plain token is never stored
            let mut stored = bot.clone();
            stored.token = String::new();
            stored
        });
            Ok(())
        }
    }

    /// Fetch a bot by its id
    async fn fetch_bot(&self, id: &str) -> Result<Bot> {
        let bots = self.bots.lock().await;
        bots.get(id).cloned().ok_or_else(|| create_error!(NotFound))
    }

    /// Fetch a bot by its token
    async fn fetch_bot_by_token(&self, token: &str) -> Result<Bot> {
        let bots = self.bots.lock().await;
        bots.values()
            .find(|bot| crate::same_token_hash(&bot.token_hash, &crate::hash_token(token)))
            .cloned()
            .ok_or_else(|| create_error!(NotFound))
    }

    /// Fetch bots owned by a user
    async fn fetch_bots_by_user(&self, user_id: &str) -> Result<Vec<Bot>> {
        let bots = self.bots.lock().await;
        Ok(bots
            .values()
            .filter(|bot| bot.owner == user_id)
            .cloned()
            .collect())
    }

    /// Fetch public bots listed on Discover, newest first
    async fn fetch_discoverable_bots(&self, limit: i64) -> Result<Vec<Bot>> {
        let bots = self.bots.lock().await;
        let mut matching: Vec<Bot> = bots
            .values()
            .filter(|bot| bot.discoverable && bot.public)
            .cloned()
            .collect();

        matching.sort_by(|a, b| b.id.cmp(&a.id));
        matching.truncate(limit.max(0) as usize);
        Ok(matching)
    }

    /// Ids of the bots Trust & Safety verified
    async fn fetch_verified_bot_ids(&self) -> Result<Vec<String>> {
        let bots = self.bots.lock().await;
        Ok(bots.values().filter(|bot| bot.is_verified()).map(|bot| bot.id.clone()).collect())
    }

    /// Bots that have this server as their official server
    async fn fetch_bots_by_official_server(&self, server_id: &str) -> Result<Vec<Bot>> {
        let bots = self.bots.lock().await;
        Ok(bots
            .values()
            .filter(|bot| bot.official_server.as_deref() == Some(server_id))
            .cloned()
            .collect())
    }

    /// Forget `server_id` as the official server of every bot (it was deleted)
    async fn clear_official_server(&self, server_id: &str) -> Result<()> {
        let mut bots = self.bots.lock().await;
        for bot in bots.values_mut() {
            if bot.official_server.as_deref() == Some(server_id) {
                bot.official_server = None;
            }
        }
        Ok(())
    }

    /// Get the number of bots owned by a user
    async fn get_number_of_bots_by_user(&self, user_id: &str) -> Result<usize> {
        let bots = self.bots.lock().await;
        Ok(bots.values().filter(|bot| bot.owner == user_id).count())
    }

    /// Update bot with new information
    async fn update_bot(
        &self,
        id: &str,
        partial: &PartialBot,
        remove: Vec<FieldsBot>,
    ) -> Result<()> {
        let mut bots = self.bots.lock().await;
        if let Some(bot) = bots.get_mut(id) {
            for field in remove {
                #[allow(clippy::disallowed_methods)]
                bot.remove_field(&field);
            }

            bot.apply_options(partial.clone());
            Ok(())
        } else {
            Err(create_error!(NotFound))
        }
    }

    /// Delete a bot from the database
    async fn delete_bot(&self, id: &str) -> Result<()> {
        let mut bots = self.bots.lock().await;
        if bots.remove(id).is_some() {
            Ok(())
        } else {
            Err(create_error!(NotFound))
        }
    }
}
