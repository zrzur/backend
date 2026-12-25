use std::collections::HashMap;

use revolt_database::{voice::leave_app, Database, User};
use revolt_models::v0::RoomAppAllowed;
use revolt_result::{create_error, Result};
use rocket::{serde::json::Json, State};
use rocket_empty::EmptyResponse;

/// # Fetch Allowed Activities
///
/// The activities of bots you opened, and what each may have.
#[openapi(tag = "User Information")]
#[get("/@me/room_apps")]
pub async fn fetch_allowed(db: &State<Database>, user: User) -> Result<Json<Vec<RoomAppAllowed>>> {
    if user.bot.is_some() {
        return Err(create_error!(IsBot));
    }
    let consents = db.fetch_room_app_consents(&user.id).await?;
    let ids: Vec<String> = consents.iter().map(|c| c.app.clone()).collect();
    let names: HashMap<String, String> = db
        .fetch_users(&ids)
        .await?
        .into_iter()
        .map(|bot| (bot.id, bot.display_name.unwrap_or(bot.username)))
        .collect();
    Ok(Json(
        consents
            .into_iter()
            .map(|c| RoomAppAllowed {
                name: names.get(&c.app).cloned().unwrap_or_default(),
                app_id: c.app,
                developer: c.developer,
                allowed: c.allowed,
                asked: c.asked,
                signed_in: c.signed_in,
                at: c.at,
            })
            .collect(),
    ))
}

/// # Take Back What An Activity May Have
///
/// You leave it where it is open, and are asked again before you open it the
/// next time.
#[openapi(tag = "User Information")]
#[delete("/@me/room_apps/<app>")]
pub async fn take_back(db: &State<Database>, user: User, app: &str) -> Result<EmptyResponse> {
    if user.bot.is_some() {
        return Err(create_error!(IsBot));
    }
    db.delete_room_app_consent(&user.id, app).await?;
    leave_app(app, &user.id).await?;
    Ok(EmptyResponse)
}
