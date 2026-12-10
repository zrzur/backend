use std::collections::HashMap;

use bson::{Bson, Document};
use futures::StreamExt;
use mongodb::options::{Collation, CollationStrength, FindOptions};
use revolt_result::Result;

use crate::{Bot, File, Invite, Member, Message, MongoDb, Server, ServerBan, User};

use super::{staff_prefix_upper, AbstractStaffAdmin, StaffWaiting};

/// The collation of the case-blind name indexes (`username`,
/// `display_name_ci`, `name_ci`): a query must use the same one to use them
fn case_blind() -> Collation {
    Collation::builder()
        .locale("en")
        .strength(CollationStrength::Secondary)
        .build()
}

/// `{ "$gt": after, "$lt": before }` with the bounds that are given
fn id_range(before: Option<&str>, after: Option<&str>) -> Option<Document> {
    let mut range = Document::new();
    if let Some(before) = before {
        range.insert("$lt", before);
    }
    if let Some(after) = after {
        range.insert("$gt", after);
    }
    (!range.is_empty()).then_some(range)
}

fn as_u64(value: Option<&Bson>) -> u64 {
    match value {
        Some(Bson::Int32(n)) => (*n).max(0) as u64,
        Some(Bson::Int64(n)) => (*n).max(0) as u64,
        Some(Bson::Double(n)) => n.max(0.0) as u64,
        _ => 0,
    }
}

impl MongoDb {
    /// `countDocuments`, stopping at `cap`
    async fn staff_capped_count(&self, collection: &str, filter: Document, cap: u64) -> Result<u64> {
        self.col::<Document>(collection)
            .count_documents(filter)
            .limit(cap)
            .await
            .map_err(|_| create_database_error!("count_documents", "waiting"))
    }

    /// A name prefix on a case-blind index, in that index's order
    async fn staff_prefix_find<T>(
        &self,
        collection: &'static str,
        field: &str,
        prefix: &str,
        limit: usize,
    ) -> Result<Vec<T>>
    where
        T: serde::de::DeserializeOwned + Unpin + Send + Sync,
    {
        let Some(upper) = staff_prefix_upper(prefix) else {
            return Ok(vec![]);
        };
        let mut sort = Document::new();
        sort.insert(field, 1_i32);
        let mut filter = Document::new();
        filter.insert(field, doc! { "$gte": prefix, "$lt": upper });
        self.find_with_options(
            collection,
            filter,
            FindOptions::builder()
                .collation(case_blind())
                .sort(sort)
                .limit(limit as i64)
                .build(),
        )
        .await
        .map_err(|_| create_database_error!("find", collection))
    }
}

#[async_trait]
impl AbstractStaffAdmin for MongoDb {
    async fn staff_users_by_prefix(&self, prefix: &str, limit: usize) -> Result<Vec<User>> {
        // two queries, each on its own index (an `$or` with a collation
        // would leave the `_id` branch without an index)
        let mut users: Vec<User> = self.staff_prefix_find("users", "username", prefix, limit).await?;
        let by_display: Vec<User> = self
            .staff_prefix_find("users", "display_name", prefix, limit)
            .await?;
        for user in by_display {
            if !users.iter().any(|u| u.id == user.id) {
                users.push(user);
            }
        }
        users.truncate(limit);
        Ok(users)
    }

    async fn staff_servers_by_prefix(&self, prefix: &str, limit: usize) -> Result<Vec<Server>> {
        self.staff_prefix_find("servers", "name", prefix, limit).await
    }

    async fn staff_account_emails(&self, ids: &[String]) -> Result<Vec<(String, String)>> {
        if ids.is_empty() {
            return Ok(vec![]);
        }
        let mut cursor = self
            .col::<Document>("accounts")
            .find(doc! { "_id": { "$in": ids } })
            .projection(doc! { "email": 1_i32 })
            .await
            .map_err(|_| create_database_error!("find", "accounts"))?;
        // addresses are sealed (0024): open each, plain ones from before as they are
        let sealer = crate::util::sealed::sealer().await?;
        let mut out = Vec::with_capacity(ids.len());
        while let Some(Ok(mut doc)) = cursor.next().await {
            if crate::models::accounts::at_rest::open_account_document(&sealer, &mut doc).is_err() {
                continue;
            }
            if let (Ok(id), Ok(email)) = (doc.get_str("_id"), doc.get_str("email")) {
                out.push((id.to_string(), email.to_string()));
            }
        }
        Ok(out)
    }

