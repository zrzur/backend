use revolt_database::{Database, User};
use revolt_models::v0;
use revolt_result::{create_error, Result};
use rocket::{serde::json::Json, State};

/// # Your Server Tags
///
/// The server tags you can wear beside your name (proposal 0025): one for
/// every server you are in whose tag is active. Wear one with
/// `PATCH /users/@me` and `server_tag`.
#[openapi(tag = "User Information")]
#[get("/@me/server_tags")]
pub async fn wearable(
    db: &State<Database>,
    user: User,
) -> Result<Json<Vec<v0::WearableServerTag>>> {
    if user.bot.is_some() {
        return Err(create_error!(IsBot));
    }
    Ok(Json(
        revolt_database::wearable_server_tags(db, &user.id).await?,
    ))
}
