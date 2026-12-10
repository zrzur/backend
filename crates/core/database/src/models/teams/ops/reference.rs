use iso8601_timestamp::Timestamp;
use revolt_models::v0::{ServerSupercharge, TeamRequestKind, TeamRequestStatus, TeamRole};
use revolt_result::Result;

use crate::ReferenceDb;
use crate::{FieldsTeam, PartialTeam, Team, TeamDiscoverQuery, TeamMemberKey, TeamMembership, TeamRequest};

use super::AbstractTeams;

fn key(team: &str, user: &str) -> TeamMemberKey {
    TeamMemberKey {
        team: team.to_string(),
        user: user.to_string(),
    }
}

#[async_trait]
impl AbstractTeams for ReferenceDb {
    async fn insert_team(&self, team: &Team) -> Result<()> {
        let mut teams = self.teams.lock().await;
        if teams.values().any(|other| other.name_ci == team.name_ci) {
            return Err(create_error!(TeamNameTaken));
        }
        if teams.contains_key(&team.id) {
            return Err(create_database_error!("insert", "teams"));
        }
        teams.insert(team.id.clone(), team.clone());
        Ok(())
    }

    async fn fetch_team(&self, id: &str) -> Result<Team> {
        self.teams
            .lock()
            .await
            .get(id)
            .cloned()
            .ok_or_else(|| create_error!(NotFound))
    }

    async fn fetch_teams(&self, ids: &[String]) -> Result<Vec<Team>> {
        let teams = self.teams.lock().await;
        Ok(ids.iter().filter_map(|id| teams.get(id).cloned()).collect())
    }

    async fn fetch_team_by_chat(&self, channel: &str) -> Result<Option<Team>> {
        Ok(self
            .teams
            .lock()
            .await
            .values()
            .find(|team| team.chat.as_deref() == Some(channel))
            .cloned())
    }

    async fn update_team(&self, id: &str, set: &PartialTeam, remove: &[FieldsTeam]) -> Result<()> {
        let mut teams = self.teams.lock().await;
        if let Some(name_ci) = &set.name_ci {
            if teams.values().any(|other| other.id != id && &other.name_ci == name_ci) {
                return Err(create_error!(TeamNameTaken));
            }
        }
        let team = teams.get_mut(id).ok_or_else(|| create_error!(NotFound))?;
        for field in remove {
            team.remove_field(field);
        }
        team.apply_options(set.clone());
        Ok(())
    }

    async fn set_team_wings(&self, id: &str, wings: &ServerSupercharge) -> Result<()> {
        if let Some(team) = self.teams.lock().await.get_mut(id) {
            team.wings = Some(wings.clone());
        }
        Ok(())
    }

    async fn set_team_tag_level(&self, id: &str, level: u32) -> Result<()> {
        if let Some(team) = self.teams.lock().await.get_mut(id) {
            team.tag_level = Some(level);
        }
        Ok(())
    }

    async fn set_team_home_level(&self, id: &str, level: u32) -> Result<()> {
        if let Some(team) = self.teams.lock().await.get_mut(id) {
            team.home_level = Some(level);
        }
        Ok(())
    }

    async fn clear_team_home(&self, id: &str) -> Result<()> {
        if let Some(team) = self.teams.lock().await.get_mut(id) {
            team.server = None;
            team.home_level = Some(0);
        }
        Ok(())
    }

    async fn set_server_teams_home_level(&self, server: &str, level: u32) -> Result<()> {
        for team in self.teams.lock().await.values_mut() {
            if team.server.as_deref() == Some(server) {
                team.home_level = Some(level);
            }
        }
        Ok(())
    }

    async fn fetch_teams_to_retag(&self, all_at: Option<u32>, top: u32) -> Result<Vec<Team>> {
        Ok(self
            .teams
            .lock()
            .await
            .values()
            .filter(|team| {
                let tagged = team.tag_level.unwrap_or_default();
                match all_at {
                    Some(level) => team.tag_level != Some(level),
                    None => {
                        let own = team.wings.as_ref().map(|w| w.level).unwrap_or_default();
                        tagged != own.max(team.home_level.unwrap_or_default()).min(top)
                    }
                }
            })
            .cloned()
            .collect())
    }

