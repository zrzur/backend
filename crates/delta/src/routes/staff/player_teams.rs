//! Teams of players (proposal 0008) in the admin console: list and look up
//! teams (`platform.servers.read`), and rename one, clear its logo or
//! disband it (`platform.servers.restrict`). Every change needs a reason
//! and is written to the platform audit log first; members see it at once.

use iso8601_timestamp::Timestamp;
use revolt_database::{
    announce_team, disband_team, refresh_team_tags, save_team_changes, team_name_key,
    teams_view, Database,
    StaffPermission,
};
use revolt_models::v0;
use revolt_result::{Result, create_error};
use rocket::{State, serde::json::Json};
use serde::{Deserialize, Serialize};

use super::audited::audited;
use super::{StaffContext, reason};
use crate::routes::teams::validate::{check_name, check_tag};

#[derive(Serialize)]
pub struct StaffTeams {
    pub teams: Vec<v0::Team>,
    pub next: Option<String>,
}

#[derive(Serialize)]
pub struct StaffTeam {
    pub team: v0::Team,
    pub members: Vec<v0::TeamMember>,
}

#[derive(Deserialize)]
pub struct DataTeamAction {
    /// rename, clear_logo or disband
    pub action: String,
    pub reason: String,
    /// rename: the new name (and, if given, a new tag)
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub tag: Option<String>,
}

#[derive(Serialize)]
pub struct TeamActionResult {
    pub id: String,
    /// `disband`: the team is gone
    pub deleted: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub team: Option<v0::Team>,
}

/// # List teams
#[get("/teams?<q>&<after>")]
pub async fn list(
    db: &State<Database>,
    staff: StaffContext,
    q: Option<String>,
    after: Option<String>,
) -> Result<Json<StaffTeams>> {
    staff.require(db, StaffPermission::ServersRead).await?;
    let limit = 50;
    let mut teams = db.search_teams(q.as_deref(), after.as_deref(), limit + 1).await?;
    let more = teams.len() as i64 > limit;
    teams.truncate(limit as usize);
    let next = if more { teams.last().map(|t| t.id.clone()) } else { None };
    Ok(Json(StaffTeams {
        teams: teams_view(db, teams, &[]).await?,
        next,
    }))
}

/// # Look at a team
#[get("/teams/<id>")]
pub async fn fetch(db: &State<Database>, staff: StaffContext, id: &str) -> Result<Json<StaffTeam>> {
    staff.require(db, StaffPermission::ServersRead).await?;
    let team = db.fetch_team(id).await?;
    let members = db.fetch_team_memberships(&team.id).await?;
    Ok(Json(StaffTeam {
        team: team.view_for(db, None).await?,
        members: members.into_iter().map(Into::into).collect(),
    }))
}

/// # Act on a team
#[post("/teams/<id>/actions", data = "<data>")]
pub async fn act(
    db: &State<Database>,
    staff: StaffContext,
    id: &str,
    data: Json<DataTeamAction>,
) -> Result<Json<TeamActionResult>> {
    staff.require(db, StaffPermission::ServersRestrict).await?;
    let data = data.into_inner();
    let why = reason(&data.reason)?;
    let mut team = db.fetch_team(id).await?;
    let before = team.clone();

    let mut record = staff.record("staff.team.action", Some(StaffPermission::ServersRestrict));
    record.target_kind = Some("team".to_string());
    record.target_id = Some(team.id.clone());
    record.reason = Some(why);

    match data.action.as_str() {
        "rename" => {
            // the owner may give a team a name kept for Zrzur
            let owner = staff.is_owner().await;
            let name = check_name(
                db,
                data.name.as_deref().ok_or_else(|| create_error!(InvalidOperation))?,
                owner,
            )
            .await?;
            let tag = match data.tag.as_deref() {
                Some(tag) => Some(check_tag(db, tag, owner).await?),
                None => None,
            };
            record.summary = Some(format!(
                "rename {:?} -> {:?}{}",
                team.name,
                name,
                tag.as_ref()
                    .map(|tag| format!(", tag {:?} -> {:?}", team.tag, tag))
                    .unwrap_or_default()
            ));
            let tag_changed = tag.as_ref().is_some_and(|tag| tag != &team.tag);
            team.name_ci = team_name_key(&name);
            team.name = name;
            if let Some(tag) = tag {
                team.tag = tag;
            }
            team.updated_at = Timestamp::now_utc();
            audited(db, record, async {
                save_team_changes(db, &before, &team).await?;
                if tag_changed {
                    refresh_team_tags(db, &team).await?;
                }
                announce_team(db, &team).await
            })
            .await?;
            Ok(Json(TeamActionResult {
                id: team.id.clone(),
                deleted: false,
                team: Some(team.view_for(db, None).await?),
            }))
        }
        "clear_logo" => {
            let Some(logo) = team.logo.clone() else {
                return Err(create_error!(InvalidOperation));
            };
            record.summary = Some(format!("clear_logo {}", logo.id));
            team.logo = None;
            team.updated_at = Timestamp::now_utc();
            audited(db, record, async {
                save_team_changes(db, &before, &team).await?;
                db.mark_attachment_as_deleted(&logo.id).await.ok();
                announce_team(db, &team).await
            })
            .await?;
            Ok(Json(TeamActionResult {
                id: team.id.clone(),
                deleted: false,
                team: Some(team.view_for(db, None).await?),
            }))
        }
        "disband" => {
            record.summary = Some(format!(
                "disband {:?} [{}], {} members",
                team.name, team.tag, team.member_count
            ));
            audited(db, record, disband_team(db, &team)).await?;
            Ok(Json(TeamActionResult {
                id: team.id.clone(),
                deleted: true,
                team: None,
            }))
        }
        _ => Err(create_error!(InvalidOperation)),
    }
}
