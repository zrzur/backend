use std::collections::HashMap;

use revolt_models::v0::{SafetyAppealStatus, SafetyStatus};
use revolt_result::Result;

use crate::{
    support_ticket_waiting, ApplicationStatus, Bot, BotVerificationStatus, CommunityItemStatus,
    DiscoverRequestStatus, File, Invite, Member, Message, ReferenceDb, Server, ServerBan,
    TeamApplicationStatus, User,
};

use super::{AbstractStaffAdmin, StaffWaiting};

fn in_range(id: &str, before: Option<&str>, after: Option<&str>) -> bool {
    before.is_none_or(|b| id < b) && after.is_none_or(|a| id > a)
}

fn capped(n: usize, cap: u64) -> u64 {
    (n as u64).min(cap)
}

#[async_trait]
impl AbstractStaffAdmin for ReferenceDb {
    async fn staff_users_by_prefix(&self, prefix: &str, limit: usize) -> Result<Vec<User>> {
        let prefix = prefix.to_lowercase();
        if prefix.is_empty() {
            return Ok(vec![]);
        }
        let users = self.users.lock().await;
        let mut by_name: Vec<User> = users
            .values()
            .filter(|u| u.username.to_lowercase().starts_with(&prefix))
            .cloned()
            .collect();
        by_name.sort_by_key(|u| u.username.to_lowercase());
        let mut by_display: Vec<User> = users
            .values()
            .filter(|u| {
                u.display_name
                    .as_ref()
                    .is_some_and(|d| d.to_lowercase().starts_with(&prefix))
            })
            .cloned()
            .collect();
        by_display.sort_by_key(|u| u.display_name.clone().unwrap_or_default().to_lowercase());
        by_name.truncate(limit);
        for user in by_display.into_iter().take(limit) {
            if !by_name.iter().any(|u| u.id == user.id) {
                by_name.push(user);
            }
        }
        by_name.truncate(limit);
        Ok(by_name)
    }

    async fn staff_servers_by_prefix(&self, prefix: &str, limit: usize) -> Result<Vec<Server>> {
        let prefix = prefix.to_lowercase();
        if prefix.is_empty() {
            return Ok(vec![]);
        }
        let mut servers: Vec<Server> = self
            .servers
            .lock()
            .await
            .values()
            .filter(|s| s.name.to_lowercase().starts_with(&prefix))
            .cloned()
            .collect();
        servers.sort_by_key(|s| s.name.to_lowercase());
        servers.truncate(limit);
        Ok(servers)
    }

    async fn staff_account_emails(&self, ids: &[String]) -> Result<Vec<(String, String)>> {
        let accounts = self.accounts.lock().await;
        Ok(ids
            .iter()
            .filter_map(|id| accounts.get(id).map(|a| (id.clone(), a.email.clone())))
            .collect())
    }

    async fn staff_owned_servers_page(
        &self,
        owner: &str,
        after: Option<&str>,
        limit: usize,
    ) -> Result<Vec<Server>> {
        let mut servers: Vec<Server> = self
            .servers
            .lock()
            .await
            .values()
            .filter(|s| s.owner == owner && in_range(&s.id, None, after))
            .cloned()
            .collect();
        servers.sort_by(|a, b| a.id.cmp(&b.id));
        servers.truncate(limit);
        Ok(servers)
    }

    async fn staff_count_owned_servers(&self, owner: &str) -> Result<u64> {
        Ok(self
            .servers
            .lock()
            .await
            .values()
            .filter(|s| s.owner == owner)
            .count() as u64)
    }

    async fn staff_memberships_page(
        &self,
        user: &str,
        after: Option<&str>,
        limit: usize,
    ) -> Result<Vec<Member>> {
        let mut members: Vec<Member> = self
            .server_members
            .lock()
            .await
            .values()
            .filter(|m| m.id.user == user && in_range(&m.id.server, None, after))
            .cloned()
            .collect();
        members.sort_by(|a, b| a.id.server.cmp(&b.id.server));
        members.truncate(limit);
        Ok(members)
    }

    async fn staff_bots_page(&self, owner: &str, after: Option<&str>, limit: usize) -> Result<Vec<Bot>> {
        let mut bots: Vec<Bot> = self
            .bots
            .lock()
            .await
            .values()
            .filter(|b| b.owner == owner && in_range(&b.id, None, after))
            .cloned()
            .collect();
        bots.sort_by(|a, b| a.id.cmp(&b.id));
        bots.truncate(limit);
        Ok(bots)
    }

    async fn staff_count_bots(&self, owner: &str) -> Result<u64> {
        Ok(self
            .bots
            .lock()
            .await
            .values()
            .filter(|b| b.owner == owner)
            .count() as u64)
    }

    async fn staff_fetch_bots(&self, ids: &[String]) -> Result<Vec<Bot>> {
        let bots = self.bots.lock().await;
        Ok(ids.iter().filter_map(|id| bots.get(id).cloned()).collect())
    }