    async fn save_team(&self, team: &Team) -> Result<()> {
        let mut teams = self.teams.lock().await;
        if teams
            .values()
            .any(|other| other.id != team.id && other.name_ci == team.name_ci)
        {
            return Err(create_error!(TeamNameTaken));
        }
        match teams.get_mut(&team.id) {
            Some(stored) => {
                *stored = team.clone();
                Ok(())
            }
            None => Err(create_error!(NotFound)),
        }
    }

    async fn delete_team(&self, id: &str) -> Result<()> {
        self.team_memberships
            .lock()
            .await
            .retain(|key, _| key.team != id);
        self.team_requests
            .lock()
            .await
            .retain(|_, request| request.team != id);
        self.teams.lock().await.remove(id);
        Ok(())
    }

    async fn fetch_discover_teams(&self, query: &TeamDiscoverQuery) -> Result<Vec<Team>> {
        let teams = self.teams.lock().await;
        let mut list: Vec<Team> = teams
            .values()
            .filter(|team| team.recruiting.open)
            .filter(|team| {
                query
                    .game
                    .as_ref()
                    .is_none_or(|game| team.recruiting.games.contains(game))
            })
            .filter(|team| {
                query
                    .region
                    .as_ref()
                    .is_none_or(|region| {
                        team.region.as_ref().is_some_and(|mine| {
                            revolt_models::v0::region_family(region).contains(mine)
                        })
                    })
            })
            .filter(|team| {
                query
                    .language
                    .as_ref()
                    .is_none_or(|language| team.languages.contains(language))
            })
            .filter(|team| query.after.as_ref().is_none_or(|after| &team.id < after))
            .cloned()
            .collect();
        list.sort_by(|a, b| b.id.cmp(&a.id));
        list.truncate(query.limit.max(0) as usize);
        Ok(list)
    }

    async fn fetch_server_teams(&self, server: &str, limit: i64) -> Result<Vec<Team>> {
        let mut teams: Vec<Team> = self
            .teams
            .lock()
            .await
            .values()
            .filter(|team| team.server.as_deref() == Some(server))
            .cloned()
            .collect();
        teams.sort_by(|a, b| b.member_count.cmp(&a.member_count).then_with(|| a.id.cmp(&b.id)));
        teams.truncate(usize::try_from(limit).unwrap_or(0));
        Ok(teams)
    }

    async fn search_teams(
        &self,
        text: Option<&str>,
        after: Option<&str>,
        limit: i64,
    ) -> Result<Vec<Team>> {
        let text = text.map(|t| t.trim().to_lowercase()).filter(|t| !t.is_empty());
        let teams = self.teams.lock().await;
        let mut list: Vec<Team> = teams
            .values()
            .filter(|team| {
                text.as_ref().is_none_or(|text| {
                    team.id.to_lowercase() == *text
                        || team.name.to_lowercase().contains(text)
                        || team.tag.to_lowercase().contains(text)
                })
            })
            .filter(|team| after.is_none_or(|after| team.id.as_str() < after))
            .cloned()
            .collect();
        list.sort_by(|a, b| b.id.cmp(&a.id));
        list.truncate(limit.max(0) as usize);
        Ok(list)
    }

    async fn save_team_membership(&self, membership: &TeamMembership) -> Result<()> {
        self.team_memberships
            .lock()
            .await
            .insert(membership.id.clone(), membership.clone());
        Ok(())
    }

    async fn fetch_team_membership(&self, team: &str, user: &str) -> Result<TeamMembership> {
        self.team_memberships
            .lock()
            .await
            .get(&key(team, user))
            .cloned()
            .ok_or_else(|| create_error!(NotFound))
    }

    async fn fetch_team_memberships(&self, team: &str) -> Result<Vec<TeamMembership>> {
        let mut list: Vec<TeamMembership> = self
            .team_memberships
            .lock()
            .await
            .values()
            .filter(|m| m.id.team == team)
            .cloned()
            .collect();
        list.sort_by(|a, b| a.joined_at.cmp(&b.joined_at));
        Ok(list)
    }

