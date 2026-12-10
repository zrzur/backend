use bson::{Bson, Document};
use futures::StreamExt;
use mongodb::options::FindOptions;
use revolt_models::v0::SafetyStatus;
use revolt_result::Result;

use crate::{
    Bot, MongoDb, PlatformAuditEntry, Server, StaffCollectionStat, StaffCounted, StaffDbStats,
    StaffGrant, StaffPanelGate, StaffRanks, StaffSession, User, PANEL_GATE_ID,
    STAFF_DB_COLLECTIONS,
};

/// Statuses of a case someone still has to work on
const OPEN_SAFETY: [SafetyStatus; 6] = [
    SafetyStatus::Submitted,
    SafetyStatus::Queued,
    SafetyStatus::UnderReview,
    SafetyStatus::MoreInfoRequired,
    SafetyStatus::Escalated,
    SafetyStatus::Appealed,
];

fn as_u64(value: Option<&Bson>) -> Option<u64> {
    match value? {
        Bson::Int32(n) => Some(*n as u64),
        Bson::Int64(n) => Some(*n as u64),
        Bson::Double(n) => Some(*n as u64),
        _ => None,
    }
}

/// The filter for one document of the data browser: `_id`, or the two
/// parts of a member's id (`<server>:<user>`)
fn data_id_filter(collection: &str, id: &str) -> Document {
    if collection == "server_members" {
        let (server, user) = id.split_once(':').unwrap_or((id, ""));
        doc! { "_id.server": server, "_id.user": user }
    } else {
        doc! { "_id": id }
    }
}

/// Set a dotted path in a BSON document, making documents on the way;
/// `false` when a step on the way is no document
fn bson_set_path(doc: &mut Document, path: &str, value: Bson) -> bool {
    match path.split_once('.') {
        None => {
            doc.insert(path, value);
            true
        }
        Some((head, rest)) => {
            if !doc.contains_key(head) {
                doc.insert(head, Document::new());
            }
            match doc.get_mut(head) {
                Some(Bson::Document(inner)) => bson_set_path(inner, rest, value),
                _ => false,
            }
        }
    }
}

fn bson_unset_path(doc: &mut Document, path: &str) {
    match path.split_once('.') {
        None => {
            doc.remove(path);
        }
        Some((head, rest)) => {
            if let Some(Bson::Document(inner)) = doc.get_mut(head) {
                bson_unset_path(inner, rest);
            }
        }
    }
}

/// Whether a document of `collection` still loads as its model
fn data_loads(collection: &str, doc: &Document) -> bool {
    fn loads<T: serde::de::DeserializeOwned>(doc: &Document) -> bool {
        bson::from_document::<T>(doc.clone()).is_ok()
    }
    match collection {
        "users" => loads::<crate::User>(doc),
        "accounts" => loads::<crate::Account>(doc),
        "sessions" => loads::<crate::Session>(doc),
        "servers" => loads::<crate::Server>(doc),
        "channels" => loads::<crate::Channel>(doc),
        "server_members" => loads::<crate::Member>(doc),
        "messages" => loads::<crate::Message>(doc),
        "bots" => loads::<crate::Bot>(doc),
        "channel_invites" => loads::<crate::Invite>(doc),
        "emojis" => loads::<crate::Emoji>(doc),
        "channel_webhooks" => loads::<crate::Webhook>(doc),
        "safety_reports" => loads::<crate::Report>(doc),
        "support_tickets" => loads::<crate::SupportTicket>(doc),
        "attachments" => loads::<crate::File>(doc),
        _ => false,
    }
}

fn to_json(doc: Document) -> serde_json::Value {
    Bson::Document(doc).into_relaxed_extjson()
}

use super::{AbstractPlatformStaff, PlatformAuditQuery};

static GRANTS: &str = "platform_staff";
static SESSIONS: &str = "staff_sessions";
static AUDIT: &str = "platform_audit";
static RANKS: &str = "staff_ranks";
static SETTINGS: &str = "staff_settings";

fn is_duplicate(error: &mongodb::error::Error) -> bool {
    error.to_string().contains("E11000")
}