    async fn staff_server_counts(&self, users: &[String]) -> Result<HashMap<String, u64>> {
        let mut out = HashMap::new();
        for member in self.server_members.lock().await.values() {
            if users.contains(&member.id.user) {
                *out.entry(member.id.user.clone()).or_default() += 1;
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
        let mut messages: Vec<Message> = self
            .messages
            .lock()
            .await
            .values()
            .filter(|m| {
                m.author == author
                    && channel.is_none_or(|c| m.channel == c)
                    && in_range(&m.id, before, after)
            })
            .cloned()
            .collect();
        messages.sort_by(|a, b| b.id.cmp(&a.id));
        messages.truncate(limit);
        Ok(messages)
    }

    async fn staff_messages_in_channel(
        &self,
        channel: &str,
        before: Option<&str>,
        after: Option<&str>,
        limit: usize,
    ) -> Result<Vec<Message>> {
        let mut messages: Vec<Message> = self
            .messages
            .lock()
            .await
            .values()
            .filter(|m| m.channel == channel && in_range(&m.id, before, after))
            .cloned()
            .collect();
        messages.sort_by(|a, b| b.id.cmp(&a.id));
        messages.truncate(limit);
        Ok(messages)
    }

    async fn staff_files_by_uploader(
        &self,
        uploader: &str,
        before: Option<&str>,
        limit: usize,
    ) -> Result<Vec<File>> {
        let mut files: Vec<File> = self
            .files
            .lock()
            .await
            .values()
            .filter(|f| f.uploader_id.as_deref() == Some(uploader) && in_range(&f.id, before, None))
            .cloned()
            .collect();
        files.sort_by(|a, b| b.id.cmp(&a.id));
        files.truncate(limit);
        Ok(files)
    }

    async fn staff_fetch_file(&self, id: &str) -> Result<File> {
        self.files
            .lock()
            .await
            .get(id)
            .cloned()
            .ok_or_else(|| create_error!(NotFound))
    }

    async fn staff_bans_page(
        &self,
        server: &str,
        after: Option<&str>,
        limit: usize,
    ) -> Result<Vec<ServerBan>> {
        let mut bans: Vec<ServerBan> = self
            .server_bans
            .lock()
            .await
            .values()
            .filter(|b| b.id.server == server && in_range(&b.id.user, None, after))
            .cloned()
            .collect();
        bans.sort_by(|a, b| a.id.user.cmp(&b.id.user));
        bans.truncate(limit);
        Ok(bans)
    }

    async fn staff_invites_page(
        &self,
        server: &str,
        after: Option<&str>,
        limit: usize,
    ) -> Result<Vec<Invite>> {
        let mut invites: Vec<Invite> = self
            .channel_invites
            .lock()
            .await
            .values()
            .filter(|invite| match invite {
                Invite::Server { server: s, code, .. } => s == server && in_range(code, None, after),
                _ => false,
            })
            .cloned()
            .collect();
        invites.sort_by(|a, b| a.code().cmp(b.code()));
        invites.truncate(limit);
        Ok(invites)
    }

    async fn staff_waiting(&self, cap: u64) -> Result<StaffWaiting> {
        let tickets = self
            .support_tickets
            .lock()
            .await
            .values()
            .filter(|t| support_ticket_waiting(t))
            .count();
        let (cases, appeals) = {
            use SafetyStatus::*;
            let store = self.trust_safety.lock().await;
            (
                store
                    .cases
                    .iter()
                    .filter(|c| {
                        matches!(
                            c.status,
                            Submitted | Queued | UnderReview | MoreInfoRequired | Escalated | Appealed
                        )
                    })
                    .count(),
                store
                    .appeals
                    .iter()
                    .filter(|a| a.status == SafetyAppealStatus::Pending)
                    .count(),
            )
        };
        let verifications = self
            .bot_verifications
            .lock()
            .await
            .values()
            .filter(|v| v.status == BotVerificationStatus::Pending)
            .count();
        let discover = self
            .discover_requests
            .lock()
            .await
            .values()
            .filter(|d| {
                matches!(
                    d.status,
                    DiscoverRequestStatus::Pending | DiscoverRequestStatus::UnderReview
                )
            })
            .count();
        let designs = self
            .community_items
            .lock()
            .await
            .values()
            .filter(|i| i.status == CommunityItemStatus::PendingReview)
            .count();
        let applications = self
            .badge_programs
            .lock()
            .await
            .applications
            .values()
            .filter(|a| matches!(a.status, ApplicationStatus::Submitted | ApplicationStatus::InReview))
            .count();
        let team_applications = self
            .team_applications
            .lock()
            .await
            .values()
            .filter(|a| {
                matches!(
                    a.status,
                    TeamApplicationStatus::Open | TeamApplicationStatus::Interview
                )
            })
            .count();
        Ok(StaffWaiting {
            tickets: capped(tickets, cap),
            cases: capped(cases, cap),
            appeals: capped(appeals, cap),
            verifications: capped(verifications, cap),
            discover: capped(discover, cap),
            designs: capped(designs, cap),
            applications: capped(applications, cap),
            team_applications: capped(team_applications, cap),
        })
    }
}
