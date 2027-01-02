//! Role carry-over: a member who linked Discord gets, in a server moved from
//! Discord, the roles they held there. Only roles the owner left on, never a
//! role that held control of the Discord server. Nothing is taken back when
//! the member unlinks: the roles are theirs here now.

use revolt_result::Result;

use crate::{events::client::EventV1, Database, MemberCompositeKey, PartialMember, Server};

/// The roles a member should get in this server from their Discord roles
pub async fn roles_for(db: &Database, server: &Server, user_id: &str) -> Result<Vec<String>> {
    let Some(map) = db.fetch_discord_role_map(&server.id).await? else {
        return Ok(vec![]);
    };
    if !map.carry_over
        || !revolt_config::config()
            .await
            .features
            .discord_move
            .carry_over
    {
        return Ok(vec![]);
    }
    let Some(held) = db
        .fetch_discord_member_roles(user_id, &map.guild_id)
        .await?
    else {
        return Ok(vec![]);
    };
    Ok(map
        .roles
        .iter()
        .filter(|link| link.carry && !link.held_back)
        .filter(|link| held.role_ids.contains(&link.discord_role_id))
        .filter(|link| server.roles.contains_key(&link.role_id))
        .map(|link| link.role_id.clone())
        .collect())
}

/// Give the roles to someone who is already a member (they linked Discord
/// after joining). Returns how many were added.
pub async fn give_now(db: &Database, server: &Server, user_id: &str) -> Result<usize> {
    let Ok(member) = db.fetch_member(&server.id, user_id).await else {
        return Ok(0);
    };
    let missing: Vec<String> = roles_for(db, server, user_id)
        .await?
        .into_iter()
        .filter(|role| !member.roles.contains(role))
        .collect();
    if missing.is_empty() {
        return Ok(0);
    }
    let key = MemberCompositeKey {
        server: server.id.clone(),
        user: user_id.to_string(),
    };
    let mut latest = member;
    for role in &missing {
        latest = db.add_member_role(&key, role).await?;
    }
    EventV1::ServerMemberUpdate {
        id: key.into(),
        data: PartialMember {
            roles: Some(latest.roles.clone()),
            ..Default::default()
        }
        .into(),
        clear: vec![],
    }
    .p(server.id.clone())
    .await;
    Ok(missing.len())
}
