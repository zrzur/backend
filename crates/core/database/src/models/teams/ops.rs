use iso8601_timestamp::Timestamp;
use revolt_models::v0::{ServerSupercharge, TeamRequestKind, TeamRequestStatus, TeamRole};
use revolt_result::Result;

use crate::{FieldsTeam, PartialTeam, Team, TeamDiscoverQuery, TeamMembership, TeamRequest};

#[cfg(feature = "mongodb")]
mod mongodb;
mod reference;

#[async_trait]
pub trait AbstractTeams: Sync + Send {
    /// Insert a new team (`TeamNameTaken` when the folded name is in use)
    async fn insert_team(&self, team: &Team) -> Result<()>;

    /// Fetch a team by its id
    async fn fetch_team(&self, id: &str) -> Result<Team>;

    /// Fetch teams by their ids (missing ones are left out)
    async fn fetch_teams(&self, ids: &[String]) -> Result<Vec<Team>>;

    /// The team whose group chat this channel is
    async fn fetch_team_by_chat(&self, channel: &str) -> Result<Option<Team>>;

    /// Write a team as it is now (`TeamNameTaken` when a new name is in use)
    async fn save_team(&self, team: &Team) -> Result<()>;

    /// Write only these fields of a team (`TeamNameTaken` when a new name is
    /// in use)
    async fn update_team(&self, id: &str, set: &PartialTeam, remove: &[FieldsTeam]) -> Result<()>;

    /// Write a team's Wings count and level (only those fields)
    async fn set_team_wings(&self, id: &str, wings: &ServerSupercharge) -> Result<()>;

    /// Write the level the worn tags were last written for (only that field)
    async fn set_team_tag_level(&self, id: &str, level: u32) -> Result<()>;

    /// Write the home server's level on one team (only that field)
    async fn set_team_home_level(&self, id: &str, level: u32) -> Result<()>;

    /// A team's home server is gone: forget it and its level (only those
    /// fields)
    async fn clear_team_home(&self, id: &str) -> Result<()>;

    /// Write a server's level on every team whose home it is
    async fn set_server_teams_home_level(&self, server: &str, level: u32) -> Result<()>;

    /// Teams whose worn tags were written for another level than they have
    /// now: every team not at `all_at` while the store gives everyone that
    /// level, else every team whose `tag_level` differs from its level (the
    /// higher of `wings.level` and `home_level`, at most `top`)
    async fn fetch_teams_to_retag(&self, all_at: Option<u32>, top: u32) -> Result<Vec<Team>>;

    /// Delete a team with its memberships and requests
    async fn delete_team(&self, id: &str) -> Result<()>;

    /// Recruiting teams for Discover, newest first
    async fn fetch_discover_teams(&self, query: &TeamDiscoverQuery) -> Result<Vec<Team>>;

    /// Teams whose home is this server, most members first (at most
    /// `limit`)
    async fn fetch_server_teams(&self, server: &str, limit: i64) -> Result<Vec<Team>>;

    /// Teams by name (any part, any case) or id, for staff; newest first
    async fn search_teams(&self, text: Option<&str>, after: Option<&str>, limit: i64)
        -> Result<Vec<Team>>;

    /// Add a person to a team (or write their membership again)
    async fn save_team_membership(&self, membership: &TeamMembership) -> Result<()>;

    /// A person's membership of a team
    async fn fetch_team_membership(&self, team: &str, user: &str) -> Result<TeamMembership>;

    /// Everyone in a team, oldest first
    async fn fetch_team_memberships(&self, team: &str) -> Result<Vec<TeamMembership>>;

    /// Every team a person is in
    async fn fetch_user_team_memberships(&self, user: &str) -> Result<Vec<TeamMembership>>;

    /// Change a person's role in a team
    async fn set_team_role(&self, team: &str, user: &str, role: TeamRole) -> Result<()>;

    /// Take a person out of a team
    async fn delete_team_membership(&self, team: &str, user: &str) -> Result<()>;

    /// Count the people in a team and write the number on the team
    async fn refresh_team_member_count(&self, team: &str) -> Result<u32>;

    /// Write a request (new, or as it is now)
    async fn save_team_request(&self, request: &TeamRequest) -> Result<()>;

    /// Fetch a request by its id
    async fn fetch_team_request(&self, id: &str) -> Result<TeamRequest>;

    /// Requests of a team, newest first
    async fn fetch_team_requests(
        &self,
        team: &str,
        status: TeamRequestStatus,
    ) -> Result<Vec<TeamRequest>>;

    /// Requests naming a person, newest first
    async fn fetch_user_team_requests(
        &self,
        user: &str,
        status: TeamRequestStatus,
    ) -> Result<Vec<TeamRequest>>;

    /// The newest request of this kind between a team and a person
    async fn fetch_latest_team_request(
        &self,
        team: &str,
        user: &str,
        kind: TeamRequestKind,
    ) -> Result<Option<TeamRequest>>;

    /// Move a pending request to `to` in one step. False when it was not
    /// pending any more (someone else decided first).
    async fn decide_team_request(
        &self,
        id: &str,
        to: TeamRequestStatus,
        reason: Option<String>,
        at: Timestamp,
    ) -> Result<bool>;

    /// Withdraw every pending request of a person (or of a team)
    async fn withdraw_team_requests(&self, team: Option<&str>, user: Option<&str>) -> Result<()>;
}
