use revolt_result::Result;

use crate::Invite;

#[cfg(feature = "mongodb")]
mod mongodb;
mod reference;

#[async_trait]
pub trait AbstractChannelInvites: Sync + Send {
    /// Insert a new invite into the database
    async fn insert_invite(&self, invite: &Invite) -> Result<()>;

    /// Fetch an invite by its id
    async fn fetch_invite(&self, code: &str) -> Result<Invite>;

    /// Fetch all invites for a server
    async fn fetch_invites_for_server(&self, server_id: &str) -> Result<Vec<Invite>>;

    /// Delete an invite by its id
    async fn delete_invite(&self, code: &str) -> Result<()>;

    /// Replace the invite of `server_id` that has this code in one step, so
    /// the code is never free in between: whether there was one of that
    /// server to replace (another server's invite is never touched)
    async fn replace_server_invite(&self, invite: &Invite) -> Result<bool>;

    /// Delete the invite with this code only if it points to `server_id`
    async fn delete_server_invite(&self, code: &str, server_id: &str) -> Result<()>;

    /// Atomically consume one use of an invite, returning the invite's state
    /// *after* the increment — or `None` if it had no uses remaining (or didn't exist).
    async fn consume_invite_use(&self, code: &str) -> Result<Option<Invite>>;

    /// Give back one use taken by `consume_invite_use` (the join failed after it)
    async fn release_invite_use(&self, code: &str) -> Result<()>;

    async fn delete_expired_invites(&self) -> Result<u64>;
}
