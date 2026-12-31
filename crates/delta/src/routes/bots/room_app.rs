//! The activity of a bot, for its owner (proposal 0067): a web page people
//! open together in a room. Nobody else ever gets this answer: it holds the
//! developer's addresses and who tests it.
use revolt_activity_ticket::host_proof;
use revolt_config::{config, FeaturesRoomActivities, Settings};
use revolt_database::{
    change_room_app, ensure_entry_command, events::client::told, look_changed, look_of, missing_in_room_app, pause_room_app, room_app_ad_day_before, room_app_files,
    room_app_refused, submit_room_app, unproved_hosts,
    util::reference::Reference,
    voice::{end_app_sessions, end_app_tests, leave_app_tests},
    Bot, Database, File, Metadata, RoomAppRules, User, DNS_RECORD_PREFIX, WEBSITE_PATH,
};
use revolt_models::v0::{
    DataPauseRoomApp, DataRoomApp, DataVerifyRoomAppHost, RoomApp, RoomAppDay, RoomAppDays, RoomAppOwned, RoomAppProof, RoomAppState, RoomAppVerifiedHost,
};
use revolt_result::{create_error, Result};
use rocket::{serde::json::Json, State};
use rocket_empty::EmptyResponse;

use crate::{routes::channels::room_apps::there, util::ownership_probe};

/// Smallest cover, in pixels: it fills the start card on a big screen
const COVER: (isize, isize) = (1280, 720);
/// And of the picture of a link, on a card in a chat
const LINK_PICTURE: (isize, isize) = (640, 360);

pub(super) fn wrong(what: &str) -> revolt_result::Error {
    room_app_refused(&[(what.to_owned(), None)])
}

/// Whether an uploaded file is their own and big enough for its place;
/// `what` is said if it is too small
pub(crate) async fn fits(db: &Database, by: &str, tag: &str, id: &str, what: &str) -> Result<()> {
    let least = match what {
        "link_picture" => LINK_PICTURE,
        _ if tag == "icons" => (1, 1),
        _ => COVER,
    };
    let gone = || wrong(match tag {
        "previews" => "preview_gone",
        "icons" => "icon_gone",
        _ => "cover_gone",
    });
    let file = there(db.fetch_attachment(tag, id).await)?.ok_or_else(gone)?;
    if file.uploader_id.as_deref() != Some(by) {
        return Err(gone());
    }
    match file.metadata {
        Metadata::Image { width, height, .. } if width >= least.0 && height >= least.1 => Ok(()),
        // the file server looked at its size, its length and its sound
        Metadata::Video { .. } if tag == "previews" => Ok(()),
        _ => Err(wrong(what)),
    }
}

/// It says what it is, everybody can read its rules and reach somebody. All
/// that is missing at once
pub(crate) fn complete(app: &RoomApp, bot: &Bot) -> Result<()> {
    let missing = missing_in_room_app(app, bot);
    if missing.is_empty() { Ok(()) } else { Err(room_app_refused(&missing)) }
}

/// Files nothing points at any more go
async fn drop_files(db: &Database, before: &RoomApp, after: Option<&RoomApp>) -> Result<()> {
    let kept = after.map(room_app_files).unwrap_or_default();
    for id in room_app_files(before).iter().filter(|id| !kept.contains(id)) {
        db.mark_attachment_as_deleted(id).await?;
    }
    Ok(())
}

