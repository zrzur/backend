use ::mongodb::options::{Collation, CollationStrength, FindOneOptions, FindOptions};
use futures::StreamExt;
use iso8601_timestamp::Timestamp;
use revolt_result::Result;

use crate::DocumentId;
use crate::IntoDocumentPath;
use crate::MongoDb;
use crate::{FieldsUser, PartialUser, RelationshipStatus, User};

use super::AbstractUsers;

static COL: &str = "users";

#[async_trait]
impl AbstractUsers for MongoDb {
    /// Insert a new user into the database
    async fn insert_user(&self, user: &User) -> Result<()> {
        query!(self, insert_one, COL, &user).map(|_| ())
    }

    /// Fetch a user from the database
    async fn fetch_user(&self, id: &str) -> Result<User> {
        query!(self, find_one_by_id, COL, id)?.ok_or_else(|| create_error!(NotFound))
    }

    /// Fetch a user from the database by their username
    async fn fetch_user_by_username(&self, username: &str, discriminator: &str) -> Result<User> {
        query!(
            self,
            find_one_with_options,
            COL,
            doc! {
                "username": username,
                "discriminator": discriminator
            },
            FindOneOptions::builder()
                .collation(
                    Collation::builder()
                        .locale("en")
                        .strength(CollationStrength::Secondary)
                        .build(),
                )
                .build()
        )?
        .ok_or_else(|| create_error!(NotFound))
    }

    /// Accounts by id, oldest first, without the bits in `bit`
    async fn fetch_users_without_badge(
        &self,
        after: Option<&str>,
        before: &str,
        bit: u32,
        limit: usize,
    ) -> Result<Vec<User>> {
        let mut range = doc! { "$lt": before };
        if let Some(after) = after {
            range.insert("$gt", after);
        }
        self.find_with_options(
            COL,
            doc! {
                "_id": range,
                "bot": { "$exists": false },
                // `$bitsAllClear` skips accounts with no badges at all
                "badges": { "$not": { "$bitsAnySet": bit as i64 } },
            },
            FindOptions::builder()
                .sort(doc! { "_id": 1 })
                .limit(limit as i64)
                .build(),
        )
        .await
        .map_err(|_| create_database_error!("find", COL))
    }

