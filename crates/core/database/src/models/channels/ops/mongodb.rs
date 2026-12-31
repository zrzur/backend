use super::{AbstractChannels, ForumPostQuery};
use crate::{
    util::ChunkedDatabaseGenerator, AbstractServers, Channel, FieldsChannel, IntoDocumentPath,
    MongoDb, PartialChannel, ThreadInformation,
};
use bson::{Bson, Document};
use futures::StreamExt;
use mongodb::options::{FindOptions, ReturnDocument};
use revolt_permissions::OverrideField;
use revolt_result::Result;

static COL: &str = "channels";

/// `thread.archived` of an active thread: absent, or false. Written as values
/// (not "$ne: true") so the index skips the archived ones instead of reading
/// them all.
fn active() -> Bson {
    Bson::Document(doc! { "$in": [Bson::Null, Bson::Boolean(false)] })
}

/// Threads whose own people include `viewer`: every public one, and the
/// private ones they were added to
fn open_to(viewer: &str) -> Vec<Document> {
    vec![
        doc! { "thread.private": { "$ne": true } },
        doc! { format!("member_permissions.{viewer}"): { "$exists": true } },
    ]
}

#[async_trait]
impl AbstractChannels for MongoDb {
    /// Insert a new channel in the database
    async fn insert_channel(&self, channel: &Channel) -> Result<()> {
        query!(self, insert_one, COL, &channel).map(|_| ())
    }

    /// Fetch a channel from the database
    async fn fetch_channel(&self, channel_id: &str) -> Result<Channel> {
        query!(self, find_one_by_id, COL, channel_id)?.ok_or_else(|| create_error!(NotFound))
    }

