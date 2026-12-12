//! A person's own stickers (owner, 2026-12-12): pictures they upload or
//! save from a message, and send in any chat (direct messages, groups, and
//! servers where they may use emoji from elsewhere).
//!
//! Files come through autumn (tag `stickers`, the same checks as a server's
//! stickers). 15 for everyone, more with Zrzur Plus.
use revolt_database::{
    readable_message, user_sticker_limit, Database, Emoji, File, FileUsedFor, FileUsedForType,
    PartialUserSticker, User, UserSticker,
};
use revolt_models::v0;
use revolt_result::{create_error, Result};
use rocket::{serde::json::Json, State};
use rocket_empty::EmptyResponse;
use validator::Validate;

fn require_person(user: &User) -> Result<()> {
    if user.bot.is_some() {
        return Err(create_error!(IsBot));
    }
    Ok(())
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

fn assert_name(name: &str) -> Result<()> {
    if name.chars().count() < 2 {
        return Err(revolt_result::failed_validation(vec![
            revolt_result::ValidationProblem::new("name", "length"),
        ]));
    }
    Ok(())
}

/// The person's own sticker, or not found
async fn own(db: &Database, user: &User, sticker_id: &str) -> Result<UserSticker> {
    let sticker = db.fetch_user_sticker(sticker_id).await?;
    if sticker.owner != user.id {
        return Err(create_error!(NotFound));
    }
    Ok(sticker)
}

async fn limit(user: &User) -> usize {
    user_sticker_limit(user.has_plus().await)
}

/// Keep it, or step back (and drop its file) when the last place was taken
async fn keep(db: &Database, sticker: UserSticker, max: usize) -> Result<Json<v0::UserSticker>> {
    if !sticker.create(db, max).await? {
        return Err(create_error!(TooManyStickers { max }));
    }
    Ok(Json(sticker.into()))
}

/// # Fetch Your Stickers
///
/// Your own stickers, oldest first, and how many you may keep.
#[openapi(tag = "User Stickers")]
#[get("/@me/stickers")]
pub async fn list(db: &State<Database>, user: User) -> Result<Json<v0::UserStickerList>> {
    require_person(&user)?;
    let stickers = db.fetch_user_stickers(&user.id).await?;
    Ok(Json(v0::UserStickerList {
        stickers: stickers.into_iter().map(Into::into).collect(),
        limit: limit(&user).await,
    }))
}

/// # Add Your Sticker
///
/// Add a sticker of your own by its Autumn upload id (tag `stickers`), which
/// becomes its id.
#[openapi(tag = "User Stickers")]
#[put("/@me/stickers/<sticker_id>", data = "<data>")]
pub async fn create(
    db: &State<Database>,
    user: User,
    sticker_id: String,
    data: Json<v0::DataCreateSticker>,
) -> Result<Json<v0::UserSticker>> {
    require_person(&user)?;
    let data = data.into_inner();
    data.validate()
        .map_err(|error| revolt_database::util::validation::validation_failed(&error))?;
    let name = data.name.trim().to_string();
    assert_name(&name)?;
    let emoji = trimmed(data.emoji);
    assert_emoji(db, &emoji).await?;

    let max = limit(&user).await;
    if db.count_user_stickers(&user.id).await? >= max {
        return Err(create_error!(TooManyStickers { max }));
    }

    let file = db
        .find_and_use_attachment(
            &sticker_id,
            "stickers",
            FileUsedFor {
                id: user.id.clone(),
                object_type: FileUsedForType::Sticker,
            },
            user.id.clone(),
        )
        .await?;
    keep(
        db,
        UserSticker {
            id: file.id.clone(),
            owner: user.id.clone(),
            name,
            description: trimmed(data.description),
            emoji,
            animated: UserSticker::moves(&file),
        },
        max,
    )
    .await
}

/// # Save Sticker From Message
///
/// Keep the sticker of a message you can read among your own. Its picture
/// is copied, so it stays yours even when the sticker is removed where it
/// came from.
#[openapi(tag = "User Stickers")]
#[put("/@me/stickers/from/<message_id>")]
pub async fn save(
    db: &State<Database>,
    user: User,
    message_id: String,
) -> Result<Json<v0::UserSticker>> {
    require_person(&user)?;
    // a message that is not there and one the person may not read give the
    // same answer
    let message = readable_message(db, &user, &message_id)
        .await
        .ok_or_else(|| create_error!(NotFound))?;
    let Some(sent) = message.sticker else {
        return Err(create_error!(NotFound));
    };

    let max = limit(&user).await;
    if db.count_user_stickers(&user.id).await? >= max {
        return Err(create_error!(TooManyStickers { max }));
    }

    let original = db.fetch_attachment("stickers", &sent.id).await?;
    if original.deleted == Some(true) || original.reported == Some(true) {
        return Err(create_error!(NotFound));
    }
    let copy = File::copy_unused(db, &original, &user.id).await?;
    let copy = db
        .find_and_use_attachment(
            &copy.id,
            "stickers",
            FileUsedFor {
                id: user.id.clone(),
                object_type: FileUsedForType::Sticker,
            },
            user.id.clone(),
        )
        .await?;
    let mut name = sent.name.trim().to_string();
    if name.chars().count() < 2 {
        name = "sticker".to_string();
    }
    keep(
        db,
        UserSticker {
            id: copy.id.clone(),
            owner: user.id.clone(),
            name: name.chars().take(30).collect(),
            description: None,
            emoji: None,
            animated: sent.animated || UserSticker::moves(&copy),
        },
        max,
    )
    .await
}

/// # Edit Your Sticker
///
/// Rename one of your stickers, change its description or emoji, or clear
/// them.
#[openapi(tag = "User Stickers")]
#[patch("/@me/stickers/<sticker_id>", data = "<data>")]
pub async fn edit(
    db: &State<Database>,
    user: User,
    sticker_id: String,
    data: Json<v0::DataEditSticker>,
) -> Result<Json<v0::UserSticker>> {
    require_person(&user)?;
    let data = data.into_inner();
    data.validate()
        .map_err(|error| revolt_database::util::validation::validation_failed(&error))?;
    let name = data.name.map(|name| name.trim().to_string());
    if let Some(name) = &name {
        assert_name(name)?;
    }
    let emoji = trimmed(data.emoji);
    assert_emoji(db, &emoji).await?;

    let mut sticker = own(db, &user, &sticker_id).await?;
    let clear: Vec<&'static str> = data
        .remove
        .unwrap_or_default()
        .into_iter()
        .map(|field| match field {
            v0::FieldsSticker::Description => "description",
            v0::FieldsSticker::Emoji => "emoji",
        })
        .collect();
    let partial = PartialUserSticker {
        name,
        description: trimmed(data.description),
        emoji,
        ..Default::default()
    };
    db.update_user_sticker(&sticker.id, &partial, clear.clone())
        .await?;
    for field in clear {
        match field {
            "description" => sticker.description = None,
            _ => sticker.emoji = None,
        }
    }
    sticker.apply_options(partial);
    Ok(Json(sticker.into()))
}

/// # Remove Your Sticker
///
/// Remove one of your stickers and its picture. Messages that carried it
/// keep its name.
#[openapi(tag = "User Stickers")]
#[delete("/@me/stickers/<sticker_id>")]
pub async fn delete(
    db: &State<Database>,
    user: User,
    sticker_id: String,
) -> Result<EmptyResponse> {
    require_person(&user)?;
    own(db, &user, &sticker_id).await?.delete(db).await?;
    Ok(EmptyResponse)
}
