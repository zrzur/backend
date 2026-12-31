use revolt_database::{
    voice::{app_session, find_app_session},
    Database, User,
};
use revolt_models::v0::RoomAppSession;
use revolt_result::{create_error, Result};
use rocket::{serde::json::Json, State};

use super::manageable_application;
use crate::routes::bots::room_app::apps_on;

/// # Fetch Activity Session
///
/// Where a session of your bot's activity runs and who is in it, as numbers.
/// `NotFound` once it is over. For the bot itself, with its token.
#[openapi(tag = "Bot Activities")]
#[get("/<application_id>/room_sessions/<session>")]
pub async fn fetch_room_session(
    db: &State<Database>,
    user: User,
    application_id: &str,
    session: &str,
) -> Result<Json<RoomAppSession>> {
    apps_on(&revolt_config::config().await)?;
    let bot = manageable_application(db, &user, application_id).await?;
    // the owner's own sign-in is not enough: it is an answer for a server
    if user.id != bot.id {
        return Err(create_error!(IsNotBot));
    }
    let found = find_app_session(&bot.id, session).await?;
    found
        .and_then(|(channel, activity)| app_session(&channel, &activity))
        .map(Json)
        .ok_or_else(|| create_error!(NotFound))
}
