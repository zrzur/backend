//! Activities of bots in a voice room (proposal 0067): what may be opened
//! there, and opening one.
//!
//! Every line of defence is checked again for each person who comes in: the
//! host's switch, the server's switch and block list, the state the activity
//! is in, the declared age, the seat in the voice room, and what the person
//! allowed. The page never learns a user id, only a number that is another
//! one in every activity.
use std::collections::HashMap;

use futures::StreamExt as _;
use revolt_activity_ticket::{
    files_mark, open_ask, open_ask_face, open_referrer, person_number, seal_referrer, seal_ticket, Launch, LaunchKey, Place, Ticket, FACE_BYTES, LAUNCH_SECONDS, TICKET_SECONDS,
};
use revolt_config::{config, FeaturesRoomActivities};
use revolt_database::{
    bot_may_act, bot_may_receive, room_app_ad_day_before, room_app_age_ok, room_app_open_to, room_app_test_open_to, room_app_waits, seen_look,
    util::{age, permissions::perms, reference::Reference},
    voice::{
        change_room_activity, find_session, get_room_activity, get_test_activities, join_app, leave_all, leave_slot, reviewing,
        room_clock, room_of_slot, test_heard_by, test_opens, test_slot, tested_app,
    },
    Bot, Channel, Database, Member, RelationshipStatus, RoomAppConsent, Server, User,
};
use revolt_models::v0::{
    AgeBand, ApplicationCommand, DataRoomAppLaunchToken, DataStartRoomApp, RoomActivity, RoomActivityApp, RoomActivityKind, RoomApp, RoomAppAge, RoomAppCard, RoomAppFriend, RoomAppFriends, RoomAppList,
    RoomAppLaunchToken, RoomAppPermission, RoomAppPerson, RoomAppPlace, RoomAppPlatform, RoomAppStarted, RoomAppState,
};
use revolt_permissions::{calculate_channel_permissions, ChannelPermission};
use revolt_result::{create_error, ErrorType, Result};
use rocket::{http::ContentType, serde::json::Json, State};
use ulid::Ulid;

use super::room_activity::{a_few, came_in, company_in, goes_on, may_start, place_of, require_in_room, right_in, room_of, shown, Company, Room};
use crate::routes::bots::room_app::apps_on;

/// Whether a bot has an activity that somebody may open in this server, or in
/// a private chat. Says nothing about any person.
async fn runs_here(db: &Database, server: Option<&Server>, bot: &Bot) -> Result<bool> {
    let open = bot.room_app.as_ref().is_some_and(|app| matches!(app.state, RoomAppState::Testing | RoomAppState::Review | RoomAppState::Published));
    Ok(open && !blocked(server, &bot.id) && bot_may_act(db, bot).await?)
}

/// Whether this person may open it as far as its state goes, and whether not
/// yet as one of everybody: as a tester, or as a reviewer who took up this
/// revision
pub(super) async fn open_to(bot: &Bot, user_id: &str) -> Result<Option<bool>> {
    if let Some(test) = room_app_open_to(bot, user_id) {
        return Ok(Some(test));
    }
    let Some(app) = bot.room_app.as_ref().filter(|app| room_app_waits(app) == Some(RoomAppState::Review)) else { return Ok(None) };
    Ok((reviewing(user_id).await?.get(&bot.id) == Some(&app.revision)).then_some(true))
}

/// Those who may start or join the test version in this channel now
async fn testers_in(db: &Database, bot: &Bot, server: Option<&Server>, channel: &Channel) -> Result<Vec<String>> {
    let mut people = bot.room_app.as_ref().map(|app| app.testers.clone()).unwrap_or_default();
    people.push(bot.owner.clone());
    let mut found = vec![];
    for id in people {
        if !found.contains(&id) && may_be_in(db, bot, server, channel, &id, true).await? {
            found.push(id);
        }
    }
    Ok(found)
}

/// The test versions running in this room that this person may try
pub(super) async fn tests_for(db: &Database, room: &Room, user: &User) -> Result<Vec<RoomActivity>> {
    let place = server_of(db, room).await?;
    let Some(server) = place.on() else { return Ok(vec![]) };
    let mut found = vec![];
    for (_, activity) in get_test_activities(room.channel.id()).await? {
        let Some(app) = &activity.app else { continue };
        let Some(bot) = there(db.fetch_bot(&app.app_id).await)? else { continue };
        if !blocked(server, &bot.id) && room_app_test_open_to(&bot, &user.id) {
            found.extend(shown(room, Some(activity), user));
        }
    }
    Ok(found)
}

/// Whether this person may be offered an activity in this server: the platform
/// and the server have it on, it is open to them, and they are old enough.
/// Opening it looks at all of it again, and at their room.
async fn offered(db: &Database, user: &User, server: &Server, bot: &Bot) -> Result<bool> {
    let Some(app) = bot.room_app.as_ref() else { return Ok(false) };
    if !runs_here(db, Some(server), bot).await? || open_to(bot, &user.id).await?.is_none() {
        return Ok(false);
    }
    // the room is not known yet: as if it were one for the person's age
    let ages = Ages { band: age::owner_band(db, user).await, mature_room: true, mature_person: age::may_open_mature(db, user).await? };
    Ok(ages.enough(app.age))
}