/// Save it, and delete the files that are not used any more: the old ones, or
/// the new ones if it was not saved
pub(crate) async fn keep(db: &Database, bot: &str, before: &RoomApp, after: &RoomApp) -> Result<()> {
    let saved = db.save_room_app(bot, Some(before.revision), Some(after)).await;
    if !matches!(saved, Ok(true)) {
        drop_files(db, after, Some(before)).await?;
        return Err(saved.err().unwrap_or_else(overtaken));
    }
    drop_files(db, before, Some(after)).await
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

async fn answer(db: &Database, features: &FeaturesRoomActivities, bot: &Bot, app: RoomApp) -> Result<Json<RoomAppOwned>> {
    Ok(Json(RoomAppOwned {
        unproved_hosts: unproved_hosts(&app),
        proof: host_proof(&features.key, &bot.id, &bot.owner),
        look_changed: look_changed(&app, &look_of(&db.fetch_user(&bot.id).await?)),
        app,
    }))
}

/// A bot the platform or its owner's suspension switched off changes nothing
async fn awake(db: &Database, bot: &Bot) -> Result<()> {
    if revolt_database::bot_may_receive(db, bot).await { Ok(()) } else { Err(wrong("bot_off")) }
}

/// Somebody else (another window, or the platform) changed it meanwhile
fn overtaken() -> revolt_result::Error {
    wrong("changed_meanwhile")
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
    answer(db, features, &bot, app).await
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
    awake(db, &bot).await?;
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
    if stored.is_ok() {
        // a name and a picture that waited, too
        for icon in old.iter().filter(|_| app.new_look.is_none()).filter_map(|o| o.new_look.as_ref()?.icon.as_ref()) {
            left.push(icon.id.clone());
        }
    }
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
    if let Some(old) = old.filter(|o| o.state == RoomAppState::Published && same_for_everybody(o, &app)) {
        // only what its owner and testers try beside it is another one
        if old.test_target != app.test_target {
            end_app_tests(&bot.id).await?;
        }
        for id in old.testers.iter().filter(|id| !app.testers.contains(id) && **id != bot.owner) {
            leave_app_tests(&bot.id, id).await?;
        }
    } else if old.is_some_and(|o| !same_for_players(o, &app)) {
        end_app_sessions(&bot.id).await?;
    }
    answer(db, features, &bot, app).await
}

/// Whether a running session can go on after this change
fn same_for_players(old: &RoomApp, new: &RoomApp) -> bool {
    same_for_everybody(old, new) && old.test_target == new.test_target && old.testers == new.testers
}

/// The same for sessions of the published one: they never see its test address
fn same_for_everybody(old: &RoomApp, new: &RoomApp) -> bool {
    old.state == new.state
        && old.mappings == new.mappings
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
    keep(db, &bot.id, old, new).await?;
    // sent in: pages of the test address are not what is reviewed
    if new.state == RoomAppState::Paused || new.state == RoomAppState::Review && new.test_target.is_some() {
        end_app_sessions(&bot.id).await?;
    }
    Ok(())
}

/// # Submit Bot Activity
///
/// Send it to the platform's team. It has to be in `testing`, with a
/// description, and the bot needs its terms, privacy and support addresses;
/// `fields` of a refusal names all that is missing. You and your testers can
/// go on using it meanwhile; `note` and `returned_for` in the activity say why
/// it came back.
///
/// People see the name and the picture the bot had when it was sent in. After
/// you change them (`look_changed`), send it in again: it stays published with
/// the old ones until the new ones are looked at.
#[openapi(tag = "Bot Activities")]
#[post("/<target>/room_app/submit")]
pub async fn submit_room_app_route(db: &State<Database>, user: User, target: Reference<'_>) -> Result<Json<RoomAppOwned>> {
    let settings = config().await;
    let features = apps_on(&settings)?;
    let bot = owned(db, &user, &target).await?;
    awake(db, &bot).await?;
    let old = bot.room_app.as_ref().ok_or_else(|| create_error!(NotFound))?;
    if old.state == RoomAppState::Testing {
        complete(old, &bot)?;
    }
    let bot_user = db.fetch_user(&bot.id).await?;
    let mut app = submit_room_app(old, features.local_targets(), revolt_database::voice::room_clock() as i64, &look_of(&bot_user))?;
    if app.new_look != old.new_look
        && let (Some(look), Some(avatar)) = (&mut app.new_look, &bot_user.avatar)
    {
        look.icon = Some(File::copy_room_app_icon(db, avatar, &bot.id).await?.into());
    }
    store(db, &bot, old, &app).await?;
    answer(db, features, &bot, app).await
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
    answer(db, features, &bot, app).await
}

/// # Fetch Bot Activity Days
///
/// How often your published activity was started and joined on each of the
/// last days, 90 at most. Never by whom or where. Tests do not count.
#[openapi(tag = "Bot Activities")]
#[get("/<target>/room_app/days?<days>")]
pub async fn room_app_days(db: &State<Database>, user: User, target: Reference<'_>, days: Option<i64>) -> Result<Json<RoomAppDays>> {
    apps_on(&config().await)?;
    let bot = owned(db, &user, &target).await?;
    bot.room_app.as_ref().ok_or_else(|| create_error!(NotFound))?;
    let from = room_app_ad_day_before(revolt_database::safety_now(), days.unwrap_or(30).clamp(1, 90));
    let days = db.fetch_room_app_days(&bot.id, &from).await?;
    let days = days.into_iter().map(|d| RoomAppDay { day: d.day, started: d.started, joined: d.joined, most_people: d.most_people }).collect();
    Ok(Json(RoomAppDays { days }))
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
    db.delete_room_app_days(&bot.id).await?;
    super::room_app_links::forget(db, Some(&bot.id), 0).await?;
    for entry in db.fetch_entry_commands(std::slice::from_ref(&bot.id)).await? {
        db.delete_application_command(&entry.id).await?;
        told(crate::routes::applications::commands::notify(db, &bot.id, None)).await;
    }
    end_app_sessions(&bot.id).await?;
    drop_files(db, app, None).await?;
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
        return answer(db, features, &bot, app).await;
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
        let help = match (data.method, found.is_empty()) {
            (RoomAppProof::Dns, true) => format!("There is no TXT record at {DNS_RECORD_PREFIX}.{host} yet. Add one with the value {proof} at your domain's DNS. A new record is often seen after minutes, at some providers after hours: then try again."),
            (RoomAppProof::Dns, false) => format!("The TXT record at {DNS_RECORD_PREFIX}.{host} has another value. It has to be exactly {proof}. A change may take as long as the record's TTL."),
            (RoomAppProof::Website, true) => format!("https://{host}{WEBSITE_PATH} gave no text. The file has to be there without a redirect or a sign-in, answer with status 200 and hold the line {proof}."),
            (RoomAppProof::Website, false) => format!("https://{host}{WEBSITE_PATH} is there, without the line {proof}. Put it on a line of its own."),
        };
        return Err(room_app_refused(&[("proof_not_found".to_owned(), Some(help))]));
    }
    let revision = app.revision;
    app.verified_hosts.push(RoomAppVerifiedHost { host, method: data.method, at: revolt_database::safety_now(), lost_at: None });
    app.revision += 1;
    if !db.save_room_app(&bot.id, Some(revision), Some(&app)).await? {
        return Err(overtaken());
    }
    answer(db, features, &bot, app).await
}
