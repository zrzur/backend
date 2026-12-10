use bson::{to_bson, Document};
use futures::StreamExt;
use iso8601_timestamp::Timestamp;
use mongodb::options::{FindOptions, ReplaceOptions};
use revolt_models::v0::{ServerSupercharge, TeamRequestKind, TeamRequestStatus, TeamRole};
use revolt_result::Result;

use crate::MongoDb;
use crate::{FieldsTeam, PartialTeam, Team, TeamDiscoverQuery, TeamMemberKey, TeamMembership, TeamRequest};

use super::AbstractTeams;

static TEAMS: &str = "teams";
static MEMBERS: &str = "team_memberships";
static REQUESTS: &str = "team_requests";

fn is_duplicate(error: &mongodb::error::Error) -> bool {
    error.to_string().contains("E11000")
}

fn status_name(status: &TeamRequestStatus) -> &'static str {
    match status {
        TeamRequestStatus::Pending => "Pending",
        TeamRequestStatus::Accepted => "Accepted",
        TeamRequestStatus::Refused => "Refused",
        TeamRequestStatus::Withdrawn => "Withdrawn",
    }
}

fn kind_name(kind: &TeamRequestKind) -> &'static str {
    match kind {
        TeamRequestKind::Invite => "Invite",
        TeamRequestKind::Application => "Application",
    }
}

fn role_name(role: &TeamRole) -> &'static str {
    match role {
        TeamRole::Captain => "Captain",
        TeamRole::CoCaptain => "CoCaptain",
        TeamRole::Member => "Member",
    }
}

/// A case-blind "contains" for a staff search, with the text escaped
fn contains_ci(text: &str) -> Document {
    doc! { "$regex": regex::escape(text), "$options": "i" }
}

impl MongoDb {
    async fn teams_find_sorted<T>(
        &self,
        collection: &'static str,
        filter: Document,
        sort: Document,
        limit: Option<i64>,
    ) -> Result<Vec<T>>
    where
        T: serde::de::DeserializeOwned + Unpin + Send + Sync,
    {
        let mut options = FindOptions::default();
        options.sort = Some(sort);
        options.limit = limit;
        Ok(self
            .col::<T>(collection)
            .find(filter)
            .with_options(options)
            .await
            .map_err(|_| create_database_error!("find", collection))?
            .filter_map(|item| async { item.ok() })
            .collect()
            .await)
    }
}

#[async_trait]
impl AbstractTeams for MongoDb {
    async fn insert_team(&self, team: &Team) -> Result<()> {
        match self.col::<Team>(TEAMS).insert_one(team).await {
            Ok(_) => Ok(()),
            Err(error) if is_duplicate(&error) => Err(create_error!(TeamNameTaken)),
            Err(_) => Err(create_database_error!("insert_one", TEAMS)),
        }
    }

    async fn fetch_team(&self, id: &str) -> Result<Team> {
        query!(self, find_one_by_id, TEAMS, id)?.ok_or_else(|| create_error!(NotFound))
    }

    async fn fetch_teams(&self, ids: &[String]) -> Result<Vec<Team>> {
        if ids.is_empty() {
            return Ok(vec![]);
        }
        query!(self, find, TEAMS, doc! { "_id": { "$in": ids } })
    }

    async fn fetch_team_by_chat(&self, channel: &str) -> Result<Option<Team>> {
        query!(self, find_one, TEAMS, doc! { "chat": channel })
    }

    async fn save_team(&self, team: &Team) -> Result<()> {
        match self
            .col::<Team>(TEAMS)
            .replace_one(doc! { "_id": &team.id }, team)
            .await
        {
            Ok(result) if result.matched_count == 1 => Ok(()),
            Ok(_) => Err(create_error!(NotFound)),
            Err(error) if is_duplicate(&error) => Err(create_error!(TeamNameTaken)),
            Err(_) => Err(create_database_error!("replace_one", TEAMS)),
        }
    }

