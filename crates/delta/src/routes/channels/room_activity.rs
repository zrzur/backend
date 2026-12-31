//! Activities in voice rooms (proposal 0067): a drawing game and watching a
//! video together.
//!
//! Off three times by default: the host switches the feature on
//! (`features.room_activities`), a manager switches it on for the server
//! (`activities_enabled`), and nothing starts before somebody in the room
//! presses it. Only people in the voice room can join, and losing the voice
//! seat ends it (see `revolt_database::voice::activity`).
//!
//! The drawing game is a page on its own service, reached with a ticket that
//! opens once and only for half a minute. "Watch together" has no page: this
//! server keeps the list and the moment, the apps play.
use redis_kiss::{get_connection, redis};
use revolt_activity_ticket::{open_ask, person_number, seal_ticket, Answer, Ticket, TICKET_SECONDS};
use revolt_config::{config, FeaturesRoomActivities};
use revolt_database::{
    util::{
        age::{assert_can_view_channel, is_mature_channel},
        permissions::perms,
        reference::Reference,
    },
    voice::{
        change_room_activity, for_outsiders, get_room_activity, is_in_voice_channel, is_stage_channel, join,
        leave_room_activity, only_here, room_clock, stands, steer, still_here, UserVoiceChannel, WatchStep,
    },
    Channel, Database, FileUsedForType, User,
};
use revolt_models::v0::{
    DataWatchAction, Embed, RoomActivity, RoomActivityInfo, RoomActivityKind, RoomAppPlace, WatchItem, WatchSource,
};
use revolt_permissions::{calculate_channel_permissions, ChannelPermission, PermissionValue};
use revolt_result::{create_error, Result};
use rocket::{serde::json::Json, State};
use rocket_empty::EmptyResponse;
use ulid::Ulid;

use super::room_apps::there;

/// The game's name in its address
const DRAW: &str = "draw";
/// Activities one person may start in chats
const STARTS_A_MINUTE: i64 = 5;
/// Longest title kept for a video
const TITLE: usize = 120;

fn off() -> revolt_result::Error {
    create_error!(FeatureDisabled {
        feature: "room_activities".to_string()
    })
}

pub(super) struct Room {
    pub(super) channel: Channel,
    features: FeaturesRoomActivities,
    pub(super) available: Vec<RoomActivityKind>,
    /// None: a voice room
    pub(super) place: Option<RoomAppPlace>,
    /// A private chat with this bot: only its own activity runs there
    pub(super) with_bot: Option<String>,
    /// May they be in it at all (not while in timeout)
    permissions: PermissionValue,
}

pub(super) fn place_of(channel: &Channel) -> RoomAppPlace {
    if channel.server().is_none() {
        RoomAppPlace::Private
    } else if channel.voice().is_some() {
        RoomAppPlace::Voice
    } else {
        RoomAppPlace::Chat
    }
}

/// What one needs in a room or chat to be in its activity
pub(super) fn right_in(channel: &Channel) -> ChannelPermission {
    match place_of(channel) {
        RoomAppPlace::Voice => ChannelPermission::Connect,
        RoomAppPlace::Chat | RoomAppPlace::Private => ChannelPermission::SendMessage,
    }
}

/// Whose activities may run in a private chat
pub(super) enum Company {
    People,
    /// A chat with this bot: its own, and nothing else
    Bot(String),
    /// None: somebody has not taken up the conversation yet, or it is no chat
    /// with anybody
    Nobody,
}

pub(super) async fn company_in(db: &Database, channel: &Channel) -> Result<Company> {
    Ok(match channel {
        Channel::DirectMessage { request_for: Some(_), .. } => Company::Nobody,
        Channel::DirectMessage { recipients, .. } => {
            let bot = db.fetch_users(recipients).await?.into_iter().find(|user| user.bot.is_some());
            bot.map_or(Company::People, |bot| Company::Bot(bot.id))
        }
        Channel::Group { .. } => Company::People,
        _ => Company::Nobody,
    })
}

