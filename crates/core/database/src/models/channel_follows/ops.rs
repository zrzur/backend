use revolt_result::Result;

use crate::{ChannelFollow, ChannelFollowJob, Message};

#[cfg(feature = "mongodb")]
mod mongodb;
mod reference;

#[async_trait]
pub trait AbstractChannelFollows: Sync + Send {
    /// Save a new follow; returns `false` when this channel follows that one
    /// already
    async fn insert_channel_follow(&self, follow: &ChannelFollow) -> Result<bool>;

    /// What a channel follows, oldest first
    async fn fetch_channel_follows(&self, channel: &str) -> Result<Vec<ChannelFollow>>;

    /// Who follows a channel, by id, after one of them
    async fn fetch_channel_followers(
        &self,
        origin: &str,
        after: Option<&str>,
        limit: i64,
    ) -> Result<Vec<ChannelFollow>>;

    async fn count_channel_followers(&self, origin: &str) -> Result<u64>;

    /// Returns whether there was one to remove
    async fn delete_channel_follow(&self, id: &str) -> Result<bool>;

    /// Nobody follows this channel any more
    async fn delete_channel_followers(&self, origin: &str) -> Result<()>;

    /// Everything this person set up that follows channels of this server, or
    /// of any (`None`)
    async fn delete_channel_follows_by(
        &self,
        origin_server: Option<&str>,
        creator: &str,
    ) -> Result<()>;

    /// Queue a job, or start it again from the beginning
    async fn queue_follow_job(&self, job: &ChannelFollowJob) -> Result<()>;

    /// Take the job that waits longest and is due, until `lease` (ms) under
    /// `token`. One that is not finished or moved on by then is due again, so
    /// a crash loses nothing.
    async fn claim_follow_job(
        &self,
        now: i64,
        lease: i64,
        token: &str,
    ) -> Result<Option<ChannelFollowJob>>;

    async fn follow_job_exists(&self, id: &str) -> Result<bool>;

    /// Put a claimed job back with where it got to. Does nothing when it was
    /// queued anew or claimed by another worker meanwhile.
    async fn return_follow_job(
        &self,
        token: &str,
        job: &ChannelFollowJob,
    ) -> Result<()>;

    /// A claimed job is done (as above)
    async fn finish_follow_job(&self, id: &str, token: &str) -> Result<()>;

    /// Copies of a published message, by channel, after one of them
    async fn fetch_followed_copies(
        &self,
        message: &str,
        after_channel: Option<&str>,
        limit: i64,
    ) -> Result<Vec<Message>>;

    /// Of these channels, the ones that have a copy of the message
    async fn channels_with_copy(&self, message: &str, channels: &[String]) -> Result<Vec<String>>;

    /// Ids of the published messages of an author (in these channels, since
    /// this id)
    async fn fetch_published_ids(
        &self,
        author: &str,
        channels: Option<&[String]>,
        since: Option<&str>,
    ) -> Result<Vec<String>>;
}