    /// Fetch multiple users by their ids
    async fn fetch_users<'a>(&self, ids: &'a [String]) -> Result<Vec<User>> {
        Ok(self
            .col::<User>(COL)
            .find(doc! {
                "_id": {
                    "$in": ids
                }
            })
            .await
            .map_err(|_| create_database_error!("find", COL))?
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

    /// Fetch the users wearing a server's tag
    async fn fetch_users_wearing_server_tag(&self, server: &str) -> Result<Vec<User>> {
        Ok(self
            .col::<User>(COL)
            .find(doc! { "server_tag.server": server })
            .await
            .map_err(|_| create_database_error!("find", COL))?
            .filter_map(|user| async { user.ok() })
            .collect::<Vec<User>>()
            .await)
    }

    /// Fetch all discriminators in use for a username
    async fn fetch_discriminators_in_use(&self, username: &str) -> Result<Vec<String>> {
        #[derive(Deserialize)]
        struct UserDocument {
            discriminator: String,
        }

        Ok(self
            .col::<UserDocument>(COL)
            .find(doc! {
                "username": username
            })
            .with_options(
                FindOptions::builder()
                    .collation(
                        Collation::builder()
                            .locale("en")
                            .strength(CollationStrength::Secondary)
                            .build(),
                    )
                    .projection(doc! { "_id": 0, "discriminator": 1 })
                    .build(),
            )
            .await
            .map_err(|_| create_database_error!("find", COL))?
            .filter_map(|s| async { s.ok() })
            .collect::<Vec<UserDocument>>()
            .await
            .into_iter()
            .map(|user| user.discriminator)
            .collect::<Vec<String>>())
    }

    /// The people (not bots) who hold a username in any capitals
    async fn fetch_people_with_username(&self, username: &str) -> Result<Vec<(String, String)>> {
        #[derive(Deserialize)]
        struct UserDocument {
            #[serde(rename = "_id")]
            id: String,
            discriminator: String,
        }

        Ok(self
            .col::<UserDocument>(COL)
            .find(doc! {
                "username": username,
                "bot": { "$exists": false }
            })
            .with_options(
                FindOptions::builder()
                    .collation(
                        Collation::builder()
                            .locale("en")
                            .strength(CollationStrength::Secondary)
                            .build(),
                    )
                    .projection(doc! { "_id": 1, "discriminator": 1 })
                    .build(),
            )
            .await
            .map_err(|_| create_database_error!("find", COL))?
            .filter_map(|s| async { s.ok() })
            .collect::<Vec<UserDocument>>()
            .await
            .into_iter()
            .map(|user| (user.id, user.discriminator))
            .collect())
    }

    /// Fetch ids of users that both users are friends with
    async fn fetch_mutual_user_ids(&self, user_a: &str, user_b: &str) -> Result<Vec<String>> {
        Ok(self
            .col::<DocumentId>(COL)
            .find(doc! {
                "$and": [
                    { "relations": { "$elemMatch": { "_id": &user_a, "status": "Friend" } } },
                    { "relations": { "$elemMatch": { "_id": &user_b, "status": "Friend" } } }
                ]
            })
            .with_options(FindOptions::builder().projection(doc! { "_id": 1 }).build())
            .await
            .map_err(|_| create_database_error!("find", COL))?
            .filter_map(|s| async { s.ok() })
            .map(|user| user.id)
            .collect()
            .await)
    }

    /// Fetch ids of channels that both users are in
    async fn fetch_mutual_channel_ids(&self, user_a: &str, user_b: &str) -> Result<Vec<String>> {
        Ok(self
            .col::<DocumentId>("channels")
            .find(doc! {
                "channel_type": {
                    "$in": ["Group", "DirectMessage"]
                },
                "recipients": {
                    "$all": [ user_a, user_b ]
                }
            })
            .with_options(FindOptions::builder().projection(doc! { "_id": 1 }).build())
            .await
            .map_err(|_| create_database_error!("find", "channels"))?
            .filter_map(|s| async { s.ok() })
            .map(|user| user.id)
            .collect()
            .await)
    }

    /// Fetch ids of servers that both users share
    async fn fetch_mutual_server_ids(&self, user_a: &str, user_b: &str) -> Result<Vec<String>> {
        Ok(self
            .col::<DocumentId>("server_members")
            .aggregate(vec![
                doc! {
                    "$match": {
                        "_id.user": user_a
                    }
                },
                doc! {
                    "$lookup": {
                        "from": "server_members",
                        "as": "members",
                        "let": {
                            "server": "$_id.server"
                        },
                        "pipeline": [
                            {
                                "$match": {
                                    "$expr": {
                                        "$and": [
                                            { "$eq": [ "$_id.user", user_b ] },
                                            { "$eq": [ "$_id.server", "$$server" ] }
                                        ]
                                    }
                                }
                            }
                        ]
                    }
                },
                doc! {
                    "$match": {
                        "members": {
                            "$size": 1_i32
                        }
                    }
                },
                doc! {
                    "$project": {
                        "_id": "$_id.server"
                    }
                },
            ])
            .await
            .map_err(|_| create_database_error!("aggregate", "server_members"))?
            .filter_map(|s| async { s.ok() })
            .filter_map(|doc| async move { doc.get_str("_id").map(|id| id.to_string()).ok() })
            .collect()
            .await)
    }

    /// Update a user by their id given some data
    async fn update_user(
        &self,
        id: &str,
        partial: &PartialUser,
        remove: Vec<FieldsUser>,
    ) -> Result<()> {
        // the status emoji and expiry go with the status text
        let mut paths: Vec<&dyn IntoDocumentPath> =
            remove.iter().map(|x| x as &dyn IntoDocumentPath).collect();
        if remove.contains(&FieldsUser::StatusText) {
            paths.push(&STATUS_EMOJI);
            paths.push(&STATUS_EXPIRES_AT);
        }

        if remove.contains(&FieldsUser::StatusText) && partial.status.is_some() {
            // workaround to fix mongo conflicting the same item
            let _: Result<()> = query!(
                self,
                update_one_by_id,
                COL,
                id,
                PartialUser {
                    ..Default::default()
                },
                paths,
                None
            )
            .map(|_| ());

            query!(self, update_one_by_id, COL, id, partial, vec![], None).map(|_| ())
        } else {
            query!(self, update_one_by_id, COL, id, partial, paths, None).map(|_| ())
        }
    }

    /// Users whose status text expired, at most `limit` (index
    /// `status_expires_at`)
    async fn fetch_expired_status_ids(&self, now: Timestamp, limit: i64) -> Result<Vec<String>> {
        Ok(self
            .col::<DocumentId>(COL)
            .find(expired_status(now)?)
            .with_options(
                FindOptions::builder()
                    .projection(doc! { "_id": 1 })
                    .limit(limit)
                    .build(),
            )
            .await
            .map_err(|_| create_database_error!("find", COL))?
            .filter_map(|s| async { s.ok() })
            .map(|user| user.id)
            .collect()
            .await)
    }

    /// Clear one status if it is still expired: the filter is applied again
    /// in the write, so a status set after the look stays
    async fn clear_expired_status(&self, id: &str, now: Timestamp) -> Result<bool> {
        let mut filter = expired_status(now)?;
        filter.insert("_id", id);
        let result = self
            .col::<User>(COL)
            .update_one(
                filter,
                doc! { "$unset": {
                    "status.text": 1_i32,
                    "status.emoji": 1_i32,
                    "status.expires_at": 1_i32,
                } },
            )
            .await
            .map_err(|_| create_database_error!("update_one", COL))?;
        Ok(result.modified_count == 1)
    }

    /// Set relationship with another user
    ///
    /// This should use pull_relationship if relationship is None.
    async fn set_relationship(
        &self,
        user_id: &str,
        target_id: &str,
        relationship: &RelationshipStatus,
    ) -> Result<()> {
        if let RelationshipStatus::None = relationship {
            return self.pull_relationship(user_id, target_id).await;
        }

        self.col::<User>(COL)
            .update_one(
                doc! {
                    "_id": user_id
                },
                vec![doc! {
                    "$set": {
                        "relations": {
                            "$concatArrays": [
                                {
                                    "$ifNull": [
                                        {
                                            "$filter": {
                                                "input": "$relations",
                                                "cond": {
                                                    "$ne": [
                                                        "$$this._id",
                                                        target_id
                                                    ]
                                                }
                                            }
                                        },
                                        []
                                    ]
                                },
                                [
                                    {
                                        "_id": target_id,
                                        "status": format!("{relationship:?}")
                                    }
                                ]
                            ]
                        }
                    }
                }],
            )
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("update_one", "user"))
    }

    /// Remove relationship with another user
    async fn pull_relationship(&self, user_id: &str, target_id: &str) -> Result<()> {
        self.col::<User>(COL)
            .update_one(
                doc! {
                    "_id": user_id
                },
                doc! {
                    "$pull": {
                        "relations": {
                            "_id": target_id
                        }
                    }
                },
            )
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("update_one", COL))
    }

    async fn mark_friend_request_spam(&self, user_id: &str, target_id: &str) -> Result<()> {
        self.col::<User>(COL)
            .update_one(
                doc! {
                    "_id": user_id,
                    "relations": {
                        "$elemMatch": { "_id": target_id, "status": "Incoming" }
                    }
                },
                doc! {
                    "$set": { "relations.$.spam": true }
                },
            )
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("update_one", COL))
    }

    async fn add_ignored_user(&self, user_id: &str, target_id: &str) -> Result<()> {
        self.col::<User>(COL)
            .update_one(
                doc! { "_id": user_id },
                doc! { "$addToSet": { "ignored": target_id } },
            )
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("update_one", COL))
    }

    async fn remove_ignored_user(&self, user_id: &str, target_id: &str) -> Result<()> {
        self.col::<User>(COL)
            .update_one(
                doc! { "_id": user_id },
                doc! { "$pull": { "ignored": target_id } },
            )
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("update_one", COL))
    }

    async fn fetch_ignorers_of(&self, target_id: &str, among: &[String]) -> Result<Vec<String>> {
        if among.is_empty() {
            return Ok(vec![]);
        }
        Ok(self
            .col::<DocumentId>(COL)
            .find(doc! {
                "_id": { "$in": among },
                "ignored": target_id,
            })
            .with_options(FindOptions::builder().projection(doc! { "_id": 1 }).build())
            .await
            .map_err(|_| create_database_error!("find", COL))?
            .filter_map(|s| async { s.ok() })
            .map(|user| user.id)
            .collect()
            .await)
    }

    /// Delete a user by their id
    async fn delete_user(&self, id: &str) -> Result<()> {
        query!(self, delete_one_by_id, COL, id).map(|_| ())
    }

    /// Removes all relationships with the user from the list of users
    async fn clear_user_relationships(&self, target_id: &str, user_ids: Vec<String>) -> Result<()> {
        self.col::<User>(COL)
            .update_many(
                doc! { "_id": { "$in": user_ids } },
                doc! {
                    "$pull": {
                        "relations": {
                            "_id": target_id.to_string()
                        }
                    }
                },
            )
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("bulk_write", COL))
    }
}

