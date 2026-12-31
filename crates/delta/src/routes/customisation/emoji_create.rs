use revolt_config::config;
use revolt_database::{AuditLogEntryAction, Database, Emoji, File, User, util::permissions::DatabasePermissionQuery};
use revolt_models::v0;
use revolt_permissions::{calculate_server_permissions, ChannelPermission};
use revolt_result::{create_error, Result};
use validator::Validate;

use rocket::{serde::json::Json, State};

use crate::util::audit_log_reason::AuditLogReason;

/// # Create New Emoji
///
/// Create an emoji by its Autumn upload id.
#[openapi(tag = "Emojis")]
#[put("/emoji/<emoji_id>", data = "<data>")]
pub async fn create_emoji(
    db: &State<Database>,
    user: User,
    reason: AuditLogReason,
    emoji_id: String,
    data: Json<v0::DataCreateEmoji>,
) -> Result<Json<v0::Emoji>> {
    let config = config().await;

    let data = data.into_inner();
    data.validate().map_err(|error| revolt_database::util::validation::validation_failed(&error))?;

    // Validate we have permission to write into parent
    let max = match &data.parent {
        v0::EmojiParent::Server { id } => {
            let server = db.fetch_server(id).await?;

            // Check for permission
            let mut query = DatabasePermissionQuery::new(db, &user).server(&server);
            calculate_server_permissions(&mut query)
                .await
                .throw_if_lacking_channel_permission(ChannelPermission::ManageCustomisation)?;

            // Check that we haven't hit the emoji limit
            let emojis = db.fetch_emoji_by_parent_id(&server.id).await?;
            let max = config.features.billing.server_emoji(
                revolt_database::server_supercharge_level(&server).await,
                config.features.limits.global.server_emoji,
            );
            if emojis.len() >= max {
                return Err(create_error!(TooManyEmoji { max }));
            }
            max
        }
        v0::EmojiParent::Detached => return Err(create_error!(InvalidOperation)),
    };

    // Find the relevant attachment
    let attachment = File::use_emoji(db, &emoji_id, &emoji_id, &user.id).await?;

    // Create the emoji object
    let emoji = Emoji {
        id: emoji_id,
        parent: data.parent.clone().into(),
        creator_id: user.id.clone(),
        name: data.name,
        animated: "image/gif" == &attachment.content_type,
        nsfw: data.nsfw,
    };

    // Save emoji (the limit again: another upload may have been faster)
    if !emoji.create_within(db, max).await? {
        return Err(create_error!(TooManyEmoji { max }));
    }

    if let v0::EmojiParent::Server { id: server_id } = data.parent {
        AuditLogEntryAction::EmojiCreate { emoji: emoji.id.clone(), name: emoji.name.clone() }
            .insert(db, server_id, reason, user.id, None)
            .await;
    }

    Ok(Json(emoji.into()))
}
