//! Private notes about other people (`/users/@me/notes`,
//! `/users/<target>/note`).
//!
//! A note is read only by the person who wrote it, never by the person it is
//! about, and it follows them to every device. Writing an empty note removes
//! it. Not for bots: a note is something a person keeps for themselves.

use revolt_database::{
    clean_user_note, now_ms, util::reference::Reference, Database, User, UserNote,
    USER_NOTE_MAX_COUNT,
};
use revolt_models::v0;
use revolt_result::{create_error, Result};
use rocket::{serde::json::Json, State};

fn require_person(user: &User) -> Result<()> {
    if user.bot.is_some() {
        return Err(create_error!(IsBot));
    }
    Ok(())
}

/// # Fetch Notes
///
/// Every private note you keep about other people, most recently changed
/// first.
#[openapi(tag = "User Notes")]
#[get("/@me/notes")]
pub async fn list(db: &State<Database>, user: User) -> Result<Json<Vec<v0::UserNote>>> {
    require_person(&user)?;
    Ok(Json(
        db.fetch_user_notes(&user.id)
            .await?
            .into_iter()
            .map(UserNote::into_model)
            .collect(),
    ))
}

/// # Fetch Note
///
/// Your private note about this person. Without one, the note is empty.
#[openapi(tag = "User Notes")]
#[get("/<target>/note")]
pub async fn fetch(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
) -> Result<Json<v0::UserNote>> {
    require_person(&user)?;
    Ok(Json(
        match db.fetch_user_note(&user.id, target.id).await? {
            Some(note) => note.into_model(),
            None => v0::UserNote {
                user: target.id.to_string(),
                note: String::new(),
                updated_at: 0,
            },
        },
    ))
}

/// # Edit Note
///
/// Write your private note about this person (at most 256 characters). An
/// empty note removes it.
#[openapi(tag = "User Notes")]
#[put("/<target>/note", data = "<data>")]
pub async fn edit(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
    data: Json<v0::DataEditUserNote>,
) -> Result<Json<v0::UserNote>> {
    require_person(&user)?;
    let note = clean_user_note(&data.into_inner().note).ok_or_else(|| {
        create_error!(FailedValidation {
            error: "the note is longer than 256 characters".to_string()
        })
    })?;

    let target = target.as_user(db).await?;

    if note.is_empty() {
        db.delete_user_note(&user.id, &target.id).await?;
        return Ok(Json(v0::UserNote {
            user: target.id,
            note,
            updated_at: now_ms(),
        }));
    }

    if db.fetch_user_note(&user.id, &target.id).await?.is_none()
        && db.count_user_notes(&user.id).await? >= USER_NOTE_MAX_COUNT
    {
        return Err(create_error!(TooManyUserNotes {
            max: USER_NOTE_MAX_COUNT
        }));
    }

    let entry = UserNote::new(&user.id, &target.id, note, now_ms());
    db.set_user_note(&entry).await?;
    Ok(Json(entry.into_model()))
}