/// A bot wants to answer a press with its activity. It never learns here
/// whether the person is old enough or a tester: their own app opens it and
/// hears the reason.
pub async fn may_launch(db: &Database, app_id: &str, server_id: Option<&str>, channel_id: &str) -> Result<()> {
    apps_on(&config().await)?;
    let bot = db.fetch_bot(app_id).await?;
    let runs = match server_id {
        Some(server) => runs_here(db, Some(&db.fetch_server(server).await?), &bot).await?,
        None => {
            // there is no voice room in a private chat: it has to run in the chat itself
            let channel = db.fetch_channel(channel_id).await?;
            on_in(db, Some(RoomAppPlace::Private), &channel, app_id).await?
                && bot.room_app.as_ref().is_some_and(|app| app.places.contains(&RoomAppPlace::Private))
                && runs_here(db, None, &bot).await?
        }
    };
    runs.then_some(()).ok_or_else(|| create_error!(NotFound))
}

/// The entry commands of the activities this person may open here
pub async fn entry_commands(db: &Database, user: &User, server: &Server) -> Result<Vec<ApplicationCommand>> {
    if apps_on(&config().await).is_err() || server.room_apps.as_ref().is_none_or(|apps| !apps.enabled) {
        return Ok(vec![]);
    }
    // only the ids from the index, then only what is read of bots in this server
    let ids = db.fetch_entry_application_ids().await?;
    let here: Vec<String> = db.fetch_members(&server.id, &ids).await?.into_iter().map(|member| member.id.user).collect();
    if here.is_empty() {
        return Ok(vec![]);
    }
    let mut found = vec![];
    for entry in db.fetch_entry_commands(&here).await? {
        let Some(bot) = there(db.fetch_bot(&entry.application_id).await)? else { continue };
        if offered(db, user, server, &bot).await? {
            found.push(entry);
        }
    }
    Ok(found)
}

/// People of one session whose rights are looked at beside each other
const PEOPLE_AT_ONCE: usize = 8;

/// Most published activities in one answer
const LISTED: i64 = 200;

/// What is known about a person's age here
pub(super) struct Ages {
    band: AgeBand,
    mature_room: bool,
    mature_person: bool,
}

impl Ages {
    async fn of(db: &Database, user: &User, channel: &Channel) -> Result<Self> {
        Ok(Self {
            // not `owner_band`: it takes a fault for an unknown age
            band: match &user.bot {
                Some(_) => AgeBand::AdultDeclared,
                None => there(db.fetch_account(&user.id).await)?.map_or(AgeBand::Unknown, |account| account.age_band()),
            },
            mature_room: age::is_mature_channel(db, channel).await?,
            mature_person: age::may_open_mature(db, user).await?,
        })
    }

    /// Where no room is known: as if it were one for the person's age
    pub(super) async fn anywhere(db: &Database, user: &User) -> Result<Self> {
        Ok(Self {
            band: match there(db.fetch_account(&user.id).await)? {
                Some(account) => account.age_band(),
                None => AgeBand::Unknown,
            },
            mature_room: true,
            mature_person: age::may_open_mature(db, user).await?,
        })
    }

    pub(super) fn enough(&self, wanted: RoomAppAge) -> bool {
        room_app_age_ok(wanted, self.band, self.mature_room, self.mature_person)
    }
}

/// Where an activity of a bot runs
pub(super) enum Where {
    Server(Server),
    /// A private chat: no server says what may run there
    Private,
    /// Activities of bots are not on here
    Off,
}

impl Where {
    /// None: they are off here
    pub(super) fn on(&self) -> Option<Option<&Server>> {
        match self {
            Where::Server(server) => Some(Some(server)),
            Where::Private => Some(None),
            Where::Off => None,
        }
    }
}

/// The server of the room, if it has activities of bots switched on
pub(super) async fn server_of(db: &Database, room: &Room) -> Result<Where> {
    // `available` holds the kind only in server rooms that are no stage and
    // while the server's switch is on
    match room.channel.server() {
        Some(id) if room.available.contains(&RoomActivityKind::App) => db.fetch_server(id).await.map(Where::Server),
        None if room.available.contains(&RoomActivityKind::App) => Ok(Where::Private),
        _ => Ok(Where::Off),
    }
}

fn blocked(server: Option<&Server>, app_id: &str) -> bool {
    let Some(server) = server else { return false };
    server.room_apps.as_ref().is_none_or(|apps| !apps.enabled || apps.blocked.iter().any(|id| id == app_id))
}

fn shown_name(user: &User) -> String {
    user.display_name.clone().unwrap_or_else(|| user.username.clone())
}