    async fn fetch_user_team_memberships(&self, user: &str) -> Result<Vec<TeamMembership>> {
        let mut list: Vec<TeamMembership> = self
            .team_memberships
            .lock()
            .await
            .values()
            .filter(|m| m.id.user == user)
            .cloned()
            .collect();
        list.sort_by(|a, b| a.joined_at.cmp(&b.joined_at));
        Ok(list)
    }

    async fn set_team_role(&self, team: &str, user: &str, role: TeamRole) -> Result<()> {
        if let Some(membership) = self.team_memberships.lock().await.get_mut(&key(team, user)) {
            membership.role = role;
        }
        Ok(())
    }

    async fn delete_team_membership(&self, team: &str, user: &str) -> Result<()> {
        self.team_memberships.lock().await.remove(&key(team, user));
        Ok(())
    }

    async fn refresh_team_member_count(&self, team: &str) -> Result<u32> {
        let count = self
            .team_memberships
            .lock()
            .await
            .keys()
            .filter(|key| key.team == team)
            .count() as u32;
        if let Some(stored) = self.teams.lock().await.get_mut(team) {
            stored.member_count = count;
        }
        Ok(count)
    }

    async fn save_team_request(&self, request: &TeamRequest) -> Result<()> {
        self.team_requests
            .lock()
            .await
            .insert(request.id.clone(), request.clone());
        Ok(())
    }

    async fn fetch_team_request(&self, id: &str) -> Result<TeamRequest> {
        self.team_requests
            .lock()
            .await
            .get(id)
            .cloned()
            .ok_or_else(|| create_error!(NotFound))
    }

    async fn fetch_team_requests(
        &self,
        team: &str,
        status: TeamRequestStatus,
    ) -> Result<Vec<TeamRequest>> {
        let mut list: Vec<TeamRequest> = self
            .team_requests
            .lock()
            .await
            .values()
            .filter(|r| r.team == team && r.status == status)
            .cloned()
            .collect();
        list.sort_by(|a, b| b.id.cmp(&a.id));
        list.truncate(200);
        Ok(list)
    }

    async fn fetch_user_team_requests(
        &self,
        user: &str,
        status: TeamRequestStatus,
    ) -> Result<Vec<TeamRequest>> {
        let mut list: Vec<TeamRequest> = self
            .team_requests
            .lock()
            .await
            .values()
            .filter(|r| r.user == user && r.status == status)
            .cloned()
            .collect();
        list.sort_by(|a, b| b.id.cmp(&a.id));
        list.truncate(200);
        Ok(list)
    }

    async fn fetch_latest_team_request(
        &self,
        team: &str,
        user: &str,
        kind: TeamRequestKind,
    ) -> Result<Option<TeamRequest>> {
        Ok(self
            .team_requests
            .lock()
            .await
            .values()
            .filter(|r| r.team == team && r.user == user && r.kind == kind)
            .max_by(|a, b| a.id.cmp(&b.id))
            .cloned())
    }

    async fn decide_team_request(
        &self,
        id: &str,
        to: TeamRequestStatus,
        reason: Option<String>,
        at: Timestamp,
    ) -> Result<bool> {
        let mut requests = self.team_requests.lock().await;
        match requests.get_mut(id) {
            Some(request) if request.status == TeamRequestStatus::Pending => {
                request.status = to;
                request.decided_at = Some(at);
                if reason.is_some() {
                    request.reason = reason;
                }
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    async fn withdraw_team_requests(&self, team: Option<&str>, user: Option<&str>) -> Result<()> {
        if team.is_none() && user.is_none() {
            return Ok(());
        }
        let now = Timestamp::now_utc();
        for request in self.team_requests.lock().await.values_mut() {
            if request.status == TeamRequestStatus::Pending
                && team.is_none_or(|team| request.team == team)
                && user.is_none_or(|user| request.user == user)
            {
                request.status = TeamRequestStatus::Withdrawn;
                request.decided_at = Some(now);
            }
        }
        Ok(())
    }
}
