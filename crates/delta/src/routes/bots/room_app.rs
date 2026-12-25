//! The activity of a bot, for its owner (proposal 0067): a web page people
//! open together in a room. Nobody else ever gets this answer: it holds the
//! developer's addresses and who tests it.
use revolt_activity_ticket::host_proof;
use revolt_config::{config, FeaturesRoomActivities, Settings};
use revolt_database::{
    change_room_app, ensure_entry_command, events::client::told, pause_room_app, submit_room_app, unproved_hosts,
    util::reference::Reference,
    voice::end_app_sessions,
    Bot, Database, File, Metadata, RoomAppRules, User, DNS_RECORD_PREFIX, WEBSITE_PATH,
};
use revolt_models::v0::{
    DataPauseRoomApp, DataRoomApp, DataVerifyRoomAppHost, RoomApp, RoomAppOwned, RoomAppProof, RoomAppState, RoomAppVerifiedHost,
};
use revolt_result::{create_error, Result};
use rocket::{serde::json::Json, State};
use rocket_empty::EmptyResponse;

use crate::util::ownership_probe;

/// Smallest cover, in pixels: it fills the start card on a big screen
const COVER: (isize, isize) = (1280, 720);

fn wrong(what: &str) -> revolt_result::Error {
    create_error!(FailedValidation {
        error: what.to_string()
    })
}

/// Whether an uploaded file is their own and big enough for its place;
/// `what` is said if it is too small
pub(crate) async fn fits(db: &Database, by: &str, tag: &str, id: &str, what: &str) -> Result<()> {
    let least = if tag == "icons" { (1, 1) } else { COVER };
    let file = db.fetch_attachment(tag, id).await?;
    if file.uploader_id.as_deref() != Some(by) {
        return Err(create_error!(NotFound));
    }
    match file.metadata {
        Metadata::Image { width, height, .. } if width >= least.0 && height >= least.1 => Ok(()),
        // the file server looked at its size, its length and its sound
        Metadata::Video { .. } if tag == "previews" => Ok(()),
        _ => Err(wrong(what)),
    }
}

/// Everybody can read its rules and reach somebody
pub(crate) fn addresses_given(bot: &Bot) -> Result<()> {
    for (field, address) in [
        ("terms_of_service_url", &bot.terms_of_service_url),
        ("privacy_policy_url", &bot.privacy_policy_url),
        ("support_url", &bot.support_url),
    ] {
        if address.is_empty() {
            return Err(wrong(field));
        }
    }
    Ok(())
}

/// The host has activities of bots switched on
pub(crate) fn apps_on(settings: &Settings) -> Result<&FeaturesRoomActivities> {
    let features = &*settings.features.room_activities;
    // pages of other people never on a site of ours, whose cookies they
    // could read or set
    let hosts = &settings.hosts;
    let ours = [&hosts.app, &hosts.api, &hosts.events, &hosts.autumn];
    if features.apps_on() && !ours.into_iter().any(|address| features.apps_share_site_with(address)) {
        Ok(features)
    } else {
        Err(create_error!(FeatureDisabled {
            feature: "room_apps".to_string()
        }))
    }
}

/// Addresses of this host itself: nothing is forwarded to them
pub(crate) fn own_hosts(settings: &Settings) -> Vec<String> {
    let hosts = &settings.hosts;
    let activities = settings.features.room_activities.address.replace("{app}.", "");
    [&hosts.app, &hosts.api, &hosts.events, &hosts.autumn, &hosts.january, &hosts.january_public, &hosts.assets, &activities]
        .into_iter()
        .chain(hosts.livekit.values())
        .filter_map(|address| url::Url::parse(address).ok()?.host_str().map(str::to_ascii_lowercase))
        .filter(|host| !matches!(host.as_str(), "localhost" | "127.0.0.1"))
        .chain(settings.january.blocked_domains.iter().map(|d| d.to_ascii_lowercase()))
        .collect()
}

async fn owned(db: &Database, user: &User, target: &Reference<'_>) -> Result<Bot> {
    if user.bot.is_some() {
        return Err(create_error!(IsBot));
    }
    let bot = target.as_bot(db).await?;
    if bot.owner != user.id {
        return Err(create_error!(NotFound));
    }
    Ok(bot)
}

fn answer(features: &FeaturesRoomActivities, bot: &Bot, app: RoomApp) -> Json<RoomAppOwned> {
    Json(RoomAppOwned {
        unproved_hosts: unproved_hosts(&app),
        proof: host_proof(&features.key, &bot.id, &bot.owner),
        app,
    })
}

/// Somebody else (another window, or the platform) changed it meanwhile
fn overtaken() -> revolt_result::Error {
    create_error!(OperationFailed)
}

/// # Fetch Bot Activity
///
/// The activity of your bot: its addresses, its state, and the hosts that
/// still need a proof.
#[openapi(tag = "Bot Activities")]
#[get("/<target>/room_app")]
pub async fn fetch_room_app(db: &State<Database>, user: User, target: Reference<'_>) -> Result<Json<RoomAppOwned>> {
    let settings = config().await;
    let features = apps_on(&settings)?;
    let bot = owned(db, &user, &target).await?;
    let app = bot.room_app.clone().ok_or_else(|| create_error!(NotFound))?;
    Ok(answer(features, &bot, app))
}