    async fn staff_owned_servers_page(
        &self,
        owner: &str,
        after: Option<&str>,
        limit: usize,
    ) -> Result<Vec<Server>> {
        let mut filter = doc! { "owner": owner };
        if let Some(range) = id_range(None, after) {
            filter.insert("_id", range);
        }
        self.find_with_options(
            "servers",
            filter,
            FindOptions::builder()
                .sort(doc! { "_id": 1_i32 })
                .limit(limit as i64)
                .build(),
        )
        .await
        .map_err(|_| create_database_error!("find", "servers"))
    }

    async fn staff_count_owned_servers(&self, owner: &str) -> Result<u64> {
        self.col::<Document>("servers")
            .count_documents(doc! { "owner": owner })
            .await
            .map_err(|_| create_database_error!("count_documents", "servers"))
    }

    async fn staff_memberships_page(
        &self,
        user: &str,
        after: Option<&str>,
        limit: usize,
    ) -> Result<Vec<Member>> {
        let mut filter = doc! { "_id.user": user, "pending_deletion_at": { "$exists": false } };
        if let Some(after) = after {
            filter.insert("_id.server", doc! { "$gt": after });
        }
        self.find_with_options(
            "server_members",
            filter,
            FindOptions::builder()
                .sort(doc! { "_id.user": 1_i32, "_id.server": 1_i32 })
                .limit(limit as i64)
                .build(),
        )
        .await
        .map_err(|_| create_database_error!("find", "server_members"))
    }

    async fn staff_bots_page(&self, owner: &str, after: Option<&str>, limit: usize) -> Result<Vec<Bot>> {
        let mut filter = doc! { "owner": owner };
        if let Some(range) = id_range(None, after) {
            filter.insert("_id", range);
        }
        self.find_with_options(
            "bots",
            filter,
            FindOptions::builder()
                .sort(doc! { "_id": 1_i32 })
                .limit(limit as i64)
                .build(),
        )
        .await
        .map_err(|_| create_database_error!("find", "bots"))
    }

    async fn staff_count_bots(&self, owner: &str) -> Result<u64> {
        self.col::<Document>("bots")
            .count_documents(doc! { "owner": owner })
            .await
            .map_err(|_| create_database_error!("count_documents", "bots"))
    }

    async fn staff_fetch_bots(&self, ids: &[String]) -> Result<Vec<Bot>> {
        if ids.is_empty() {
            return Ok(vec![]);
        }
        self.find("bots", doc! { "_id": { "$in": ids } })
            .await
            .map_err(|_| create_database_error!("find", "bots"))
    }

    async fn staff_server_counts(&self, users: &[String]) -> Result<HashMap<String, u64>> {
        if users.is_empty() {
            return Ok(HashMap::new());
        }
        let mut cursor = self
            .col::<Document>("server_members")
            .aggregate(vec![
                doc! { "$match": {
                    "_id.user": { "$in": users },
                    "pending_deletion_at": { "$exists": false },
                } },
                doc! { "$group": { "_id": "$_id.user", "n": { "$sum": 1_i32 } } },
            ])
            .await
            .map_err(|_| create_database_error!("aggregate", "server_members"))?;
        let mut out = HashMap::new();
        while let Some(Ok(doc)) = cursor.next().await {
            if let Ok(user) = doc.get_str("_id") {
                out.insert(user.to_string(), as_u64(doc.get("n")));
            }
        }
        Ok(out)
    }

    async fn staff_messages_by_author(
        &self,
        author: &str,
        channel: Option<&str>,
        before: Option<&str>,
        after: Option<&str>,
        limit: usize,
    ) -> Result<Vec<Message>> {
        let mut filter = doc! { "author": author };
        if let Some(channel) = channel {
            filter.insert("channel", channel);
        }
        if let Some(range) = id_range(before, after) {
            filter.insert("_id", range);
        }
        self.find_with_options(
            "messages",
            filter,
            FindOptions::builder()
                .sort(doc! { "_id": -1_i32 })
                .limit(limit as i64)
                .build(),
        )
        .await
        .map_err(|_| create_database_error!("find", "messages"))
    }

