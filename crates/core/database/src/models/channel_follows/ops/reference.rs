use revolt_result::Result;

use crate::{ChannelFollow, ChannelFollowJob, Message, ReferenceDb};

use super::AbstractChannelFollows;

#[async_trait]
impl AbstractChannelFollows for ReferenceDb {
    async fn insert_channel_follow(&self, follow: &ChannelFollow) -> Result<bool> {
        let mut follows = self.channel_follows.lock().await;
        if follows
            .values()
            .any(|known| known.channel == follow.channel && known.origin == follow.origin)
        {
            return Ok(false);
        }
        follows.insert(follow.id.clone(), follow.clone());
        Ok(true)
    }

    async fn fetch_channel_follows(&self, channel: &str) -> Result<Vec<ChannelFollow>> {
        let follows = self.channel_follows.lock().await;
        let mut found: Vec<ChannelFollow> = follows
            .values()
            .filter(|follow| follow.channel == channel)
            .cloned()
            .collect();
        found.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(found)
    }

    async fn fetch_channel_followers(
        &self,
        origin: &str,
        after: Option<&str>,
        limit: i64,
    ) -> Result<Vec<ChannelFollow>> {
        let follows = self.channel_follows.lock().await;
        let mut found: Vec<ChannelFollow> = follows
            .values()
            .filter(|follow| {
                follow.origin == origin && after.is_none_or(|after| follow.id.as_str() > after)
            })
            .cloned()
            .collect();
        found.sort_by(|a, b| a.id.cmp(&b.id));
        found.truncate(limit.max(0) as usize);
        Ok(found)
    }

    async fn count_channel_followers(&self, origin: &str) -> Result<u64> {
        let follows = self.channel_follows.lock().await;
        Ok(follows.values().filter(|follow| follow.origin == origin).count() as u64)
    }

    async fn delete_channel_follow(&self, id: &str) -> Result<bool> {
        Ok(self.channel_follows.lock().await.remove(id).is_some())
    }

    async fn delete_channel_followers(&self, origin: &str) -> Result<()> {
        self.channel_follows
            .lock()
            .await
            .retain(|_, follow| follow.origin != origin);
        Ok(())
    }

    async fn delete_channel_follows_by(
        &self,
        origin_server: Option<&str>,
        creator: &str,
    ) -> Result<()> {
        self.channel_follows
            .lock()
            .await
            .retain(|_, follow| {
                follow.creator_id != creator
                    || origin_server.is_some_and(|server| follow.origin_server != server)
            });
        Ok(())
    }

    async fn queue_follow_job(&self, job: &ChannelFollowJob) -> Result<()> {
        self.channel_follow_jobs
            .lock()
            .await
            .insert(job.id.clone(), job.clone());
        Ok(())
    }

    async fn claim_follow_job(
        &self,
        now: i64,
        lease: i64,
        token: &str,
    ) -> Result<Option<ChannelFollowJob>> {
        let mut jobs = self.channel_follow_jobs.lock().await;
        let Some(job) = jobs
            .values_mut()
            .filter(|job| job.due_at <= now)
            .min_by_key(|job| job.due_at)
        else {
            return Ok(None);
        };
        job.due_at = lease;
        job.token = Some(token.to_string());
        Ok(Some(job.clone()))
    }

    async fn follow_job_exists(&self, id: &str) -> Result<bool> {
        Ok(self.channel_follow_jobs.lock().await.contains_key(id))
    }

    async fn return_follow_job(&self, token: &str, job: &ChannelFollowJob) -> Result<()> {
        if let Some(stored) = self.channel_follow_jobs.lock().await.get_mut(&job.id) {
            if stored.token.as_deref() == Some(token) {
                *stored = job.clone();
            }
        }
        Ok(())
    }

    async fn finish_follow_job(&self, id: &str, token: &str) -> Result<()> {
        self.channel_follow_jobs
            .lock()
            .await
            .retain(|key, job| key != id || job.token.as_deref() != Some(token));
        Ok(())
    }

    async fn fetch_followed_copies(
        &self,
        message: &str,
        after_channel: Option<&str>,
        limit: i64,
    ) -> Result<Vec<Message>> {
        let messages = self.messages.lock().await;
        let mut found: Vec<Message> = messages
            .values()
            .filter(|copy| {
                copy.followed_from.as_deref() == Some(message)
                    && after_channel.is_none_or(|after| copy.channel.as_str() > after)
            })
            .cloned()
            .collect();
        found.sort_by(|a, b| a.channel.cmp(&b.channel));
        found.truncate(limit.max(0) as usize);
        Ok(found)
    }

    async fn channels_with_copy(&self, message: &str, channels: &[String]) -> Result<Vec<String>> {
        let messages = self.messages.lock().await;
        Ok(messages
            .values()
            .filter(|copy| {
                copy.followed_from.as_deref() == Some(message) && channels.contains(&copy.channel)
            })
            .map(|copy| copy.channel.clone())
            .collect())
    }

    async fn fetch_published_ids(
        &self,
        author: &str,
        channels: Option<&[String]>,
        since: Option<&str>,
    ) -> Result<Vec<String>> {
        let messages = self.messages.lock().await;
        Ok(messages
            .values()
            .filter(|message| {
                message.author == author
                    && message.is_published()
                    && channels.is_none_or(|channels| channels.contains(&message.channel))
                    && since.is_none_or(|since| message.id.as_str() >= since)
            })
            .map(|message| message.id.clone())
            .collect())
    }
}