/// The voice room or the chat the user can see, and what may be opened there
pub(super) async fn room_of(db: &Database, user: &User, target: &Reference<'_>) -> Result<Room> {
    let config = config().await;
    let features = &config.features.room_activities;
    if !features.enabled {
        return Err(off());
    }
    if user.bot.is_some() {
        return Err(create_error!(IsBot));
    }
    let channel = target.as_channel(db).await?;
    let mut query = perms(db, user).channel(&channel);
    let permissions = calculate_channel_permissions(&mut query).await;
    permissions.throw_if_lacking_channel_permission(ChannelPermission::ViewChannel)?;
    assert_can_view_channel(db, user, &channel).await?;
    let place = Some(place_of(&channel)).filter(|place| *place != RoomAppPlace::Voice);
    // posts of a forum are chats, the forum itself is none
    let none = matches!(&channel, Channel::SavedMessages { .. } | Channel::TextChannel { forum: Some(_), .. });
    if (none && place.is_some()) || (place == Some(RoomAppPlace::Chat) && !features.chats_on()) {
        return Err(create_error!(NotAVoiceChannel));
    }
    let (mut available, mut with_bot) = (vec![], None);
    if channel.server().is_none() {
        let company = if features.chats_on() { company_in(db, &channel).await? } else { Company::Nobody };
        if features.apps_on() && !matches!(company, Company::Nobody) {
            available.push(RoomActivityKind::App);
        }
        match company {
            Company::People => {
                if features.watch_on() {
                    available.push(RoomActivityKind::Watch);
                }
                if features.draw_on(&config.hosts.app) {
                    available.push(RoomActivityKind::Draw);
                }
            }
            Company::Bot(id) => with_bot = Some(id),
            Company::Nobody => {}
        }
    // no stages: their audience only listens
    } else if let Some(server) = channel.server().filter(|_| !is_stage_channel(&channel)) {
        let server = db.fetch_server(server).await?;
        if features.apps_on() && server.room_apps.as_ref().is_some_and(|apps| apps.enabled) {
            available.push(RoomActivityKind::App);
        }
        if server.activities_enabled {
            if features.watch_on() {
                available.push(RoomActivityKind::Watch);
            }
            if features.draw_on(&config.hosts.app) {
                available.push(RoomActivityKind::Draw);
            }
        }
    }
    Ok(Room {
        channel,
        features: (**features).clone(),
        available,
        place,
        with_bot,
        permissions,
    })
}

pub(super) async fn require_in_room(user: &User, room: &Room) -> Result<()> {
    // a timeout leaves the seat in the call, but it is no seat in here
    room.permissions.throw_if_lacking_channel_permission(right_in(&room.channel))?;
    if room.place.is_some() {
        return Ok(());
    }
    if is_in_voice_channel(&user.id, &UserVoiceChannel::from_channel(&room.channel)).await? {
        Ok(())
    } else {
        Err(create_error!(NotConnected))
    }
}

/// Whether what runs may go on running here
pub(super) fn goes_on(available: &[RoomActivityKind], place: Option<RoomAppPlace>, activity: &RoomActivity) -> bool {
    // a text channel may have become a voice room meanwhile
    available.contains(&activity.kind) && activity.place == place
}

/// Before somebody goes into an activity of a chat: nobody starts many there.
/// Joining one costs nothing. A start is no message, so the chat's slowmode
/// has nothing to do with it.
pub(super) async fn may_start(room: &Room, user: &User, same: impl Fn(&RoomActivity) -> bool) -> Result<()> {
    let running = get_room_activity(room.channel.id()).await?;
    if room.place.is_none() || running.is_some_and(|a| goes_on(&room.available, room.place, &a) && stands(&a, same(&a))) {
        return Ok(());
    }
    a_few("starts", &user.id, STARTS_A_MINUTE).await
}

/// So many of one kind in a minute, and no more
pub(super) async fn a_few(what: &str, user: &str, most: i64) -> Result<()> {
    let key = format!("room_activity:{what}:{user}");
    let mut conn = get_connection().await.map_err(|_| create_error!(InternalError))?.into_inner();
    // both in one step, so that the count always ends
    let (starts, left): (i64, u64) = redis::pipe()
        .atomic()
        .cmd("SET").arg(&key).arg(0).arg("EX").arg(60).arg("NX").ignore()
        .incr(&key, 1)
        .cmd("TTL").arg(&key)
        .query_async(&mut conn)
        .await
        .map_err(|_| create_error!(InternalError))?;
    if starts > most {
        return Err(create_error!(RateLimited { retry_after: left * 1000, global: false }));
    }
    Ok(())
}

