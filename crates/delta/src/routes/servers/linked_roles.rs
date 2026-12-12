//! Linked roles (P7-15): a role a member may take once they have linked an
//! account on another service. Moderators choose the service; members take
//! or drop the role themselves; unlinking the service takes it back.

use revolt_database::{
    events::client::EventV1,
    util::{permissions::DatabasePermissionQuery, reference::Reference},
    AuditLogEntryAction, Database, LinkedRoleClaim, PartialMember, User, LINKED_ROLE_SERVICES,
    MAX_LINKED_ROLES,
};
use revolt_models::v0;
use revolt_permissions::{calculate_server_permissions, ChannelPermission};
use revolt_result::{create_error, Result};
use rocket::{serde::json::Json, State};
use rocket_empty::EmptyResponse;
use validator::Validate;

use super::lobby_answer::check_public_role;
use crate::util::{audit_log_reason::AuditLogReason, linked_roles::take_role};

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or_default()
}

fn view(role: revolt_database::LinkedRole) -> v0::LinkedRole {
    v0::LinkedRole {
        role: role.role_id,
        service: role.service,
    }
}

/// # Fetch Linked Roles
///
/// The roles of this server a member can take by linking an account.
#[openapi(tag = "Server Permissions")]
#[get("/<target>/linked_roles")]
pub async fn list(db: &State<Database>, user: User, target: Reference<'_>) -> Result<Json<Vec<v0::LinkedRole>>> {
    let server = target.as_server(db).await?;
    // members only
    Reference::from_unchecked(&user.id).as_member(db, &server.id).await?;
    let mut roles = db.fetch_linked_roles(&server.id).await?;
    // a role that was deleted is no longer offered
    roles.retain(|r| server.roles.contains_key(&r.role_id));
    Ok(Json(roles.into_iter().map(view).collect()))
}

/// # Set Linked Role
///
/// Make a role one that members take by linking an account on a service.
/// The role may only carry ordinary member permissions.
#[openapi(tag = "Server Permissions")]
#[put("/<target>/linked_roles/<role_id>", data = "<data>")]
pub async fn set(
    db: &State<Database>,
    user: User,
    reason: AuditLogReason,
    target: Reference<'_>,
    role_id: String,
    data: Json<v0::DataSetLinkedRole>,
) -> Result<Json<v0::LinkedRole>> {
    let data = data.into_inner();
    data.validate()
        .map_err(|error| revolt_database::util::validation::validation_failed(&error))?;
    if !LINKED_ROLE_SERVICES.contains(&data.service.as_str()) {
        return Err(create_error!(InvalidOperation));
    }
    let server = target.as_server(db).await?;
    let mut query = DatabasePermissionQuery::new(db, &user).server(&server);
    calculate_server_permissions(&mut query)
        .await
        .throw_if_lacking_channel_permission(ChannelPermission::ManageRole)?;
    let member_rank = query.get_member_rank().unwrap_or(i64::MIN);
    let role = server.roles.get(&role_id).ok_or_else(|| create_error!(InvalidRole))?;
    if role.rank <= member_rank {
        return Err(create_error!(NotElevated));
    }
    check_public_role(db, &server, &role_id).await?;

    let existing = db.fetch_linked_roles(&server.id).await?;
    if existing.len() >= MAX_LINKED_ROLES && !existing.iter().any(|r| r.role_id == role_id) {
        return Err(create_error!(TooManyRoles {
            max: MAX_LINKED_ROLES
        }));
    }
    let linked = revolt_database::LinkedRole {
        id: revolt_database::LinkedRole::key(&server.id, &role_id),
        server_id: server.id.clone(),
        role_id: role_id.clone(),
        service: data.service,
    };
    // a new service: whoever took it through the old one keeps nothing
    if let Some(old) = existing.iter().find(|r| r.role_id == role_id) {
        if old.service != linked.service {
            db.delete_linked_role(&server.id, &role_id).await?;
        }
    }
    db.save_linked_role(&linked).await?;
    AuditLogEntryAction::RoleEdit {
        role: role_id.clone(),
        before: Default::default(),
        after: Default::default(),
    }
    .insert(db, server.id, reason, user.id, None)
    .await;
    Ok(Json(view(linked)))
}

