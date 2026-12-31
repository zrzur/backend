use revolt_database::{
    util::{permissions::DatabasePermissionQuery, reference::Reference},
    Channel, Database, User,
};
use revolt_models::v0;
use revolt_permissions::{calculate_channel_permissions, ChannelPermission};
use revolt_result::{create_error, Result};
use rocket::{serde::json::Json, State};

/// # Fetch Group Members
///
/// Retrieves all users who are part of this group, or who were added to this
/// private thread.
///
/// This may not return full user information if users are not friends but have mutual connections.
#[openapi(tag = "Groups")]
#[get("/<target>/members")]
pub async fn fetch_members(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
) -> Result<Json<Vec<v0::User>>> {
    let channel = target.as_channel(db).await?;
    let mut query = DatabasePermissionQuery::new(db, &user).channel(&channel);
    calculate_channel_permissions(&mut query)
        .await
        .throw_if_lacking_channel_permission(ChannelPermission::ViewChannel)?;

    let recipients = match channel {
        Channel::Group { recipients, .. } => Some(recipients),
        channel if channel.is_private_thread() => Some(channel.private_thread_members()),
        _ => None,
    };
    if let Some(recipients) = recipients {
        let mut users = User::fetch_many_ids_as_mutuals(db, &user, &recipients).await?;
        revolt_database::hide_presence(db, &user, &mut users).await;
        Ok(Json(users))
    } else {
        Err(create_error!(InvalidOperation))
    }
}