/// Somebody went into an activity: they are out of any other one, and
/// in a chat they have a seat
pub(super) async fn came_in(room: &Room, slot: &str, user: &User, activity: &RoomActivity) -> Result<()> {
    only_here(slot, &user.id).await?;
    if room.place.is_some() {
        still_here(room.channel.id(), &activity.id, &user.id).await?;
    }
    Ok(())
}

/// What is running, unless it has been switched off meanwhile; what is
/// watched is only for the people in it
pub(super) fn shown(room: &Room, activity: Option<RoomActivity>, user: &User) -> Option<RoomActivity> {
    activity
        .filter(|a| goes_on(&room.available, room.place, a))
        .map(|a| if a.people.contains(&user.id) { a } else { for_outsiders(a) })
}

/// # Fetch Room Activity
///
/// What is open in this voice room or chat and what may be opened.
#[openapi(tag = "Voice")]
#[get("/<target>/activity")]
pub async fn fetch_activity(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
) -> Result<Json<RoomActivityInfo>> {
    let room = room_of(db, &user, &target).await?;
    let activity = shown(&room, get_room_activity(room.channel.id()).await?, &user);
    Ok(Json(RoomActivityInfo {
        tests: super::room_apps::tests_for(db, &room, &user).await?,
        available: room.available,
        activity,
        open: None,
        now: room_clock(),
    }))
}

/// # Join Room Activity
///
/// Open an activity in the voice room you are in or in a chat you may write
/// in, or join it if it runs. In a chat, say `ActivityHere` on the gateway
/// every 25 s; after 75 s without it you are out. For
/// an activity that is a page the answer holds the address to open, once.
#[openapi(tag = "Voice")]
#[put("/<target>/activity/<kind>")]
pub async fn join_activity(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
    kind: String,
) -> Result<Json<RoomActivityInfo>> {
    let room = room_of(db, &user, &target).await?;
    let kind = match kind.as_str() {
        "watch" => RoomActivityKind::Watch,
        DRAW => RoomActivityKind::Draw,
        _ => return Err(create_error!(NotFound)),
    };
    if !room.available.contains(&kind) {
        return Err(off());
    }
    require_in_room(&user, &room).await?;

    may_start(&room, &user, |a| a.kind == kind).await?;
    let id = room.channel.id();
    let activity = change_room_activity(id, |before| {
        // one that was switched off meanwhile does not stand in the way
        join(before.filter(|a| goes_on(&room.available, room.place, a)), kind, room.place, &user.id)
    })
    .await?;
    // the seat may have gone while we wrote: nobody stays in without one
    if let Err(error) = require_in_room(&user, &room).await {
        leave_room_activity(id, &user.id).await?;
        return Err(error);
    }
    if let Some(activity) = &activity {
        came_in(&room, id, &user, activity).await?;
    }

    let open = match (&activity, kind) {
        (Some(activity), RoomActivityKind::Draw) => {
            Some(page_address(db, &room, &user, &activity.id).await)
        }
        _ => None,
    };
    Ok(Json(RoomActivityInfo {
        available: room.available,
        activity,
        tests: vec![],
        open,
        now: room_clock(),
    }))
}

/// The address of the game for this person, good once
async fn page_address(db: &Database, room: &Room, user: &User, session: &str) -> String {
    let nickname = match room.channel.server() {
        Some(server) => db
            .fetch_member(server, &user.id)
            .await
            .ok()
            .and_then(|member| member.nickname),
        None => None,
    };
    let name = nickname
        .or_else(|| user.display_name.clone())
        .unwrap_or_else(|| user.username.clone());
    let ticket = seal_ticket(
        &room.features.key,
        &Ticket {
            app: DRAW.to_string(),
            channel: room.channel.id().to_string(),
            session: session.to_string(),
            person: person_number(&room.features.key, DRAW, &user.id),
            name,
            id: Ulid::new().to_string(),
            expires: room_clock() / 1000 + TICKET_SECONDS,
            custom_id: None,
            referrer_id: None,
        },
    );
    format!(
        "{}/.zrzur/start?ticket={ticket}",
        room.features.address.replace("{app}", DRAW).trim_end_matches('/')
    )
}