/// Users whose status expired at or before `now`. The expiry is stored as
/// int64 millis or as text depending on how it was written, so both forms
/// are matched (as the poll queries do).
fn expired_status(now: Timestamp) -> Result<bson::Document> {
    let millis = now.duration_since(Timestamp::UNIX_EPOCH).whole_milliseconds() as i64;
    let text = bson::to_bson(&now).map_err(|_| create_database_error!("to_bson", COL))?;
    Ok(doc! {
        "$or": [
            { "status.expires_at": { "$lte": millis } },
            { "status.expires_at": { "$lte": text } },
        ]
    })
}

/// A status path that has no `FieldsUser` of its own
struct StatusPath(&'static str);
static STATUS_EMOJI: StatusPath = StatusPath("status.emoji");
static STATUS_EXPIRES_AT: StatusPath = StatusPath("status.expires_at");

impl IntoDocumentPath for StatusPath {
    fn as_path(&self) -> Option<&'static str> {
        Some(self.0)
    }
}

impl IntoDocumentPath for FieldsUser {
    fn as_path(&self) -> Option<&'static str> {
        Some(match self {
            FieldsUser::Avatar => "avatar",
            FieldsUser::ProfileBackground => "profile.background",
            FieldsUser::ProfileContent => "profile.content",
            FieldsUser::StatusPresence => "status.presence",
            FieldsUser::StatusText => "status.text",
            FieldsUser::DisplayName => "display_name",
            FieldsUser::Pronouns => "pronouns",
            FieldsUser::Style => "style",
            FieldsUser::ServerTag => "server_tag",
            FieldsUser::Suspension => "suspended_until",
            FieldsUser::None => "none",
        })
    }
}
