//! The shelf of activities (proposal 0072): our own, those of bots, and ads,
//! in one answer for the chat or the room a person is in. What somebody may
//! not open is left out without a word about it.
use rand::seq::SliceRandom;
use revolt_config::{config, Settings};
use revolt_database::{
    bot_may_receive, count_room_app_ad, room_app_ad_host, room_app_ad_words, room_app_test_open_to,
    util::{age::assert_can_view_channel, permissions::perms, reference::Reference},
    voice::{get_room_activity, room_clock},
    Channel, Database, User,
};
use revolt_models::v0::{
    DataRoomAppAdSeen, RoomActivityKind, RoomAppAd, RoomAppAdCard, RoomAppAdKind, RoomAppAdState, RoomAppCard, RoomAppLinkCard, RoomAppPlace,
    RoomAppPlatform, RoomAppShelf,
};
use revolt_permissions::{calculate_channel_permissions, ChannelPermission};
use revolt_result::{create_error, Result};
use rocket::{serde::json::Json, State};
use rocket_empty::EmptyResponse;

use super::{
    room_activity::{place_of, require_in_room, room_of, shown},
    room_apps::{card, listed, open_to, server_of, tests_for, there, Ages},
};
use crate::routes::bots::room_app::apps_on;

/// Ads that run at the same time; more are not looked at
const RUNNING: i64 = 100;
/// Ads in one answer. The app shows two; a person may have hidden others
const SENT: usize = 8;

/// Something can be opened on this host at all
fn shelf_on(settings: &Settings) -> Result<()> {
    let features = &settings.features.room_activities;
    if features.watch_on() || features.draw_on(&settings.hosts.app) || apps_on(settings).is_ok() {
        Ok(())
    } else {
        Err(create_error!(FeatureDisabled {
            feature: "room_activities".to_string()
        }))
    }
}

/// An ad as people see it; `app`: the card of the activity it is for
pub(crate) fn ad_card(ad: RoomAppAd, app: Option<RoomAppCard>, language: &str) -> RoomAppAdCard {
    let words = room_app_ad_words(&ad, language);
    let outside = ad.kind == RoomAppAdKind::Outside;
    RoomAppAdCard {
        host: ad.url.as_deref().and_then(room_app_ad_host),
        shop: outside.then_some(ad.shop),
        id: ad.id,
        kind: ad.kind,
        advertiser: ad.advertiser,
        payer: ad.payer,
        app,
        name: ad.name,
        line: words.line,
        text: words.text,
        icon: ad.icon,
        cover: ad.cover,
        preview: ad.preview,
        colour: ad.colour,
        tags: ad.tags,
        age: ad.age,
        url: ad.url,
    }
}

/// The ads that run, in a new chance order each time. `apps`: what can be
/// started here; an activity that is not in it is not shown as an ad either.
async fn ads(db: &Database, ages: &Ages, apps: &[RoomAppCard], language: &str) -> Result<Vec<RoomAppAdCard>> {
    let mut running = db.fetch_room_app_ads(Some(RoomAppAdState::Running), room_clock() as i64, None, RUNNING).await?;
    running.shuffle(&mut rand::thread_rng());
    let cards = running.into_iter().filter_map(|ad| match ad.kind {
        RoomAppAdKind::Activity => {
            let app = apps.iter().find(|app| ad.app_id.as_ref() == Some(&app.app_id))?.clone();
            Some(ad_card(ad, Some(app), language))
        }
        RoomAppAdKind::Outside => ages.enough(ad.age).then(|| ad_card(ad, None, language)),
    });
    Ok(cards.take(SENT).collect())
}

