use iso8601_timestamp::Timestamp;
use revolt_database::{
    announce_member, hand_over_captaincy, leave_team, refuse_by_level, team_plan,
    voice::VoiceClient, Database, User,
};
use revolt_models::v0::{self, TeamRole};
use revolt_result::{create_error, Result};
use rocket::{serde::json::Json, State};
use rocket_empty::EmptyResponse;

use super::{drop_from_team_call, person, require_role, teams_on};

/// # Fetch Team Members
///
/// Everyone in a team with their role, and their users. Anyone signed in.
#[openapi(tag = "Teams")]
#[get("/<target>/members")]
pub async fn list(
    db: &State<Database>,
    user: User,
    target: &str,
) -> Result<Json<v0::TeamMemberList>> {
    teams_on().await?;
    let team = db.fetch_team(target).await?;
    let members = db.fetch_team_memberships(&team.id).await?;
    let ids: Vec<String> = members.iter().map(|m| m.id.user.clone()).collect();
    let mut users = Vec::with_capacity(ids.len());
    for member in db.fetch_users(&ids).await? {
        users.push(member.into(db, Some(&user)).await);
    }
    Ok(Json(v0::TeamMemberList {
        members: members.into_iter().map(Into::into).collect(),
        users,
    }))
}

/// # Edit Team Member
///
/// Captain only: make a member a co-captain (up to `team_cocaptains`; more
/// needs the captain's Plus) or a co-captain a member again. To make
/// someone captain use `POST /teams/<t>/captain`.
#[openapi(tag = "Teams")]
#[patch("/<target>/members/<member>", data = "<data>")]
pub async fn edit(
    db: &State<Database>,
    user: User,
    target: &str,
    member: &str,
    data: Json<v0::DataEditTeamMember>,
) -> Result<Json<v0::TeamMember>> {
    teams_on().await?;
    person(&user)?;
    let mut team = db.fetch_team(target).await?;
    require_role(db, &team, &user.id, TeamRole::Captain).await?;
    let mut membership = db.fetch_team_membership(&team.id, member).await.map_err(|_| {
        create_error!(TeamConflict {
            reason: "not_member".to_string()
        })
    })?;
    let role = data.into_inner().role;
    match (&membership.role, &role) {
        (TeamRole::Captain, _) | (_, TeamRole::Captain) => {
            return Err(create_error!(TeamConflict {
                reason: "use_captain_route".to_string()
            }));
        }
        (old, new) if old == new => return Ok(Json(membership.into())),
        _ => {}
    }

    if role == TeamRole::CoCaptain {
        let max = team_plan(&team).await.limits.size("team_cocaptains");
        let count = db
            .fetch_team_memberships(&team.id)
            .await?
            .iter()
            .filter(|m| m.role == TeamRole::CoCaptain)
            .count();
        if count >= max {
            let wanted = count + 1;
            return Err(refuse_by_level(
                "team_cocaptains",
                |l| l.size("team_cocaptains") >= wanted,
                create_error!(TeamFull { max }),
            )
            .await);
        }
    }

    db.set_team_role(&team.id, member, role.clone()).await?;
    membership.role = role;
    team.updated_at = Timestamp::now_utc();
    announce_member(db, &team.id, member, Some(membership.clone().into()), &[]).await?;
    Ok(Json(membership.into()))
}

/// # Remove Team Member / Leave Team
///
/// With your own id (or `@me`): leave the team (the captain hands over or
/// disbands first). Otherwise the captain removes anyone else, and a
/// co-captain removes plain members.
#[openapi(tag = "Teams")]
#[delete("/<target>/members/<member>")]
pub async fn remove(
    db: &State<Database>,
    voice_client: &State<VoiceClient>,
    user: User,
    target: &str,
    member: &str,
) -> Result<EmptyResponse> {
    teams_on().await?;
    person(&user)?;
    let team = db.fetch_team(target).await?;
    let leaving = member == "@me" || member == user.id;
    let member_id = if leaving { user.id.clone() } else { member.to_string() };

    if leaving {
        let membership = db.fetch_team_membership(&team.id, &user.id).await.map_err(|_| {
            create_error!(TeamConflict {
                reason: "not_member".to_string()
            })
        })?;
        if membership.role == TeamRole::Captain {
            return Err(create_error!(TeamConflict {
                reason: "captain_must_hand_over".to_string()
            }));
        }
        leave_team(db, &team, &user, None).await?;
    } else {
        let actor = require_role(db, &team, &user.id, TeamRole::CoCaptain).await?;
        let target = db.fetch_team_membership(&team.id, &member_id).await.map_err(|_| {
            create_error!(TeamConflict {
                reason: "not_member".to_string()
            })
        })?;
        let allowed = match (&actor.role, &target.role) {
            (_, TeamRole::Captain) => false,
            (TeamRole::Captain, _) => true,
            (TeamRole::CoCaptain, TeamRole::Member) => true,
            _ => false,
        };
        if !allowed {
            return Err(create_error!(TeamRoleRequired {
                role: "Captain".to_string()
            }));
        }
        let removed = db.fetch_user(&member_id).await?;
        leave_team(db, &team, &removed, Some(&user.id)).await?;
    }
    drop_from_team_call(voice_client, &team, &member_id).await;
    Ok(EmptyResponse)
}

/// # Hand Over Captaincy
///
/// Captain only: make another member the captain. You become a co-captain.
/// The team chat goes to the new captain too. The captain of a team is its
/// server's owner (owner, 2026-12-10), so while the server exists only its
/// owner can take over (`TeamConflict { reason: "captain_is_server_owner" }`
/// for anyone else); a server transfer moves the captaincy by itself.
#[openapi(tag = "Teams")]
#[post("/<target>/captain", data = "<data>")]
pub async fn captain(
    db: &State<Database>,
    user: User,
    target: &str,
    data: Json<v0::DataTeamCaptain>,
) -> Result<Json<v0::Team>> {
    teams_on().await?;
    person(&user)?;
    let mut team = db.fetch_team(target).await?;
    require_role(db, &team, &user.id, TeamRole::Captain).await?;
    let owner = match &team.server {
        Some(server) => db.fetch_server(server).await.ok().map(|server| server.owner),
        None => None,
    };
    if owner.is_some_and(|owner| owner != data.user) {
        return Err(create_error!(TeamConflict {
            reason: "captain_is_server_owner".to_string()
        }));
    }
    hand_over_captaincy(db, &mut team, &data.user).await?;
    Ok(Json(team.view_for(db, Some(&user.id)).await?))
}
