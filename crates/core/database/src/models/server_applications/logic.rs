use revolt_permissions::{calculate_server_permissions, ChannelPermission};
use revolt_result::Result;

use crate::{util::permissions::DatabasePermissionQuery, Database, File, FileUsedForType, User};

/// Whether `viewer` may download a file sent as the answer to a server
/// application: the person who applied, the server's owner, the reviewers
/// of the form and those who manage the server. Nobody signed out, and
/// nobody once the application, its form or the server is gone.
pub async fn application_file_access(
    db: &Database,
    file: &File,
    viewer: Option<&User>,
) -> Result<bool> {
    let Some(used_for) = &file.used_for else {
        return Ok(false);
    };
    if used_for.object_type != FileUsedForType::ServerApplication {
        return Ok(false);
    }
    let Some(viewer) = viewer else {
        return Ok(false);
    };
    let Ok(application) = db.fetch_application(&used_for.id).await else {
        return Ok(false);
    };
    if application.user == viewer.id {
        return Ok(true);
    }
    let Ok(server) = db.fetch_server(&application.server).await else {
        return Ok(false);
    };
    if server.owner == viewer.id {
        return Ok(true);
    }
    let Ok(member) = db.fetch_member(&server.id, &viewer.id).await else {
        return Ok(false);
    };
    let Ok(form) = db.fetch_application_form(&application.form).await else {
        return Ok(false);
    };
    // the form's reviewer roles, else the server's
    let reviewer_roles = if form.reviewer_roles.is_empty() {
        server
            .applications
            .as_ref()
            .map(|a| a.reviewer_roles.clone())
            .unwrap_or_default()
    } else {
        form.reviewer_roles.clone()
    };
    if member.roles.iter().any(|role| reviewer_roles.contains(role)) {
        return Ok(true);
    }
    let mut query = DatabasePermissionQuery::new(db, viewer)
        .server(&server)
        .member(&member);
    Ok(calculate_server_permissions(&mut query)
        .await
        .has_channel_permission(ChannelPermission::ManageServer))
}