    async fn update_team(&self, id: &str, set: &PartialTeam, remove: &[FieldsTeam]) -> Result<()> {
        let set = bson::to_document(set).map_err(|_| create_database_error!("to_document", TEAMS))?;
        let mut unset = Document::new();
        for field in remove {
            unset.insert(
                match field {
                    FieldsTeam::TagBadge => "tag_badge",
                    FieldsTeam::Logo => "logo",
                    FieldsTeam::Banner => "banner",
                    FieldsTeam::TagColour => "tag_colour",
                    FieldsTeam::Description => "description",
                    FieldsTeam::Region => "region",
                    FieldsTeam::Chat => "chat",
                    FieldsTeam::Wings => "wings",
                    FieldsTeam::TagLevel => "tag_level",
                    FieldsTeam::Crest => "crest",
                },
                1_i32,
            );
        }
        let mut update = Document::new();
        if !set.is_empty() {
            update.insert("$set", set);
        }
        if !unset.is_empty() {
            update.insert("$unset", unset);
        }
        if update.is_empty() {
            return Ok(());
        }
        match self.col::<Document>(TEAMS).update_one(doc! { "_id": id }, update).await {
            Ok(result) if result.matched_count == 1 => Ok(()),
            Ok(_) => Err(create_error!(NotFound)),
            Err(error) if is_duplicate(&error) => Err(create_error!(TeamNameTaken)),
            Err(_) => Err(create_database_error!("update_one", TEAMS)),
        }
    }