    /// Fetch all channels from the database
    async fn fetch_channels<'a>(&self, ids: &'a [String]) -> Result<Vec<Channel>> {
        Ok(self
            .col::<Channel>(COL)
            .find(doc! {
                "_id": {
                    "$in": ids
                }
            })
            .await
            .map_err(|_| create_database_error!("fetch", "channels"))?
            .filter_map(|s| async {
                if cfg!(debug_assertions) {
                    Some(s.unwrap())
                } else {
                    s.ok()
                }
            })
            .collect()
            .await)
    }

    async fn fetch_channels_with_member_override<'a>(
        &self,
        ids: &'a [String],
        user_id: &str,
    ) -> Result<Vec<Channel>> {
        // the id becomes part of a field path: ids are ULIDs, nothing else
        if user_id.is_empty() || !user_id.chars().all(|c| c.is_ascii_alphanumeric()) {
            return Ok(vec![]);
        }
        let mut filter = doc! { "_id": { "$in": ids } };
        filter.insert(
            format!("member_permissions.{user_id}"),
            doc! { "$exists": true },
        );
        Ok(self
            .col::<Channel>(COL)
            .find(filter)
            .await
            .map_err(|_| create_database_error!("fetch", "channels"))?
            .filter_map(|s| async { s.ok() })
            .collect()
            .await)
    }

    /// Threads of a channel, newest first
    async fn fetch_threads(
        &self,
        parent: &str,
        archived: bool,
        before: Option<&str>,
        limit: i64,
        viewer: Option<&str>,
    ) -> Result<Vec<Channel>> {
        let mut filter = doc! {
            "parent": parent,
            "thread.archived": if archived { Bson::Boolean(true) } else { active() },
        };
        if let Some(viewer) = viewer {
            filter.insert("$or", open_to(viewer));
        }
        if let Some(before) = before {
            filter.insert("_id", doc! { "$lt": before });
        }
        self.find_with_options(
            COL,
            filter,
            FindOptions::builder()
                .sort(doc! { "_id": -1_i32 })
                .limit(limit)
                .build(),
        )
        .await
        .map_err(|_| create_database_error!("find", COL))
    }

    async fn fetch_forum_posts(&self, query: &ForumPostQuery<'_>) -> Result<Vec<Channel>> {
        let order = if query.by_activity { "last_message_id" } else { "_id" };
        let mut filter = doc! {
            "parent": query.forum,
            "thread.archived": if query.archived { Bson::Boolean(true) } else { active() },
            "thread.pinned": if query.pinned { Bson::Boolean(true) } else { active() },
        };
        if let Some(before) = query.before {
            filter.insert(order, doc! { "$lt": before });
        }
        if !query.tags.is_empty() {
            filter.insert("thread.tags", doc! { "$in": query.tags });
        }
        if let Some(title) = query.title {
            filter.insert("name", doc! { "$regex": regex::escape(title), "$options": "i" });
        }
        self.find_with_options(
            COL,
            filter,
            FindOptions::builder().sort(doc! { order: -1_i32 }).limit(query.limit).build(),
        )
        .await
        .map_err(|_| create_database_error!("find", COL))
    }

    /// Active threads of these channels, newest first
    async fn fetch_active_threads(
        &self,
        parents: &[String],
        limit: i64,
        viewer: &str,
        moderated: &[String],
    ) -> Result<Vec<Channel>> {
        if parents.is_empty() {
            return Ok(vec![]);
        }
        let mut open = open_to(viewer);
        if !moderated.is_empty() {
            open.push(doc! { "parent": { "$in": moderated } });
        }
        self.find_with_options(
            COL,
            doc! {
                "parent": { "$in": parents },
                "thread.archived": active(),
                "$or": open,
            },
            FindOptions::builder()
                .sort(doc! { "_id": -1_i32 })
                .limit(limit)
                .build(),
        )
        .await
        .map_err(|_| create_database_error!("find", COL))
    }

    async fn fetch_private_threads_of_member(
        &self,
        server_id: &str,
        user_id: &str,
    ) -> Result<Vec<Channel>> {
        self.find_with_options(
            COL,
            doc! {
                "server": server_id,
                "thread.private": true,
                format!("member_permissions.{user_id}"): { "$exists": true },
            },
            FindOptions::builder().build(),
        )
        .await
        .map_err(|_| create_database_error!("find", COL))
    }

    async fn count_thread_message(
        &self,
        channel_id: &str,
        archive_at: i64,
    ) -> Result<Option<ThreadInformation>> {
        let before = self
            .col::<Channel>(COL)
            .find_one_and_update(
                doc! { "_id": channel_id, "thread": { "$exists": true } },
                doc! {
                    "$inc": { "thread.message_count": 1_i32 },
                    "$set": { "thread.archive_at": archive_at },
                    "$unset": { "thread.archived": "" },
                },
            )
            .return_document(ReturnDocument::Before)
            .await
            .map_err(|_| create_database_error!("find_one_and_update", COL))?;
        Ok(match before {
            Some(Channel::TextChannel { thread, .. }) => thread,
            _ => None,
        })
    }

    async fn fetch_threads_to_archive(&self, now: i64, limit: i64) -> Result<Vec<Channel>> {
        self.find_with_options(
            COL,
            doc! { "thread.archive_at": { "$lte": now } },
            FindOptions::builder()
                .sort(doc! { "thread.archive_at": 1_i32 })
                .limit(limit)
                .build(),
        )
        .await
        .map_err(|_| create_database_error!("find", COL))
    }

    async fn archive_quiet_thread(&self, channel_id: &str, now: i64) -> Result<Option<Channel>> {
        self.col::<Channel>(COL)
            .find_one_and_update(
                doc! { "_id": channel_id, "thread.archive_at": { "$lte": now } },
                doc! {
                    "$set": { "thread.archived": true },
                    "$unset": { "thread.archive_at": "" },
                },
            )
            .return_document(ReturnDocument::After)
            .await
            .map_err(|_| create_database_error!("find_one_and_update", COL))
    }

    /// Fetch all direct messages for a user
    async fn find_direct_messages(&self, user_id: &str) -> Result<Vec<Channel>> {
        query!(
            self,
            find,
            COL,
            doc! {
                "$or": [
                    {
                        "$or": [
                            {
                                "channel_type": "DirectMessage"
                            },
                            {
                                "channel_type": "Group"
                            }
                        ],
                        "recipients": user_id
                    },
                    {
                        "channel_type": "SavedMessages",
                        "user": user_id
                    }
                ]
            }
        )
    }

    // Fetch all group dms for a user
    async fn find_group_message_channels(
        &self,
        user_id: &str,
    ) -> Result<ChunkedDatabaseGenerator<Channel>> {
        let mut session = self
            .start_session()
            .await
            .map_err(|_| create_database_error!("start_session", COL))?;

        // a plain session cursor, no snapshot transaction: a standalone
        // MongoDB (our production) refuses transactions. Callers only read
        // or make changes that are safe to repeat, so a document changed
        // while the cursor runs does no harm (K20, fix A)

        let cursor = self
            .col(COL)
            .find(doc! {
                "channel_type": "Group",
                "recipients": user_id
            })
            .session(&mut session)
            .batch_size(100)
            .await
            .map_err(|_| create_database_error!("find", COL))?;

        Ok(ChunkedDatabaseGenerator::new_mongo(session, cursor))
    }

    // Fetch saved messages channel
    async fn find_saved_messages_channel(&self, user_id: &str) -> Result<Channel> {
        query!(
            self,
            find_one,
            COL,
            doc! {
                "channel_type": "SavedMessages",
                "user": user_id
            }
        )?
        .ok_or_else(|| create_error!(InternalError))
    }

    // Fetch direct message channel (DM or Saved Messages)
    async fn find_direct_message_channel(&self, user_a: &str, user_b: &str) -> Result<Channel> {
        let doc = match (user_a, user_b) {
            self_user if self_user.0 == self_user.1 => {
                doc! {
                    "channel_type": "SavedMessages",
                    "user": self_user.0
                }
            }
            users => {
                doc! {
                    "channel_type": "DirectMessage",
                    "recipients": {
                        "$all": [ users.0, users.1 ]
                    }
                }
            }
        };
        query!(self, find_one, COL, doc)?.ok_or_else(|| create_error!(NotFound))
    }

    /// Insert a user to a group
    async fn add_user_to_group(&self, channel: &str, user: &str) -> Result<()> {
        self.col::<Document>(COL)
            .update_one(
                doc! {
                    "_id": channel
                },
                doc! {
                    "$push": {
                        "recipients": user
                    }
                },
            )
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("update_one", "channel"))
    }

    async fn set_bot_started(&self, channel: &str, user: &str, started: bool) -> Result<()> {
        let update = if started {
            doc! { "$addToSet": { "started_by": user }, "$pull": { "stopped_by": user } }
        } else {
            doc! { "$pull": { "started_by": user }, "$addToSet": { "stopped_by": user } }
        };
        self.col::<Document>(COL)
            .update_one(doc! { "_id": channel, "channel_type": "DirectMessage" }, update)
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("update_one", "channel"))
    }

    /// Insert channel role permissions
    async fn set_channel_role_permission(
        &self,
        channel: &str,
        role: &str,
        permissions: OverrideField,
    ) -> Result<()> {
        self.col::<Document>(COL)
            .update_one(
                doc! { "_id": channel },
                doc! {
                "$set": {
                    "role_permissions.".to_owned() + role: permissions
                }
                },
            )
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("update_one", "channel"))
    }

    async fn set_channel_member_permission(
        &self,
        channel_id: &str,
        user_id: &str,
        permissions: Option<OverrideField>,
    ) -> Result<Channel> {
        let path = format!("member_permissions.{user_id}");
        let update = match permissions {
            Some(permissions) => doc! { "$set": { path: permissions } },
            None => doc! { "$unset": { path: "" } },
        };
        self.col::<Channel>(COL)
            .find_one_and_update(doc! { "_id": channel_id }, update)
            .return_document(ReturnDocument::After)
            .await
            .map_err(|_| create_database_error!("find_one_and_update", COL))?
            .ok_or_else(|| create_error!(NotFound))
    }

    // Update channel
    async fn update_channel(
        &self,
        id: &str,
        channel: &PartialChannel,
        remove: Vec<FieldsChannel>,
    ) -> Result<()> {
        query!(
            self,
            update_one_by_id,
            COL,
            id,
            channel,
            remove.iter().map(|x| x as &dyn IntoDocumentPath).collect(),
            None
        )
        .map(|_| ())
    }

    // Remove a user from a group
    async fn remove_user_from_group(&self, channel: &str, user: &str) -> Result<()> {
        self.col::<Document>(COL)
            .update_one(
                doc! {
                    "_id": channel
                },
                doc! {
                    "$pull": {
                        "recipients": user
                    }
                },
            )
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("update_one", "channels"))
    }

    // Remove a user from all specified groups
    async fn remove_user_from_groups(&self, channel_ids: Vec<String>, user_id: &str) -> Result<()> {
        self.col::<Document>(COL)
            .update_many(
                doc! {
                    "_id": { "$in": channel_ids },
                },
                doc! {
                    "$pull": {
                        "recipients": user_id
                    }
                },
            )
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("update_many", COL))
    }

    // Delete a channel
    async fn delete_unattached_channels(&self, channel_ids: &[String]) -> Result<()> {
        self.col::<Document>(COL)
            .delete_many(doc! {
                "_id": { "$in": channel_ids }
            })
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("delete_many", COL))
    }

    async fn delete_channel(&self, channel: &Channel) -> Result<()> {
        let id = channel.id().to_string();
        let server_id = match channel {
            Channel::TextChannel { server, .. } => Some(server),
            _ => None,
        };

        // Delete invites and unreads.
        self.delete_associated_channel_objects(Bson::String(id.to_string()))
            .await?;

        // Delete messages.
        self.delete_bulk_messages(doc! {
            "channel": &id
        })
        .await?;

        // Remove from server object.
        if let Some(server) = server_id {
            let server = self.fetch_server(server).await?;
            let mut update = doc! {
                "$pull": {
                    "channels": &id
                }
            };

            // and from every category, so no category keeps a dead id
            // ($[] needs the array to exist)
            if server.categories.as_ref().is_some_and(|c| !c.is_empty()) {
                update
                    .get_document_mut("$pull")
                    .expect("$pull is set above")
                    .insert("categories.$[].channels", &id);
            }

            if let Some(sys) = &server.system_messages {
                let mut unset = doc! {};

                if let Some(cid) = &sys.user_joined {
                    if &id == cid {
                        unset.insert("system_messages.user_joined", 1_i32);
                    }
                }

                if let Some(cid) = &sys.user_left {
                    if &id == cid {
                        unset.insert("system_messages.user_left", 1_i32);
                    }
                }

                if let Some(cid) = &sys.user_kicked {
                    if &id == cid {
                        unset.insert("system_messages.user_kicked", 1_i32);
                    }
                }

                if let Some(cid) = &sys.user_banned {
                    if &id == cid {
                        unset.insert("system_messages.user_banned", 1_i32);
                    }
                }

                if !unset.is_empty() {
                    update.insert("$unset", unset);
                }
            }

            // a deleted rules channel leaves the server without one
            if server.rules_channel.as_deref() == Some(id.as_str()) {
                match update.get_document_mut("$unset") {
                    Ok(unset) => {
                        unset.insert("rules_channel", 1_i32);
                    }
                    Err(_) => {
                        update.insert("$unset", doc! { "rules_channel": 1_i32 });
                    }
                }
            }

            self.col::<Document>("servers")
                .update_one(
                    doc! {
                        "_id": server.id
                    },
                    update,
                )
                .await
                .map_err(|_| create_database_error!("update_one", "servers"))?;
        }

        // Delete associated attachments
        self.delete_many_attachments(doc! {
            "used_for.id": &id
        })
        .await?;

        // Delete the channel itself
        query!(self, delete_one_by_id, COL, channel.id()).map(|_| ())
    }

    async fn fetch_last_message(&self, channel_id: &str) -> Result<Option<String>> {
        self.col::<Document>("messages")
            .find_one(doc! {"channel": channel_id})
            .sort(doc! {"_id": -1})
            .projection(doc! {"_id": 1})
            .await
            .map(|doc| doc.map(|d| String::from(d.get_str("_id").expect("failed to get _id"))))
            .map_err(|_| create_database_error!("find_one", "messages"))
    }

    async fn update_last_messsage_id(
        &self,
        channel_id: &str,
        message_id: Option<&str>,
    ) -> Result<()> {
        if let Some(message_id) = message_id {
            self.col::<Document>(COL)
                .update_one(
                    doc! {"_id": channel_id},
                    doc! {"$set": {"last_message_id": message_id}},
                )
                .await
                .map(|_| ())
                .map_err(|_| create_database_error!("update_one", "channels"))
        } else {
            self.col::<Document>(COL)
                .update_one(
                    doc! {"_id": channel_id},
                    doc! {"$unset": {"last_message_id": ""}},
                )
                .await
                .map(|_| ())
                .map_err(|_| create_database_error!("update_one", "channels"))
        }
    }
}

