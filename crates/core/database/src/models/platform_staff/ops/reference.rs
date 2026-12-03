use revolt_models::v0::SafetyStatus;
use revolt_result::Result;

use crate::{
    Bot, PlatformAuditEntry, ReferenceDb, Server, StaffCollectionStat, StaffCounted, StaffDbStats,
    StaffGrant, StaffPanelGate, StaffRanks, StaffSession, StaffSessionKind, User,
};

fn in_range(id: &str, from: Option<&str>, to: Option<&str>) -> bool {
    from.is_none_or(|f| id >= f) && to.is_none_or(|t| id < t)
}

/// Every value of a reference map as the JSON a document would be
fn all_json<'a, V: serde::Serialize + 'a>(values: impl Iterator<Item = &'a V>) -> Vec<serde_json::Value> {
    values.filter_map(|v| serde_json::to_value(v).ok()).collect()
}

/// Change one value of a reference map through its JSON form; refused
/// when the result no longer loads as the model
fn update_json<'a, V: serde::Serialize + serde::de::DeserializeOwned + 'a>(
    values: impl Iterator<Item = &'a mut V>,
    id: &str,
    set: &serde_json::Map<String, serde_json::Value>,
    unset: &[String],
) -> Result<serde_json::Value> {
    for value in values {
        let Ok(mut doc) = serde_json::to_value(&*value) else {
            continue;
        };
        if crate::staff_data_doc_id(&doc).as_deref() != Some(id) {
            continue;
        }
        for (path, new) in set {
            if !crate::staff_data_set_path(&mut doc, path, new.clone()) {
                return Err(create_error!(FailedValidation {
                    error: format!("{path} is inside a value that is no object")
                }));
            }
        }
        for path in unset {
            crate::staff_data_unset_path(&mut doc, path);
        }
        let loaded: V = serde_json::from_value(doc).map_err(|_| {
            create_error!(FailedValidation {
                error: "the document would no longer load".to_string()
            })
        })?;
        *value = loaded;
        return serde_json::to_value(&*value).map_err(|_| create_error!(InternalError));
    }
    Err(create_error!(NotFound))
}

/// Run `$body` with `$map` bound to the reference map of a data browser
/// collection, or give `$default` for any other name
macro_rules! data_map {
    ($self:ident, $collection:expr, $map:ident => $body:expr, $default:expr) => {
        match $collection {
            "users" => { let $map = &$self.users; $body }
            "accounts" => { let $map = &$self.accounts; $body }
            "sessions" => { let $map = &$self.sessions; $body }
            "servers" => { let $map = &$self.servers; $body }
            "channels" => { let $map = &$self.channels; $body }
            "server_members" => { let $map = &$self.server_members; $body }
            "messages" => { let $map = &$self.messages; $body }
            "bots" => { let $map = &$self.bots; $body }
            "channel_invites" => { let $map = &$self.channel_invites; $body }
            "emojis" => { let $map = &$self.emojis; $body }
            "channel_webhooks" => { let $map = &$self.channel_webhooks; $body }
            "safety_reports" => { let $map = &$self.safety_reports; $body }
            "support_tickets" => { let $map = &$self.support_tickets; $body }
            "attachments" => { let $map = &$self.files; $body }
            _ => $default,
        }
    };
}

use super::{AbstractPlatformStaff, PlatformAuditQuery};

#[async_trait]
impl AbstractPlatformStaff for ReferenceDb {
    async fn fetch_staff_grant(&self, user_id: &str) -> Result<Option<StaffGrant>> {
        Ok(self.platform_staff.lock().await.grants.get(user_id).cloned())
    }

    async fn fetch_staff_grants(&self) -> Result<Vec<StaffGrant>> {
        let mut grants: Vec<_> = self.platform_staff.lock().await.grants.values().cloned().collect();
        grants.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
        grants.truncate(500);
        Ok(grants)
    }

    async fn save_staff_grant(
        &self,
        grant: &StaffGrant,
        expected_version: Option<i64>,
    ) -> Result<bool> {
        let mut store = self.platform_staff.lock().await;
        let current = store.grants.get(&grant.id).map(|g| g.version);
        if current != expected_version {
            return Ok(false);
        }
        store.grants.insert(grant.id.clone(), grant.clone());
        Ok(true)
    }

