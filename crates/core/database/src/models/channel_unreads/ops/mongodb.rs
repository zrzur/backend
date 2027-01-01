use std::collections::HashSet;

use bson::Document;
use futures::StreamExt;
use mongodb::options::FindOneAndUpdateOptions;
use mongodb::options::ReturnDocument;
use mongodb::options::UpdateOptions;
use revolt_result::Result;
use ulid::Ulid;

use crate::ChannelUnread;
use crate::MongoDb;

use super::AbstractChannelUnreads;

static COL: &str = "channel_unreads";

/// Every document that was not written is there already
fn only_duplicates(error: &mongodb::error::Error) -> bool {
    match error.kind.as_ref() {
        mongodb::error::ErrorKind::InsertMany(failed) => {
            failed.write_concern_error.is_none()
                && failed.write_errors.as_ref().is_some_and(|all| all.iter().all(|one| one.code == 11000))
        }
        _ => false,
    }
}

/// Add mentions, but only of messages after the reader's read mark, in the
/// same write that reads the mark. Mentions are added by a debounced task
/// seconds after the message; a read that landed in between must win, or
/// the mention comes back after it was read.
fn unread_mentions_pipeline(message_ids: &[String]) -> Vec<Document> {
    vec![doc! {
        "$set": {
            "mentions": {
                "$let": {
                    "vars": {
                        "new": {
                            "$filter": {
                                "input": message_ids.to_vec(),
                                "as": "id",
                                "cond": { "$gt": ["$$id", { "$ifNull": ["$last_id", ""] }] }
                            }
                        }
                    },
                    // nothing new: the field stays as it was (absent stays
                    // absent, as in the reference database), never `[]`
                    "in": {
                        "$cond": [
                            { "$eq": [{ "$size": "$$new" }, 0] },
                            { "$ifNull": ["$mentions", "$$REMOVE"] },
                            { "$concatArrays": [{ "$ifNull": ["$mentions", []] }, "$$new"] }
                        ]
                    }
                }
            }
        }
    }]
}

#[async_trait]
impl AbstractChannelUnreads for MongoDb {
    /// Acknowledge a message, and returns updated channel unread.
    async fn acknowledge_message(
        &self,
        channel_id: &str,
        user_id: &str,
        message_id: &str,
    ) -> Result<Option<ChannelUnread>> {
        self.col::<ChannelUnread>(COL)
            .find_one_and_update(
                doc! {
                    "_id.channel": channel_id,
                    "_id.user": user_id,
                },
                doc! {
                    "$pull": {
                        "mentions": {
                            "$lte": message_id
                        }
                    },
                    "$set": {
                        "last_id": message_id
                    }
                },
            )
            .with_options(
                FindOneAndUpdateOptions::builder()
                    .upsert(true)
                    .return_document(ReturnDocument::After)
                    .build(),
            )
            .await
            .map_err(|_| create_database_error!("update_one", COL))
    }

    /// Acknowledge many channels.
    async fn acknowledge_channels(&self, user_id: &str, channel_ids: &[String]) -> Result<()> {
        let current_time = Ulid::new().to_string();

        self.col::<Document>(COL)
            .delete_many(doc! {
                "_id.channel": {
                    "$in": channel_ids
                },
                "_id.user": user_id
            })
            .await
            .map_err(|_| create_database_error!("delete_many", COL))?;

        self.col::<Document>(COL)
            .insert_many(
                channel_ids
                    .iter()
                    .map(|channel_id| {
                        doc! {
                            "_id": {
                                "channel": channel_id,
                                "user": user_id
                            },
                            "last_id": &current_time
                        }
                    })
                    .collect::<Vec<Document>>(),
            )
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("update_many", COL))
    }

    /// Add a mention.
    async fn add_mention_to_unread<'a>(
        &self,
        channel_id: &str,
        user_id: &str,
        message_ids: &[String],
    ) -> Result<()> {
        self.col::<Document>(COL)
            .update_one(
                doc! {
                    "_id.channel": channel_id,
                    "_id.user": user_id,
                },
                unread_mentions_pipeline(message_ids),
            )
            .with_options(UpdateOptions::builder().upsert(true).build())
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("update_one", COL))
    }

    /// Add a mention to multiple users.
    async fn add_mention_to_many_unreads<'a>(
        &self,
        channel_id: &str,
        user_ids: &[String],
        message_ids: &[String],
    ) -> Result<()> {
        if user_ids.is_empty() {
            return Ok(());
        }
        let readers = doc! { "_id.channel": channel_id, "_id.user": { "$in": user_ids } };

        // An upsert for many makes one document at most, and that one without a
        // user: whoever never read the channel has to get theirs first.
        let mut known = self
            .col::<Document>(COL)
            .find(readers.clone())
            .projection(doc! { "_id": 1_i32 })
            .await
            .map_err(|_| create_database_error!("find", COL))?;
        let mut missing: HashSet<&str> = user_ids.iter().map(String::as_str).collect();
        while let Some(unread) = known.next().await {
            let unread = unread.map_err(|_| create_database_error!("find", COL))?;
            if let Some(user) = unread.get_document("_id").ok().and_then(|id| id.get_str("user").ok()) {
                missing.remove(user);
            }
        }
        if !missing.is_empty() {
            let new: Vec<Document> = missing
                .into_iter()
                .map(|user| doc! { "_id": { "channel": channel_id, "user": user } })
                .collect();
            if let Err(error) = self.col::<Document>(COL).insert_many(new).ordered(false).await {
                // somebody opened the channel in this moment: theirs is there
                if !only_duplicates(&error) {
                    return Err(create_database_error!("insert_many", COL));
                }
            }
        }

        self.col::<Document>(COL)
            .update_many(readers, unread_mentions_pipeline(message_ids))
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("update_many", COL))
    }

    /// Fetch all channel unreads for a user.
    async fn fetch_unreads(&self, user_id: &str) -> Result<Vec<ChannelUnread>> {
        query!(
            self,
            find,
            COL,
            doc! {
                "_id.user": user_id
            }
        )
    }

    /// Take the mentions of deleted messages back from everybody.
    async fn remove_mentions_of_messages(&self, channel_id: &str, message_ids: &[String]) -> Result<()> {
        if message_ids.is_empty() {
            return Ok(());
        }
        self.col::<Document>(COL)
            .update_many(
                doc! { "_id.channel": channel_id, "mentions": { "$in": message_ids } },
                doc! { "$pull": { "mentions": { "$in": message_ids } } },
            )
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("update_many", COL))
    }

    async fn fetch_unread_mentions(&self, user_id: &str) -> Result<Vec<ChannelUnread>> {
        query! {
            self,
            find,
            COL,
            doc! {
                "_id.user": user_id,
                "mentions": {"$ne": null}
            }
        }
    }

    /// Fetch unread for a specific user in a channel.
    async fn fetch_unread(&self, user_id: &str, channel_id: &str) -> Result<Option<ChannelUnread>> {
        query!(
            self,
            find_one,
            COL,
            doc! {
                "_id.user": user_id,
                "_id.channel": channel_id
            }
        )
    }
}
