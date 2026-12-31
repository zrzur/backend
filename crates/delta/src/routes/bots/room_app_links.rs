//! Links to an activity with words and a picture of their own (see
//! `room_apps::links` in the database).
use revolt_config::config;
use revolt_database::{
    bot_may_receive, new_room_app_link, util::reference::Reference, voice::room_clock, Bot, Database, File, User, ROOM_APP_LINKS_SHORT, ROOM_APP_LINKS_STAY,
};
use revolt_models::v0::{DataCreateRoomAppLink, RoomAppLink};
use revolt_result::{create_error, Result};
use rocket::{serde::json::Json, State};
use rocket_empty::EmptyResponse;

use super::room_app::{apps_on, fits, wrong};

/// The bot, for its owner or for itself; `true`: it is the bot
async fn own(db: &Database, user: &User, target: &Reference<'_>) -> Result<(Bot, bool)> {
    let none = || create_error!(NotFound);
    let bot = target.as_bot(db).await?;
    let itself = user.id == bot.id;
    if !itself && (user.bot.is_some() || bot.owner != user.id) || bot.room_app.is_none() {
        return Err(none());
    }
    Ok((bot, itself))
}

/// Links that go, with their pictures: all of one activity, or those that ran
/// out
pub(crate) async fn forget(db: &Database, app: Option<&str>, now: i64) -> Result<()> {
    for link in db.delete_room_app_links(app, now).await? {
        if let Some(picture) = link.picture {
            db.mark_attachment_as_deleted(&picture.id).await?;
        }
    }
    Ok(())
}

/// # Fetch Activity Links
///
/// The links of your bot's activity that stay. Those its bot made are not in
/// the list.
#[openapi(tag = "Bot Activities")]
#[get("/<target>/room_app_links")]
pub async fn fetch_links(db: &State<Database>, user: User, target: Reference<'_>) -> Result<Json<Vec<RoomAppLink>>> {
    apps_on(&config().await)?;
    let (bot, _) = own(db, &user, &target).await?;
    db.fetch_room_app_links(&bot.id).await.map(Json)
}

/// # Create Activity Link
///
/// A link to the activity with a title, a line and a picture of its own, for
/// `/activities/<bot>?link=<id>`. Made by the owner it stays until it is
/// deleted (50 at most). Made with the bot's token, such as by the game's
/// server while people play, it is good for 30 days.
#[openapi(tag = "Bot Activities")]
#[post("/<target>/room_app_links", data = "<data>")]
pub async fn create_link(db: &State<Database>, user: User, target: Reference<'_>, data: Json<DataCreateRoomAppLink>) -> Result<Json<RoomAppLink>> {
    apps_on(&config().await)?;
    let (bot, itself) = own(db, &user, &target).await?;
    if !bot_may_receive(db, &bot).await || bot.room_app.as_ref().is_some_and(|app| app.stopped) {
        return Err(wrong("bot_off"));
    }
    let mut link = new_room_app_link(&bot.id, &data, !itself, room_clock() as i64)?;
    let most = if itself { ROOM_APP_LINKS_SHORT } else { ROOM_APP_LINKS_STAY };
    if db.count_room_app_links(&bot.id, !itself).await? >= most {
        return Err(wrong("too_many_links"));
    }
    if let Some(id) = &data.picture {
        fits(db, &user.id, "banners", id, "link_picture").await?;
        link.picture = Some(File::use_room_app_cover(db, id, &bot.id, &user.id).await?.into());
    }
    if let Err(error) = db.insert_room_app_link(&link).await {
        if let Some(picture) = &link.picture {
            db.mark_attachment_as_deleted(&picture.id).await?;
        }
        return Err(error);
    }
    Ok(Json(link))
}

/// # Delete Activity Link
///
/// Its card in messages becomes the activity's usual one.
#[openapi(tag = "Bot Activities")]
#[delete("/<target>/room_app_links/<link>")]
pub async fn delete_link(db: &State<Database>, user: User, target: Reference<'_>, link: String) -> Result<EmptyResponse> {
    apps_on(&config().await)?;
    let (bot, _) = own(db, &user, &target).await?;
    let link = db.delete_room_app_link(&bot.id, &link).await?.ok_or_else(|| create_error!(NotFound))?;
    if let Some(picture) = link.picture {
        db.mark_attachment_as_deleted(&picture.id).await?;
    }
    Ok(EmptyResponse)
}