#[async_trait]
impl AbstractPlatformStaff for MongoDb {
    async fn fetch_staff_grant(&self, user_id: &str) -> Result<Option<StaffGrant>> {
        query!(self, find_one_by_id, GRANTS, user_id)
    }

    async fn fetch_staff_grants(&self) -> Result<Vec<StaffGrant>> {
        self.find_with_options(
            GRANTS,
            doc! {},
            FindOptions::builder()
                .sort(doc! { "updated_at": -1 })
                .limit(500)
                .build(),
        )
        .await
        .map_err(|_| create_database_error!("find", GRANTS))
    }

    async fn save_staff_grant(
        &self,
        grant: &StaffGrant,
        expected_version: Option<i64>,
    ) -> Result<bool> {
        let col = self.col::<StaffGrant>(GRANTS);
        match expected_version {
            None => match col.insert_one(grant).await {
                Ok(_) => Ok(true),
                Err(error) if is_duplicate(&error) => Ok(false),
                Err(_) => Err(create_database_error!("insert_one", GRANTS)),
            },
            Some(version) => col
                .replace_one(doc! { "_id": &grant.id, "version": version }, grant)
                .await
                .map(|result| result.matched_count == 1)
                .map_err(|_| create_database_error!("replace_one", GRANTS)),
        }
    }

    async fn claim_staff_totp_step(&self, user_id: &str, step: u64) -> Result<bool> {
        self.col::<StaffGrant>(GRANTS)
            .update_one(
                doc! { "_id": user_id, "last_totp_step": { "$lt": step as i64 } },
                doc! { "$set": { "last_totp_step": step as i64 } },
            )
            .await
            .map(|result| result.modified_count == 1)
            .map_err(|_| create_database_error!("update_one", GRANTS))
    }

    async fn fetch_staff_ranks(&self, user_id: &str) -> Result<Option<StaffRanks>> {
        query!(self, find_one_by_id, RANKS, user_id)
    }

    async fn fetch_all_staff_ranks(&self) -> Result<Vec<StaffRanks>> {
        self.find_with_options(
            RANKS,
            doc! {},
            FindOptions::builder()
                .sort(doc! { "updated_at": -1 })
                .limit(1000)
                .build(),
        )
        .await
        .map_err(|_| create_database_error!("find", RANKS))
    }

    async fn save_staff_ranks(
        &self,
        ranks: &StaffRanks,
        expected_version: Option<i64>,
    ) -> Result<bool> {
        let col = self.col::<StaffRanks>(RANKS);
        match expected_version {
            None => match col.insert_one(ranks).await {
                Ok(_) => Ok(true),
                Err(error) if is_duplicate(&error) => Ok(false),
                Err(_) => Err(create_database_error!("insert_one", RANKS)),
            },
            Some(version) => col
                .replace_one(doc! { "_id": &ranks.id, "version": version }, ranks)
                .await
                .map(|result| result.matched_count == 1)
                .map_err(|_| create_database_error!("replace_one", RANKS)),
        }
    }

    async fn fetch_staff_panel_gate(&self) -> Result<Option<StaffPanelGate>> {
        query!(self, find_one_by_id, SETTINGS, PANEL_GATE_ID)
    }

    async fn save_staff_panel_gate(
        &self,
        gate: &StaffPanelGate,
        expected_version: Option<i64>,
    ) -> Result<bool> {
        let col = self.col::<StaffPanelGate>(SETTINGS);
        match expected_version {
            None => match col.insert_one(gate).await {
                Ok(_) => Ok(true),
                Err(error) if is_duplicate(&error) => Ok(false),
                Err(_) => Err(create_database_error!("insert_one", SETTINGS)),
            },
            Some(version) => col
                .replace_one(doc! { "_id": PANEL_GATE_ID, "version": version }, gate)
                .await
                .map(|result| result.matched_count == 1)
                .map_err(|_| create_database_error!("replace_one", SETTINGS)),
        }
    }

    async fn insert_staff_session(&self, session: &StaffSession) -> Result<()> {
        query!(self, insert_one, SESSIONS, &session).map(|_| ())
    }

    async fn fetch_staff_session_by_hash(&self, token_hash: &str) -> Result<Option<StaffSession>> {
        query!(self, find_one, SESSIONS, doc! { "token_hash": token_hash })
    }

