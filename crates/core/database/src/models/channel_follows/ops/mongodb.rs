use bson::Document;
use futures::StreamExt;
use mongodb::options::{FindOptions, ReturnDocument};
use revolt_result::Result;

use crate::{ChannelFollow, ChannelFollowJob, Message, MongoDb, PUBLISHED};

use super::AbstractChannelFollows;

static FOLLOWS: &str = "channel_follows";
static JOBS: &str = "channel_follow_jobs";
static MESSAGES: &str = "messages";

#[async_trait]
impl AbstractChannelFollows for MongoDb {
    async fn insert_channel_follow(&self, follow: &ChannelFollow) -> Result<bool> {
        let document = bson::to_document(follow)
            .map_err(|_| create_database_error!("to_document", FOLLOWS))?;
        let known = doc! { "channel": &follow.channel, "origin": &follow.origin };
        match self
            .col::<Document>(FOLLOWS)
            .update_one(known.clone(), doc! { "$setOnInsert": document })
            .upsert(true)
            .await
        {
            Ok(result) => Ok(result.upserted_id.is_some()),
            // two at the same moment: the unique index lets one in
            Err(_) => self
                .col::<Document>(FOLLOWS)
                .find_one(known)
                .await
                .ok()
                .flatten()
                .map(|_| false)
                .ok_or_else(|| create_database_error!("update_one", FOLLOWS)),
        }
    }

    async fn fetch_channel_follows(&self, channel: &str) -> Result<Vec<ChannelFollow>> {
        self.find_with_options(
            FOLLOWS,
            doc! { "channel": channel },
            FindOptions::builder().sort(doc! { "_id": 1_i32 }).build(),
        )
        .await
        .map_err(|_| create_database_error!("find", FOLLOWS))
    }

    async fn fetch_channel_followers(
        &self,
        origin: &str,
        after: Option<&str>,
        limit: i64,
    ) -> Result<Vec<ChannelFollow>> {
        let mut filter = doc! { "origin": origin };
        if let Some(after) = after {
            filter.insert("_id", doc! { "$gt": after });
        }
        self.find_with_options(
            FOLLOWS,
            filter,
            FindOptions::builder()
                .sort(doc! { "_id": 1_i32 })
                .limit(limit)
                .build(),
        )
        .await
        .map_err(|_| create_database_error!("find", FOLLOWS))
    }

    async fn count_channel_followers(&self, origin: &str) -> Result<u64> {
        self.col::<Document>(FOLLOWS)
            .count_documents(doc! { "origin": origin })
            .await
            .map_err(|_| create_database_error!("count_documents", FOLLOWS))
    }

    async fn delete_channel_follow(&self, id: &str) -> Result<bool> {
        self.col::<Document>(FOLLOWS)
            .delete_one(doc! { "_id": id })
            .await
            .map(|result| result.deleted_count > 0)
            .map_err(|_| create_database_error!("delete_one", FOLLOWS))
    }

    async fn delete_channel_followers(&self, origin: &str) -> Result<()> {
        self.col::<Document>(FOLLOWS)
            .delete_many(doc! { "origin": origin })
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("delete_many", FOLLOWS))
    }

    async fn delete_channel_follows_by(
        &self,
        origin_server: Option<&str>,
        creator: &str,
    ) -> Result<()> {
        let mut filter = doc! { "creator_id": creator };
        if let Some(server) = origin_server {
            filter.insert("origin_server", server);
        }
        self.col::<Document>(FOLLOWS)
            .delete_many(filter)
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("delete_many", FOLLOWS))
    }

    async fn queue_follow_job(&self, job: &ChannelFollowJob) -> Result<()> {
        self.col::<ChannelFollowJob>(JOBS)
            .replace_one(doc! { "_id": &job.id }, job)
            .upsert(true)
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("replace_one", JOBS))
    }

    async fn claim_follow_job(
        &self,
        now: i64,
        lease: i64,
        token: &str,
    ) -> Result<Option<ChannelFollowJob>> {
        self.col::<ChannelFollowJob>(JOBS)
            .find_one_and_update(
                doc! { "due_at": { "$lte": now } },
                doc! { "$set": { "due_at": lease, "token": token } },
            )
            .sort(doc! { "due_at": 1_i32 })
            .return_document(ReturnDocument::After)
            .await
            .map_err(|_| create_database_error!("find_one_and_update", JOBS))
    }

    async fn follow_job_exists(&self, id: &str) -> Result<bool> {
        self.col::<Document>(JOBS)
            .find_one(doc! { "_id": id })
            .await
            .map(|job| job.is_some())
            .map_err(|_| create_database_error!("find_one", JOBS))
    }

    async fn return_follow_job(&self, token: &str, job: &ChannelFollowJob) -> Result<()> {
        self.col::<ChannelFollowJob>(JOBS)
            .replace_one(doc! { "_id": &job.id, "token": token }, job)
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("replace_one", JOBS))
    }

    async fn finish_follow_job(&self, id: &str, token: &str) -> Result<()> {
        self.col::<Document>(JOBS)
            .delete_one(doc! { "_id": id, "token": token })
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("delete_one", JOBS))
    }

    async fn fetch_followed_copies(
        &self,
        message: &str,
        after_channel: Option<&str>,
        limit: i64,
    ) -> Result<Vec<Message>> {
        let mut filter = doc! { "followed_from": message };
        if let Some(after) = after_channel {
            filter.insert("channel", doc! { "$gt": after });
        }
        self.find_with_options(
            MESSAGES,
            filter,
            FindOptions::builder()
                .sort(doc! { "channel": 1_i32 })
                .limit(limit)
                .build(),
        )
        .await
        .map_err(|_| create_database_error!("find", MESSAGES))
    }

    async fn channels_with_copy(&self, message: &str, channels: &[String]) -> Result<Vec<String>> {
        let mut cursor = self
            .col::<Document>(MESSAGES)
            .find(doc! { "followed_from": message, "channel": { "$in": channels } })
            .projection(doc! { "channel": 1_i32 })
            .await
            .map_err(|_| create_database_error!("find", MESSAGES))?;
        let mut found = vec![];
        while let Some(message) = cursor.next().await {
            let message = message.map_err(|_| create_database_error!("find", MESSAGES))?;
            if let Ok(channel) = message.get_str("channel") {
                found.push(channel.to_string());
            }
        }
        Ok(found)
    }

    async fn fetch_published_ids(
        &self,
        author: &str,
        channels: Option<&[String]>,
        since: Option<&str>,
    ) -> Result<Vec<String>> {
        let mut filter = doc! {
            "author": author,
            "flags": { "$bitsAllSet": i64::from(PUBLISHED) },
        };
        if let Some(channels) = channels {
            filter.insert("channel", doc! { "$in": channels });
        }
        if let Some(since) = since {
            filter.insert("_id", doc! { "$gte": since });
        }
        let mut cursor = self
            .col::<Document>(MESSAGES)
            .find(filter)
            .projection(doc! { "_id": 1_i32 })
            .await
            .map_err(|_| create_database_error!("find", MESSAGES))?;
        let mut found = vec![];
        while let Some(message) = cursor.next().await {
            let message = message.map_err(|_| create_database_error!("find", MESSAGES))?;
            if let Ok(id) = message.get_str("_id") {
                found.push(id.to_string());
            }
        }
        Ok(found)
    }
}
