use crate::{
    revolt_result::Result, util::ChunkedDatabaseGenerator, Channel, FieldsChannel, PartialChannel,
    ThreadInformation,
};
use revolt_permissions::OverrideField;

#[cfg(feature = "mongodb")]
mod mongodb;
mod reference;

/// Which posts of a forum, see [`AbstractChannels::fetch_forum_posts`]
#[derive(Default)]
pub struct ForumPostQuery<'a> {
    pub forum: &'a str,
    pub archived: bool,
    pub pinned: bool,
    /// By the last message instead of by when they were made
    pub by_activity: bool,
    /// Only what comes after this one: a message id by activity, else a post id
    pub before: Option<&'a str>,
    /// Any of these; empty: all posts
    pub tags: &'a [&'a str],
    /// Part of the title
    pub title: Option<&'a str>,
    pub limit: i64,
}

#[async_trait]
pub trait AbstractChannels: Sync + Send {
    /// Insert a new channel in the database
    async fn insert_channel(&self, channel: &Channel) -> Result<()>;

    /// Fetch a channel from the database
    async fn fetch_channel(&self, channel_id: &str) -> Result<Channel>;

    /// Fetch all channels from the database
    async fn fetch_channels<'a>(&self, ids: &'a [String]) -> Result<Vec<Channel>>;

    /// Of these channels, only the ones holding an override of this user's
    /// own (`member_permissions.<user>`), so a leave reads no other channel
    async fn fetch_channels_with_member_override<'a>(
        &self,
        ids: &'a [String],
        user_id: &str,
    ) -> Result<Vec<Channel>>;

    /// Threads of a channel, newest first: archived or active ones, before
    /// a thread id. With a `viewer`, private threads they were not added to
    /// are left out; without one every thread comes.
    async fn fetch_threads(
        &self,
        parent: &str,
        archived: bool,
        before: Option<&str>,
        limit: i64,
        viewer: Option<&str>,
    ) -> Result<Vec<Channel>>;

    /// Posts of a forum in the order asked for
    async fn fetch_forum_posts(&self, query: &ForumPostQuery<'_>) -> Result<Vec<Channel>>;

    /// Active threads of these channels, newest first. Private ones only when
    /// `viewer` was added to them, or their parent is one of `moderated`.
    async fn fetch_active_threads(
        &self,
        parents: &[String],
        limit: i64,
        viewer: &str,
        moderated: &[String],
    ) -> Result<Vec<Channel>>;

    /// Private threads of a server this person was added to
    async fn fetch_private_threads_of_member(
        &self,
        server_id: &str,
        user_id: &str,
    ) -> Result<Vec<Channel>>;

    /// Count a message in a thread, reopen it when it was archived and move
    /// the time it archives itself. Returns the thread's state before that;
    /// `None` when it is gone. One write, so messages sent at the same time
    /// are all counted and undo nobody's edit.
    async fn count_thread_message(
        &self,
        channel_id: &str,
        archive_at: i64,
    ) -> Result<Option<ThreadInformation>>;

    /// Active threads whose quiet time is over at `now` (ms), longest first
    async fn fetch_threads_to_archive(&self, now: i64, limit: i64) -> Result<Vec<Channel>>;

    /// Archive a thread whose quiet time is still over at `now`. Returns it
    /// as it is after; `None` when a message came first or another crond did
    /// it already.
    async fn archive_quiet_thread(&self, channel_id: &str, now: i64) -> Result<Option<Channel>>;

    /// Fetch all direct messages for a user
    async fn find_direct_messages(&self, user_id: &str) -> Result<Vec<Channel>>;

    // Fetch all group dms for a user
    async fn find_group_message_channels(
        &self,
        user_id: &str,
    ) -> Result<ChunkedDatabaseGenerator<Channel>>;

    // Fetch saved messages channel
    async fn find_saved_messages_channel(&self, user_id: &str) -> Result<Channel>;

    // Fetch direct message channel (DM or Saved Messages)
    async fn find_direct_message_channel(&self, user_a: &str, user_b: &str) -> Result<Channel>;

    /// Insert a user to a group
    async fn add_user_to_group(&self, channel_id: &str, user_id: &str) -> Result<()>;

    /// Note that a person pressed Start in their direct message with a bot
    /// (`started`), or stopped the bot (`!started`): each undoes the other.
    /// Safe to repeat.
    async fn set_bot_started(&self, channel_id: &str, user_id: &str, started: bool) -> Result<()>;

    /// Insert channel role permissions
    async fn set_channel_role_permission(
        &self,
        channel_id: &str,
        role_id: &str,
        permissions: OverrideField,
    ) -> Result<()>;

    /// Set (or with `None` remove) one member's override, leaving everyone
    /// else's alone. Returns the channel as it is after.
    async fn set_channel_member_permission(
        &self,
        channel_id: &str,
        user_id: &str,
        permissions: Option<OverrideField>,
    ) -> Result<Channel>;

    // Update channel
    async fn update_channel(
        &self,
        id: &str,
        channel_id: &PartialChannel,
        remove: Vec<FieldsChannel>,
    ) -> Result<()>;

    // Remove a user from a group
    async fn remove_user_from_group(&self, channel_id: &str, user_id: &str) -> Result<()>;

    // Remove a user from all specified groups
    async fn remove_user_from_groups(&self, channel_ids: Vec<String>, user_id: &str) -> Result<()>;

    // Delete a channel
    async fn delete_channel(&self, channel_id: &Channel) -> Result<()>;

    /// Delete channels of a server that was never saved, so nothing else refers to them
    async fn delete_unattached_channels(&self, channel_ids: &[String]) -> Result<()>;

    // Fetch the last message in the channel
    // Used to update the last_message_id when the current last_message_id is deleted.
    async fn fetch_last_message(&self, channel_id: &str) -> Result<Option<String>>;

    // Update the last_message_id on the channel
    // Setting this to None will remove the last_message_id
    async fn update_last_messsage_id(
        &self,
        channel_id: &str,
        message_id: Option<&str>,
    ) -> Result<()>;
}