/// # Leave Room Activity
///
/// Leave the activity and stay in the call. The last one out ends it; in a
/// chat it waits 30 s for somebody.
#[openapi(tag = "Voice")]
#[delete("/<target>/activity")]
pub async fn leave_activity(user: User, target: Reference<'_>) -> Result<EmptyResponse> {
    // no permission needed to go: only one's own place is given up
    leave_room_activity(target.id, &user.id).await?;
    Ok(EmptyResponse)
}

/// # Steer Watch Together
///
/// Add or skip a video, play, pause or jump, for everybody at once.
#[openapi(tag = "Voice")]
#[post("/<target>/activity/watch", data = "<data>")]
pub async fn steer_watch(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
    data: Json<DataWatchAction>,
) -> Result<Json<RoomActivityInfo>> {
    let room = room_of(db, &user, &target).await?;
    if !room.available.contains(&RoomActivityKind::Watch) {
        return Err(off());
    }
    require_in_room(&user, &room).await?;
    let step = match data.into_inner() {
        DataWatchAction::Add { link } => {
            // nobody outside the activity makes us look up links
            let inside = get_room_activity(room.channel.id())
                .await?
                .is_some_and(|a| a.kind == RoomActivityKind::Watch && a.people.contains(&user.id));
            if !inside {
                return Err(create_error!(NotConnected));
            }
            WatchStep::Add(video_of(db, &user, &room.channel, &link).await?)
        }
        DataWatchAction::Remove { id } => WatchStep::Remove(id),
        DataWatchAction::Pick { id } => WatchStep::Pick(id),
        DataWatchAction::Play { position_ms } => WatchStep::Play(position_ms),
        DataWatchAction::Pause { position_ms } => WatchStep::Pause(position_ms),
        DataWatchAction::Seek { position_ms } => WatchStep::Seek(position_ms),
        DataWatchAction::Next { id } => WatchStep::Next(id),
        DataWatchAction::HostOnly { on } => WatchStep::HostOnly(on),
    };
    let activity = change_room_activity(room.channel.id(), |before| {
        steer(before, &user.id, &step, room_clock())
    })
    .await?;
    Ok(Json(RoomActivityInfo {
        tests: vec![],
        available: room.available,
        activity,
        open: None,
        now: room_clock(),
    }))
}

/// The id of a YouTube video, from any of its usual links
pub(super) fn youtube_id(link: &str) -> Option<String> {
    let url = url::Url::parse(link.trim()).ok()?;
    if !matches!(url.scheme(), "https" | "http") {
        return None;
    }
    let host = url.host_str()?;
    let mut path = url.path_segments()?;
    let id = match host {
        "youtu.be" => path.next()?.to_string(),
        "youtube.com" | "www.youtube.com" | "m.youtube.com" | "music.youtube.com"
        | "www.youtube-nocookie.com" => match path.next()? {
            "watch" => url.query_pairs().find(|(k, _)| k == "v")?.1.into_owned(),
            "shorts" | "embed" | "live" => path.next()?.to_string(),
            _ => return None,
        },
        _ => return None,
    };
    let plain = id.len() == 11 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    plain.then_some(id)
}

/// The id of a file sent on this host, from its address
pub(super) fn own_file_id(link: &str, files: &str) -> Option<String> {
    let rest = link.trim().strip_prefix(files.trim_end_matches('/'))?.strip_prefix("/attachments/")?;
    let id = rest.split(['/', '?', '#']).next()?;
    let plain = (1..=128).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    plain.then(|| id.to_string())
}

fn short(title: &str) -> Option<String> {
    let title: String = title.chars().filter(|c| !c.is_control()).take(TITLE).collect();
    let title = title.trim();
    (!title.is_empty()).then(|| title.to_string())
}

