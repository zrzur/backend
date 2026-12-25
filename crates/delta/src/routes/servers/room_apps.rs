use revolt_database::{
    util::{permissions::DatabasePermissionQuery, reference::Reference},
    voice::end_apps_in,
    AuditLogEntryAction, Database, PartialServer, User,
};
use revolt_models::v0::{DataServerRoomApps, ServerRoomApps};
use revolt_permissions::{calculate_server_permissions, ChannelPermission};
use revolt_result::{create_error, Result};
use rocket::{serde::json::Json, State};

use crate::{routes::bots::room_app::apps_on, util::audit_log_reason::AuditLogReason};

const MAX_BLOCKED: usize = 200;

/// # Set Server Room Apps
///
/// Allow activities of bots in the voice rooms of this server (off until
/// then), and choose those that may not be opened here. What is switched off
/// or blocked ends at once. Needs Manage Server.
#[openapi(tag = "Server Information")]
#[patch("/<target>/room_apps", data = "<data>")]
pub async fn set_room_apps(
    db: &State<Database>,
    user: User,
    reason: AuditLogReason,
    target: Reference<'_>,
    data: Json<DataServerRoomApps>,
) -> Result<Json<ServerRoomApps>> {
    apps_on(&revolt_config::config().await)?;
    let mut server = target.as_server(db).await?;
    let mut query = DatabasePermissionQuery::new(db, &user).server(&server);
    calculate_server_permissions(&mut query)
        .await
        .throw_if_lacking_channel_permission(ChannelPermission::ManageServer)?;

    let old = server.room_apps.clone().unwrap_or_default();
    let data = data.into_inner();
    let mut blocked = data.blocked.unwrap_or_else(|| old.blocked.clone());
    blocked.sort();
    blocked.dedup();
    if blocked.len() > MAX_BLOCKED || blocked.iter().any(|id| ulid::Ulid::from_string(id).is_err()) {
        return Err(create_error!(InvalidProperty));
    }
    let new = ServerRoomApps { enabled: data.enabled.unwrap_or(old.enabled), blocked };
    if new != old {
        let partial = PartialServer { room_apps: Some(new.clone()), ..Default::default() };
        let before = server.generate_diff(&partial, &[]);
        server.update(db, partial.clone(), vec![]).await?;
        AuditLogEntryAction::ServerEdit { before, after: partial }
            .insert(db, server.id.clone(), reason, user.id.clone(), None)
            .await;
        end_apps_in(&server.channels, |app| !new.enabled || new.blocked.iter().any(|id| id == app)).await?;
    }
    Ok(Json(new))
}