/// # Set Bot Activity
///
/// Make or change the activity of your bot. Send all of it. It can be tried
/// (`testing`) once every host is proved to be yours; new testers have to be
/// your friends. Changing the addresses, the permissions, the age, the
/// developer's name or anything on its card of a published activity takes it
/// back to `testing`.
#[openapi(tag = "Bot Activities")]
#[put("/<target>/room_app", data = "<data>")]
pub async fn set_room_app(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
    data: Json<DataRoomApp>,
) -> Result<Json<RoomAppOwned>> {
    let settings = config().await;
    let features = apps_on(&settings)?;
    let bot = owned(db, &user, &target).await?;
    if !revolt_database::bot_may_receive(db, &bot).await {
        return Err(create_error!(InvalidOperation));
    }
    let data = data.into_inner();
    let blocked = own_hosts(&settings);
    let rules = RoomAppRules { local: features.local_targets(), blocked: &blocked };
    let old = bot.room_app.as_ref();
    let mut app = change_room_app(old, &data, &rules)?;

    // nobody finds a stranger's activity in their list
    let known = |id: &String| old.is_some_and(|o| o.testers.contains(id));
    let friend = |id: &String| user.relationship_with(id) == revolt_database::RelationshipStatus::Friend;
    if data.testers.iter().any(|id| !known(id) && !friend(id)) {
        return Err(create_error!(NotFriends));
    }

    let (old_cover, old_preview) = old.map(|o| (o.cover.clone(), o.preview.clone())).unwrap_or_default();
    let id_of = |file: &Option<revolt_models::v0::File>| file.as_ref().map(|f| f.id.clone());
    let (new_cover, new_preview) = (data.cover != id_of(&old_cover), data.preview != id_of(&old_preview));
    // both are looked at before one is taken
    if let Some(id) = data.cover.as_ref().filter(|_| new_cover) {
        fits(db, &user.id, "banners", id, "cover_size").await?;
    }
    if let Some(id) = data.preview.as_ref().filter(|_| new_preview) {
        fits(db, &user.id, "previews", id, "preview").await?;
    }
    let (mut taken, mut left) = (vec![], vec![]);
    let stored = async {
        if new_cover {
            app.cover = match &data.cover {
                Some(id) => Some(File::use_room_app_cover(db, id, &bot.id, &user.id).await?.into()),
                None => None,
            };
            taken.extend(id_of(&app.cover));
            left.extend(id_of(&old_cover));
        }
        if new_preview {
            app.preview = match &data.preview {
                Some(id) => Some(File::use_room_app_preview(db, id, &bot.id, &user.id).await?.into()),
                None => None,
            };
            taken.extend(id_of(&app.preview));
            left.extend(id_of(&old_preview));
        }
        if db.save_room_app(&bot.id, old.map(|o| o.revision), Some(&app)).await? { Ok(()) } else { Err(overtaken()) }
    }
    .await;
    // what nothing points at any more goes: the old ones, or the new ones
    for id in if stored.is_ok() { left } else { taken } {
        db.mark_attachment_as_deleted(&id).await?;
    }
    stored?;
    // the activity is saved: without its command it still opens from the room
    match ensure_entry_command(db, &bot.id).await {
        Ok(true) => told(crate::routes::applications::commands::notify(db, &bot.id, None)).await,
        Ok(false) => {}
        Err(error) => log::error!("the entry command of {} was not made: {error:?}", bot.id),
    }
    // open pages know the old addresses and the old rules
    if old.is_some_and(|o| !same_for_players(o, &app)) {
        end_app_sessions(&bot.id).await?;
    }
    Ok(answer(features, &bot, app))
}

/// Whether a running session can go on after this change
fn same_for_players(old: &RoomApp, new: &RoomApp) -> bool {
    old.state == new.state
        && old.mappings == new.mappings
        && old.test_target == new.test_target
        && old.testers == new.testers
        && old.permissions == new.permissions
        && old.age == new.age
        && old.developer == new.developer
}

/// Store what became of it; pages that are open now end if its state is
/// another one for players
async fn store(db: &Database, bot: &Bot, old: &RoomApp, new: &RoomApp) -> Result<()> {
    if old == new {
        return Ok(());
    }
    if !db.save_room_app(&bot.id, Some(old.revision), Some(new)).await? {
        return Err(overtaken());
    }
    // sent in: pages of the test address are not what is reviewed
    if new.state == RoomAppState::Paused || new.state == RoomAppState::Review && new.test_target.is_some() {
        end_app_sessions(&bot.id).await?;
    }
    Ok(())
}