pub(crate) fn card(bot: &Bot, app: &RoomApp, user: &User, test: bool, installed: bool) -> RoomAppCard {
    let (name, icon) = seen_look(app, user, test);
    RoomAppCard {
        app_id: bot.id.clone(),
        name,
        icon,
        colour: app.colour.clone(),
        preview: app.preview.clone(),
        kind: app.kind,
        tags: app.tags.clone(),
        min_people: app.min_people.max(1),
        purchases: app.purchases,
        places: app.places.clone(),
        support_url: bot.support_url.clone(),
        developer: app.developer.clone(),
        description: app.description.clone(),
        cover: app.cover.clone(),
        max_people: app.max_people,
        platforms: app.platforms.clone(),
        orientation: app.orientation,
        age: app.age,
        permissions: app.permissions.clone(),
        terms_of_service_url: bot.terms_of_service_url.clone(),
        privacy_policy_url: bot.privacy_policy_url.clone(),
        test,
        can_test: false,
        installed,
    }
}

/// The activities of bots this person may open in this room of the server;
/// those whose bot is on the server first, then by name
pub(super) async fn listed(db: &Database, user: &User, server: Option<&Server>, room: &Room) -> Result<Vec<RoomAppCard>> {
    let channel = &room.channel;
    let ages = Ages::of(db, user, channel).await?;
    let place = place_of(channel);

    let mut bots = match &room.with_bot {
        Some(bot) => there(db.fetch_bot(bot).await)?.into_iter().collect(),
        None => {
            let mut bots = db.fetch_room_apps_in_testing(&user.id).await?;
            bots.extend(db.fetch_published_room_apps(LISTED).await?);
            bots
        }
    };
    for app_id in reviewing(&user.id).await?.keys().filter(|_| room.with_bot.is_none()) {
        if !bots.iter().any(|bot| bot.id == *app_id) {
            bots.extend(there(db.fetch_bot(app_id).await)?);
        }
    }
    let mut open = vec![];
    for bot in bots {
        let (Some(app), Some(test)) = (bot.room_app.clone(), open_to(&bot, &user.id).await?) else { continue };
        if app.places.contains(&place) && !blocked(server, &bot.id) && ages.enough(app.age) && bot_may_receive(db, &bot).await {
            open.push((bot, app, test));
        }
    }
    let ids: Vec<String> = open.iter().map(|(bot, ..)| bot.id.clone()).collect();
    let users: HashMap<String, User> = db.fetch_users(&ids).await?.into_iter().map(|user| (user.id.clone(), user)).collect();
    let installed: Vec<String> = match server {
        Some(server) => db.fetch_members(&server.id, &ids).await?.into_iter().map(|member| member.id.user).collect(),
        None => vec![],
    };
    let mut apps: Vec<RoomAppCard> = open
        .iter()
        .filter_map(|(bot, app, test)| {
            let card = card(bot, app, users.get(&bot.id)?, *test, installed.contains(&bot.id));
            Some(RoomAppCard { can_test: room_app_test_open_to(bot, &user.id), ..card })
        })
        .collect();
    apps.sort_by_key(|card| (!card.installed, card.name.to_lowercase()));
    Ok(apps)
}

/// # Fetch Room Apps
///
/// The activities of bots you may open in this voice room or chat, and what is open
/// there now. Those you are too young for, or that the server blocked, are
/// not in the list.
#[openapi(tag = "Voice")]
#[get("/<target>/room_apps")]
pub async fn fetch_room_apps(db: &State<Database>, user: User, target: Reference<'_>) -> Result<Json<RoomAppList>> {
    let settings = config().await;
    apps_on(&settings)?;
    let room = room_of(db, &user, &target).await?;
    let place = server_of(db, &room).await?;
    let Some(server) = place.on() else {
        return Ok(Json(RoomAppList { enabled: false, apps: vec![], activity: None, tests: vec![] }));
    };
    let apps = listed(db, &user, server, &room).await?;
    Ok(Json(RoomAppList {
        enabled: true,
        apps,
        activity: shown(&room, get_room_activity(room.channel.id()).await?, &user),
        tests: tests_for(db, &room, &user).await?,
    }))
}

/// What the person allows, or nothing if they have to be asked first. The
/// version that nobody reviewed (`test`) is asked for on its own
async fn allowed(
    db: &Database,
    user: &User,
    bot: &Bot,
    app: &RoomApp,
    test: bool,
    given: Option<&[RoomAppPermission]>,
) -> Result<std::result::Result<Vec<RoomAppPermission>, Vec<RoomAppPermission>>> {
    let asks: Vec<RoomAppPermission> = app.permissions.iter().map(|ask| ask.id).collect();
    let before = db.fetch_room_app_consent(&user.id, &bot.id, test).await?;
    let Some(given) = given else {
        let still = |list: &[RoomAppPermission]| list.iter().copied().filter(|p| asks.contains(p)).collect::<Vec<_>>();
        return Ok(match before {
            Some(before) if before.developer == app.developer && asks.iter().all(|p| before.asked.contains(p)) => {
                Ok(still(&before.allowed))
            }
            Some(before) => Err(still(&before.allowed)),
            None => Err(vec![]),
        });
    };
    if given.iter().any(|p| !asks.contains(p)) {
        return Err(create_error!(InvalidProperty));
    }
    let allowed: Vec<RoomAppPermission> = asks.iter().copied().filter(|p| given.contains(p)).collect();
    db.save_room_app_consent(&RoomAppConsent {
        id: RoomAppConsent::key(&user.id, &bot.id, test),
        test,
        user: user.id.clone(),
        app: bot.id.clone(),
        allowed: allowed.clone(),
        asked: asks,
        developer: app.developer.clone(),
        signed_in: before.filter(|b| b.developer == app.developer).map(|b| b.signed_in).unwrap_or_default(),
        at: room_clock() as i64,
    })
    .await?;
    Ok(Ok(allowed))
}

