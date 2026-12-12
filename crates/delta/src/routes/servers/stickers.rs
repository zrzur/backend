//! A server's stickers: pictures members send on their own (proposal 0029).
//!
//! Files come through autumn (tag `stickers`: PNG, APNG, GIF or WebP, at most
//! 320 px a side, checked there like community designs). Sending one is a
//! message with `sticker` set (`Message::create_full`).
use revolt_database::{
    server_supercharge_level, sticker_limit,
    util::{permissions::DatabasePermissionQuery, reference::Reference},
    AuditLogEntryAction, Database, Emoji, File, Metadata, PartialSticker, Server, Sticker, User,
};
use revolt_models::v0;
use revolt_permissions::{calculate_server_permissions, ChannelPermission, PermissionQuery};
use revolt_result::{create_error, Result};
use rocket::{serde::json::Json, State};
use rocket_empty::EmptyResponse;
use validator::Validate;

use crate::util::audit_log_reason::AuditLogReason;

/// Manage Stickers, or Manage Customisation (which covers emoji and
/// stickers alike, so emoji managers need no new right)
async fn assert_can_manage(db: &Database, user: &User, server: &Server) -> Result<()> {
    let mut query = DatabasePermissionQuery::new(db, user).server(server);
    let permissions = calculate_server_permissions(&mut query).await;
    if permissions.has_channel_permission(ChannelPermission::ManageCustomisation) {
        return Ok(());
    }
    permissions.throw_if_lacking_channel_permission(ChannelPermission::ManageStickers)
}

/// A related emoji is one unicode emoji or a custom emoji that exists
async fn assert_emoji(db: &Database, emoji: &Option<String>) -> Result<()> {
    match emoji {
        Some(emoji) if !Emoji::can_use(db, emoji.trim()).await.unwrap_or(false) => {
            Err(revolt_result::failed_validation(vec![
                revolt_result::ValidationProblem::new("emoji", "not_an_emoji"),
            ]))
        }
        _ => Ok(()),
    }
}

/// Text with its outer spaces gone; nothing left means none
fn trimmed(text: Option<String>) -> Option<String> {
    text.map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty())
}

/// # Fetch Stickers
///
/// The stickers of a server and how many it may have.
#[openapi(tag = "Server Customisation")]
#[get("/<target>/stickers")]
pub async fn list_stickers(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
) -> Result<Json<v0::StickerList>> {
    let server = target.as_server(db).await?;
    let mut query = DatabasePermissionQuery::new(db, &user).server(&server);
    if !query.are_we_a_member().await {
        return Err(create_error!(NotFound));
    }

    let stickers = db.fetch_stickers(&server.id).await?;
    Ok(Json(v0::StickerList {
        stickers: stickers.into_iter().map(Into::into).collect(),
        limit: sticker_limit(server_supercharge_level(&server).await),
    }))
}

/// # Add Sticker
///
/// Add a sticker by its Autumn upload id (tag `stickers`), which becomes its
/// id. Needs Manage Stickers (or Manage Customisation); how many a server may
/// have grows with its Wings level.
#[openapi(tag = "Server Customisation")]
#[put("/<target>/stickers/<sticker_id>", data = "<data>")]
pub async fn create_sticker(
    db: &State<Database>,
    user: User,
    reason: AuditLogReason,
    target: Reference<'_>,
    sticker_id: String,
    data: Json<v0::DataCreateSticker>,
) -> Result<Json<v0::Sticker>> {
    let data = data.into_inner();
    data.validate()
        .map_err(|error| revolt_database::util::validation::validation_failed(&error))?;
    let server = target.as_server(db).await?;
    assert_can_manage(db, &user, &server).await?;
    let name = data.name.trim().to_string();
    if name.chars().count() < 2 {
        return Err(revolt_result::failed_validation(vec![
            revolt_result::ValidationProblem::new("name", "length"),
        ]));
    }
    let emoji = trimmed(data.emoji);
    assert_emoji(db, &emoji).await?;

    let max = sticker_limit(server_supercharge_level(&server).await);
    if db.count_stickers(&server.id).await? >= max {
        return Err(create_error!(TooManyStickers { max }));
    }

    let file = File::use_sticker(db, &sticker_id, &server.id, &user.id).await?;
    let animated = matches!(
        file.metadata,
        Metadata::Image {
            animated: Some(true),
            ..
        }
    ) || file.content_type == "image/gif";

    let sticker = Sticker {
        id: sticker_id,
        server: server.id.clone(),
        creator_id: user.id.clone(),
        name,
        description: trimmed(data.description),
        emoji,
        animated,
    };
    if !sticker.create(db, max).await? {
        db.mark_attachment_as_deleted(&sticker.id).await?;
        return Err(create_error!(TooManyStickers { max }));
    }

    AuditLogEntryAction::StickerCreate {
        sticker: sticker.id.clone(),
        name: sticker.name.clone(),
    }
    .insert(db, server.id.clone(), reason, user.id, None)
    .await;
    Ok(Json(sticker.into()))
}

/// # Edit Sticker
///
/// Rename a sticker, change its description or emoji, or clear them (needs
/// Manage Stickers or Manage Customisation).
#[openapi(tag = "Server Customisation")]
#[patch("/<target>/stickers/<sticker_id>", data = "<data>")]
pub async fn edit_sticker(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
    sticker_id: String,
    data: Json<v0::DataEditSticker>,
) -> Result<Json<v0::Sticker>> {
    let data = data.into_inner();
    data.validate()
        .map_err(|error| revolt_database::util::validation::validation_failed(&error))?;
    let server = target.as_server(db).await?;
    assert_can_manage(db, &user, &server).await?;

    let name = data.name.map(|name| name.trim().to_string());
    if name.as_ref().is_some_and(|name| name.chars().count() < 2) {
        return Err(revolt_result::failed_validation(vec![
            revolt_result::ValidationProblem::new("name", "length"),
        ]));
    }
    let emoji = trimmed(data.emoji);
    assert_emoji(db, &emoji).await?;

    let mut sticker = db.fetch_sticker(&sticker_id).await?;
    if sticker.server != server.id {
        return Err(create_error!(NotFound));
    }
    sticker
        .update(
            db,
            PartialSticker {
                name,
                description: trimmed(data.description),
                emoji,
                ..Default::default()
            },
            data.remove
                .unwrap_or_default()
                .into_iter()
                .map(Into::into)
                .collect(),
        )
        .await?;
    Ok(Json(sticker.into()))
}

/// # Remove Sticker
///
/// Remove a sticker and its file (needs Manage Stickers or Manage
/// Customisation). Messages that carried it keep its name.
#[openapi(tag = "Server Customisation")]
#[delete("/<target>/stickers/<sticker_id>")]
pub async fn delete_sticker(
    db: &State<Database>,
    user: User,
    reason: AuditLogReason,
    target: Reference<'_>,
    sticker_id: String,
) -> Result<EmptyResponse> {
    let server = target.as_server(db).await?;
    assert_can_manage(db, &user, &server).await?;

    let sticker = db.fetch_sticker(&sticker_id).await?;
    if sticker.server != server.id {
        return Err(create_error!(NotFound));
    }
    let (id, name) = (sticker.id.clone(), sticker.name.clone());
    sticker.delete(db).await?;
    AuditLogEntryAction::StickerDelete { sticker: id, name }
        .insert(db, server.id.clone(), reason, user.id, None)
        .await;
    Ok(EmptyResponse)
}