    async fn claim_staff_totp_step(&self, user_id: &str, step: u64) -> Result<bool> {
        let mut store = self.platform_staff.lock().await;
        match store.grants.get_mut(user_id) {
            Some(grant) if grant.last_totp_step < step => {
                grant.last_totp_step = step;
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    async fn fetch_staff_ranks(&self, user_id: &str) -> Result<Option<StaffRanks>> {
        Ok(self.platform_staff.lock().await.ranks.get(user_id).cloned())
    }

    async fn fetch_all_staff_ranks(&self) -> Result<Vec<StaffRanks>> {
        let mut all: Vec<_> = self.platform_staff.lock().await.ranks.values().cloned().collect();
        all.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
        all.truncate(1000);
        Ok(all)
    }

    async fn save_staff_ranks(
        &self,
        ranks: &StaffRanks,
        expected_version: Option<i64>,
    ) -> Result<bool> {
        let mut store = self.platform_staff.lock().await;
        let current = store.ranks.get(&ranks.id).map(|r| r.version);
        if current != expected_version {
            return Ok(false);
        }
        store.ranks.insert(ranks.id.clone(), ranks.clone());
        Ok(true)
    }

    async fn fetch_staff_panel_gate(&self) -> Result<Option<StaffPanelGate>> {
        Ok(self.platform_staff.lock().await.panel_gate.clone())
    }

    async fn save_staff_panel_gate(
        &self,
        gate: &StaffPanelGate,
        expected_version: Option<i64>,
    ) -> Result<bool> {
        let mut store = self.platform_staff.lock().await;
        let current = store.panel_gate.as_ref().map(|g| g.version);
        if current != expected_version {
            return Ok(false);
        }
        store.panel_gate = Some(gate.clone());
        Ok(true)
    }

    async fn insert_staff_session(&self, session: &StaffSession) -> Result<()> {
        self.platform_staff
            .lock()
            .await
            .sessions
            .insert(session.id.clone(), session.clone());
        Ok(())
    }

    async fn fetch_staff_session_by_hash(&self, token_hash: &str) -> Result<Option<StaffSession>> {
        Ok(self
            .platform_staff
            .lock()
            .await
            .sessions
            .values()
            .find(|s| s.token_hash == token_hash)
            .cloned())
    }

    async fn touch_staff_session(&self, id: &str, at: i64) -> Result<()> {
        if let Some(s) = self.platform_staff.lock().await.sessions.get_mut(id) {
            s.last_seen_at = at;
        }
        Ok(())
    }

    async fn set_staff_step_up(&self, id: &str, at: i64, until: i64) -> Result<()> {
        if let Some(s) = self.platform_staff.lock().await.sessions.get_mut(id) {
            s.step_up_until = Some(until);
            s.step_up_at = Some(at);
        }
        Ok(())
    }

    async fn consume_staff_step_up(&self, id: &str, now: i64) -> Result<bool> {
        let mut store = self.platform_staff.lock().await;
        match store.sessions.get_mut(id) {
            Some(session) if session.step_up_until.is_some_and(|until| now < until) => {
                session.step_up_until = None;
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    async fn revoke_staff_session(&self, id: &str, at: i64) -> Result<()> {
        if let Some(s) = self.platform_staff.lock().await.sessions.get_mut(id) {
            s.revoked_at.get_or_insert(at);
        }
        Ok(())
    }

    async fn revoke_staff_sessions_for_user(&self, user_id: &str, at: i64) -> Result<usize> {
        let mut store = self.platform_staff.lock().await;
        let mut count = 0;
        for s in store.sessions.values_mut() {
            if s.user_id == user_id && s.revoked_at.is_none() {
                s.revoked_at = Some(at);
                count += 1;
            }
        }
        Ok(count)
    }

    async fn delete_staff_sessions_for_user(&self, user_id: &str) -> Result<usize> {
        let mut store = self.platform_staff.lock().await;
        let before = store.sessions.len();
        store.sessions.retain(|_, s| s.user_id != user_id);
        Ok(before - store.sessions.len())
    }

    async fn fetch_desk_session(
        &self,
        user_id: &str,
        bot_id: &str,
        now: i64,
    ) -> Result<Option<StaffSession>> {
        Ok(self
            .platform_staff
            .lock()
            .await
            .sessions
            .values()
            .filter(|s| {
                s.kind == StaffSessionKind::Desk
                    && s.user_id == user_id
                    && s.bot_id.as_deref() == Some(bot_id)
                    && s.revoked_at.is_none()
                    && now < s.expires_at
            })
            .max_by_key(|s| s.created_at)
            .cloned())
    }

    async fn revoke_desk_sessions_for_user(&self, user_id: &str, at: i64) -> Result<usize> {
        let mut store = self.platform_staff.lock().await;
        let mut count = 0;
        for s in store.sessions.values_mut() {
            if s.kind == StaffSessionKind::Desk && s.user_id == user_id && s.revoked_at.is_none() {
                s.revoked_at = Some(at);
                count += 1;
            }
        }
        Ok(count)
    }

    async fn fetch_staff_sessions_for_user(
        &self,
        user_id: &str,
        now: i64,
    ) -> Result<Vec<StaffSession>> {
        let mut sessions: Vec<_> = self
            .platform_staff
            .lock()
            .await
            .sessions
            .values()
            .filter(|s| s.user_id == user_id && s.revoked_at.is_none() && s.expires_at > now)
            .cloned()
            .collect();
        sessions.sort_by(|a, b| b.created_at.cmp(&a.created_at));
        Ok(sessions)
    }

    async fn fetch_last_platform_audit(&self) -> Result<Option<PlatformAuditEntry>> {
        Ok(self.platform_staff.lock().await.audit.last().cloned())
    }

    async fn insert_platform_audit(&self, entry: &PlatformAuditEntry) -> Result<bool> {
        let mut store = self.platform_staff.lock().await;
        if store.audit.iter().any(|e| e.seq == entry.seq) {
            return Ok(false);
        }
        store.audit.push(entry.clone());
        store.audit.sort_by_key(|e| e.seq);
        Ok(true)
    }

    async fn fetch_platform_audit(
        &self,
        query: PlatformAuditQuery,
    ) -> Result<Vec<PlatformAuditEntry>> {
        Ok(self
            .platform_staff
            .lock()
            .await
            .audit
            .iter()
            .rev()
            .filter(|e| query.before_seq.is_none_or(|b| e.seq < b))
            .filter(|e| query.actor_id.as_ref().is_none_or(|a| &e.actor_id == a))
            .filter(|e| {
                query
                    .target_id
                    .as_ref()
                    .is_none_or(|t| e.target_id.as_ref() == Some(t))
            })
            .filter(|e| {
                query
                    .action_prefix
                    .as_ref()
                    .is_none_or(|p| e.action.starts_with(p.as_str()))
            })
            .take(query.limit)
            .cloned()
            .collect())
    }

    async fn fetch_platform_audit_range(
        &self,
        from_seq: i64,
        limit: usize,
    ) -> Result<Vec<PlatformAuditEntry>> {
        Ok(self
            .platform_staff
            .lock()
            .await
            .audit
            .iter()
            .filter(|e| e.seq >= from_seq)
            .take(limit)
            .cloned()
            .collect())
    }

    async fn staff_count(
        &self,
        what: StaffCounted,
        from_id: Option<&str>,
        to_id: Option<&str>,
    ) -> Result<u64> {
        let ids: Vec<String> = match what {
            StaffCounted::Users => self.users.lock().await.keys().cloned().collect(),
            StaffCounted::Servers => self.servers.lock().await.keys().cloned().collect(),
            StaffCounted::Channels => self.channels.lock().await.keys().cloned().collect(),
            StaffCounted::Messages => self.messages.lock().await.keys().cloned().collect(),
            StaffCounted::Bots => self.bots.lock().await.keys().cloned().collect(),
        };
        Ok(ids.iter().filter(|id| in_range(id, from_id, to_id)).count() as u64)
    }

    async fn staff_open_safety_cases(&self) -> Result<u64> {
        use SafetyStatus::*;
        Ok(self
            .trust_safety
            .lock()
            .await
            .cases
            .iter()
            .filter(|c| {
                matches!(
                    c.status,
                    Submitted | Queued | UnderReview | MoreInfoRequired | Escalated | Appealed
                )
            })
            .count() as u64)
    }

    async fn staff_channel_types(&self) -> Result<Vec<(String, u64)>> {
        let mut counts = std::collections::BTreeMap::<String, u64>::new();
        for channel in self.channels.lock().await.values() {
            let kind = serde_json::to_value(channel)
                .ok()
                .and_then(|v| v.get("channel_type").and_then(|k| k.as_str()).map(String::from))
                .unwrap_or_else(|| "Unknown".to_string());
            *counts.entry(kind).or_default() += 1;
        }
        let mut out: Vec<_> = counts.into_iter().collect();
        out.sort_by(|a, b| b.1.cmp(&a.1));
        Ok(out)
    }

    async fn staff_list_users(&self, before: Option<&str>, limit: usize) -> Result<Vec<User>> {
        let mut users: Vec<User> = self
            .users
            .lock()
            .await
            .values()
            .filter(|u| before.is_none_or(|b| u.id.as_str() < b))
            .cloned()
            .collect();
        users.sort_by(|a, b| b.id.cmp(&a.id));
        users.truncate(limit);
        Ok(users)
    }

    async fn staff_list_servers(
        &self,
        query: Option<&str>,
        before: Option<&str>,
        limit: usize,
    ) -> Result<Vec<Server>> {
        let query = query.map(|q| q.trim().to_lowercase()).filter(|q| !q.is_empty());
        let mut servers: Vec<Server> = self
            .servers
            .lock()
            .await
            .values()
            .filter(|s| before.is_none_or(|b| s.id.as_str() < b))
            .filter(|s| {
                query
                    .as_ref()
                    .is_none_or(|q| s.id.to_lowercase() == *q || s.name.to_lowercase().contains(q))
            })
            .cloned()
            .collect();
        servers.sort_by(|a, b| b.id.cmp(&a.id));
        servers.truncate(limit);
        Ok(servers)
    }

    async fn staff_list_bots(
        &self,
        query: Option<&str>,
        before: Option<&str>,
        limit: usize,
    ) -> Result<Vec<Bot>> {
        let query = query.map(str::trim).filter(|q| !q.is_empty());
        let mut bots: Vec<Bot> = self
            .bots
            .lock()
            .await
            .values()
            .filter(|b| before.is_none_or(|x| b.id.as_str() < x))
            .filter(|b| query.is_none_or(|q| b.id == q || b.owner == q))
            .cloned()
            .collect();
        bots.sort_by(|a, b| b.id.cmp(&a.id));
        bots.truncate(limit);
        Ok(bots)
    }

    async fn staff_db_stats(&self) -> Result<StaffDbStats> {
        let collections = vec![
            ("users", self.users.lock().await.len()),
            ("accounts", self.accounts.lock().await.len()),
            ("sessions", self.sessions.lock().await.len()),
            ("servers", self.servers.lock().await.len()),
            ("server_members", self.server_members.lock().await.len()),
            ("channels", self.channels.lock().await.len()),
            ("messages", self.messages.lock().await.len()),
            ("platform_audit", self.platform_staff.lock().await.audit.len()),
        ];
        Ok(StaffDbStats {
            engine: "reference".to_string(),
            collections: collections
                .into_iter()
                .map(|(name, n)| StaffCollectionStat {
                    name: name.to_string(),
                    documents: n as u64,
                    size_bytes: None,
                })
                .collect(),
            data_bytes: None,
            storage_bytes: None,
            index_bytes: None,
        })
    }

    async fn staff_users_by_username_prefix(&self, prefix: &str, limit: usize) -> Result<Vec<User>> {
        let prefix = prefix.to_lowercase();
        let mut users: Vec<User> = self
            .users
            .lock()
            .await
            .values()
            .filter(|u| u.username.to_lowercase().starts_with(&prefix))
            .cloned()
            .collect();
        users.sort_by(|a, b| a.username.to_lowercase().cmp(&b.username.to_lowercase()));
        users.truncate(limit);
        Ok(users)
    }

    async fn staff_data_count(&self, collection: &str) -> Result<u64> {
        Ok(data_map!(self, collection, map => map.lock().await.len() as u64, 0))
    }

    async fn staff_data_list(
        &self,
        collection: &str,
        after: Option<&str>,
        filter: Option<(&str, &str)>,
        limit: usize,
    ) -> Result<Vec<serde_json::Value>> {
        let all = data_map!(self, collection, map => all_json(map.lock().await.values()), Vec::new());
        let mut page: Vec<(String, serde_json::Value)> = all
            .into_iter()
            .filter_map(|doc| crate::staff_data_doc_id(&doc).map(|id| (id, doc)))
            .filter(|(id, _)| after.is_none_or(|a| id.as_str() > a))
            .filter(|(_, doc)| {
                filter.is_none_or(|(path, value)| {
                    crate::staff_data_get_path(doc, path).and_then(|v| v.as_str()) == Some(value)
                })
            })
            .collect();
        page.sort_by(|a, b| a.0.cmp(&b.0));
        page.truncate(limit);
        Ok(page.into_iter().map(|(_, doc)| doc).collect())
    }

    async fn staff_data_get(&self, collection: &str, id: &str) -> Result<Option<serde_json::Value>> {
        let all = data_map!(self, collection, map => all_json(map.lock().await.values()), Vec::new());
        Ok(all
            .into_iter()
            .find(|doc| crate::staff_data_doc_id(doc).as_deref() == Some(id)))
    }

    async fn staff_data_update(
        &self,
        collection: &str,
        id: &str,
        set: serde_json::Map<String, serde_json::Value>,
        unset: Vec<String>,
    ) -> Result<serde_json::Value> {
        data_map!(
            self,
            collection,
            map => update_json(map.lock().await.values_mut(), id, &set, &unset),
            Err(create_error!(NotFound))
        )
    }
}