/// The name others in the room see the person by
async fn name_here(db: &Database, server: Option<&str>, user: &User) -> Result<String> {
    let Some(server) = server else { return Ok(shown_name(user)) };
    Ok(own_here(db.fetch_member(server, &user.id).await, |member| member.nickname)?.unwrap_or_else(|| shown_name(user)))
}

/// What a member has of their own on a server. A fault is one, and not
/// "nothing": their other name or picture may be one they do not show here
pub(super) fn own_here<T>(member: Result<Member>, what: impl Fn(Member) -> Option<T>) -> Result<Option<T>> {
    Ok(there(member)?.and_then(what))
}

/// Whether a chat may have activities at all; a voice room may
async fn on_in(db: &Database, place: Option<RoomAppPlace>, channel: &Channel, app_id: &str) -> Result<bool> {
    // a text channel may have become a voice room meanwhile
    if place.unwrap_or(RoomAppPlace::Voice) != place_of(channel) {
        return Ok(false);
    }
    let chats = config().await.features.room_activities.chats_on();
    Ok(match place {
        None => true,
        Some(RoomAppPlace::Private) => {
            chats && match company_in(db, channel).await? {
                Company::People => true,
                Company::Bot(id) => id == app_id,
                Company::Nobody => false,
            }
        }
        Some(_) => chats,
    })
}

/// The number an activity knows a private chat by: another one in every
/// activity, so that two developers cannot compare. None: its id is no secret
fn known_room(key: &str, app: &str, channel: &Channel) -> Option<String> {
    channel.server().is_none().then(|| person_number(key, app, &format!("chat {}", channel.id())))
}

/// The page's address for this person, good once
fn page_address(features: &FeaturesRoomActivities, app: &str, room: &str, session: &str, person: &RoomAppPerson, link: [&Option<String>; 2]) -> String {
    let ticket = Ticket {
        app: app.to_string(),
        channel: room.to_string(),
        session: session.to_string(),
        person: person.id.clone(),
        name: person.name.clone(),
        id: Ulid::new().to_string(),
        expires: room_clock() / 1000 + TICKET_SECONDS,
        custom_id: link[0].clone(),
        referrer_id: link[1].clone(),
    };
    format!(
        "{}/.zrzur/start?ticket={}",
        // host names have no capital letters
        features.address.replace("{app}", &app.to_ascii_lowercase()).trim_end_matches('/'),
        seal_ticket(&features.key, &ticket)
    )
}

/// What the page shows to its own server, good for two minutes
fn launch_token(key: &LaunchKey, api: &str, app: &str, room: &str, session: &str, person: &RoomAppPerson, test: bool) -> String {
    let now = room_clock() / 1000;
    key.sign(&Launch {
        iss: api.trim_end_matches('/').to_string(),
        aud: app.to_string(),
        sub: person.id.clone(),
        name: person.name.clone(),
        session: session.to_string(),
        room: room.to_string(),
        iat: now,
        exp: now + LAUNCH_SECONDS,
        jti: Ulid::new().to_string(),
        test,
    })
}

/// The person's number, if they are in this session and may still be there: the
/// same look at everybody's rights as a sign of life
pub(super) async fn seat_in(
    db: &Database,
    features: &FeaturesRoomActivities,
    user: &User,
    room: &Room,
    app: &str,
    session: &str,
) -> Result<(String, RoomActivity)> {
    require_in_room(user, room).await?;
    let none = || create_error!(NotFound);
    let (slot, activity) = find_session(room.channel.id(), session).await?.ok_or_else(none)?;
    let people = still_in(db, app, &slot, session).await?.unwrap_or_default();
    let number = person_number(&features.key, app, &user.id);
    people.contains(&number).then_some((number, activity)).ok_or_else(none)
}

