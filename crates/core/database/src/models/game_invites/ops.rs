use revolt_result::Result;

use crate::GameInvite;

#[cfg(feature = "mongodb")]
mod mongodb;
mod reference;

#[async_trait]
pub trait AbstractGameInvites: Sync + Send {
    /// Insert an invite or request, deleting every one that expired before
    /// `now_ms` (milliseconds since the epoch)
    async fn insert_game_invite(&self, invite: &GameInvite, now_ms: i64) -> Result<()>;

    /// Fetch one that has not expired at `now_ms`
    async fn fetch_game_invite(&self, id: &str, now_ms: i64) -> Result<GameInvite>;

    /// Join requests of `requester` that have not expired at `now_ms`
    async fn fetch_join_requests_by(&self, requester: &str, now_ms: i64)
        -> Result<Vec<GameInvite>>;

    /// Remove one (answered, or its message was deleted)
    async fn delete_game_invite(&self, id: &str) -> Result<()>;
}