    async fn set_team_wings(&self, id: &str, wings: &ServerSupercharge) -> Result<()> {
        self.col::<Document>(TEAMS)
            .update_one(
                doc! { "_id": id },
                doc! { "$set": { "wings": { "count": wings.count as i64, "level": wings.level as i64 } } },
            )
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("update_one", TEAMS))
    }

    async fn set_team_tag_level(&self, id: &str, level: u32) -> Result<()> {
        self.col::<Document>(TEAMS)
            .update_one(doc! { "_id": id }, doc! { "$set": { "tag_level": level as i64 } })
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("update_one", TEAMS))
    }

    async fn set_team_home_level(&self, id: &str, level: u32) -> Result<()> {
        self.col::<Document>(TEAMS)
            .update_one(doc! { "_id": id }, doc! { "$set": { "home_level": level as i64 } })
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("update_one", TEAMS))
    }

    async fn clear_team_home(&self, id: &str) -> Result<()> {
        self.col::<Document>(TEAMS)
            .update_one(
                doc! { "_id": id },
                doc! { "$set": { "home_level": 0_i64 }, "$unset": { "server": 1 } },
            )
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("update_one", TEAMS))
    }

    async fn set_server_teams_home_level(&self, server: &str, level: u32) -> Result<()> {
        self.col::<Document>(TEAMS)
            .update_many(
                doc! { "server": server, "home_level": { "$ne": level as i64 } },
                doc! { "$set": { "home_level": level as i64 } },
            )
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("update_many", TEAMS))
    }

    async fn fetch_teams_to_retag(&self, all_at: Option<u32>, top: u32) -> Result<Vec<Team>> {
        let filter = match all_at {
            Some(level) => doc! { "tag_level": { "$ne": level as i64 } },
            None => doc! { "$expr": { "$ne": [
                { "$ifNull": ["$tag_level", 0_i64] },
                { "$min": [
                    { "$max": [
                        { "$ifNull": ["$wings.level", 0_i64] },
                        { "$ifNull": ["$home_level", 0_i64] },
                    ] },
                    top as i64,
                ] },
            ] } },
        };
        self.teams_find_sorted(TEAMS, filter, doc! { "_id": 1_i32 }, None)
            .await
    }

    async fn delete_team(&self, id: &str) -> Result<()> {
        self.col::<Document>(MEMBERS)
            .delete_many(doc! { "_id.team": id })
            .await
            .map_err(|_| create_database_error!("delete_many", MEMBERS))?;
        self.col::<Document>(REQUESTS)
            .delete_many(doc! { "team": id })
            .await
            .map_err(|_| create_database_error!("delete_many", REQUESTS))?;
        query!(self, delete_one_by_id, TEAMS, id).map(|_| ())
    }

    async fn fetch_discover_teams(&self, query: &TeamDiscoverQuery) -> Result<Vec<Team>> {
        let mut filter = doc! { "recruiting.open": true };
        if let Some(game) = &query.game {
            filter.insert("recruiting.games", game);
        }
        if let Some(region) = &query.region {
            filter.insert(
                "region",
                doc! { "$in": revolt_models::v0::region_family(region) },
            );
        }
        if let Some(language) = &query.language {
            filter.insert("languages", language);
        }
        if let Some(after) = &query.after {
            filter.insert("_id", doc! { "$lt": after });
        }
        self.teams_find_sorted(TEAMS, filter, doc! { "_id": -1_i32 }, Some(query.limit))
            .await
    }

    async fn fetch_server_teams(&self, server: &str, limit: i64) -> Result<Vec<Team>> {
        self.teams_find_sorted(
            TEAMS,
            doc! { "server": server },
            doc! { "member_count": -1_i32, "_id": 1_i32 },
            Some(limit),
        )
        .await
    }

    async fn search_teams(
        &self,
        text: Option<&str>,
        after: Option<&str>,
        limit: i64,
    ) -> Result<Vec<Team>> {
        let mut filter = doc! {};
        if let Some(text) = text.map(str::trim).filter(|t| !t.is_empty()) {
            filter.insert(
                "$or",
                vec![
                    doc! { "_id": text },
                    doc! { "name": contains_ci(text) },
                    doc! { "tag": contains_ci(text) },
                ],
            );
        }
        if let Some(after) = after {
            filter.insert("_id", doc! { "$lt": after });
        }
        self.teams_find_sorted(TEAMS, filter, doc! { "_id": -1_i32 }, Some(limit))
            .await
    }

    async fn save_team_membership(&self, membership: &TeamMembership) -> Result<()> {
        let id = to_bson(&membership.id).map_err(|_| create_database_error!("to_bson", MEMBERS))?;
        self.col::<TeamMembership>(MEMBERS)
            .replace_one(doc! { "_id": id }, membership)
            .with_options(ReplaceOptions::builder().upsert(true).build())
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("replace_one", MEMBERS))
    }

    async fn fetch_team_membership(&self, team: &str, user: &str) -> Result<TeamMembership> {
        query!(self, find_one, MEMBERS, doc! { "_id.team": team, "_id.user": user })?
            .ok_or_else(|| create_error!(NotFound))
    }

    async fn fetch_team_memberships(&self, team: &str) -> Result<Vec<TeamMembership>> {
        self.teams_find_sorted(
            MEMBERS,
            doc! { "_id.team": team },
            doc! { "joined_at": 1_i32 },
            None,
        )
        .await
    }

    async fn fetch_user_team_memberships(&self, user: &str) -> Result<Vec<TeamMembership>> {
        self.teams_find_sorted(
            MEMBERS,
            doc! { "_id.user": user },
            doc! { "joined_at": 1_i32 },
            None,
        )
        .await
    }

    async fn set_team_role(&self, team: &str, user: &str, role: TeamRole) -> Result<()> {
        self.col::<Document>(MEMBERS)
            .update_one(
                doc! { "_id.team": team, "_id.user": user },
                doc! { "$set": { "role": role_name(&role) } },
            )
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("update_one", MEMBERS))
    }

    async fn delete_team_membership(&self, team: &str, user: &str) -> Result<()> {
        let id = to_bson(&TeamMemberKey {
            team: team.to_string(),
            user: user.to_string(),
        })
        .map_err(|_| create_database_error!("to_bson", MEMBERS))?;
        self.col::<Document>(MEMBERS)
            .delete_one(doc! { "_id": id })
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("delete_one", MEMBERS))
    }

    async fn refresh_team_member_count(&self, team: &str) -> Result<u32> {
        let count = self
            .col::<Document>(MEMBERS)
            .count_documents(doc! { "_id.team": team })
            .await
            .map_err(|_| create_database_error!("count_documents", MEMBERS))?
            as u32;
        self.col::<Document>(TEAMS)
            .update_one(
                doc! { "_id": team },
                doc! { "$set": { "member_count": count as i64 } },
            )
            .await
            .map_err(|_| create_database_error!("update_one", TEAMS))?;
        Ok(count)
    }

    async fn save_team_request(&self, request: &TeamRequest) -> Result<()> {
        self.col::<TeamRequest>(REQUESTS)
            .replace_one(doc! { "_id": &request.id }, request)
            .with_options(ReplaceOptions::builder().upsert(true).build())
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("replace_one", REQUESTS))
    }

    async fn fetch_team_request(&self, id: &str) -> Result<TeamRequest> {
        query!(self, find_one_by_id, REQUESTS, id)?.ok_or_else(|| create_error!(NotFound))
    }

    async fn fetch_team_requests(
        &self,
        team: &str,
        status: TeamRequestStatus,
    ) -> Result<Vec<TeamRequest>> {
        self.teams_find_sorted(
            REQUESTS,
            doc! { "team": team, "status": status_name(&status) },
            doc! { "_id": -1_i32 },
            Some(200),
        )
        .await
    }

    async fn fetch_user_team_requests(
        &self,
        user: &str,
        status: TeamRequestStatus,
    ) -> Result<Vec<TeamRequest>> {
        self.teams_find_sorted(
            REQUESTS,
            doc! { "user": user, "status": status_name(&status) },
            doc! { "_id": -1_i32 },
            Some(200),
        )
        .await
    }

    async fn fetch_latest_team_request(
        &self,
        team: &str,
        user: &str,
        kind: TeamRequestKind,
    ) -> Result<Option<TeamRequest>> {
        Ok(self
            .teams_find_sorted::<TeamRequest>(
                REQUESTS,
                doc! { "team": team, "user": user, "kind": kind_name(&kind) },
                doc! { "_id": -1_i32 },
                Some(1),
            )
            .await?
            .into_iter()
            .next())
    }

    async fn decide_team_request(
        &self,
        id: &str,
        to: TeamRequestStatus,
        reason: Option<String>,
        at: Timestamp,
    ) -> Result<bool> {
        let at = to_bson(&at).map_err(|_| create_database_error!("to_bson", REQUESTS))?;
        let mut set = doc! { "status": status_name(&to), "decided_at": at };
        if let Some(reason) = reason {
            set.insert("reason", reason);
        }
        self.col::<Document>(REQUESTS)
            .update_one(
                doc! { "_id": id, "status": "Pending" },
                doc! { "$set": set },
            )
            .await
            .map(|result| result.matched_count == 1)
            .map_err(|_| create_database_error!("update_one", REQUESTS))
    }

    async fn withdraw_team_requests(&self, team: Option<&str>, user: Option<&str>) -> Result<()> {
        let mut filter = doc! { "status": "Pending" };
        if let Some(team) = team {
            filter.insert("team", team);
        }
        if let Some(user) = user {
            filter.insert("user", user);
        }
        if team.is_none() && user.is_none() {
            return Ok(());
        }
        let at = to_bson(&Timestamp::now_utc())
            .map_err(|_| create_database_error!("to_bson", REQUESTS))?;
        self.col::<Document>(REQUESTS)
            .update_many(
                filter,
                doc! { "$set": { "status": "Withdrawn", "decided_at": at } },
            )
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("update_many", REQUESTS))
    }
}
