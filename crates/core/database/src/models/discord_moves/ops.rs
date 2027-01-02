use iso8601_timestamp::Timestamp;
use revolt_result::Result;

use crate::{DiscordMemberRoles, DiscordMove, DiscordRoleMap};

#[cfg(feature = "mongodb")]
mod mongodb;
mod reference;

#[async_trait]
pub trait AbstractDiscordMoves: Sync + Send {
    /// Insert or replace a move
    async fn save_discord_move(&self, discord_move: &DiscordMove) -> Result<()>;

    async fn fetch_discord_move(&self, id: &str) -> Result<DiscordMove>;

    /// The owner's moves, newest first
    async fn fetch_discord_moves_of(&self, owner_id: &str, limit: i64) -> Result<Vec<DiscordMove>>;

    /// Moves the sweeper looks at: open ones, and any whose bot may still
    /// be in its guild
    async fn fetch_discord_moves_to_sweep(&self) -> Result<Vec<DiscordMove>>;

    /// Moves the owner started since then
    async fn count_discord_moves_since(&self, owner_id: &str, since: Timestamp) -> Result<usize>;

    /// Every move this person made (when the account is deleted)
    async fn delete_discord_moves_of(&self, owner_id: &str) -> Result<()>;

    async fn save_discord_role_map(&self, map: &DiscordRoleMap) -> Result<()>;

    async fn fetch_discord_role_map(&self, server_id: &str) -> Result<Option<DiscordRoleMap>>;

    /// Role maps of servers moved from these guilds
    async fn fetch_discord_role_maps_by_guilds(
        &self,
        guild_ids: &[String],
    ) -> Result<Vec<DiscordRoleMap>>;

    async fn delete_discord_role_map(&self, server_id: &str) -> Result<()>;

    async fn save_discord_member_roles(&self, roles: &DiscordMemberRoles) -> Result<()>;

    async fn fetch_discord_member_roles(
        &self,
        user_id: &str,
        guild_id: &str,
    ) -> Result<Option<DiscordMemberRoles>>;

    /// A member's read roles, one entry per moved guild (at most 50)
    async fn fetch_discord_member_roles_of(&self, user_id: &str)
        -> Result<Vec<DiscordMemberRoles>>;

    /// Everything stored for a member who unlinked Discord
    async fn delete_discord_member_roles_of(&self, user_id: &str) -> Result<()>;
}
