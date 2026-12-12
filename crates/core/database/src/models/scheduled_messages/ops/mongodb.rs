use futures::StreamExt;
use mongodb::options::{FindOneAndUpdateOptions, FindOptions, ReturnDocument};
use revolt_result::Result;

use crate::MongoDb;
use crate::ScheduledMessage;

use super::AbstractScheduledMessages;

static COL: &str = "scheduled_messages";

impl MongoDb {
    async fn find_scheduled(
        &self,
        filter: bson::Document,
        limit: Option<i64>,
    ) -> Result<Vec<ScheduledMessage>> {
        let options = FindOptions::builder()
            .sort(doc! { "send_at": 1_i32, "_id": 1_i32 })
            .limit(limit)
            .build();
        let mut cursor = self
            .col::<ScheduledMessage>(COL)
            .find(filter)
            .with_options(options)
            .await
            .map_err(|_| create_database_error!("find", COL))?;
        let mut found = vec![];
        while let Some(message) = cursor.next().await {
            found.push(message.map_err(|_| create_database_error!("find", COL))?);
        }
        Ok(found)
    }
}

#[async_trait]
impl AbstractScheduledMessages for MongoDb {
    async fn insert_scheduled_message(&self, message: &ScheduledMessage) -> Result<()> {
        self.col::<ScheduledMessage>(COL)
            .insert_one(message)
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("insert_one", COL))
    }

    async fn fetch_scheduled_message(&self, author: &str, id: &str) -> Result<ScheduledMessage> {
        self.col::<ScheduledMessage>(COL)
            .find_one(doc! { "_id": id, "author": author })
            .await
            .map_err(|_| create_database_error!("find_one", COL))?
            .ok_or_else(|| create_error!(NotFound))
    }

    async fn fetch_scheduled_messages(&self, author: &str) -> Result<Vec<ScheduledMessage>> {
        self.find_scheduled(doc! { "author": author }, None).await
    }

    async fn count_waiting_scheduled_messages(&self, author: &str) -> Result<usize> {
        self.col::<ScheduledMessage>(COL)
            .count_documents(doc! { "author": author, "state": { "$in": ["Pending", "Sending"] } })
            .await
            .map(|count| count as usize)
            .map_err(|_| create_database_error!("count_documents", COL))
    }

    async fn edit_scheduled_message(
        &self,
        author: &str,
        id: &str,
        content: Option<String>,
        send_at: Option<i64>,
        silent: Option<bool>,
    ) -> Result<bool> {
        let mut set = doc! { "state": "Pending" };
        if let Some(content) = content {
            set.insert("content", content);
        }
        if let Some(send_at) = send_at {
            set.insert("send_at", send_at);
        }
        if let Some(silent) = silent {
            set.insert("silent", silent);
        }
        self.col::<ScheduledMessage>(COL)
            .update_one(
                doc! { "_id": id, "author": author, "state": { "$in": ["Pending", "Failed"] } },
                doc! { "$set": set, "$unset": { "error": 1_i32, "claimed_at": 1_i32 } },
            )
            .await
            .map(|result| result.matched_count > 0)
            .map_err(|_| create_database_error!("update_one", COL))
    }

    async fn delete_scheduled_message(&self, author: &str, id: &str) -> Result<bool> {
        self.col::<ScheduledMessage>(COL)
            .delete_one(doc! { "_id": id, "author": author, "state": { "$ne": "Sending" } })
            .await
            .map(|result| result.deleted_count > 0)
            .map_err(|_| create_database_error!("delete_one", COL))
    }

    async fn delete_scheduled_messages_of(&self, author: &str) -> Result<()> {
        self.col::<ScheduledMessage>(COL)
            .delete_many(doc! { "author": author })
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("delete_many", COL))
    }

    async fn fetch_due_scheduled_messages(
        &self,
        now: i64,
        limit: i64,
    ) -> Result<Vec<ScheduledMessage>> {
        self.find_scheduled(
            doc! { "state": "Pending", "send_at": { "$lte": now } },
            Some(limit),
        )
        .await
    }

    async fn claim_scheduled_message(
        &self,
        id: &str,
        now: i64,
    ) -> Result<Option<ScheduledMessage>> {
        self.col::<ScheduledMessage>(COL)
            .find_one_and_update(
                doc! { "_id": id, "state": "Pending" },
                doc! { "$set": { "state": "Sending", "claimed_at": now } },
            )
            .with_options(
                FindOneAndUpdateOptions::builder()
                    .return_document(ReturnDocument::After)
                    .build(),
            )
            .await
            .map_err(|_| create_database_error!("find_one_and_update", COL))
    }

    async fn finish_scheduled_message(&self, id: &str) -> Result<()> {
        self.col::<ScheduledMessage>(COL)
            .delete_one(doc! { "_id": id, "state": "Sending" })
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("delete_one", COL))
    }

    async fn fail_scheduled_message(&self, id: &str, error: &str) -> Result<()> {
        self.col::<ScheduledMessage>(COL)
            .update_one(
                doc! { "_id": id, "state": "Sending" },
                doc! { "$set": { "state": "Failed", "error": error }, "$unset": { "claimed_at": 1_i32 } },
            )
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("update_one", COL))
    }

    async fn fail_stuck_scheduled_messages(&self, before: i64) -> Result<u64> {
        self.col::<ScheduledMessage>(COL)
            .update_many(
                doc! { "state": "Sending", "claimed_at": { "$lt": before } },
                doc! { "$set": { "state": "Failed", "error": "Unknown" }, "$unset": { "claimed_at": 1_i32 } },
            )
            .await
            .map(|result| result.modified_count)
            .map_err(|_| create_database_error!("update_many", COL))
    }
}