/// # Submit Bot Activity
///
/// Send it to the platform's team. It has to be in `testing`, with a
/// description, and the bot needs its terms, privacy and support addresses.
/// You and your testers can go on using it meanwhile; `note` in the activity
/// says why it came back.
#[openapi(tag = "Bot Activities")]
#[post("/<target>/room_app/submit")]
pub async fn submit_room_app_route(db: &State<Database>, user: User, target: Reference<'_>) -> Result<Json<RoomAppOwned>> {
    let settings = config().await;
    let features = apps_on(&settings)?;
    let bot = owned(db, &user, &target).await?;
    if !revolt_database::bot_may_receive(db, &bot).await {
        return Err(create_error!(InvalidOperation));
    }
    let old = bot.room_app.as_ref().ok_or_else(|| create_error!(NotFound))?;
    let app = submit_room_app(old, features.local_targets(), revolt_database::voice::room_clock() as i64)?;
    addresses_given(&bot)?;
    store(db, &bot, old, &app).await?;
    Ok(answer(features, &bot, app))
}

/// # Pause Bot Activity
///
/// Switch it off for everybody at once, also where it runs now, or on again
/// where it was before. What the platform stopped only the platform can
/// start again.
#[openapi(tag = "Bot Activities")]
#[post("/<target>/room_app/pause", data = "<data>")]
pub async fn pause_room_app_route(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
    data: Json<DataPauseRoomApp>,
) -> Result<Json<RoomAppOwned>> {
    let settings = config().await;
    let features = apps_on(&settings)?;
    let bot = owned(db, &user, &target).await?;
    let old = bot.room_app.as_ref().ok_or_else(|| create_error!(NotFound))?;
    let app = pause_room_app(old, data.paused)?;
    store(db, &bot, old, &app).await?;
    Ok(answer(features, &bot, app))
}

/// # Remove Bot Activity
///
/// The activity ends everywhere, and what people allowed it is forgotten.
/// The bot stays.
#[openapi(tag = "Bot Activities")]
#[delete("/<target>/room_app")]
pub async fn delete_room_app(db: &State<Database>, user: User, target: Reference<'_>) -> Result<EmptyResponse> {
    // also with the feature off: what is stored can always be removed
    let bot = owned(db, &user, &target).await?;
    let app = bot.room_app.as_ref().ok_or_else(|| create_error!(NotFound))?;
    // it would be a way to start again after the platform stopped it
    if app.stopped {
        return Err(create_error!(NotPrivileged));
    }
    // from here nobody can open it; the activity itself goes last, so that a
    // second try finds and finishes what a fault left over
    let closed = RoomApp { state: RoomAppState::Draft, paused_from: None, revision: app.revision + 1, ..app.clone() };
    if !db.save_room_app(&bot.id, Some(app.revision), Some(&closed)).await? {
        return Err(overtaken());
    }
    db.delete_room_app_consents(&bot.id).await?;
    for entry in db.fetch_entry_commands(std::slice::from_ref(&bot.id)).await? {
        db.delete_application_command(&entry.id).await?;
        told(crate::routes::applications::commands::notify(db, &bot.id, None)).await;
    }
    end_app_sessions(&bot.id).await?;
    for file in app.cover.iter().chain(&app.preview) {
        db.mark_attachment_as_deleted(&file.id).await?;
    }
    if !db.save_room_app(&bot.id, Some(closed.revision), None).await? {
        return Err(overtaken());
    }
    Ok(EmptyResponse)
}

/// # Prove Activity Host
///
/// Looks now for your proof (`proof` in the activity) at one of the hosts it
/// uses: a TXT record at `_zrzur-verification.<host>`, or a line in
/// `https://<host>/.well-known/zrzur-verification.txt`.
#[openapi(tag = "Bot Activities")]
#[post("/<target>/room_app/verify_host", data = "<data>")]
pub async fn verify_host(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
    data: Json<DataVerifyRoomAppHost>,
) -> Result<Json<RoomAppOwned>> {
    let settings = config().await;
    let features = apps_on(&settings)?;
    let bot = owned(db, &user, &target).await?;
    let mut app = bot.room_app.clone().ok_or_else(|| create_error!(NotFound))?;
    let host = data.host.trim().to_ascii_lowercase();
    if app.verified_hosts.iter().any(|v| v.host == host) {
        return Ok(answer(features, &bot, app));
    }
    // only hosts it uses: this is no tool to look at other people's hosts
    if !unproved_hosts(&app).contains(&host) {
        return Err(wrong("host"));
    }
    let found = match data.method {
        RoomAppProof::Dns => ownership_probe::lookup_txt(&format!("{DNS_RECORD_PREFIX}.{host}")).await,
        RoomAppProof::Website => ownership_probe::fetch_website_file(&host, WEBSITE_PATH).await,
    };
    let proof = host_proof(&features.key, &bot.id, &bot.owner);
    if !found.iter().any(|line| line.trim() == proof) {
        return Err(wrong("proof_not_found"));
    }
    let revision = app.revision;
    app.verified_hosts.push(RoomAppVerifiedHost { host, method: data.method, at: revolt_database::safety_now() });
    app.revision += 1;
    if !db.save_room_app(&bot.id, Some(revision), Some(&app)).await? {
        return Err(overtaken());
    }
    Ok(answer(features, &bot, app))
}