/// # Fresh Launch Token
///
/// For a page that loaded itself anew or lost its server: the token it had is
/// used up. Only for a person who is in this session; it never lets anyone
/// in.
#[openapi(tag = "Voice")]
#[post("/<target>/room_apps/<app>/launch_token", data = "<data>")]
pub async fn fresh_launch_token(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
    app: &str,
    data: Json<DataRoomAppLaunchToken>,
) -> Result<Json<RoomAppLaunchToken>> {
    let settings = config().await;
    let features = apps_on(&settings)?;
    let key = LaunchKey::read(&features.launch_key).ok_or_else(|| create_error!(InternalError))?;
    let room = room_of(db, &user, &target).await?;
    let (number, activity) = seat_in(db, features, &user, &room, app, &data.session).await?;
    let channel = known_room(&features.key, app, &room.channel);
    let channel = channel.as_deref().unwrap_or(room.channel.id());
    let name = name_here(db, room.channel.server(), &user).await?;
    let person = RoomAppPerson { id: number, name, voice: false };
    let launch_token = launch_token(&key, &settings.hosts.api, app, channel, &data.session, &person, activity.app.is_some_and(|app| app.test));
    Ok(Json(RoomAppLaunchToken { launch_token }))
}

/// Friends one activity is told about at most
const FRIENDS: usize = 100;
const FRIENDS_A_MINUTE: i64 = 5;

/// # Friends In Room App
///
/// Which of your friends play this activity: those in this session, and those
/// who opened it before. Only friends who allowed it `friends.read`
/// themselves, also when you see them in the session. As the numbers it knows
/// them by. Only while you are in the session and allow it; five times a
/// minute.
#[openapi(tag = "Voice")]
#[get("/<target>/room_apps/<app>/friends?<session>")]
pub async fn friends(db: &State<Database>, user: User, target: Reference<'_>, app: &str, session: &str) -> Result<Json<RoomAppFriends>> {
    if user.bot.is_some() {
        return Err(create_error!(IsBot));
    }
    let settings = config().await;
    let features = apps_on(&settings)?;
    let room = room_of(db, &user, &target).await?;
    let (_, activity) = seat_in(db, features, &user, &room, app, session).await?;
    let bot = db.fetch_bot(app).await?;
    let asks = bot.room_app.filter(|app| app.permissions.iter().any(|ask| ask.id == RoomAppPermission::FriendsRead));
    // given to this developer, for something the activity still asks for
    let may = |consent: &RoomAppConsent| {
        asks.as_ref().is_some_and(|app| app.developer == consent.developer) && consent.allowed.contains(&RoomAppPermission::FriendsRead)
    };
    let test = activity.app.as_ref().is_some_and(|app| app.test);
    if !db.fetch_room_app_consent(&user.id, app, test).await?.is_some_and(|consent| may(&consent)) {
        return Err(create_error!(NotPrivileged));
    }
    a_few("friends", &user.id, FRIENDS_A_MINUTE).await?;
    let is_friend = |one: &User, id: &str| one.relationship_with(id) == RelationshipStatus::Friend;
    let ids: Vec<String> = user.relations.iter().flatten().map(|r| r.id.clone()).filter(|id| is_friend(&user, id)).collect();
    let here = activity.app.map(|a| a.known_as).unwrap_or_default();
    let ids: Vec<String> = db.fetch_room_app_consents_of(app, &ids, test).await?.into_iter().filter(may).map(|c| c.user).collect();
    let mut friends: Vec<RoomAppFriend> = db
        .fetch_users(&ids)
        .await?
        .iter()
        // both of them say so
        .filter(|friend| is_friend(friend, &user.id))
        .map(|friend| match here.get(&friend.id) {
            Some(person) => RoomAppFriend { id: person.id.clone(), name: person.name.clone(), here: true },
            None => RoomAppFriend { id: person_number(&features.key, app, &friend.id), name: shown_name(friend), here: false },
        })
        .collect();
    friends.sort_by_key(|friend| (!friend.here, friend.name.to_lowercase()));
    friends.truncate(FRIENDS);
    Ok(Json(RoomAppFriends { friends }))
}