impl MongoDb {
    pub async fn delete_associated_channel_objects(&self, id: Bson) -> Result<()> {
        // Nobody follows these channels any more, and they follow nobody.
        self.col::<Document>("channel_follows")
            .delete_many(doc! {
                "$or": [ { "origin": &id }, { "channel": &id } ]
            })
            .await
            .map_err(|_| create_database_error!("delete_many", "channel_follows"))?;

        // Delete all invites to these channels.
        self.col::<Document>("channel_invites")
            .delete_many(doc! {
                "channel": &id
            })
            .await
            .map_err(|_| create_database_error!("delete_many", "channel_invites"))?;

        // Delete unread message objects on channels.
        self.col::<Document>("channel_unreads")
            .delete_many(doc! {
                "_id.channel": &id
            })
            .await
            .map_err(|_| create_database_error!("delete_many", "channel_unreads"))
            .map(|_| ())?;

        // update many attachments with parent id

        // Delete all webhooks on this channel. `id` is a single channel id
        // or an `$in` of a whole server's channels, so filter with it as is.
        self.col::<Document>("channel_webhooks")
            .delete_many(doc! {
                "channel_id": &id
            })
            .await
            .map_err(|_| create_database_error!("delete_many", "channel_webhooks"))
            .map(|_| ())
    }
}
