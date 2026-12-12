use revolt_result::Result;

use crate::{FieldsUser, PartialUser, RelationshipStatus, User};

#[cfg(feature = "mongodb")]
mod mongodb;
mod reference;

#[async_trait]
pub trait AbstractUsers: Sync + Send {
    /// Insert a new user into the database
    async fn insert_user(&self, user: &User) -> Result<()>;

    /// Fetch a user from the database
    async fn fetch_user(&self, id: &str) -> Result<User>;

    /// Fetch a user from the database by their username
    async fn fetch_user_by_username(&self, username: &str, discriminator: &str) -> Result<User>;

    /// Fetch multiple users by their ids
    async fn fetch_users<'a>(&self, ids: &'a [String]) -> Result<Vec<User>>;

    /// Fetch the users wearing a server's tag (`server_tag.server`)
    async fn fetch_users_wearing_server_tag(&self, server: &str) -> Result<Vec<User>>;

    /// Accounts by id, oldest first, without any of the bits in `bit`, with
    /// ids after `after` (if any) and before `before`. Bots are left out.
    async fn fetch_users_without_badge(
        &self,
        after: Option<&str>,
        before: &str,
        bit: u32,
        limit: usize,
    ) -> Result<Vec<User>>;

    /// Fetch all discriminators in use for a username
    async fn fetch_discriminators_in_use(&self, username: &str) -> Result<Vec<String>>;

    /// The people (not bots) who hold a username in any capitals, as
    /// `(id, discriminator)`
    async fn fetch_people_with_username(&self, username: &str) -> Result<Vec<(String, String)>>;

    /// Fetch ids of users that both users are friends with
    async fn fetch_mutual_user_ids(&self, user_a: &str, user_b: &str) -> Result<Vec<String>>;

    /// Fetch ids of channels that both users are in
    async fn fetch_mutual_channel_ids(&self, user_a: &str, user_b: &str) -> Result<Vec<String>>;

    /// Fetch ids of servers that both users share
    async fn fetch_mutual_server_ids(&self, user_a: &str, user_b: &str) -> Result<Vec<String>>;

    /// Update a user by their id given some data
    async fn update_user(
        &self,
        id: &str,
        user: &PartialUser,
        remove: Vec<FieldsUser>,
    ) -> Result<()>;

    /// Ids of users whose status text expired at or before `now`, at most
    /// `limit` (index `status_expires_at`)
    async fn fetch_expired_status_ids(
        &self,
        now: iso8601_timestamp::Timestamp,
        limit: i64,
    ) -> Result<Vec<String>>;

    /// Clear one user's status text, emoji and expiry if it is still
    /// expired at `now`; false when a newer status was set in between
    async fn clear_expired_status(
        &self,
        id: &str,
        now: iso8601_timestamp::Timestamp,
    ) -> Result<bool>;

    /// Set relationship with another user
    ///
    /// This should use pull_relationship if relationship is None.
    async fn set_relationship(
        &self,
        user_id: &str,
        target_id: &str,
        relationship: &RelationshipStatus,
    ) -> Result<()>;

    /// Remove relationship with another user
    async fn pull_relationship(&self, user_id: &str, target_id: &str) -> Result<()>;

    /// Put the incoming friend request from `target_id` in `user_id`'s
    /// Spam folder (no effect if there is no such request)
    async fn mark_friend_request_spam(&self, user_id: &str, target_id: &str) -> Result<()>;

    /// Add someone to the people this user ignores (no-op if already there)
    async fn add_ignored_user(&self, user_id: &str, target_id: &str) -> Result<()>;

    /// Take someone off the people this user ignores
    async fn remove_ignored_user(&self, user_id: &str, target_id: &str) -> Result<()>;

    /// Which of `among` ignore `target` (by `_id`, so served by the id index)
    async fn fetch_ignorers_of(&self, target_id: &str, among: &[String]) -> Result<Vec<String>>;

    /// Delete a user by their id
    async fn delete_user(&self, id: &str) -> Result<()>;

    /// Removes all relationships with the user from the list of users
    async fn clear_user_relationships(&self, target_id: &str, user_ids: Vec<String>) -> Result<()>;
}
