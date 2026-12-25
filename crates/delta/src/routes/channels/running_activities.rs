//! What runs at this moment in many chats at once, for an app that starts:
//! after this it hears `RoomActivityUpdate`.
use revolt_config::config;
use revolt_database::{
    util::{age::assert_can_view_channel, permissions::perms, reference::Reference},
    voice::{for_outsiders, get_room_activities},
    Channel, Database, User,
};
use revolt_models::v0::RoomActivities;
use revolt_permissions::{calculate_channel_permissions, ChannelPermission};
use revolt_result::{create_error, Result};
use rocket::{serde::json::Json, State};

/// Those of these channels the person can see, as somebody outside sees them
async fn running(db: &Database, user: &User, ids: &[String]) -> Result<Json<RoomActivities>> {
    let features = config().await.features.room_activities;
    if !features.enabled {
        return Err(create_error!(FeatureDisabled { feature: "room_activities".to_string() }));
    }
    let mut activities = get_room_activities(ids).await?;
    activities.retain(|_, activity| activity.place.is_none() || features.chats_on());
    let running: Vec<String> = activities.keys().cloned().collect();
    for channel in db.fetch_channels(&running).await? {
        if !can_see(db, user, &channel).await {
            activities.remove(channel.id());
        }
    }
    Ok(Json(RoomActivities { activities: activities.into_iter().map(|(id, activity)| (id, for_outsiders(activity))).collect() }))
}

async fn can_see(db: &Database, user: &User, channel: &Channel) -> bool {
    let mut query = perms(db, user).channel(channel);
    calculate_channel_permissions(&mut query).await.has_channel_permission(ChannelPermission::ViewChannel)
        && assert_can_view_channel(db, user, channel).await.is_ok()
}

/// # Fetch Running Activities Of A Server
///
/// By channel, only those you can see.
#[openapi(tag = "Voice")]
#[get("/<target>/activities")]
pub async fn of_server(db: &State<Database>, user: User, target: Reference<'_>) -> Result<Json<RoomActivities>> {
    if user.bot.is_some() {
        return Err(create_error!(IsBot));
    }
    let server = target.as_server(db).await?;
    db.fetch_member(&server.id, &user.id).await?;
    running(db, &user, &server.channels).await
}

/// # Fetch Running Activities Of Private Chats
///
/// By channel: your direct messages and groups.
#[openapi(tag = "Voice")]
#[get("/@me/activities")]
pub async fn of_private_chats(db: &State<Database>, user: User) -> Result<Json<RoomActivities>> {
    if user.bot.is_some() {
        return Err(create_error!(IsBot));
    }
    let chats: Vec<String> = db.find_direct_messages(&user.id).await?.iter().map(|chat| chat.id().to_string()).collect();
    running(db, &user, &chats).await
}