/// # Fetch Activity Shelf
///
/// Everything the shelf of activities shows for this chat or voice room:
/// our own activities, those of bots, what is open there now, and ads.
#[openapi(tag = "Bot Activities")]
#[get("/shelf?<channel>&<platform>&<lang>")]
pub async fn fetch_shelf(
    db: &State<Database>,
    user: User,
    channel: String,
    platform: Option<String>,
    lang: Option<String>,
) -> Result<Json<RoomAppShelf>> {
    let settings = config().await;
    shelf_on(&settings)?;
    if user.bot.is_some() {
        return Err(create_error!(IsBot));
    }
    let platform: Option<RoomAppPlatform> = match platform {
        Some(name) => Some(serde_json::from_value(name.into()).map_err(|_| create_error!(InvalidProperty))?),
        None => None,
    };
    let target = Reference::from_unchecked(&channel);
    let channel = target.as_channel(db).await?;
    let place = place_of(&channel);
    let mut shelf =
        RoomAppShelf { place, can_start: false, ours: vec![], apps: vec![], testing: vec![], activity: None, tests: vec![], ads: vec![] };
    let saved = matches!(channel, Channel::SavedMessages { .. });
    if place == RoomAppPlace::Voice || (settings.features.room_activities.chats_on() && !saved) {
        let room = room_of(db, &user, &target).await?;
        shelf.ours = room.available.iter().copied().filter(|kind| *kind != RoomActivityKind::App).collect();
        shelf.can_start = !room.available.is_empty() && match require_in_room(&user, &room).await {
            Ok(()) => true,
            Err(error) if matches!(error.error_type, revolt_result::ErrorType::NotConnected | revolt_result::ErrorType::MissingPermission { .. }) => false,
            Err(error) => return Err(error),
        };
        if let Some(server) = server_of(db, &room).await?.on().filter(|_| apps_on(&settings).is_ok()) {
            let mut apps = listed(db, &user, server, &room).await?;
            apps.retain(|app| platform.is_none_or(|p| app.platforms.contains(&p)));
            (shelf.testing, shelf.apps) = apps.into_iter().partition(|app| app.test);
        }
        shelf.activity = shown(&room, get_room_activity(room.channel.id()).await?, &user);
        shelf.tests = tests_for(db, &room, &user).await?;
    } else {
        // nothing is started in chats on this host; the same look as for a room
        let mut query = perms(db, &user).channel(&channel);
        calculate_channel_permissions(&mut query)
            .await
            .throw_if_lacking_channel_permission(ChannelPermission::ViewChannel)?;
        assert_can_view_channel(db, &user, &channel).await?;
    }
    if settings.features.room_activities.ads_on() {
        let ages = Ages::anywhere(db, &user).await?;
        shelf.ads = ads(db, &ages, &shelf.apps, lang.as_deref().unwrap_or("en")).await?;
    }
    Ok(Json(shelf))
}

/// # Fetch Activity Card
///
/// The card of one activity you may open, for a link to it.
#[openapi(tag = "Bot Activities")]
#[get("/<app>")]
pub async fn fetch_card(db: &State<Database>, user: User, app: String) -> Result<Json<RoomAppCard>> {
    card_for(db, &user, &app).await.map(Json)
}

/// # Fetch Activity Link
///
/// What a link with words of its own looks like in a message, and the card of
/// its activity. `NotFound` once it ran out: then the activity's card is left.
#[openapi(tag = "Bot Activities")]
#[get("/<app>/links/<link>")]
pub async fn fetch_link(db: &State<Database>, user: User, app: String, link: String) -> Result<Json<RoomAppLinkCard>> {
    let card = card_for(db, &user, &app).await?;
    let link = db.fetch_room_app_link(&app, &link, room_clock() as i64).await?.ok_or_else(|| create_error!(NotFound))?;
    Ok(Json(RoomAppLinkCard { app: card, link }))
}

/// The card of an activity this person may open; whatever is in the way, they
/// learn only that there is none
async fn card_for(db: &Database, user: &User, app: &str) -> Result<RoomAppCard> {
    apps_on(&config().await)?;
    if user.bot.is_some() {
        return Err(create_error!(IsBot));
    }
    let none = || create_error!(NotFound);
    let bot = there(db.fetch_bot(app).await)?.ok_or_else(none)?;
    let test = open_to(&bot, &user.id).await?.ok_or_else(none)?;
    let app = bot.room_app.as_ref().ok_or_else(none)?;
    if !Ages::anywhere(db, user).await?.enough(app.age) || !bot_may_receive(db, &bot).await {
        return Err(none());
    }
    let card = card(&bot, app, &db.fetch_user(&bot.id).await?, test, false);
    Ok(RoomAppCard { can_test: room_app_test_open_to(&bot, &user.id), ..card })
}

/// # Count Ad
///
/// Say that an ad was shown, opened or followed. It becomes a number of that
/// day; who it was is not kept. The answer is always the same.
#[openapi(tag = "Bot Activities")]
#[post("/ads/<ad>/seen", data = "<data>")]
pub async fn ad_seen(db: &State<Database>, user: User, ad: String, data: Json<DataRoomAppAdSeen>) -> Result<EmptyResponse> {
    let settings = config().await;
    let features = &settings.features.room_activities;
    if !features.ads_on() || user.bot.is_some() {
        return Ok(EmptyResponse);
    }
    let now = room_clock() as i64;
    let counted = async {
        let Some(ad) = there(db.fetch_room_app_ad(&ad).await)? else { return Ok(()) };
        if revolt_database::room_app_ad_state(&ad, now) != RoomAppAdState::Running {
            return Ok(());
        }
        count_room_app_ad(db, &features.key, &ad.id, data.what, &user.id, now).await
    };
    if let Err(error) = counted.await {
        // without the person
        log::warn!("an ad was not counted: {:?}", error.error_type);
    }
    Ok(EmptyResponse)
}
