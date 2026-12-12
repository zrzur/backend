//! Teams (proposal 0008): `/teams`, `/team-requests`, a person's teams and
//! requests under `/users`, Discover's Teams tab under `/discover`, and the
//! staff tools under `/staff/teams`.
//!
//! Who may do what: the captain everything (edit, roles, hand over,
//! disband); a co-captain invites, decides applications and removes plain
//! members; a member leaves and wears the tag. Bots may read teams; only
//! people manage them. The paid side is Wings given to the team by its
//! members (`POST /billing/supercharges` with `team`); the level's limits
//! are in `[features.teams]`.
//!
//! Tournament registration with a team (proposal 0006) calls
//! `revolt_database::check_team_roster` (see the API notes).

use revolt_config::config;
use revolt_database::{
    voice::{
        is_in_voice_channel, remove_user_from_voice_channel, revoke_voice_reentry,
        UserVoiceChannel, VoiceClient,
    },
    Database, Team, TeamMembership, User,
};
use revolt_models::v0::TeamRole;
use revolt_result::{create_error, Result};
use revolt_rocket_okapi::revolt_okapi::openapi3::OpenApi;
use rocket::Route;

pub(crate) mod members;
pub(crate) mod profile;
pub(crate) mod requests;
pub(crate) mod teams;
pub(crate) mod validate;

#[cfg(test)]
mod tests;

pub fn routes() -> (Vec<Route>, OpenApi) {
    openapi_get_routes_spec![
        teams::create,
        teams::fetch,
        teams::perks,
        teams::edit,
        teams::disband,
        members::list,
        members::edit,
        members::remove,
        members::captain,
        requests::invite,
        requests::apply,
        requests::list,
        requests::accept,
        requests::refuse,
        crate::routes::leagues::team_badges,
    ]
}

/// `/team-requests`: a person answers an invite, or withdraws what they sent
pub fn request_routes() -> (Vec<Route>, OpenApi) {
    openapi_get_routes_spec![
        requests::accept_invite,
        requests::decline_invite,
        requests::withdraw,
    ]
}

/// Teams are on for this instance
pub(crate) async fn teams_on() -> Result<()> {
    if config().await.features.teams.enabled {
        Ok(())
    } else {
        Err(create_error!(TeamsDisabled))
    }
}

/// Only people manage teams
pub(crate) fn person(user: &User) -> Result<()> {
    if user.bot.is_some() {
        Err(create_error!(IsBot))
    } else {
        Ok(())
    }
}

/// The person's membership, if they hold `role` or a higher one
/// (`CoCaptain` lets the captain through too)
pub(crate) async fn require_role(
    db: &Database,
    team: &Team,
    user: &str,
    role: TeamRole,
) -> Result<TeamMembership> {
    let refuse = || {
        create_error!(TeamRoleRequired {
            role: match role {
                TeamRole::Captain => "Captain",
                TeamRole::CoCaptain => "CoCaptain",
                TeamRole::Member => "Member",
            }
            .to_string()
        })
    };
    let membership = db
        .fetch_team_membership(&team.id, user)
        .await
        .map_err(|_| refuse())?;
    let enough = match role {
        TeamRole::Captain => membership.role == TeamRole::Captain,
        TeamRole::CoCaptain => membership.leads(),
        TeamRole::Member => true,
    };
    if enough { Ok(membership) } else { Err(refuse()) }
}

/// Someone left the team chat: out of its call, and no way back in with an
/// old voice pass
pub(crate) async fn drop_from_team_call(voice_client: &VoiceClient, team: &Team, user: &str) {
    let Some(chat) = &team.chat else {
        return;
    };
    let _ = revoke_voice_reentry(chat, user).await;
    let channel = UserVoiceChannel {
        id: chat.clone(),
        server_id: None,
    };
    if is_in_voice_channel(user, &channel).await.unwrap_or(false) {
        let _ = remove_user_from_voice_channel(voice_client, &channel, user).await;
    }
}