    async fn touch_staff_session(&self, id: &str, at: i64) -> Result<()> {
        self.col::<StaffSession>(SESSIONS)
            .update_one(doc! { "_id": id }, doc! { "$set": { "last_seen_at": at } })
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("update_one", SESSIONS))
    }

    async fn set_staff_step_up(&self, id: &str, at: i64, until: i64) -> Result<()> {
        self.col::<StaffSession>(SESSIONS)
            .update_one(
                doc! { "_id": id },
                doc! { "$set": { "step_up_until": until, "step_up_at": at } },
            )
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("update_one", SESSIONS))
    }

    async fn consume_staff_step_up(&self, id: &str, now: i64) -> Result<bool> {
        self.col::<StaffSession>(SESSIONS)
            .update_one(
                doc! { "_id": id, "step_up_until": { "$gt": now } },
                doc! { "$unset": { "step_up_until": 1 } },
            )
            .await
            .map(|result| result.modified_count == 1)
            .map_err(|_| create_database_error!("update_one", SESSIONS))
    }

    async fn revoke_staff_session(&self, id: &str, at: i64) -> Result<()> {
        self.col::<StaffSession>(SESSIONS)
            .update_one(
                doc! { "_id": id, "revoked_at": { "$exists": false } },
                doc! { "$set": { "revoked_at": at } },
            )
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("update_one", SESSIONS))
    }

    async fn revoke_staff_sessions_for_user(&self, user_id: &str, at: i64) -> Result<usize> {
        self.col::<StaffSession>(SESSIONS)
            .update_many(
                doc! { "user_id": user_id, "revoked_at": { "$exists": false } },
                doc! { "$set": { "revoked_at": at } },
            )
            .await
            .map(|result| result.modified_count as usize)
            .map_err(|_| create_database_error!("update_many", SESSIONS))
    }

    async fn delete_staff_sessions_for_user(&self, user_id: &str) -> Result<usize> {
        self.col::<StaffSession>(SESSIONS)
            .delete_many(doc! { "user_id": user_id })
            .await
            .map(|result| result.deleted_count as usize)
            .map_err(|_| create_database_error!("delete_many", SESSIONS))
    }

    async fn fetch_desk_session(
        &self,
        user_id: &str,
        bot_id: &str,
        now: i64,
    ) -> Result<Option<StaffSession>> {
        let mut found: Vec<StaffSession> = self
            .find_with_options(
                SESSIONS,
                doc! {
                    "user_id": user_id,
                    "kind": "desk",
                    "bot_id": bot_id,
                    "revoked_at": { "$exists": false },
                    "expires_at": { "$gt": now },
                },
                FindOptions::builder()
                    .sort(doc! { "created_at": -1 })
                    .limit(1)
                    .build(),
            )
            .await
            .map_err(|_| create_database_error!("find", SESSIONS))?;
        Ok(found.pop())
    }

    async fn revoke_desk_sessions_for_user(&self, user_id: &str, at: i64) -> Result<usize> {
        self.col::<StaffSession>(SESSIONS)
            .update_many(
                doc! { "user_id": user_id, "kind": "desk", "revoked_at": { "$exists": false } },
                doc! { "$set": { "revoked_at": at } },
            )
            .await
            .map(|result| result.modified_count as usize)
            .map_err(|_| create_database_error!("update_many", SESSIONS))
    }

    async fn fetch_staff_sessions_for_user(
        &self,
        user_id: &str,
        now: i64,
    ) -> Result<Vec<StaffSession>> {
        self.find_with_options(
            SESSIONS,
            doc! {
                "user_id": user_id,
                "revoked_at": { "$exists": false },
                "expires_at": { "$gt": now },
            },
            FindOptions::builder()
                .sort(doc! { "created_at": -1 })
                .limit(50)
                .build(),
        )
        .await
        .map_err(|_| create_database_error!("find", SESSIONS))
    }

    async fn fetch_last_platform_audit(&self) -> Result<Option<PlatformAuditEntry>> {
        let mut last: Vec<PlatformAuditEntry> = self
            .find_with_options(
                AUDIT,
                doc! {},
                FindOptions::builder().sort(doc! { "seq": -1 }).limit(1).build(),
            )
            .await
            .map_err(|_| create_database_error!("find", AUDIT))?;
        Ok(last.pop())
    }

    async fn insert_platform_audit(&self, entry: &PlatformAuditEntry) -> Result<bool> {
        match self.col::<PlatformAuditEntry>(AUDIT).insert_one(entry).await {
            Ok(_) => Ok(true),
            Err(error) if is_duplicate(&error) => Ok(false),
            Err(_) => Err(create_database_error!("insert_one", AUDIT)),
        }
    }

    async fn fetch_platform_audit(
        &self,
        query: PlatformAuditQuery,
    ) -> Result<Vec<PlatformAuditEntry>> {
        let mut filter = doc! {};
        if let Some(before) = query.before_seq {
            filter.insert("seq", doc! { "$lt": before });
        }
        if let Some(actor) = query.actor_id {
            filter.insert("actor_id", actor);
        }
        if let Some(target) = query.target_id {
            filter.insert("target_id", target);
        }
        if let Some(prefix) = query.action_prefix {
            // actions are dotted lowercase words: only those are searched for
            if prefix.chars().all(|c| c.is_ascii_lowercase() || c == '.' || c == '_') {
                filter.insert(
                    "action",
                    doc! { "$regex": format!("^{}", regex::escape(&prefix)) },
                );
            } else {
                return Ok(vec![]);
            }
        }
        self.find_with_options(
            AUDIT,
            filter,
            FindOptions::builder()
                .sort(doc! { "seq": -1 })
                .limit(query.limit as i64)
                .build(),
        )
        .await
        .map_err(|_| create_database_error!("find", AUDIT))
    }

    async fn fetch_platform_audit_range(
        &self,
        from_seq: i64,
        limit: usize,
    ) -> Result<Vec<PlatformAuditEntry>> {
        self.find_with_options(
            AUDIT,
            doc! { "seq": { "$gte": from_seq } },
            FindOptions::builder()
                .sort(doc! { "seq": 1 })
                .limit(limit as i64)
                .build(),
        )
        .await
        .map_err(|_| create_database_error!("find", AUDIT))
    }

    async fn staff_count(
        &self,
        what: StaffCounted,
        from_id: Option<&str>,
        to_id: Option<&str>,
    ) -> Result<u64> {
        let col = self.col::<Document>(what.collection());
        if from_id.is_none() && to_id.is_none() {
            return col
                .estimated_document_count()
                .await
                .map_err(|_| create_database_error!("estimated_document_count", what.collection()));
        }
        let mut range = doc! {};
        if let Some(from) = from_id {
            range.insert("$gte", from);
        }
        if let Some(to) = to_id {
            range.insert("$lt", to);
        }
        col.count_documents(doc! { "_id": range })
            .await
            .map_err(|_| create_database_error!("count_documents", what.collection()))
    }

    async fn staff_open_safety_cases(&self) -> Result<u64> {
        let statuses: Vec<Bson> = OPEN_SAFETY
            .iter()
            .filter_map(|s| bson::to_bson(s).ok())
            .collect();
        self.col::<Document>("safety_cases")
            .count_documents(doc! { "status": { "$in": statuses } })
            .await
            .map_err(|_| create_database_error!("count_documents", "safety_cases"))
    }

    async fn staff_channel_types(&self) -> Result<Vec<(String, u64)>> {
        let mut cursor = self
            .col::<Document>("channels")
            .aggregate(vec![
                doc! { "$group": { "_id": "$channel_type", "n": { "$sum": 1 } } },
                doc! { "$sort": { "n": -1 } },
            ])
            .await
            .map_err(|_| create_database_error!("aggregate", "channels"))?;
        let mut out = vec![];
        while let Some(Ok(doc)) = cursor.next().await {
            let kind = doc.get_str("_id").unwrap_or("Unknown").to_string();
            out.push((kind, as_u64(doc.get("n")).unwrap_or(0)));
        }
        Ok(out)
    }

    async fn staff_list_users(&self, before: Option<&str>, limit: usize) -> Result<Vec<User>> {
        let filter = match before {
            Some(id) => doc! { "_id": { "$lt": id } },
            None => doc! {},
        };
        self.find_with_options(
            "users",
            filter,
            FindOptions::builder()
                .sort(doc! { "_id": -1 })
                .limit(limit as i64)
                .build(),
        )
        .await
        .map_err(|_| create_database_error!("find", "users"))
    }

    async fn staff_list_servers(
        &self,
        query: Option<&str>,
        before: Option<&str>,
        limit: usize,
    ) -> Result<Vec<Server>> {
        let mut filter = doc! {};
        if let Some(query) = query.map(str::trim).filter(|q| !q.is_empty()) {
            let name = doc! { "name": { "$regex": regex::escape(query), "$options": "i" } };
            filter = if query.len() == 26 {
                doc! { "$or": [ { "_id": query }, name ] }
            } else {
                name
            };
        }
        if let Some(id) = before {
            filter.insert("_id", doc! { "$lt": id });
        }
        self.find_with_options(
            "servers",
            filter,
            FindOptions::builder()
                .sort(doc! { "_id": -1 })
                .limit(limit as i64)
                .build(),
        )
        .await
        .map_err(|_| create_database_error!("find", "servers"))
    }

    async fn staff_list_bots(
        &self,
        query: Option<&str>,
        before: Option<&str>,
        limit: usize,
    ) -> Result<Vec<Bot>> {
        let mut filter = doc! {};
        if let Some(query) = query.map(str::trim).filter(|q| !q.is_empty()) {
            filter = doc! { "$or": [ { "_id": query }, { "owner": query } ] };
        }
        if let Some(id) = before {
            filter.insert("_id", doc! { "$lt": id });
        }
        self.find_with_options(
            "bots",
            filter,
            FindOptions::builder()
                .sort(doc! { "_id": -1 })
                .limit(limit as i64)
                .build(),
        )
        .await
        .map_err(|_| create_database_error!("find", "bots"))
    }

    async fn staff_db_stats(&self) -> Result<StaffDbStats> {
        let stats = self
            .db()
            .run_command(doc! { "dbStats": 1 })
            .await
            .map_err(|_| create_database_error!("dbStats", "database"))?;
        let mut collections = Vec::with_capacity(STAFF_DB_COLLECTIONS.len());
        for name in STAFF_DB_COLLECTIONS {
            let documents = self
                .col::<Document>(name)
                .estimated_document_count()
                .await
                .unwrap_or(0);
            collections.push(StaffCollectionStat {
                name: name.to_string(),
                documents,
                size_bytes: None,
            });
        }
        Ok(StaffDbStats {
            engine: "mongodb".to_string(),
            collections,
            data_bytes: as_u64(stats.get("dataSize")),
            storage_bytes: as_u64(stats.get("storageSize")),
            index_bytes: as_u64(stats.get("indexSize")),
        })
    }

    async fn staff_users_by_username_prefix(&self, prefix: &str, limit: usize) -> Result<Vec<User>> {
        // a range on the case-blind `username` index: from the prefix to
        // the prefix with its last character one higher
        let Some(last) = prefix.chars().last() else {
            return Ok(vec![]);
        };
        let Some(next) = char::from_u32(last as u32 + 1) else {
            return Ok(vec![]);
        };
        let upper = format!("{}{next}", &prefix[..prefix.len() - last.len_utf8()]);
        self.find_with_options(
            "users",
            doc! { "username": { "$gte": prefix, "$lt": upper } },
            FindOptions::builder()
                .collation(
                    mongodb::options::Collation::builder()
                        .locale("en")
                        .strength(mongodb::options::CollationStrength::Secondary)
                        .build(),
                )
                .limit(limit as i64)
                .build(),
        )
        .await
        .map_err(|_| create_database_error!("find", "users"))
    }

    async fn staff_data_count(&self, collection: &str) -> Result<u64> {
        self.col::<Document>(collection)
            .estimated_document_count()
            .await
            .map_err(|_| create_database_error!("estimated_document_count", "data"))
    }

    async fn staff_data_list(
        &self,
        collection: &str,
        after: Option<&str>,
        filter: Option<(&str, &str)>,
        limit: usize,
    ) -> Result<Vec<serde_json::Value>> {
        let members = collection == "server_members";
        let mut query = doc! {};
        if let Some((path, value)) = filter {
            if (collection, path) == ("accounts", "email_normalised") {
                // addresses are sealed: find them through the keyed index
                // (and accounts not sealed yet by the plain value)
                let sealer = crate::util::sealed::sealer().await?;
                let normalised = match value.split_once('@') {
                    Some((name, host)) if !name.is_empty() && !host.is_empty() => {
                        crate::util::email::normalise_email(value.to_string())
                    }
                    _ => value.to_lowercase(),
                };
                query = doc! { "$or": [
                    { crate::models::accounts::at_rest::EMAIL_INDEX: crate::models::accounts::at_rest::email_index(&sealer, &normalised) },
                    { "email_normalised": value },
                ] };
            } else {
                query.insert(path, value);
            }
        }
        if let Some(after) = after {
            if members {
                let (server, user) = after.split_once(':').unwrap_or((after, ""));
                let page = doc! { "$or": [
                    { "_id.server": { "$gt": server } },
                    { "_id.server": server, "_id.user": { "$gt": user } }
                ] };
                query = if query.is_empty() {
                    page
                } else {
                    doc! { "$and": [query, page] }
                };
            } else {
                query.insert("_id", doc! { "$gt": after });
            }
        }
        let sort = if members {
            doc! { "_id.server": 1, "_id.user": 1 }
        } else {
            doc! { "_id": 1 }
        };
        // the username and address indexes are case-blind: the same
        // collation lets the filter use them (and matches in any case)
        let by_username = filter.is_some_and(|(path, _)| {
            matches!((collection, path), ("users", "username") | ("accounts", "email_normalised"))
        });
        let col = self.col::<Document>(collection);
        let mut find = col
            .find(query)
            .sort(sort)
            .limit(limit as i64);
        if by_username {
            find = find.collation(
                mongodb::options::Collation::builder()
                    .locale("en")
                    .strength(mongodb::options::CollationStrength::Secondary)
                    .build(),
            );
        }
        let mut cursor = find
            .await
            .map_err(|_| create_database_error!("find", "data"))?;
        let mut out = Vec::new();
        while let Some(Ok(doc)) = cursor.next().await {
            out.push(to_json(doc));
        }
        Ok(out)
    }

    async fn staff_data_get(&self, collection: &str, id: &str) -> Result<Option<serde_json::Value>> {
        Ok(self
            .col::<Document>(collection)
            .find_one(data_id_filter(collection, id))
            .await
            .map_err(|_| create_database_error!("find_one", "data"))?
            .map(to_json))
    }

    async fn staff_data_update(
        &self,
        collection: &str,
        id: &str,
        set: serde_json::Map<String, serde_json::Value>,
        unset: Vec<String>,
    ) -> Result<serde_json::Value> {
        let filter = data_id_filter(collection, id);
        let col = self.col::<Document>(collection);
        let mut doc = col
            .find_one(filter.clone())
            .await
            .map_err(|_| create_database_error!("find_one", "data"))?
            .ok_or_else(|| create_error!(NotFound))?;
        let mut set_doc = Document::new();
        for (path, value) in set {
            let value = Bson::try_from(value).map_err(|_| {
                create_error!(FailedValidation {
                    error: format!("{path}: not a value the database can hold")
                })
            })?;
            if !bson_set_path(&mut doc, &path, value.clone()) {
                return Err(create_error!(FailedValidation {
                    error: format!("{path} is inside a value that is no object")
                }));
            }
            set_doc.insert(path, value);
        }
        let mut unset_doc = Document::new();
        for path in unset {
            bson_unset_path(&mut doc, &path);
            unset_doc.insert(path, "");
        }
        // nothing is written that the server could no longer read
        if !data_loads(collection, &doc) {
            return Err(create_error!(FailedValidation {
                error: "the document would no longer load".to_string()
            }));
        }
        let mut update = Document::new();
        if !set_doc.is_empty() {
            update.insert("$set", set_doc);
        }
        if !unset_doc.is_empty() {
            update.insert("$unset", unset_doc);
        }
        col.update_one(filter, update)
            .await
            .map_err(|_| create_database_error!("update_one", "data"))?;
        Ok(to_json(doc))
    }
}