/// # Open Room App
///
/// Open the activity of a bot in the voice room you are in or in a chat you
/// may write in, or join it if it runs. In a chat, say `ActivityHere` on the
/// gateway every 25 s; after 75 s without it you are out. The first time, and when it asks for something new, the answer is
/// `consent_needed`: show the card, then send `consents` (it may be empty).
/// Leave it with `DELETE /channels/{id}/activity`.
#[openapi(tag = "Voice")]
#[post("/<target>/room_apps/<app>", data = "<data>")]
pub async fn open_room_app(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
    app: String,
    data: Json<DataStartRoomApp>,
) -> Result<Json<RoomAppStarted>> {
    let settings = config().await;
    let features = apps_on(&settings)?;
    let key = LaunchKey::read(&features.launch_key).ok_or_else(|| create_error!(InternalError))?;
    let room = room_of(db, &user, &target).await?;
    let place = server_of(db, &room).await?;
    let server = place.on().ok_or_else(|| {
        create_error!(FeatureDisabled {
            feature: "room_apps".to_string()
        })
    })?;
    let mut query = perms(db, &user).channel(&room.channel);
    calculate_channel_permissions(&mut query)
        .await
        .throw_if_lacking_channel_permission(right_in(&room.channel))?;
    require_in_room(&user, &room).await?;

    // whatever keeps it from being opened, a stranger learns nothing more
    let none = || create_error!(NotFound);
    let bot = there(db.fetch_bot(&app).await)?.ok_or_else(none)?;
    // the test version beside a published one is another door, and says no
    // more than that there is none
    let test = match data.test && bot.room_app.as_ref().is_some_and(|app| app.state == RoomAppState::Published) {
        true => room_app_test_open_to(&bot, &user.id).then_some(true),
        false => open_to(&bot, &user.id).await?.filter(|test| *test || !data.test),
    };
    let test = test.ok_or_else(none)?;
    let app = bot.room_app.clone().ok_or_else(none)?;
    if room.with_bot.as_ref().is_some_and(|id| *id != bot.id) || blocked(server, &bot.id) || !app.places.contains(&place_of(&room.channel)) || !bot_may_receive(db, &bot).await {
        return Err(none());
    }
    if !Ages::of(db, &user, &room.channel).await?.enough(app.age) {
        return Err(create_error!(AgeRestricted));
    }
    let lang = data.lang.as_deref().unwrap_or("en");
    if !(2..=12).contains(&lang.len()) || !lang.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return Err(create_error!(InvalidProperty));
    }
    let plain = |word: &str| (1..=64).contains(&word.len()) && word.bytes().all(|b| b.is_ascii_alphanumeric() || b"._~-".contains(&b));
    if data.custom_id.as_deref().is_some_and(|word| !plain(word)) {
        return Err(create_error!(InvalidProperty));
    }
    if data.platform.is_some_and(|platform| !app.platforms.contains(&platform)) {
        return Err(create_error!(InvalidOperation));
    }
    let bot_user = db.fetch_user(&bot.id).await?;
    let allowed = match allowed(db, &user, &bot, &app, test, data.consents.as_deref()).await? {
        Ok(allowed) => allowed,
        Err(allowed) => {
            let installed = match server {
                Some(server) => there(db.fetch_member(&server.id, &bot.id).await)?.is_some(),
                None => false,
            };
            return Ok(Json(RoomAppStarted::ConsentNeeded {
                app: card(&bot, &app, &bot_user, test, installed),
                allowed,
            }));
        }
    };

    let channel = room.channel.id();
    let beside = test && app.state == RoomAppState::Published;
    let slot = if beside { test_slot(channel, &bot.id) } else { channel.to_string() };
    let person = RoomAppPerson {
        id: person_number(&features.key, &bot.id, &user.id),
        name: name_here(db, server.map(|s| s.id.as_str()), &user).await?,
        voice: allowed.contains(&RoomAppPermission::VoiceRead),
    };
    let (name, icon) = seen_look(&app, &bot_user, test);
    let part = RoomActivityApp {
        app_id: bot.id.clone(),
        name,
        icon,
        colour: app.colour.clone(),
        developer: app.developer.clone(),
        cover: app.cover.clone(),
        server: server.map(|server| server.id.clone()),
        room: known_room(&features.key, &bot.id, &room.channel),
        max_people: app.max_people,
        test,
        known_as: Default::default(),
    };
    if data.join.is_none() {
        may_start(&room, &user, |a| a.app.as_ref().is_some_and(|app| app.app_id == bot.id)).await?;
    }
    if beside {
        test_opens(&slot, &testers_in(db, &bot, server, &room.channel).await?).await?;
    }
    let before = get_room_activity(&slot).await?;
    let session = change_room_activity(&slot, |before| {
        // one that was switched off meanwhile does not stand in the way
        let before = before.filter(|a| goes_on(&room.available, room.place, a));
        join_app(before, room.place, &part, &user.id, &person, data.join.as_deref())
    })
    .await?
    .ok_or_else(none)?;

    // while we wrote, the seat may have gone, or the activity may have been
    // changed, paused or blocked: nobody stays in without a right to it
    let changed = db.fetch_bot(&bot.id).await.ok().and_then(|b| b.room_app).map(|a| a.revision) != Some(app.revision);
    let gone = changed || match server {
        Some(server) => db.fetch_server(&server.id).await.map_or(true, |server| blocked(Some(&server), &bot.id)),
        None => false,
    };
    let seat = require_in_room(&user, &room).await;
    if gone || seat.is_err() {
        leave_slot(&slot, &user.id).await?;
        seat?;
        return Err(none());
    }

    came_in(&room, &slot, &user, &session).await?;
    // how often, never who; opening it again is not another one
    let before = before.filter(|a| a.id == session.id);
    if app.state == RoomAppState::Published && !beside && !before.as_ref().is_some_and(|a| a.people.contains(&user.id)) {
        let day = room_app_ad_day_before(room_clock() as i64, 1);
        if let Err(error) = db.count_room_app_day(&bot.id, &day, before.is_none(), session.people.len() as i64).await {
            log::warn!("a start was not counted: {error:?}");
        }
    }

    let now = room_clock() / 1000;
    let sharer = data.referrer_id.as_deref().and_then(|sealed| open_referrer(&features.key, &bot.id, sealed, now));
    let known = session.app.as_ref().and_then(|app| app.room.as_deref()).unwrap_or(channel);
    let launch_token = launch_token(&key, &settings.hosts.api, &bot.id, known, &session.id, &person, test);
    Ok(Json(RoomAppStarted::Opened {
        open: format!(
            "{}&platform={}&lang={lang}",
            page_address(features, &bot.id, &slot, &session.id, &person, [&data.custom_id, &sharer]),
            // Discord's words for it
            if data.platform == Some(RoomAppPlatform::Phone) { "mobile" } else { "desktop" }
        ),
        session,
        launch_token,
        referrer: seal_referrer(&features.key, &bot.id, &person.id, now),
        person: person.id,
        allowed,
    }))
}