async fn video_of(db: &Database, user: &User, room: &Channel, link: &str) -> Result<WatchItem> {
    let item = |source, media, title| WatchItem {
        id: Ulid::new().to_string(),
        source,
        media,
        title,
        added_by: user.id.clone(),
    };
    if link.len() > 2048 {
        return Err(create_error!(InvalidProperty));
    }
    if let Some(id) = youtube_id(link) {
        let title = youtube_title(&id).await;
        return Ok(item(WatchSource::Youtube, id, title));
    }
    // a video from a message the person can read themselves; other addresses
    // would show everybody's network address to whoever owns them
    let files = config().await.hosts.autumn;
    let Some(id) = own_file_id(link, &files) else {
        return Err(create_error!(InvalidProperty));
    };
    let file = db.fetch_attachment("attachments", &id).await?;
    if file.deleted == Some(true) || file.reported == Some(true) {
        return Err(create_error!(NotFound));
    }
    let message = match &file.used_for {
        Some(used) if matches!(used.object_type, FileUsedForType::Message) => {
            db.fetch_message(&used.id).await?
        }
        _ => return Err(create_error!(NotFound)),
    };
    let channel = db.fetch_channel(&message.channel).await?;
    let mut query = perms(db, user).channel(&channel);
    let permissions = calculate_channel_permissions(&mut query).await;
    if !permissions.has(ChannelPermission::ViewChannel as u64)
        || !permissions.has(ChannelPermission::ReadMessageHistory as u64)
    {
        return Err(create_error!(NotFound));
    }
    // mature videos stay among adults, as when a message is forwarded
    assert_can_view_channel(db, user, &channel).await?;
    if is_mature_channel(db, &channel).await? && !is_mature_channel(db, room).await? {
        return Err(create_error!(ForwardMatureContent));
    }
    if !file.content_type.starts_with("video/") {
        return Err(create_error!(FileTypeNotAllowed));
    }
    let title = short(&file.filename);
    Ok(item(
        WatchSource::File,
        // the file server knows the name itself (it can be very long)
        format!("{}/original", file.id),
        title,
    ))
}

/// The title through our own link service, so nobody's app asks YouTube
/// before the person opened the activity. Without an answer: no title.
async fn youtube_title(id: &str) -> Option<String> {
    let config = config().await;
    let page = format!("https://www.youtube.com/watch?v={id}");
    let answer = reqwest::Client::new()
        .get(format!("{}/embed", config.hosts.january))
        .query(&[("url", page)])
        .header("x-january-key", config.january.embed_key)
        .timeout(std::time::Duration::from_secs(3))
        .send()
        .await
        .ok()?;
    match answer.json::<Embed>().await.ok()? {
        Embed::Website(data) => data.title.as_deref().and_then(short),
        _ => None,
    }
}

/// Who is in a drawing board, if it still runs and its room is still one for
/// activities: there, no stage, its server has them on. A fault stays one.
async fn still_drawing(db: &Database, key: &str, channel: &str, session: &str) -> Result<Option<Vec<String>>> {
    let running = get_room_activity(channel).await?.filter(|a| a.id == session && a.kind == RoomActivityKind::Draw);
    let Some(activity) = running else { return Ok(None) };
    let Some(channel) = there(db.fetch_channel(channel).await)? else { return Ok(None) };
    let chats = config().await.features.room_activities.chats_on();
    if (activity.place.is_some() && !chats) || is_stage_channel(&channel) {
        return Ok(None);
    }
    match channel.server() {
        Some(server) if !there(db.fetch_server(server).await)?.is_some_and(|server| server.activities_enabled) => return Ok(None),
        None if !matches!(company_in(db, &channel).await?, Company::People) => return Ok(None),
        _ => {}
    }
    Ok(Some(activity.people.iter().map(|id| person_number(key, DRAW, id)).collect()))
}

/// The activities service asks who is still in its sessions. Its question is
/// signed with the shared key; the answer holds numbers, no user ids.
#[post("/still_there", data = "<ask>")]
pub async fn still_there(db: &State<Database>, ask: String) -> Result<Json<Answer>> {
    let config = config().await;
    let features = &config.features.room_activities;
    let ask = open_ask(&features.key, &ask, room_clock() / 1000).ok_or_else(|| create_error!(InvalidCredentials))?;
    let mut answer = Answer::default();
    let draw = ask.app == DRAW;
    // switched off: every session is over
    if !(if draw { features.draw_on(&config.hosts.app) } else { features.apps_on() }) {
        return Ok(Json(answer));
    }
    for (channel, session) in ask.sessions {
        let people = if draw {
            still_drawing(db, &features.key, &channel, &session).await
        } else {
            super::room_apps::still_in(db, &ask.app, &channel, &session).await
        };
        match people {
            Ok(Some(people)) => answer.sessions.push((session, people)),
            Ok(None) => {}
            // a fault of ours takes nobody's right away, and is no reason
            // to say nothing about the others
            Err(error) => {
                log::warn!("who is in an activity in {channel}: {error:?}");
                answer.failed.push(session);
            }
        }
    }
    Ok(Json(answer))
}
