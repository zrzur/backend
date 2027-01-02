use iso8601_timestamp::Timestamp;
use revolt_result::Result;

use crate::{DiscordMemberRoles, DiscordMove, DiscordRoleMap, ReferenceDb};

use super::AbstractDiscordMoves;

#[async_trait]
impl AbstractDiscordMoves for ReferenceDb {
    async fn save_discord_move(&self, discord_move: &DiscordMove) -> Result<()> {
        self.discord_moves
            .lock()
            .await
            .insert(discord_move.id.clone(), discord_move.clone());
        Ok(())
    }

    async fn fetch_discord_move(&self, id: &str) -> Result<DiscordMove> {
        self.discord_moves
            .lock()
            .await
            .get(id)
            .cloned()
            .ok_or_else(|| create_error!(NotFound))
    }

    async fn fetch_discord_moves_of(&self, owner_id: &str, limit: i64) -> Result<Vec<DiscordMove>> {
        let mut list: Vec<DiscordMove> = self
            .discord_moves
            .lock()
            .await
            .values()
            .filter(|item| item.owner_id == owner_id)
            .cloned()
            .collect();
        list.sort_by(|a, b| b.id.cmp(&a.id));
        list.truncate(limit.max(0) as usize);
        Ok(list)
    }

    async fn fetch_discord_moves_to_sweep(&self) -> Result<Vec<DiscordMove>> {
        Ok(self
            .discord_moves
            .lock()
            .await
            .values()
            .filter(|item| item.is_open() || !item.bot_left || item.source.is_some())
            .cloned()
            .collect())
    }

    async fn count_discord_moves_since(&self, owner_id: &str, since: Timestamp) -> Result<usize> {
        Ok(self
            .discord_moves
            .lock()
            .await
            .values()
            .filter(|item| item.owner_id == owner_id && item.created_at >= since)
            .count())
    }

    async fn delete_discord_moves_of(&self, owner_id: &str) -> Result<()> {
        self.discord_moves
            .lock()
            .await
            .retain(|_, item| item.owner_id != owner_id);
        Ok(())
    }

    async fn save_discord_role_map(&self, map: &DiscordRoleMap) -> Result<()> {
        self.discord_role_maps
            .lock()
            .await
            .insert(map.server_id.clone(), map.clone());
        Ok(())
    }

    async fn fetch_discord_role_map(&self, server_id: &str) -> Result<Option<DiscordRoleMap>> {
        Ok(self.discord_role_maps.lock().await.get(server_id).cloned())
    }

    async fn fetch_discord_role_maps_by_guilds(
        &self,
        guild_ids: &[String],
    ) -> Result<Vec<DiscordRoleMap>> {
        Ok(self
            .discord_role_maps
            .lock()
            .await
            .values()
            .filter(|map| guild_ids.contains(&map.guild_id))
            .cloned()
            .collect())
    }

    async fn delete_discord_role_map(&self, server_id: &str) -> Result<()> {
        self.discord_role_maps.lock().await.remove(server_id);
        Ok(())
    }

    async fn save_discord_member_roles(&self, roles: &DiscordMemberRoles) -> Result<()> {
        self.discord_member_roles
            .lock()
            .await
            .insert(roles.id.clone(), roles.clone());
        Ok(())
    }

    async fn fetch_discord_member_roles(
        &self,
        user_id: &str,
        guild_id: &str,
    ) -> Result<Option<DiscordMemberRoles>> {
        Ok(self
            .discord_member_roles
            .lock()
            .await
            .get(&DiscordMemberRoles::key(user_id, guild_id))
            .cloned())
    }

    async fn fetch_discord_member_roles_of(
        &self,
        user_id: &str,
    ) -> Result<Vec<DiscordMemberRoles>> {
        let mut found: Vec<DiscordMemberRoles> = self
            .discord_member_roles
            .lock()
            .await
            .values()
            .filter(|roles| roles.user_id == user_id)
            .cloned()
            .collect();
        found.sort_by(|a, b| a.guild_id.cmp(&b.guild_id));
        found.truncate(50);
        Ok(found)
    }

    async fn delete_discord_member_roles_of(&self, user_id: &str) -> Result<()> {
        self.discord_member_roles
            .lock()
            .await
            .retain(|_, roles| roles.user_id != user_id);
        Ok(())
    }
}