/// # Remove Linked Role
///
/// The role stays an ordinary role. Members who took it keep it.
#[openapi(tag = "Server Permissions")]
#[delete("/<target>/linked_roles/<role_id>")]
pub async fn remove(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
    role_id: String,
) -> Result<EmptyResponse> {
    let server = target.as_server(db).await?;
    let mut query = DatabasePermissionQuery::new(db, &user).server(&server);
    calculate_server_permissions(&mut query)
        .await
        .throw_if_lacking_channel_permission(ChannelPermission::ManageRole)?;
    let member_rank = query.get_member_rank().unwrap_or(i64::MIN);
    if let Some(role) = server.roles.get(&role_id) {
        if role.rank <= member_rank {
            return Err(create_error!(NotElevated));
        }
    }
    db.delete_linked_role(&server.id, &role_id).await?;
    Ok(EmptyResponse)
}

/// # Take Linked Role
///
/// Take a linked role. Needs a linked account on the role's service.
#[openapi(tag = "Server Members")]
#[post("/<target>/linked_roles/<role_id>/claim")]
pub async fn claim(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
    role_id: String,
) -> Result<Json<v0::Member>> {
    if user.bot.is_some() {
        return Err(create_error!(IsBot));
    }
    let server = target.as_server(db).await?;
    let mut member = Reference::from_unchecked(&user.id)
        .as_member(db, &server.id)
        .await?;
    if member.in_timeout() {
        return Err(create_error!(InvalidOperation));
    }
    let linked = db
        .fetch_linked_roles(&server.id)
        .await?
        .into_iter()
        .find(|r| r.role_id == role_id)
        .ok_or_else(|| create_error!(NotFound))?;
    // rechecked now: the role may have gained rights since it was set
    check_public_role(db, &server, &role_id).await?;
    let account = db
        .fetch_linked_account(&user.id, &linked.service)
        .await?
        .ok_or_else(|| create_error!(MissingPermission {
            permission: "LinkedAccount".into()
        }))?;
    if account.expires_at.is_some_and(|at| at <= now_ms()) {
        return Err(create_error!(MissingPermission {
            permission: "LinkedAccount".into()
        }));
    }

    db.save_linked_role_claim(&LinkedRoleClaim {
        id: LinkedRoleClaim::key(&server.id, &role_id, &user.id),
        server_id: server.id.clone(),
        role_id: role_id.clone(),
        user_id: user.id.clone(),
        service: linked.service.clone(),
    })
    .await?;
    if !member.roles.contains(&role_id) {
        let mut roles = member.roles.clone();
        roles.push(role_id.clone());
        let partial = PartialMember {
            roles: Some(roles),
            ..Default::default()
        };
        let before = member.generate_diff(&partial, &[]);
        member = db.add_member_role(&member.id, &role_id).await?;
        let partial = PartialMember {
            roles: Some(member.roles.clone()),
            ..Default::default()
        };
        EventV1::ServerMemberUpdate {
            id: member.id.clone().into(),
            data: partial.clone().into(),
            clear: vec![],
        }
        .p(server.id.clone())
        .await;
        AuditLogEntryAction::MemberEdit {
            user: user.id.clone(),
            before,
            after: partial,
        }
        .insert(
            db,
            server.id,
            AuditLogReason(Some(format!("Linked role ({})", linked.service))),
            user.id.clone(),
            Some(user.id),
        )
        .await;
    }
    Ok(Json(member.into()))
}

/// # Drop Linked Role
///
/// Give a linked role back.
#[openapi(tag = "Server Members")]
#[delete("/<target>/linked_roles/<role_id>/claim")]
pub async fn unclaim(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
    role_id: String,
) -> Result<EmptyResponse> {
    let server = target.as_server(db).await?;
    Reference::from_unchecked(&user.id)
        .as_member(db, &server.id)
        .await?;
    let linked = db
        .fetch_linked_roles(&server.id)
        .await?
        .into_iter()
        .find(|r| r.role_id == role_id)
        .ok_or_else(|| create_error!(NotFound))?;
    take_role(db, &server.id, &linked.role_id, &user.id, "Linked role dropped").await;
    db.delete_linked_role_claim(&server.id, &role_id, &user.id)
        .await?;
    Ok(EmptyResponse)
}