    async fn staff_messages_in_channel(
        &self,
        channel: &str,
        before: Option<&str>,
        after: Option<&str>,
        limit: usize,
    ) -> Result<Vec<Message>> {
        let mut filter = doc! { "channel": channel };
        if let Some(range) = id_range(before, after) {
            filter.insert("_id", range);
        }
        self.find_with_options(
            "messages",
            filter,
            FindOptions::builder()
                .sort(doc! { "_id": -1_i32 })
                .limit(limit as i64)
                .build(),
        )
        .await
        .map_err(|_| create_database_error!("find", "messages"))
    }

    async fn staff_files_by_uploader(
        &self,
        uploader: &str,
        before: Option<&str>,
        limit: usize,
    ) -> Result<Vec<File>> {
        let mut filter = doc! { "uploader_id": uploader };
        if let Some(range) = id_range(before, None) {
            filter.insert("_id", range);
        }
        self.find_with_options(
            "attachments",
            filter,
            FindOptions::builder()
                .sort(doc! { "_id": -1_i32 })
                .limit(limit as i64)
                .build(),
        )
        .await
        .map_err(|_| create_database_error!("find", "attachments"))
    }

    async fn staff_fetch_file(&self, id: &str) -> Result<File> {
        self.find_one::<File>("attachments", doc! { "_id": id })
            .await
            .map_err(|_| create_database_error!("find_one", "attachments"))?
            .ok_or_else(|| create_error!(NotFound))
    }

    async fn staff_bans_page(
        &self,
        server: &str,
        after: Option<&str>,
        limit: usize,
    ) -> Result<Vec<ServerBan>> {
        let mut filter = doc! { "_id.server": server };
        if let Some(after) = after {
            filter.insert("_id.user", doc! { "$gt": after });
        }
        self.find_with_options(
            "server_bans",
            filter,
            FindOptions::builder()
                .sort(doc! { "_id.server": 1_i32, "_id.user": 1_i32 })
                .limit(limit as i64)
                .build(),
        )
        .await
        .map_err(|_| create_database_error!("find", "server_bans"))
    }

    async fn staff_invites_page(
        &self,
        server: &str,
        after: Option<&str>,
        limit: usize,
    ) -> Result<Vec<Invite>> {
        let mut filter = doc! { "server": server };
        if let Some(range) = id_range(None, after) {
            filter.insert("_id", range);
        }
        self.find_with_options(
            "channel_invites",
            filter,
            FindOptions::builder()
                .sort(doc! { "server": 1_i32, "_id": 1_i32 })
                .limit(limit as i64)
                .build(),
        )
        .await
        .map_err(|_| create_database_error!("find", "channel_invites"))
    }

    async fn staff_waiting(&self, cap: u64) -> Result<StaffWaiting> {
        let open_cases = [
            "Submitted",
            "Queued",
            "UnderReview",
            "MoreInfoRequired",
            "Escalated",
            "Appealed",
        ];
        Ok(StaffWaiting {
            tickets: self
                .staff_capped_count("support_tickets", doc! { "status": "Open", "waiting": true }, cap)
                .await?,
            cases: self
                .staff_capped_count("safety_cases", doc! { "status": { "$in": open_cases.to_vec() } }, cap)
                .await?,
            appeals: self
                .staff_capped_count("safety_appeals", doc! { "status": "Pending" }, cap)
                .await?,
            verifications: self
                .staff_capped_count("bot_verifications", doc! { "status": "Pending" }, cap)
                .await?,
            discover: self
                .staff_capped_count(
                    "discover_requests",
                    doc! { "status": { "$in": ["Pending", "UnderReview"] } },
                    cap,
                )
                .await?,
            designs: self
                .staff_capped_count("community_items", doc! { "status": "PendingReview" }, cap)
                .await?,
            applications: self
                .staff_capped_count(
                    "badge_applications",
                    doc! { "status": { "$in": ["Submitted", "InReview"] } },
                    cap,
                )
                .await?,
            team_applications: self
                .staff_capped_count(
                    "team_applications",
                    doc! { "status": { "$in": ["Open", "Interview"] } },
                    cap,
                )
                .await?,
        })
    }
}