/// Who may still be in this session: asked by the gateway again and again
/// while pages are open. The seat in the room is part of the activity's
/// state; every other right is looked at anew, and whoever lost it is taken
/// out. Nothing if the session is over.
pub(super) async fn still_in(db: &Database, app_id: &str, channel_id: &str, session: &str) -> Result<Option<Vec<String>>> {
    let running = |a: &RoomActivity| a.id == session && a.app.as_ref().is_some_and(|app| app.app_id == app_id);
    let Some(activity) = get_room_activity(channel_id).await?.filter(running) else { return Ok(None) };
    let bot = there(db.fetch_bot(app_id).await)?;
    let channel = there(db.fetch_channel(room_of_slot(channel_id)).await)?;
    let test = tested_app(channel_id).is_some();
    let server = match channel.as_ref().and_then(|channel| channel.server()) {
        Some(id) => there(db.fetch_server(id).await)?,
        None => None,
    };
    let place = match (&bot, &channel, &server) {
        (Some(bot), Some(channel), server)
            // the server is there, or it is a private chat
            if server.is_some() == channel.server().is_some()
                && on_in(db, activity.place, channel, app_id).await?
                && !blocked(server.as_ref(), app_id)
                && bot.room_app.as_ref().is_some_and(|app| app.places.contains(&place_of(channel)))
                && bot_may_act(db, bot).await? =>
        {
            Some((bot, channel, server.as_ref()))
        }
        _ => None,
    };
    let found: Vec<(String, Result<bool>)> = futures::stream::iter(activity.people.clone())
        .map(|user_id| async move {
            let Some((bot, channel, server)) = place else { return (user_id, Ok(false)) };
            let stays = may_be_in(db, bot, server, channel, &user_id, test).await;
            (user_id, stays)
        })
        .buffered(PEOPLE_AT_ONCE)
        .collect()
        .await;
    let gone: Vec<String> = found.iter().filter(|(_, stays)| matches!(stays, Ok(false))).map(|(id, _)| id.clone()).collect();
    // a tester may have lost the channel, or got it back, without ever having
    // been in here; a fault changes nothing until the next question
    if test && let Some((bot, channel, server)) = place {
        let heard = async { test_heard_by(channel_id, &testers_in(db, bot, server, channel).await?).await };
        if let Err(error) = heard.await {
            log::warn!("who hears of a test version was not looked at anew: {error:?}");
        }
    }
    if !gone.is_empty() {
        leave_all(channel_id, session, &gone).await?;
    }
    let mut people = vec![];
    for (user_id, stays) in found {
        // a no counts for that person; a fault for nobody
        if stays? && let Some(person) = activity.app.as_ref().and_then(|app| app.known_as.get(&user_id)) {
            people.push(person.id.clone());
        }
    }
    // one in a chat waits a little for somebody
    Ok((activity.place.is_some() || !people.is_empty()).then_some(people))
}

/// The database or Redis did not answer: no answer about anybody's rights
fn fault(error: &revolt_result::Error) -> bool {
    matches!(error.error_type, ErrorType::DatabaseError { .. } | ErrorType::InternalError)
}

/// Deleted is nothing; a fault of ours stays one and takes no right away
pub(crate) fn there<T>(found: Result<T>) -> Result<Option<T>> {
    match found {
        Ok(found) => Ok(Some(found)),
        Err(error) if fault(&error) => Err(error),
        Err(_) => Ok(None),
    }
}

/// Where a session leads to: asked by the service that forwards, once for
/// each person who opens the page. Sealed like `still_there`.
#[post("/place", data = "<ask>")]
pub async fn place(db: &State<Database>, ask: String) -> Result<Json<Place>> {
    let settings = config().await;
    let features = apps_on(&settings)?;
    let ask = open_ask(&features.key, &ask, room_clock() / 1000).ok_or_else(|| create_error!(InvalidCredentials))?;
    let none = || create_error!(NotFound);
    let (channel, session) = ask.sessions.first().ok_or_else(none)?;
    let running = get_room_activity(channel).await?.filter(|a| a.id == *session).and_then(|a| a.app);
    let running = running.filter(|app| app.app_id == ask.app).ok_or_else(none)?;
    let app = db.fetch_bot(&ask.app).await?.room_app.ok_or_else(none)?;
    let beside = tested_app(channel).is_some();
    if beside && app.test_target.is_none() {
        return Err(none());
    }
    let revision = app.revision;
    let ways = match app.test_target.filter(|_| beside || app.state == RoomAppState::Testing) {
        // while it is tried, everything may come from the owner's computer;
        // in review everybody sees what would be published
        Some(target) => vec![("/".to_string(), target)],
        None => app.mappings.into_iter().map(|way| (way.prefix, way.target)).collect(),
    };
    // the page never hears that it runs in a place of its own
    let room = running.room.or_else(|| beside.then(|| room_of_slot(channel).to_string()));
    Ok(Json(Place { server: running.server.unwrap_or_default(), room, files: files_mark(&features.key, &ask.app, revision, &ways), ways }))
}

/// The small picture of a person in a session, for the page they are in
/// together: the one they show on this server. Asked by the service, sealed
/// like `still_there`; nobody learns whose it is from the address.
#[post("/avatar", data = "<ask>")]
pub async fn avatar(db: &State<Database>, ask: String) -> Result<(ContentType, Vec<u8>)> {
    let settings = config().await;
    let features = apps_on(&settings)?;
    let ask = open_ask_face(&features.key, &ask, room_clock() / 1000).ok_or_else(|| create_error!(InvalidCredentials))?;
    let none = || create_error!(NotFound);
    let running = get_room_activity(&ask.channel).await?.filter(|a| a.id == ask.session).and_then(|a| a.app);
    let running = running.filter(|app| app.app_id == ask.app).ok_or_else(none)?;
    let user_id = running.known_as.iter().find(|(_, p)| p.id == ask.person).map(|(id, _)| id).ok_or_else(none)?;
    // the same yes as for their name: they read the card and came in
    if db.fetch_room_app_consent(user_id, &ask.app, running.test).await?.is_none() {
        return Err(none());
    }
    let here = match &running.server {
        Some(server) => own_here(db.fetch_member(server, user_id).await, |member| member.avatar)?,
        None => None,
    };
    let file = match here {
        Some(file) => file,
        None => db.fetch_user(user_id).await?.avatar.ok_or_else(none)?,
    };
    fetch_small(&settings.hosts.autumn, &file.tag, &file.id).await
}

/// A small still picture from the file server
async fn fetch_small(files: &str, tag: &str, id: &str) -> Result<(ContentType, Vec<u8>)> {
    static CLIENT: std::sync::LazyLock<reqwest::Client> = std::sync::LazyLock::new(|| {
        reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(8))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("client")
    });
    let fault = |_| create_error!(ProxyError);
    let address = format!("{}/{tag}/{id}?size=small", files.trim_end_matches('/'));
    let mut r = CLIENT.get(address).send().await.map_err(fault)?;
    let kind = r.headers().get("content-type").and_then(|v| v.to_str().ok()).unwrap_or_default();
    let kind = match kind {
        "image/webp" => ContentType::WEBP,
        "image/png" => ContentType::PNG,
        "image/jpeg" => ContentType::JPEG,
        _ => return Err(create_error!(NotFound)),
    };
    if !r.status().is_success() {
        return Err(create_error!(NotFound));
    }
    let mut bytes = vec![];
    while let Some(part) = r.chunk().await.map_err(fault)? {
        if bytes.len() + part.len() > FACE_BYTES {
            return Err(create_error!(NotFound));
        }
        bytes.extend_from_slice(&part);
    }
    Ok((kind, bytes))
}

async fn may_be_in(db: &Database, bot: &Bot, server: Option<&Server>, channel: &Channel, user_id: &str, test: bool) -> Result<bool> {
    let Some(app) = bot.room_app.as_ref() else { return Ok(false) };
    let open = if test { room_app_test_open_to(bot, user_id) } else { open_to(bot, user_id).await?.is_some() };
    if !open {
        return Ok(false);
    }
    let Some(user) = there(db.fetch_user(user_id).await)? else { return Ok(false) };
    // read here, because the sums below take a fault for a no
    let member = match server {
        Some(server) => match there(db.fetch_member(&server.id, user_id).await)? {
            Some(member) => Some(member),
            None => return Ok(false),
        },
        None => None,
    };
    // first, because the look at the room below takes a fault for a no
    let ages = Ages::of(db, &user, channel).await?;
    let mut query = perms(db, &user).channel(channel);
    if let (Some(server), Some(member)) = (server, &member) {
        query = query.server(server).member(member);
    }
    let rights = calculate_channel_permissions(&mut query).await;
    Ok(rights.has_channel_permission(ChannelPermission::ViewChannel)
        && rights.has_channel_permission(right_in(channel))
        && there(age::assert_can_view_channel(db, &user, channel).await)?.is_some()
        && ages.enough(app.age))
}

/// The public half of the key that signs launch tokens, as a JWK set. Always
/// at `<api>/activities/keys`; developers' servers read it.
#[get("/keys")]
pub async fn launch_keys() -> Result<Json<serde_json::Value>> {
    let settings = config().await;
    let key = LaunchKey::read(&apps_on(&settings)?.launch_key).ok_or_else(|| create_error!(InternalError))?;
    Ok(Json(key.jwks()))
}
