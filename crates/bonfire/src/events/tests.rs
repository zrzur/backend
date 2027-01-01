//! Channel visibility in the event stream (zrzur-u7-01).
//!
//! These run against the in-memory reference database; no Redis or MongoDB.

use std::{collections::HashMap, num::NonZeroUsize};

use revolt_database::{
    events::client::EventV1, Channel, Database, DatabaseInfo, Member, MemberCompositeKey,
    PartialChannel, Presence, Relationship, RelationshipStatus, Role, Server, User, UserStatus,
};
use revolt_models::v0;
use revolt_permissions::{ChannelPermission, OverrideField, DEFAULT_PERMISSION_SERVER};

use super::state::{State, SubscriptionStateChange};

const SERVER: &str = "server";
const CHANNEL: &str = "channel";
const STAFF: &str = "staff";
const OWNER: &str = "owner";

fn view() -> i64 {
    ChannelPermission::ViewChannel as i64
}

/// A server whose @everyone can or cannot see channels. The staff role adds
/// nothing at server level; channels grant it access with an override.
fn server(private: bool) -> Server {
    let default = *DEFAULT_PERMISSION_SERVER as i64;
    serde_json::from_value(serde_json::json!({
        "_id": SERVER,
        "owner": OWNER,
        "name": "Test",
        "channels": [CHANNEL],
        "default_permissions": if private { default & !view() } else { default },
        "roles": {
            STAFF: {
                "_id": STAFF,
                "name": "Staff",
                "permissions": { "a": 0, "d": 0 },
                "hoist": false,
                "rank": 1
            }
        }
    }))
    .expect("valid server")
}

fn channel(
    role_permissions: HashMap<String, OverrideField>,
    default_permissions: Option<OverrideField>,
) -> Channel {
    Channel::TextChannel {
        id: CHANNEL.to_string(),
        server: SERVER.to_string(),
        name: "staff-only".to_string(),
        description: None,
        icon: None,
        last_message_id: None,
        default_permissions,
        role_permissions,
        member_permissions: HashMap::new(),
        nsfw: false,
        voice: None,
        slowmode: None,
        announcement: false,
        permissions_synced: false,
        parent: None,
        thread: None,
        forum: None,
        ticket: None,
        default_auto_archive_minutes: None,
    }
}

fn staff_can_view() -> HashMap<String, OverrideField> {
    HashMap::from([(STAFF.to_string(), OverrideField { a: view(), d: 0 })])
}

async fn db() -> Database {
    DatabaseInfo::Reference.connect().await.expect("reference db")
}

async fn state(user_id: &str, server: &Server, roles: &[&str]) -> State {
    let user = User {
        id: user_id.to_string(),
        username: user_id.to_string(),
        ..Default::default()
    };

    let mut state = State::from(user, "session".to_string(), NonZeroUsize::new(16).unwrap());
    state.state = SubscriptionStateChange::None;
    state.cache.servers.insert(SERVER.to_string(), server.clone());
    state.cache.members.insert(
        SERVER.to_string(),
        Member {
            id: MemberCompositeKey {
                server: SERVER.to_string(),
                user: user_id.to_string(),
            },
            roles: roles.iter().map(|r| r.to_string()).collect(),
            ..Default::default()
        },
    );
    state.insert_subscription(SERVER.to_string()).await;
    state
}

/// Put a channel the user can already see into its state, as Ready would.
async fn follow(state: &mut State, channel: &Channel) {
    state
        .cache
        .channels
        .insert(CHANNEL.to_string(), channel.clone());
    state.insert_subscription(CHANNEL.to_string()).await;
}

async fn subscribed(state: &State, topic: &str) -> bool {
    state.subscribed.read().await.contains(topic)
}

fn permissions_update(data: PartialChannel) -> EventV1 {
    EventV1::ChannelUpdate {
        id: CHANNEL.to_string(),
        data: data.into(),
        clear: vec![],
    }
}

// ChannelCreate

#[tokio::test]
async fn hidden_channel_create_is_dropped_for_member() {
    let db = db().await;
    let server = server(true);
    let mut state = state("member", &server, &[]).await;
    let mut event = EventV1::ChannelCreate(channel(staff_can_view(), None).into());

    assert!(!state.handle_incoming_event_v1(&db, &mut event, SERVER).await);
    assert!(!subscribed(&state, CHANNEL).await);
    assert!(!state.cache.channels.contains_key(CHANNEL));
}

#[tokio::test]
async fn hidden_channel_create_reaches_role_with_access() {
    let db = db().await;
    let server = server(true);
    let mut state = state("staff-member", &server, &[STAFF]).await;
    let mut event = EventV1::ChannelCreate(channel(staff_can_view(), None).into());

    assert!(state.handle_incoming_event_v1(&db, &mut event, SERVER).await);
    assert!(subscribed(&state, CHANNEL).await);
}

#[tokio::test]
async fn hidden_channel_create_reaches_owner() {
    let db = db().await;
    let server = server(true);
    let mut state = state(OWNER, &server, &[]).await;
    let mut event = EventV1::ChannelCreate(channel(HashMap::new(), None).into());

    assert!(state.handle_incoming_event_v1(&db, &mut event, SERVER).await);
    assert!(subscribed(&state, CHANNEL).await);
}

#[tokio::test]
async fn public_channel_create_reaches_member() {
    let db = db().await;
    let server = server(false);
    let mut state = state("member", &server, &[]).await;
    let mut event = EventV1::ChannelCreate(channel(HashMap::new(), None).into());

    assert!(state.handle_incoming_event_v1(&db, &mut event, SERVER).await);
    assert!(subscribed(&state, CHANNEL).await);
}

#[tokio::test]
async fn channel_denied_to_everyone_is_dropped_for_member() {
    let db = db().await;
    let server = server(false);
    let mut state = state("member", &server, &[]).await;
    let deny = Some(OverrideField { a: 0, d: view() });
    let mut event = EventV1::ChannelCreate(channel(HashMap::new(), deny).into());

    assert!(!state.handle_incoming_event_v1(&db, &mut event, SERVER).await);
    assert!(!subscribed(&state, CHANNEL).await);
}

#[tokio::test]
async fn group_create_is_unchanged() {
    let db = db().await;
    let server = server(true);
    let mut state = state("member", &server, &[]).await;
    let group = Channel::Group {
        id: "group".to_string(),
        name: "Group".to_string(),
        owner: "member".to_string(),
        description: None,
        recipients: vec!["member".to_string(), "friend".to_string()],
        icon: None,
        last_message_id: None,
        permissions: None,
        nsfw: false,
    };
    let mut event = EventV1::ChannelCreate(group.into());

    assert!(state.handle_incoming_event_v1(&db, &mut event, "member!").await);
    assert!(subscribed(&state, "group").await);
}

// ChannelUpdate after a permission change

#[tokio::test]
async fn grant_on_server_topic_opens_channel_for_role() {
    let db = db().await;
    db.insert_channel(&channel(staff_can_view(), None))
        .await
        .unwrap();
    let server = server(true);
    let mut state = state("staff-member", &server, &[STAFF]).await;
    let mut event = permissions_update(PartialChannel {
        role_permissions: Some(staff_can_view()),
        ..Default::default()
    });

    assert!(state.handle_incoming_event_v1(&db, &mut event, SERVER).await);
    assert!(matches!(event, EventV1::ChannelCreate(_)));
    assert!(subscribed(&state, CHANNEL).await);
}

#[tokio::test]
async fn grant_on_server_topic_is_dropped_for_others() {
    let db = db().await;
    db.insert_channel(&channel(staff_can_view(), None))
        .await
        .unwrap();
    let server = server(true);
    let mut state = state("member", &server, &[]).await;
    let mut event = permissions_update(PartialChannel {
        role_permissions: Some(staff_can_view()),
        ..Default::default()
    });

    assert!(!state.handle_incoming_event_v1(&db, &mut event, SERVER).await);
    assert!(!subscribed(&state, CHANNEL).await);
    assert!(!state.cache.channels.contains_key(CHANNEL));
}

#[tokio::test]
async fn update_reaches_viewer_once() {
    let db = db().await;
    let server = server(false);
    let mut state = state("member", &server, &[]).await;
    follow(&mut state, &channel(HashMap::new(), None)).await;
    let change = PartialChannel {
        role_permissions: Some(staff_can_view()),
        ..Default::default()
    };

    // The server topic copy is only for members without access.
    let mut event = permissions_update(change.clone());
    assert!(!state.handle_incoming_event_v1(&db, &mut event, SERVER).await);

    let mut event = permissions_update(change);
    assert!(state.handle_incoming_event_v1(&db, &mut event, CHANNEL).await);
    assert!(matches!(event, EventV1::ChannelUpdate { .. }));
    assert!(subscribed(&state, CHANNEL).await);
}

#[tokio::test]
async fn revoke_removes_channel_from_member() {
    let db = db().await;
    let server = server(false);
    let mut state = state("member", &server, &[]).await;
    follow(&mut state, &channel(HashMap::new(), None)).await;
    let change = PartialChannel {
        default_permissions: Some(OverrideField { a: 0, d: view() }),
        ..Default::default()
    };

    let mut event = permissions_update(change.clone());
    assert!(state.handle_incoming_event_v1(&db, &mut event, CHANNEL).await);
    assert!(matches!(event, EventV1::ChannelDelete { .. }));
    assert!(!subscribed(&state, CHANNEL).await);

    // The other copy of the same change says nothing more.
    let mut event = permissions_update(change);
    assert!(!state.handle_incoming_event_v1(&db, &mut event, SERVER).await);
}

#[tokio::test]
async fn revoke_on_server_topic_first_removes_channel_too() {
    let db = db().await;
    let server = server(false);
    let mut state = state("member", &server, &[]).await;
    follow(&mut state, &channel(HashMap::new(), None)).await;
    let change = PartialChannel {
        default_permissions: Some(OverrideField { a: 0, d: view() }),
        ..Default::default()
    };

    let mut event = permissions_update(change.clone());
    assert!(state.handle_incoming_event_v1(&db, &mut event, SERVER).await);
    assert!(matches!(event, EventV1::ChannelDelete { .. }));
    assert!(!subscribed(&state, CHANNEL).await);

    let mut event = permissions_update(change);
    assert!(!state.handle_incoming_event_v1(&db, &mut event, CHANNEL).await);
}

// Roles created after Ready

#[tokio::test]
async fn new_role_keeps_channel_after_everyone_is_denied() {
    let db = db().await;
    let server = server(false);
    let mut state = state("member", &server, &[]).await;
    follow(&mut state, &channel(HashMap::new(), None)).await;
    let ticket = "ticket";

    // Role::create announces the whole role.
    let role = Role {
        id: ticket.to_string(),
        name: "Ticket".to_string(),
        permissions: OverrideField { a: 0, d: 0 },
        colour: None,
        hoist: false,
        rank: 2,
        icon: None,
        owner: None,
        name_style: None,
    };
    let mut event = EventV1::ServerRoleUpdate {
        id: SERVER.to_string(),
        role_id: ticket.to_string(),
        data: role.into_optional().into(),
        clear: vec![],
    };
    assert!(state.handle_incoming_event_v1(&db, &mut event, SERVER).await);
    assert!(state.cache.servers[SERVER].roles.contains_key(ticket));

    let mut event = permissions_update(PartialChannel {
        role_permissions: Some(HashMap::from([(
            ticket.to_string(),
            OverrideField { a: view(), d: 0 },
        )])),
        ..Default::default()
    });
    assert!(state.handle_incoming_event_v1(&db, &mut event, CHANNEL).await);
    assert!(matches!(event, EventV1::ChannelUpdate { .. }));

    let mut event = EventV1::ServerMemberUpdate {
        id: v0::MemberCompositeKey {
            server: SERVER.to_string(),
            user: "member".to_string(),
        },
        data: v0::PartialMember {
            roles: Some(vec![ticket.to_string()]),
            ..Default::default()
        },
        clear: vec![],
    };
    assert!(state.handle_incoming_event_v1(&db, &mut event, SERVER).await);
    assert!(subscribed(&state, CHANNEL).await);

    let mut event = permissions_update(PartialChannel {
        default_permissions: Some(OverrideField { a: 0, d: view() }),
        ..Default::default()
    });
    assert!(state.handle_incoming_event_v1(&db, &mut event, CHANNEL).await);
    assert!(matches!(event, EventV1::ChannelUpdate { .. }));
    assert!(subscribed(&state, CHANNEL).await);
    assert!(state.cache.channels.contains_key(CHANNEL));
}

#[tokio::test]
async fn reopened_channel_can_be_closed_again() {
    let db = db().await;
    let open = OverrideField { a: view(), d: 0 };
    let closed = OverrideField { a: 0, d: view() };
    // the database already holds the opened channel when the event arrives
    db.insert_channel(&channel(HashMap::new(), Some(open.clone())))
        .await
        .unwrap();
    let server = server(false);
    let mut state = state("member", &server, &[]).await;

    let mut event = permissions_update(PartialChannel {
        default_permissions: Some(open.clone()),
        ..Default::default()
    });
    assert!(state.handle_incoming_event_v1(&db, &mut event, SERVER).await);
    assert!(matches!(event, EventV1::ChannelCreate(_)));

    // the channel topic copy of the same change, once subscribed
    let mut event = permissions_update(PartialChannel {
        default_permissions: Some(open),
        ..Default::default()
    });
    assert!(state.handle_incoming_event_v1(&db, &mut event, CHANNEL).await);
    assert!(matches!(event, EventV1::ChannelUpdate { .. }));

    let mut event = permissions_update(PartialChannel {
        default_permissions: Some(closed),
        ..Default::default()
    });
    assert!(state.handle_incoming_event_v1(&db, &mut event, SERVER).await);
    assert!(matches!(event, EventV1::ChannelDelete { .. }));
}

// Age safety: mature channels only reach declared adults

fn mature_channel() -> Channel {
    let mut channel = channel(HashMap::new(), None);
    if let Channel::TextChannel { nsfw, .. } = &mut channel {
        *nsfw = true;
    }
    channel
}

#[tokio::test]
async fn mature_channel_is_not_followed_by_minor() {
    let server = server(false);
    let mut state = state("teen", &server, &[]).await;
    state.cache.mature_allowed = false;
    follow(&mut state, &mature_channel()).await;
    assert!(!subscribed(&state, CHANNEL).await);
    // the Server itself is still followed (names, members, no messages)
    assert!(subscribed(&state, SERVER).await);
}

#[tokio::test]
async fn mature_channel_is_followed_by_declared_adult() {
    let server = server(false);
    let mut state = state("adult", &server, &[]).await;
    state.cache.mature_allowed = true;
    follow(&mut state, &mature_channel()).await;
    assert!(subscribed(&state, CHANNEL).await);
}

#[tokio::test]
async fn channels_of_mature_server_are_not_followed_by_minor() {
    let mut server = server(false);
    server.nsfw = true;
    let mut state = state("teen", &server, &[]).await;
    state.cache.mature_allowed = false;
    follow(&mut state, &channel(HashMap::new(), None)).await;
    assert!(!subscribed(&state, CHANNEL).await);
}

#[tokio::test]
async fn lowering_the_age_drops_mature_channels_at_once() {
    let db = db().await;
    let server = server(false);
    let mut state = state("adult", &server, &[]).await;
    state.cache.mature_allowed = true;
    follow(&mut state, &mature_channel()).await;
    assert!(subscribed(&state, CHANNEL).await);

    let mut event = EventV1::AccountAgeUpdate {
        band: v0::AgeBand::Teen,
    };
    assert!(state.handle_incoming_event_v1(&db, &mut event, "adult!").await);
    assert!(!state.cache.mature_allowed);
    assert!(!subscribed(&state, CHANNEL).await);
}

#[tokio::test]
async fn marking_a_channel_mature_drops_it_for_minor() {
    let db = db().await;
    let server = server(false);
    let mut state = state("teen", &server, &[]).await;
    state.cache.mature_allowed = false;
    follow(&mut state, &channel(HashMap::new(), None)).await;
    assert!(subscribed(&state, CHANNEL).await);

    let mut event = permissions_update(PartialChannel {
        nsfw: Some(true),
        ..Default::default()
    });
    state.handle_incoming_event_v1(&db, &mut event, CHANNEL).await;
    assert!(!subscribed(&state, CHANNEL).await);
}

#[tokio::test]
async fn mature_message_is_dropped_for_minor() {
    let db = db().await;
    let server = server(false);
    let mut state = state("teen", &server, &[]).await;
    state.cache.mature_allowed = false;
    state
        .cache
        .channels
        .insert(CHANNEL.to_string(), mature_channel());

    let message: v0::Message = serde_json::from_value(serde_json::json!({
        "_id": "message",
        "channel": CHANNEL,
        "author": OWNER,
    }))
    .expect("valid message");
    let mut event = EventV1::Message(message);
    assert!(!state.handle_incoming_event_v1(&db, &mut event, CHANNEL).await);
}

// Gateway intents (bot security hardening, task 1)

const BOT: &str = "bot";
const DM: &str = "dm";

/// A bot in the server, with the given intents, that can see the channel
async fn bot_state(intents: u64) -> State {
    let server = server(false);
    let mut state = state(BOT, &server, &[]).await;
    state.cache.is_bot = true;
    state.cache.intents = intents;
    follow(&mut state, &channel(HashMap::new(), None)).await;
    state.cache.channels.insert(
        DM.to_string(),
        Channel::DirectMessage {
            id: DM.to_string(),
            active: true,
            recipients: vec![BOT.to_string(), OWNER.to_string()],
            last_message_id: None,
            started_by: vec![],
            stopped_by: vec![],
            request_for: None,
            request_spam: false,
        },
    );
    state
}

fn message(channel: &str, author: &str, mentions: &[&str]) -> EventV1 {
    EventV1::Message(
        serde_json::from_value(serde_json::json!({
            "_id": "message",
            "channel": channel,
            "author": author,
            "content": "secret plans",
            "embeds": [{ "type": "Text", "title": "card" }],
            "mentions": mentions,
        }))
        .expect("valid message"),
    )
}

/// What the bot receives of a message, or None when it was dropped
async fn deliver(state: &mut State, mut event: EventV1) -> Option<v0::Message> {
    let db = db().await;
    let topic = match &event {
        EventV1::Message(m) => m.channel.clone(),
        _ => CHANNEL.to_string(),
    };
    if !state.handle_incoming_event_v1(&db, &mut event, &topic).await {
        return None;
    }
    match event {
        EventV1::Message(m) => Some(m),
        _ => None,
    }
}

use v0::GatewayIntents as I;

#[tokio::test]
async fn without_message_content_a_bot_gets_no_text() {
    let mut state = bot_state(I::DEFAULT).await;
    let got = deliver(&mut state, message(CHANNEL, OWNER, &[])).await.expect("delivered");
    assert_eq!(got.content.as_deref(), Some(""));
    assert!(got.embeds.is_none());
    // who wrote it, and where, are still there
    assert_eq!(got.author, OWNER);
}

#[tokio::test]
async fn without_message_content_mentions_dms_and_own_messages_are_whole() {
    let mut state = bot_state(I::DEFAULT).await;
    let mentioned = deliver(&mut state, message(CHANNEL, OWNER, &[BOT])).await.unwrap();
    assert_eq!(mentioned.content.as_deref(), Some("secret plans"));
    let direct = deliver(&mut state, message(DM, OWNER, &[])).await.unwrap();
    assert_eq!(direct.content.as_deref(), Some("secret plans"));
    let own = deliver(&mut state, message(CHANNEL, BOT, &[])).await.unwrap();
    assert_eq!(own.content.as_deref(), Some("secret plans"));
    assert!(own.embeds.is_some());
}

#[tokio::test]
async fn with_message_content_a_bot_gets_everything() {
    let mut state = bot_state(I::DEFAULT | I::MESSAGE_CONTENT).await;
    let got = deliver(&mut state, message(CHANNEL, OWNER, &[])).await.unwrap();
    assert_eq!(got.content.as_deref(), Some("secret plans"));
}

#[tokio::test]
async fn people_always_get_message_content() {
    let server = server(false);
    let mut state = state("person", &server, &[]).await;
    follow(&mut state, &channel(HashMap::new(), None)).await;
    let got = deliver(&mut state, message(CHANNEL, OWNER, &[])).await.unwrap();
    assert_eq!(got.content.as_deref(), Some("secret plans"));
}

#[tokio::test]
async fn without_server_messages_server_channel_messages_are_dropped() {
    let mut state = bot_state(I::DIRECT_MESSAGES | I::MESSAGE_CONTENT).await;
    assert!(deliver(&mut state, message(CHANNEL, OWNER, &[])).await.is_none());
    assert!(deliver(&mut state, message(DM, OWNER, &[])).await.is_some());
}

fn member_join(user: &str) -> EventV1 {
    #[allow(deprecated)]
    EventV1::ServerMemberJoin {
        id: SERVER.to_string(),
        user: user.to_string(),
        member: serde_json::from_value(serde_json::json!({
            "_id": { "server": SERVER, "user": user },
            "joined_at": "2026-11-02T00:00:00Z"
        }))
        .expect("valid member"),
    }
}

#[tokio::test]
async fn without_server_members_a_bot_gets_no_member_join() {
    let db = db().await;
    let mut state = bot_state(I::DEFAULT).await;
    let mut event = member_join("someone");
    assert!(!state.handle_incoming_event_v1(&db, &mut event, SERVER).await);
    // with the intent it does
    state.cache.intents = I::DEFAULT | I::SERVER_MEMBERS;
    let mut event = member_join("someone");
    assert!(state.handle_incoming_event_v1(&db, &mut event, SERVER).await);
}

#[tokio::test]
async fn without_presence_a_bot_gets_no_online_changes() {
    let db = db().await;
    let mut state = bot_state(I::DEFAULT).await;
    let mut online = EventV1::UserUpdate {
        id: OWNER.to_string(),
        data: v0::PartialUser {
            online: Some(true),
            ..Default::default()
        },
        clear: vec![],
        event_id: None,
    };
    assert!(!state.handle_incoming_event_v1(&db, &mut online, SERVER).await);
    // other changes still arrive, without the presence part
    let mut renamed = EventV1::UserUpdate {
        id: OWNER.to_string(),
        data: v0::PartialUser {
            online: Some(true),
            display_name: Some("New name".to_string()),
            ..Default::default()
        },
        clear: vec![],
        event_id: None,
    };
    // (on the user's own topic: a name change through a server needs the
    // member intent, see a_bot_without_the_member_intent_gets_no_appearance_from_a_server_topic)
    assert!(state.handle_incoming_event_v1(&db, &mut renamed, OWNER).await);
    if let EventV1::UserUpdate { data, .. } = renamed {
        assert_eq!(data.online, None);
        assert_eq!(data.display_name.as_deref(), Some("New name"));
    }
}

// Gateway intents: what each one really covers (stream bots-parity)

fn server_update() -> EventV1 {
    EventV1::ServerUpdate {
        id: SERVER.to_string(),
        data: v0::PartialServer {
            name: Some("Renamed".to_string()),
            ..Default::default()
        },
        clear: vec![],
    }
}

#[tokio::test]
async fn without_servers_a_bot_gets_no_server_events_but_keeps_its_state() {
    let db = db().await;
    let mut state = bot_state(I::DEFAULT & !I::SERVERS).await;

    let mut event = server_update();
    assert!(!state.handle_incoming_event_v1(&db, &mut event, SERVER).await);
    // permission checks later on need the current server
    assert_eq!(state.cache.servers[SERVER].name, "Renamed");

    for mut event in [
        EventV1::EmojiDelete { id: "emoji".to_string() },
        EventV1::ServerRoleDelete { id: SERVER.to_string(), role_id: STAFF.to_string() },
        EventV1::WebhookDelete { id: "hook".to_string(), channel_id: CHANNEL.to_string() },
    ] {
        assert!(!state.handle_incoming_event_v1(&db, &mut event, SERVER).await);
    }

    // with the intent they arrive
    state.cache.intents = I::DEFAULT;
    let mut event = server_update();
    assert!(state.handle_incoming_event_v1(&db, &mut event, SERVER).await);
}

#[tokio::test]
async fn without_servers_a_lost_channel_stays_quiet_and_is_forgotten() {
    let db = db().await;
    let mut state = bot_state(I::DEFAULT & !I::SERVERS).await;
    let mut event = EventV1::ChannelDelete { id: CHANNEL.to_string() };
    assert!(!state.handle_incoming_event_v1(&db, &mut event, CHANNEL).await);
    assert!(!state.cache.channels.contains_key(CHANNEL));
    assert!(!subscribed(&state, CHANNEL).await);
}

#[tokio::test]
async fn people_get_server_events_whatever_the_intents_say() {
    let db = db().await;
    let server = server(false);
    let mut state = state("person", &server, &[]).await;
    state.cache.intents = 0;
    let mut event = server_update();
    assert!(state.handle_incoming_event_v1(&db, &mut event, SERVER).await);
}

fn message_with_user(online: bool) -> EventV1 {
    EventV1::Message(
        serde_json::from_value(serde_json::json!({
            "_id": "message",
            "channel": CHANNEL,
            "author": OWNER,
            "user": {
                "_id": OWNER,
                "username": "owner",
                "discriminator": "0001",
                "relationship": "None",
                "online": online,
                "status": { "text": "at the dentist", "presence": "Busy" },
            },
        }))
        .expect("valid message"),
    )
}

#[tokio::test]
async fn without_presence_the_author_of_a_message_is_not_shown_online() {
    let mut state = bot_state(I::DEFAULT).await;
    let got = deliver(&mut state, message_with_user(true)).await.unwrap();
    let author = got.user.expect("author stays");
    assert!(!author.online);
    assert!(author.status.is_none());

    state.cache.intents = I::DEFAULT | I::PRESENCE;
    let got = deliver(&mut state, message_with_user(true)).await.unwrap();
    let author = got.user.unwrap();
    assert!(author.online);
    assert!(author.status.is_some());
}

#[tokio::test]
async fn without_voice_states_a_bot_gets_no_call_updates() {
    let db = db().await;
    let mut state = bot_state(I::DEFAULT & !I::VOICE_STATES).await;
    let mut event = EventV1::VoiceCallUpdate {
        initiator_id: OWNER.to_string(),
        channel_id: CHANNEL.to_string(),
        started_at: None,
        ended: false,
    };
    assert!(!state.handle_incoming_event_v1(&db, &mut event, CHANNEL).await);
}

#[tokio::test]
async fn without_message_content_an_edit_of_a_mention_stays_readable() {
    let db = db().await;
    let mut state = bot_state(I::DEFAULT).await;

    let stored = |id: &str, mentions: Vec<String>| -> revolt_database::Message {
        serde_json::from_value(serde_json::json!({
            "_id": id,
            "channel": CHANNEL,
            "author": OWNER,
            "mentions": mentions,
        }))
        .expect("valid message")
    };
    db.insert_message(&stored("mentions-bot", vec![BOT.to_string()])).await.unwrap();
    db.insert_message(&stored("other", vec![])).await.unwrap();

    let edit = |id: &str| EventV1::MessageUpdate {
        id: id.to_string(),
        channel: CHANNEL.to_string(),
        data: v0::PartialMessage {
            content: Some("edited".to_string()),
            ..Default::default()
        },
        clear: vec![],
    };

    let mut event = edit("mentions-bot");
    assert!(state.handle_incoming_event_v1(&db, &mut event, CHANNEL).await);
    let EventV1::MessageUpdate { data, .. } = event else { panic!() };
    assert_eq!(data.content.as_deref(), Some("edited"));

    let mut event = edit("other");
    assert!(state.handle_incoming_event_v1(&db, &mut event, CHANNEL).await);
    let EventV1::MessageUpdate { data, .. } = event else { panic!() };
    assert_eq!(data.content.as_deref(), Some(""));
}

fn ready(channels: Vec<Channel>) -> EventV1 {
    let member = |user: &str| Member {
        id: MemberCompositeKey { server: SERVER.to_string(), user: user.to_string() },
        ..Default::default()
    };
    let user: v0::User = serde_json::from_value(serde_json::json!({
        "_id": OWNER,
        "username": "owner",
        "discriminator": "0001",
        "relationship": "None",
        "online": true,
        "status": { "text": "away", "presence": "Idle" },
    }))
    .unwrap();
    EventV1::Ready {
        users: Some(vec![user]),
        servers: Some(vec![]),
        channels: Some(channels.into_iter().map(Into::into).collect()),
        members: Some(vec![member(BOT).into(), member(OWNER).into()]),
        emojis: Some(vec![]),
        voice_states: Some(vec![]),
        user_settings: None,
        channel_unreads: None,
        policy_changes: None,
        session_id: None,
    }
}

#[tokio::test]
async fn ready_carries_only_what_the_intents_cover() {
    let state = bot_state(I::INTERACTIONS).await;
    let dm = state.cache.channels[DM].clone();
    let text = channel(HashMap::new(), None);

    let mut event = ready(vec![dm, text]);
    state.limit_ready(&mut event);
    let EventV1::Ready { users, servers, channels, members, emojis, voice_states, .. } = event
    else {
        panic!()
    };
    assert!(servers.is_none() && emojis.is_none() && voice_states.is_none());
    let channels = channels.unwrap();
    assert_eq!(channels.len(), 1, "the DM stays, the server channel goes");
    assert_eq!(channels[0].id(), DM);
    let members = members.unwrap();
    assert_eq!(members.len(), 1);
    assert_eq!(members[0].id.user, BOT);
    let user = &users.unwrap()[0];
    assert!(!user.online && user.status.is_none());
}

#[tokio::test]
async fn ready_is_whole_with_every_intent_and_for_people() {
    let mut state = bot_state(I::ALL).await;
    let text = channel(HashMap::new(), None);
    let mut event = ready(vec![text.clone()]);
    state.limit_ready(&mut event);
    let EventV1::Ready { users, servers, members, .. } = event else { panic!() };
    assert!(servers.is_some());
    assert_eq!(members.unwrap().len(), 2);
    assert!(users.unwrap()[0].online);

    state.cache.is_bot = false;
    state.cache.intents = 0;
    let mut event = ready(vec![text]);
    state.limit_ready(&mut event);
    let EventV1::Ready { servers, members, .. } = event else { panic!() };
    assert!(servers.is_some());
    assert_eq!(members.unwrap().len(), 2);
}

#[tokio::test]
async fn without_presence_the_people_in_an_interaction_are_not_shown_online() {
    let db = db().await;
    let person = serde_json::json!({
        "_id": OWNER,
        "username": "owner",
        "discriminator": "0001",
        "relationship": "None",
        "online": true,
        "status": { "text": "away" },
    });
    let interaction = serde_json::json!({
        "_id": "interaction",
        "version": 1,
        "application_id": BOT,
        "type": "Command",
        "user": person,
        "channel_id": CHANNEL,
        "user_permissions": 0,
        "app_permissions": 0,
        "command": {
            "id": "command",
            "name": "who",
            "type": "ChatInput",
            "version": "1",
            "options": [],
            "resolved": { "users": { OWNER: person } },
        },
        "respond_by": "2026-11-04T00:00:00Z",
        "expires_at": "2026-11-04T00:00:00Z",
    });
    let mut event = EventV1::InteractionCreate {
        interaction: serde_json::from_value(interaction).expect("valid interaction"),
    };
    let mut state = bot_state(I::DEFAULT).await;
    assert!(state.handle_incoming_event_v1(&db, &mut event, SERVER).await);
    let EventV1::InteractionCreate { interaction } = event else { panic!() };
    assert!(!interaction.user.online && interaction.user.status.is_none());
    let resolved = interaction.command.unwrap().resolved.unwrap();
    assert!(!resolved.users[OWNER].online);
}

/// A user select and a form carry people too
#[tokio::test]
async fn without_presence_people_picked_in_selects_and_forms_are_not_shown_online() {
    let db = db().await;
    let person = serde_json::json!({
        "_id": OWNER,
        "username": "owner",
        "discriminator": "0001",
        "relationship": "None",
        "online": true,
        "status": { "text": "away" },
    });
    let base = serde_json::json!({
        "_id": "interaction",
        "version": 1,
        "application_id": BOT,
        "type": "Component",
        "user": person,
        "channel_id": CHANNEL,
        "user_permissions": 0,
        "app_permissions": 0,
        "respond_by": "2026-11-04T00:00:00Z",
        "expires_at": "2026-11-04T00:00:00Z",
    });
    let picked = serde_json::json!({ "users": { OWNER: person } });

    let mut select = base.clone();
    select["component"] = serde_json::json!({
        "custom_id": "who",
        "component_type": "UserSelect",
        "values": [OWNER],
        "resolved": picked,
    });
    let mut form = base;
    form["type"] = serde_json::json!("ModalSubmit");
    form["modal"] = serde_json::json!({
        "custom_id": "form",
        "fields": [],
        "resolved": picked,
    });

    let mut state = bot_state(I::DEFAULT).await;
    for interaction in [select, form] {
        let mut event = EventV1::InteractionCreate {
            interaction: serde_json::from_value(interaction).expect("valid interaction"),
        };
        assert!(state.handle_incoming_event_v1(&db, &mut event, SERVER).await);
        let EventV1::InteractionCreate { interaction } = event else { panic!() };
        let resolved = interaction
            .component
            .and_then(|data| data.resolved)
            .or(interaction.modal.and_then(|data| data.resolved))
            .expect("people were picked");
        assert!(!resolved.users[OWNER].online);
        assert!(resolved.users[OWNER].status.is_none());
    }
}

// (d) only server channels belong to the Servers intent

#[tokio::test]
async fn without_servers_dm_and_group_channels_still_arrive() {
    let db = db().await;
    let mut state = bot_state(I::DEFAULT & !I::SERVERS).await;

    let mut update = EventV1::ChannelUpdate {
        id: DM.to_string(),
        data: v0::PartialChannel {
            active: Some(true),
            ..Default::default()
        },
        clear: vec![],
    };
    assert!(state.handle_incoming_event_v1(&db, &mut update, DM).await);

    let mut joined = EventV1::ChannelGroupJoin {
        id: DM.to_string(),
        user: OWNER.to_string(),
    };
    assert!(state.handle_incoming_event_v1(&db, &mut joined, DM).await);

    let group: v0::Channel = serde_json::from_value(serde_json::json!({
        "channel_type": "Group",
        "_id": "group",
        "name": "friends",
        "owner": OWNER,
        "recipients": [BOT, OWNER],
    }))
    .expect("valid group");
    let mut created = EventV1::ChannelCreate(group);
    assert!(state.handle_incoming_event_v1(&db, &mut created, "bot!").await);

    let mut deleted = EventV1::ChannelDelete { id: DM.to_string() };
    assert!(state.handle_incoming_event_v1(&db, &mut deleted, DM).await);
}

// (e) voice participants are the Voice States intent's

#[tokio::test]
async fn without_voice_states_ready_looks_up_no_voice_participants() {
    let fields = revolt_database::events::client::ReadyPayloadFields::default();
    let state = bot_state(I::DEFAULT & !I::VOICE_STATES).await;
    assert!(!state.wants_voice_states(&fields));
    let state = bot_state(I::DEFAULT).await;
    assert!(state.wants_voice_states(&fields));
}

fn webhook_event(channel: &str) -> EventV1 {
    EventV1::WebhookCreate(
        serde_json::from_value(serde_json::json!({
            "id": "W", "name": "Deploys", "creator_id": OWNER, "channel_id": channel, "permissions": 0
        }))
        .unwrap(),
    )
}

async fn webhook_events(state: &mut State, db: &Database, channel: &str) -> [bool; 3] {
    let events = [
        webhook_event(channel),
        EventV1::WebhookUpdate {
            id: "W".to_string(),
            channel_id: channel.to_string(),
            data: Default::default(),
            remove: vec![],
        },
        EventV1::WebhookDelete {
            id: "W".to_string(),
            channel_id: channel.to_string(),
        },
    ];
    let mut seen = [false; 3];
    for (index, mut event) in events.into_iter().enumerate() {
        seen[index] = state.handle_incoming_event_v1(db, &mut event, channel).await;
    }
    seen
}

#[tokio::test]
async fn webhook_events_are_for_managers_only() {
    let db = db().await;
    let server = server(false);
    let everyone_sees = channel(HashMap::new(), None);
    db.insert_channel(&everyone_sees).await.unwrap();

    // reads the channel, does not manage it
    let mut reader = state("reader", &server, &[]).await;
    follow(&mut reader, &everyone_sees).await;
    assert_eq!(webhook_events(&mut reader, &db, CHANNEL).await, [false; 3]);

    let mut owner = state(OWNER, &server, &[]).await;
    follow(&mut owner, &everyone_sees).await;
    assert_eq!(webhook_events(&mut owner, &db, CHANNEL).await, [true; 3]);
}

// Resume: a kept event is sent again only if the session may still see it

fn message_in(channel: &str) -> EventV1 {
    EventV1::Message(
        serde_json::from_value(serde_json::json!({
            "_id": "message",
            "channel": channel,
            "author": OWNER,
            "content": "for those who can see the channel",
        }))
        .expect("valid message"),
    )
}

#[tokio::test]
async fn a_kept_message_is_not_replayed_after_its_channel_was_hidden() {
    let db = db().await;
    let server = server(false);
    let mut state = state("member", &server, &[]).await;
    follow(&mut state, &channel(HashMap::new(), None)).await;

    // kept while the socket was down
    let kept = message_in(CHANNEL);
    assert!(state.may_replay(&db, &kept).await.is_some());

    // then, before the resume, @everyone loses the channel
    let mut removal = permissions_update(PartialChannel {
        default_permissions: Some(OverrideField { a: 0, d: view() }),
        ..Default::default()
    });
    assert!(state.handle_incoming_event_v1(&db, &mut removal, CHANNEL).await);
    assert!(matches!(removal, EventV1::ChannelDelete { .. }));

    assert!(
        state.may_replay(&db, &kept).await.is_none(),
        "the message must not be sent again"
    );
    let typing = EventV1::ChannelStartTyping {
        id: CHANNEL.to_string(),
        user: OWNER.to_string(),
    };
    assert!(state.may_replay(&db, &typing).await.is_none());
    // what takes the channel away is sent
    assert!(state.may_replay(&db, &removal).await.is_some());
}

#[tokio::test]
async fn kept_server_events_are_not_replayed_after_leaving() {
    let db = db().await;
    let server = server(false);
    let mut state = state("member", &server, &[]).await;
    follow(&mut state, &channel(HashMap::new(), None)).await;

    let update = EventV1::ServerUpdate {
        id: SERVER.to_string(),
        data: Default::default(),
        clear: vec![],
    };
    assert!(state.may_replay(&db, &update).await.is_some());

    let mut leave = EventV1::ServerMemberLeave {
        id: SERVER.to_string(),
        user: "member".to_string(),
        reason: v0::RemovalIntention::Kick,
    };
    assert!(state.handle_incoming_event_v1(&db, &mut leave, SERVER).await);

    assert!(state.may_replay(&db, &update).await.is_none());
    assert!(state.may_replay(&db, &message_in(CHANNEL)).await.is_none());
    assert!(state.may_replay(&db, &leave).await.is_some());
}

#[tokio::test]
async fn a_kept_bulk_event_keeps_only_what_is_still_visible() {
    let db = db().await;
    let server = server(false);
    let mut state = state("member", &server, &[]).await;
    follow(&mut state, &channel(HashMap::new(), None)).await;

    let bulk = EventV1::Bulk {
        v: vec![
            message_in(CHANNEL),
            message_in("elsewhere"),
            EventV1::ChannelDelete {
                id: "gone".to_string(),
            },
        ],
    };
    let kept = state.may_replay(&db, &bulk).await.expect("some of it");
    let EventV1::Bulk { v } = kept.as_ref() else { panic!() };
    assert_eq!(v.len(), 2);
    assert!(matches!(&v[0], EventV1::Message(m) if m.channel == CHANNEL));
    assert!(matches!(&v[1], EventV1::ChannelDelete { .. }));

    let nothing_left = EventV1::Bulk {
        v: vec![message_in("elsewhere")],
    };
    assert!(state.may_replay(&db, &nothing_left).await.is_none());
}

/// Review S3: what is about one channel follows that channel on a resume
#[tokio::test]
async fn kept_interaction_answers_and_voice_moves_follow_their_channel() {
    let db = db().await;
    let server = server(false);
    let mut state = state("member", &server, &[]).await;
    follow(&mut state, &channel(HashMap::new(), None)).await;

    let ephemeral: v0::EphemeralMessage = serde_json::from_value(serde_json::json!({
        "_id": "e", "interaction_id": "i", "author": "bot", "channel_id": CHANNEL,
        "embeds": [], "components": []
    }))
    .expect("valid ephemeral message");
    let state_update = |channel: &str| EventV1::InteractionStateUpdate {
        id: "i".to_string(),
        channel_id: channel.to_string(),
        state: serde_json::from_value(serde_json::json!("Deferred")).expect("a state"),
        message_id: None,
    };
    let kept = vec![
        EventV1::EphemeralMessageCreate { message: ephemeral.clone() },
        EventV1::EphemeralMessageUpdate { message: ephemeral },
        EventV1::EphemeralMessageDelete { id: "e".to_string(), channel_id: CHANNEL.to_string() },
        state_update(CHANNEL),
        EventV1::UserMoveVoiceChannel {
            node: "n".to_string(),
            from: "elsewhere".to_string(),
            to: CHANNEL.to_string(),
            token: "t".to_string(),
        },
    ];
    for event in &kept {
        assert!(state.may_replay(&db, event).await.is_some(), "{event:?}");
    }
    // a channel the session never followed is not replayed
    assert!(state.may_replay(&db, &state_update("elsewhere")).await.is_none());

    let mut removal = permissions_update(PartialChannel {
        default_permissions: Some(OverrideField { a: 0, d: view() }),
        ..Default::default()
    });
    assert!(state.handle_incoming_event_v1(&db, &mut removal, CHANNEL).await);
    for event in &kept {
        assert!(state.may_replay(&db, event).await.is_none(), "{event:?}");
    }
}

#[tokio::test]
async fn a_kept_voice_move_is_replayed_while_either_side_is_followed() {
    let db = db().await;
    let server = server(false);
    let mut state = state("member", &server, &[]).await;
    follow(&mut state, &channel(HashMap::new(), None)).await;
    let user_state: v0::UserVoiceState = serde_json::from_value(serde_json::json!({
        "id": "someone", "joined_at": "2026-11-09T00:00:00Z", "is_receiving": true, "is_publishing": false,
        "screensharing": false, "camera": false
    }))
    .expect("a voice state");
    let moved = |from: &str, to: &str| EventV1::VoiceChannelMove {
        user: "someone".to_string(),
        from: from.to_string(),
        to: to.to_string(),
        state: user_state.clone(),
    };
    assert!(state.may_replay(&db, &moved(CHANNEL, "elsewhere")).await.is_some());
    assert!(state.may_replay(&db, &moved("elsewhere", CHANNEL)).await.is_some());
    assert!(state.may_replay(&db, &moved("elsewhere", "other")).await.is_none());
}

#[tokio::test]
async fn a_kept_emoji_update_follows_its_server() {
    let db = db().await;
    let server = server(false);
    let mut state = state("member", &server, &[]).await;
    db.insert_emoji(&revolt_database::Emoji {
        id: "emoji".to_string(),
        parent: revolt_database::EmojiParent::Server {
            id: SERVER.to_string(),
        },
        creator_id: OWNER.to_string(),
        name: "wave".to_string(),
        animated: false,
        nsfw: false,
    })
    .await
    .unwrap();
    let update = EventV1::EmojiUpdate {
        id: "emoji".to_string(),
        data: serde_json::from_value(serde_json::json!({ "name": "hi" })).expect("a change"),
    };
    assert!(state.may_replay(&db, &update).await.is_some());

    let mut leave = EventV1::ServerMemberLeave {
        id: SERVER.to_string(),
        user: "member".to_string(),
        reason: v0::RemovalIntention::Leave,
    };
    assert!(state.handle_incoming_event_v1(&db, &mut leave, SERVER).await);
    assert!(state.may_replay(&db, &update).await.is_none());
}

// A channel made private, then reopened by a role change (owner report 2026-11-09)

/// The bulk the gateway forwards after a role change, as event type names
fn created_in(event: &EventV1) -> bool {
    match event {
        EventV1::ChannelCreate(_) => true,
        EventV1::Bulk { v } => v.iter().any(created_in),
        _ => false,
    }
}

fn member_roles(roles: &[&str]) -> EventV1 {
    EventV1::ServerMemberUpdate {
        id: v0::MemberCompositeKey {
            server: SERVER.to_string(),
            user: "member".to_string(),
        },
        data: v0::PartialMember {
            roles: Some(roles.iter().map(|r| r.to_string()).collect()),
            ..Default::default()
        },
        clear: vec![],
    }
}

/// Everyone sees the channel, then @everyone is denied: the member's
/// connection drops it, as it would never have got it on Ready.
async fn made_private(db: &Database, state: &mut State) {
    let deny = OverrideField { a: 0, d: view() };
    db.insert_channel(&channel(staff_can_view(), Some(deny.clone())))
        .await
        .unwrap();
    follow(state, &channel(staff_can_view(), None)).await;
    let mut event = permissions_update(PartialChannel {
        default_permissions: Some(deny),
        ..Default::default()
    });
    assert!(state.handle_incoming_event_v1(db, &mut event, CHANNEL).await);
    assert!(matches!(event, EventV1::ChannelDelete { .. }));
    assert!(!state.cache.channels.contains_key(CHANNEL));
}

#[tokio::test]
async fn private_channel_arrives_when_role_is_given() {
    let db = db().await;
    let server = server(false);
    let mut state = state("member", &server, &[]).await;
    made_private(&db, &mut state).await;

    let mut event = member_roles(&[STAFF]);
    assert!(state.handle_incoming_event_v1(&db, &mut event, SERVER).await);
    assert!(created_in(&event), "no ChannelCreate in {event:?}");
    assert!(subscribed(&state, CHANNEL).await);
}

#[tokio::test]
async fn private_channel_arrives_when_role_gains_view() {
    let db = db().await;
    let server = server(false);
    // this role's channel override is not there: it gets View server-wide
    let mut state = state("member", &server, &[STAFF]).await;
    let deny = OverrideField { a: 0, d: view() };
    db.insert_channel(&channel(HashMap::new(), Some(deny.clone())))
        .await
        .unwrap();
    follow(&mut state, &channel(HashMap::new(), None)).await;
    let mut event = permissions_update(PartialChannel {
        default_permissions: Some(deny),
        ..Default::default()
    });
    assert!(state.handle_incoming_event_v1(&db, &mut event, CHANNEL).await);
    assert!(matches!(event, EventV1::ChannelDelete { .. }));

    let mut event = EventV1::ServerRoleUpdate {
        id: SERVER.to_string(),
        role_id: STAFF.to_string(),
        data: v0::PartialRole {
            permissions: Some(OverrideField { a: view(), d: 0 }),
            ..Default::default()
        },
        clear: vec![],
    };
    assert!(state.handle_incoming_event_v1(&db, &mut event, SERVER).await);
    assert!(created_in(&event), "no ChannelCreate in {event:?}");
    assert!(subscribed(&state, CHANNEL).await);
}

#[tokio::test]
async fn private_channel_leaves_and_returns_with_the_role() {
    let db = db().await;
    let server = server(false);
    let mut state = state("member", &server, &[]).await;
    made_private(&db, &mut state).await;

    let mut event = member_roles(&[STAFF]);
    assert!(state.handle_incoming_event_v1(&db, &mut event, SERVER).await);
    assert!(created_in(&event));

    let mut event = member_roles(&[]);
    assert!(state.handle_incoming_event_v1(&db, &mut event, SERVER).await);
    assert!(!subscribed(&state, CHANNEL).await);
    assert!(!state.cache.channels.contains_key(CHANNEL));

    let mut event = member_roles(&[STAFF]);
    assert!(state.handle_incoming_event_v1(&db, &mut event, SERVER).await);
    assert!(created_in(&event), "no ChannelCreate in {event:?}");
}

// A custom status emoji in UserUpdate (status_emoji privacy)

/// An owner in SERVER whose status carries a custom emoji of SERVER
async fn status_with_server_emoji(db: &Database) -> (String, EventV1) {
    let owner = ulid::Ulid::new().to_string();
    db.insert_or_merge_member(&Member {
        id: MemberCompositeKey {
            server: SERVER.to_string(),
            user: owner.clone(),
        },
        ..Default::default()
    })
    .await
    .unwrap();
    let emoji = revolt_database::Emoji {
        id: ulid::Ulid::new().to_string(),
        parent: revolt_database::EmojiParent::Server {
            id: SERVER.to_string(),
        },
        creator_id: owner.clone(),
        name: "secret".to_string(),
        animated: false,
        nsfw: false,
    };
    db.insert_emoji(&emoji).await.unwrap();
    let event = EventV1::UserUpdate {
        id: owner.clone(),
        data: v0::PartialUser {
            status: Some(v0::UserStatus {
                text: Some("Hi".to_string()),
                emoji: Some(emoji.id.clone()),
                ..Default::default()
            }),
            ..Default::default()
        },
        clear: vec![],
        event_id: None,
    };
    (emoji.id, event)
}

fn emoji_of(event: &EventV1) -> Option<String> {
    match event {
        EventV1::UserUpdate { data, .. } => data.status.as_ref().and_then(|s| s.emoji.clone()),
        _ => panic!("not a UserUpdate"),
    }
}

#[tokio::test]
async fn a_member_of_the_emoji_server_gets_the_status_emoji() {
    let db = db().await;
    let (emoji, mut event) = status_with_server_emoji(&db).await;
    let mut state = state("insider", &server(false), &[]).await;
    assert!(state.handle_incoming_event_v1(&db, &mut event, SERVER).await);
    assert_eq!(emoji_of(&event), Some(emoji));
}

#[tokio::test]
async fn someone_outside_the_emoji_server_gets_the_status_without_it() {
    let db = db().await;
    let (_, mut event) = status_with_server_emoji(&db).await;
    let mut state = state("outsider", &server(false), &[]).await;
    // a friend of the owner, in none of the owner's servers
    state.cache.servers.clear();
    state.handle_incoming_event_v1(&db, &mut event, "owner-topic").await;
    assert_eq!(emoji_of(&event), None);
    match &event {
        EventV1::UserUpdate { data, .. } => {
            assert_eq!(data.status.as_ref().and_then(|s| s.text.as_deref()), Some("Hi"))
        }
        _ => unreachable!(),
    }
}

// Categories: a private one is not told to people outside it

/// "Team" denies View Channel to everyone and lets the staff role in;
/// "Open" has no permissions of its own
fn categories() -> Vec<v0::Category> {
    serde_json::from_value(serde_json::json!([
        {
            "id": "team",
            "title": "Team",
            "channels": [],
            "default_permissions": { "a": 0, "d": view() },
            "role_permissions": { STAFF: { "a": view(), "d": 0 } }
        },
        { "id": "open", "title": "Open", "channels": [] }
    ]))
    .expect("valid categories")
}

fn categories_update() -> EventV1 {
    EventV1::ServerUpdate {
        id: SERVER.to_string(),
        data: v0::PartialServer {
            categories: Some(categories()),
            ..Default::default()
        },
        clear: vec![],
    }
}

/// The category titles an event tells its receiver, wherever they sit in it
fn told(event: &EventV1) -> Option<Vec<String>> {
    match event {
        EventV1::ServerUpdate { data, .. } => data
            .categories
            .as_ref()
            .map(|list| list.iter().map(|c| c.title.clone()).collect()),
        EventV1::Bulk { v } => v.iter().find_map(told),
        _ => None,
    }
}

#[tokio::test]
async fn private_category_is_left_out_for_a_member() {
    let db = db().await;
    let mut state = state("member", &server(false), &[]).await;
    let mut event = categories_update();

    assert!(state.handle_incoming_event_v1(&db, &mut event, SERVER).await);
    assert_eq!(told(&event), Some(vec!["Open".to_string()]));
    // the connection itself keeps the whole list, to work permissions out
    assert_eq!(
        state.cache.servers[SERVER].categories.as_ref().map(Vec::len),
        Some(2)
    );
}

#[tokio::test]
async fn private_category_reaches_its_role_and_the_owner() {
    let db = db().await;
    for (user, roles) in [("staff-member", vec![STAFF]), (OWNER, vec![])] {
        let mut state = state(user, &server(false), &roles).await;
        let mut event = categories_update();

        assert!(state.handle_incoming_event_v1(&db, &mut event, SERVER).await);
        assert_eq!(
            told(&event),
            Some(vec!["Team".to_string(), "Open".to_string()]),
            "{user}"
        );
    }
}

#[tokio::test]
async fn being_given_the_role_shows_the_category_at_once() {
    let db = db().await;
    let mut state = state("member", &server(false), &[]).await;
    let mut event = categories_update();
    state.handle_incoming_event_v1(&db, &mut event, SERVER).await;

    let key = MemberCompositeKey {
        server: SERVER.to_string(),
        user: "member".to_string(),
    };
    let mut event = EventV1::ServerMemberUpdate {
        id: key.clone().into(),
        data: v0::PartialMember {
            roles: Some(vec![STAFF.to_string()]),
            ..Default::default()
        },
        clear: vec![],
    };
    assert!(state.handle_incoming_event_v1(&db, &mut event, SERVER).await);
    assert_eq!(
        told(&event),
        Some(vec!["Team".to_string(), "Open".to_string()])
    );

    // and losing it takes the category away again
    let mut event = EventV1::ServerMemberUpdate {
        id: key.into(),
        data: v0::PartialMember {
            roles: Some(vec![]),
            ..Default::default()
        },
        clear: vec![],
    };
    assert!(state.handle_incoming_event_v1(&db, &mut event, SERVER).await);
    assert_eq!(told(&event), Some(vec!["Open".to_string()]));
}

// Scheduled events limited to roles or invited people

/// A server with its owner, a guest and an outsider as members, in a
/// database the event code can read
async fn event_server() -> (Database, Server) {
    let db = db().await;
    let server = server(false);
    db.insert_server(&server).await.expect("server");
    for id in [OWNER, "guest", "outsider"] {
        let user = User {
            id: id.to_string(),
            username: id.to_string(),
            ..Default::default()
        };
        db.insert_user(&user).await.expect("user");
        db.insert_or_merge_member(&Member {
            id: MemberCompositeKey {
                server: SERVER.to_string(),
                user: id.to_string(),
            },
            ..Default::default()
        })
        .await
        .expect("member");
    }
    (db, server)
}

fn scheduled_event() -> revolt_database::ServerEvent {
    revolt_database::ServerEvent::new(
        SERVER,
        OWNER,
        "Private".to_string(),
        None,
        serde_json::from_value(serde_json::json!("2030-01-01T18:00:00Z")).expect("a time"),
        None,
        v0::ServerEventPlace::External {
            location: "Park".to_string(),
        },
        None,
    )
}

/// Whether a session listens on any of the topics an event is sent to
async fn hears(state: &State, audience: &revolt_database::EventAudience) -> bool {
    match audience {
        revolt_database::EventAudience::Nobody => false,
        revolt_database::EventAudience::Topic(topic) => subscribed(state, topic).await,
        revolt_database::EventAudience::People(people) => {
            for user in people {
                if subscribed(state, &format!("{user}!")).await {
                    return true;
                }
            }
            false
        }
    }
}

/// The two halves together: where the API sends an invited-only event, and
/// which sessions the gateway has listening there. The session of someone
/// who may not see the event listens on none of those topics.
#[tokio::test]
async fn an_invited_only_event_reaches_only_the_sessions_of_people_who_may_see_it() {
    let (db, server) = event_server().await;
    let mut event = scheduled_event();
    event.visibility = v0::ServerEventVisibility::Invited;
    event.invited = vec!["guest".to_string()];
    let audience = event.audience(&db).await;
    // person by person, never the topic every member listens on
    let revolt_database::EventAudience::People(people) = &audience else {
        panic!("sent to {audience:?}");
    };
    let mut sorted = people.clone();
    sorted.sort();
    assert_eq!(sorted, vec!["guest".to_string(), OWNER.to_string()]);

    for (user, sees) in [(OWNER, true), ("guest", true), ("outsider", false)] {
        let session = state(user, &server, &[]).await;
        // every session listens on the server topic and on its own
        assert!(subscribed(&session, SERVER).await);
        assert!(subscribed(&session, &format!("{user}!")).await);
        assert_eq!(hears(&session, &audience).await, sees, "{user}");
        // nobody listens on another person's own topic
        for other in [OWNER, "guest", "outsider"] {
            if other != user {
                assert!(!subscribed(&session, &format!("{other}!")).await, "{user} hears {other}");
            }
        }
    }

    // the guest's session passes the event on to the app, without the list
    // of who else is invited
    let mut guest = state("guest", &server, &[]).await;
    let mut sent = EventV1::ServerEventCreate(event.clone().into());
    assert!(guest.handle_incoming_event_v1(&db, &mut sent, "guest!").await);
    let EventV1::ServerEventCreate(shown) = &sent else {
        panic!("changed into {sent:?}");
    };
    assert!(shown.invited.is_none());
    assert!(!serde_json::to_string(&sent).unwrap().contains("outsider"));
}

#[tokio::test]
async fn a_role_event_reaches_role_holders_and_a_draft_reaches_nobody() {
    let (db, server) = event_server().await;
    // one more member, who holds the staff role
    db.insert_or_merge_member(&Member {
        id: MemberCompositeKey {
            server: SERVER.to_string(),
            user: "holder".to_string(),
        },
        roles: vec![STAFF.to_string()],
        ..Default::default()
    })
    .await
    .expect("member");
    db.insert_user(&User {
        id: "holder".to_string(),
        username: "holder".to_string(),
        ..Default::default()
    })
    .await
    .expect("user");
    let mut event = scheduled_event();
    event.visibility = v0::ServerEventVisibility::Roles;
    event.visible_roles = vec![STAFF.to_string()];
    let audience = event.audience(&db).await;
    for (user, roles, sees) in [
        ("holder", vec![STAFF], true),
        (OWNER, vec![], true),
        ("guest", vec![], false),
        ("outsider", vec![], false),
    ] {
        let session = state(user, &server, &roles).await;
        assert_eq!(hears(&session, &audience).await, sees, "{user}");
    }

    // an event open to everyone who sees the place goes to the server topic
    let open = scheduled_event();
    let audience = open.audience(&db).await;
    assert_eq!(audience, revolt_database::EventAudience::Topic(SERVER.to_string()));
    let session = state("outsider", &server, &[]).await;
    assert!(hears(&session, &audience).await);

    // a draft goes nowhere
    let mut draft = scheduled_event();
    draft.status = v0::ServerEventStatus::Draft;
    let audience = draft.audience(&db).await;
    assert_eq!(audience, revolt_database::EventAudience::Nobody);
    for user in [OWNER, "guest", "outsider"] {
        let session = state(user, &server, &[]).await;
        assert!(!hears(&session, &audience).await, "{user}");
    }
}

// UserRelationship: `id` is this session's user, `user` the other person
// (hotfix bonfire-self-cache). The session must go on reasoning as itself.

/// REFERENCE, or a fresh MongoDB database under TEST_DB=MONGODB
async fn relationship_db() -> Database {
    if std::env::var("TEST_DB").is_ok() {
        DatabaseInfo::Test(format!("bonfire_self_{}", ulid::Ulid::new()))
            .connect()
            .await
            .expect("test db")
    } else {
        db().await
    }
}

/// The other person as the relationship event carries them
fn other(id: &str, relationship: &str) -> v0::User {
    serde_json::from_value(serde_json::json!({
        "_id": id,
        "username": id,
        "discriminator": "0001",
        "relationship": relationship,
        "online": true,
        "status": { "presence": "Online" },
    }))
    .expect("valid user")
}

/// What `apply_relationship` sends privately to this session about `them`
async fn relate(state: &mut State, db: &Database, them: &str, relationship: &str) {
    let me = state.cache.user_id.clone();
    let mut event = EventV1::UserRelationship {
        id: me.clone(),
        user: other(them, relationship),
    };
    assert!(
        state
            .handle_incoming_event_v1(db, &mut event, &format!("{me}!"))
            .await
    );
}

/// A session of `id` with the given relationships and presence
fn person(id: &str, relations: &[(&str, RelationshipStatus)], presence: Option<Presence>) -> State {
    let user = User {
        id: id.to_string(),
        username: id.to_string(),
        relations: Some(
            relations
                .iter()
                .map(|(id, status)| Relationship {
                    id: id.to_string(),
                    status: status.clone(),
                    spam: false,
                })
                .collect(),
        ),
        status: presence.map(|presence| UserStatus {
            presence: Some(presence),
            ..Default::default()
        }),
        ..Default::default()
    };
    let mut state = State::from(user, "session".to_string(), NonZeroUsize::new(16).unwrap());
    state.state = SubscriptionStateChange::None;
    state
}

/// The relationship this session is shown with a message's author
async fn shown_relationship(state: &mut State, db: &Database, author: &str) -> v0::RelationshipStatus {
    let mut event = EventV1::Message(
        serde_json::from_value(serde_json::json!({
            "_id": ulid::Ulid::new().to_string(),
            "channel": DM,
            "author": author,
            "content": "hello",
            "user": {
                "_id": author,
                "username": author,
                "discriminator": "0001",
                "relationship": "None",
                "online": false,
            },
        }))
        .expect("valid message"),
    );
    assert!(state.handle_incoming_event_v1(db, &mut event, DM).await);
    let EventV1::Message(message) = event else {
        panic!("message changed into {event:?}");
    };
    message.user.expect("author").relationship
}

#[tokio::test]
async fn a_friend_request_to_the_owner_does_not_open_their_private_channels() {
    let db = relationship_db().await;
    let server = server(false);
    let mut state = state("member", &server, &[]).await;
    made_private(&db, &mut state).await;

    // the member sends the server owner a friend request
    relate(&mut state, &db, OWNER, "Outgoing").await;

    // then anything that recalculates the server: a server-wide permission edit
    let mut event = EventV1::ServerUpdate {
        id: SERVER.to_string(),
        data: v0::PartialServer {
            default_permissions: Some(*DEFAULT_PERMISSION_SERVER as i64),
            ..Default::default()
        },
        clear: vec![],
    };
    state.handle_incoming_event_v1(&db, &mut event, SERVER).await;
    assert!(!created_in(&event), "private channel sent: {event:?}");
    assert!(!subscribed(&state, CHANNEL).await, "follows the private channel");
    assert!(!state.cache.channels.contains_key(CHANNEL));

    // nor does a new private channel reach the member
    let deny = OverrideField { a: 0, d: view() };
    let mut event = EventV1::ChannelCreate(channel(staff_can_view(), Some(deny)).into());
    assert!(!state.handle_incoming_event_v1(&db, &mut event, SERVER).await);
    assert!(!subscribed(&state, CHANNEL).await);
}

#[tokio::test]
async fn relationship_changes_keep_the_own_topic_and_follow_the_other_person() {
    let db = relationship_db().await;
    let server = server(false);
    let mut state = state("member", &server, &[]).await;

    relate(&mut state, &db, "friend", "Outgoing").await;
    assert!(subscribed(&state, "member").await, "own topic dropped");
    assert!(subscribed(&state, "friend").await, "other person not followed");
    assert_eq!(state.clone_user().id, "member");
    assert!(state.cache.users.contains_key("friend"));

    relate(&mut state, &db, "friend", "Friend").await;
    assert!(subscribed(&state, "member").await);
    assert!(subscribed(&state, "friend").await);

    relate(&mut state, &db, "friend", "Blocked").await;
    assert!(subscribed(&state, "member").await);
    assert!(!subscribed(&state, "friend").await, "blocked person still followed");

    relate(&mut state, &db, "friend", "None").await;
    assert!(subscribed(&state, "member").await);
    assert!(!subscribed(&state, "friend").await);
    assert_eq!(state.clone_user().id, "member");
}

#[tokio::test]
async fn an_invisible_user_stays_invisible_after_relationship_changes() {
    let db = relationship_db().await;
    let mut state = person("hidden", &[], Some(Presence::Invisible));
    assert!(!state.cache.shows_presence());

    for relationship in ["Outgoing", "Friend", "Blocked", "None"] {
        relate(&mut state, &db, "friend", relationship).await;
        assert!(
            !state.cache.shows_presence(),
            "online changes would be broadcast after {relationship}"
        );
    }

    let mut visible = person("visible", &[], None);
    relate(&mut visible, &db, "friend", "Outgoing").await;
    assert!(visible.cache.shows_presence());
}

#[tokio::test]
async fn the_blocked_mark_and_message_relationships_stay_right() {
    use v0::RelationshipStatus as R;
    let db = relationship_db().await;
    let mut state = person("member", &[("pest", RelationshipStatus::Blocked)], None);

    // a friend request to someone else must not lose the block
    relate(&mut state, &db, "friend", "Outgoing").await;
    assert_eq!(shown_relationship(&mut state, &db, "pest").await, R::Blocked);
    assert_eq!(shown_relationship(&mut state, &db, "friend").await, R::Outgoing);
    assert_eq!(shown_relationship(&mut state, &db, "member").await, R::User);

    relate(&mut state, &db, "friend", "Friend").await;
    assert_eq!(shown_relationship(&mut state, &db, "friend").await, R::Friend);
    assert_eq!(shown_relationship(&mut state, &db, "pest").await, R::Blocked);

    relate(&mut state, &db, "friend", "Blocked").await;
    assert_eq!(shown_relationship(&mut state, &db, "friend").await, R::Blocked);

    // unblocking removes the entry
    relate(&mut state, &db, "pest", "None").await;
    assert_eq!(shown_relationship(&mut state, &db, "pest").await, R::None);
    assert_eq!(shown_relationship(&mut state, &db, "friend").await, R::Blocked);
    let me = state.clone_user();
    assert_eq!(me.id, "member");
    assert_eq!(me.relations.as_ref().map(Vec::len), Some(1));
}

// Bug #10 (2026-11-22): a user's avatar and names now also reach every
// server they are in. A bot hears that only with the member intent.

fn renamed(on: &str) -> EventV1 {
    EventV1::UserUpdate {
        id: on.to_string(),
        data: v0::PartialUser {
            display_name: Some("Layla".to_string()),
            ..Default::default()
        },
        clear: vec![v0::FieldsUser::Avatar],
        event_id: None,
    }
}

#[tokio::test]
async fn a_bot_without_the_member_intent_gets_no_appearance_from_a_server_topic() {
    let db = db().await;
    let mut state = bot_state(I::DEFAULT).await;
    let mut event = renamed(OWNER);
    assert!(!state.handle_incoming_event_v1(&db, &mut event, SERVER).await);
}

#[tokio::test]
async fn a_bot_with_the_member_intent_gets_appearance_from_a_server_topic() {
    let db = db().await;
    let mut state = bot_state(I::DEFAULT | I::SERVER_MEMBERS).await;
    let mut event = renamed(OWNER);
    assert!(state.handle_incoming_event_v1(&db, &mut event, SERVER).await);
    let EventV1::UserUpdate { data, clear, .. } = event else {
        unreachable!()
    };
    assert_eq!(data.display_name.as_deref(), Some("Layla"));
    assert_eq!(clear, vec![v0::FieldsUser::Avatar]);
}

#[tokio::test]
async fn a_bot_still_gets_appearance_from_the_users_own_topic() {
    // a friend or DM partner: the user's own topic, as before
    let db = db().await;
    let mut state = bot_state(I::DEFAULT).await;
    let mut event = renamed(OWNER);
    assert!(state.handle_incoming_event_v1(&db, &mut event, OWNER).await);
}

#[tokio::test]
async fn presence_on_a_server_topic_still_reaches_a_bot_with_the_presence_intent() {
    let db = db().await;
    let mut state = bot_state(I::DEFAULT | I::PRESENCE).await;
    let mut event = EventV1::UserUpdate {
        id: OWNER.to_string(),
        data: v0::PartialUser {
            online: Some(true),
            ..Default::default()
        },
        clear: vec![],
        event_id: None,
    };
    assert!(state.handle_incoming_event_v1(&db, &mut event, SERVER).await);
}

#[tokio::test]
async fn people_get_appearance_from_a_server_topic() {
    let db = db().await;
    let server = server(false);
    let mut state = state("member", &server, &[]).await;
    let mut event = renamed(OWNER);
    assert!(state.handle_incoming_event_v1(&db, &mut event, SERVER).await);
}

/// A voice state as the voice server keeps it
fn seat(id: &str, publishing: bool) -> v0::UserVoiceState {
    serde_json::from_value(serde_json::json!({
        "id": id,
        "joined_at": "2026-12-01T12:00:00Z",
        "is_receiving": true,
        "is_publishing": publishing,
        "screensharing": false,
        "camera": false,
    }))
    .unwrap()
}

// Owner, 2026-12-01: a person who joined a room was missing for the others
// until a reload. Ready is read and sent before the session listens, so
// what happened in between is sent once it does.
#[test]
fn voice_catch_up_sends_what_changed_since_ready() {
    use super::r#impl::voice_changes;

    let before = vec![seat("stays", true), seat("leaves", true), seat("mutes", true)];
    let now = vec![seat("stays", true), seat("mutes", false), seat("joins", true)];
    let events = voice_changes(CHANNEL, &before, now);

    let mut left = Vec::new();
    let mut joined = Vec::new();
    for event in events {
        match event {
            EventV1::VoiceChannelLeave { id, user } => {
                assert_eq!(id, CHANNEL);
                left.push(user);
            }
            EventV1::VoiceChannelJoin { id, state } => {
                assert_eq!(id, CHANNEL);
                joined.push((state.id, state.is_publishing));
            }
            other => panic!("unexpected event {other:?}"),
        }
    }
    assert_eq!(left, vec!["leaves".to_string()]);
    // a join replaces the person on clients: it carries the new mute too
    joined.sort();
    assert_eq!(
        joined,
        vec![("joins".to_string(), true), ("mutes".to_string(), false)]
    );
}

#[test]
fn voice_catch_up_is_silent_when_nothing_changed() {
    use super::r#impl::voice_changes;

    let same = vec![seat("a", true), seat("b", false)];
    assert!(voice_changes(CHANNEL, &same, same.clone()).is_empty());
    assert!(voice_changes(CHANNEL, &[], Vec::new()).is_empty());
}

// Owner, 2026-12-01: a room that came into sight (unhidden, a guest let
// in, a new role) showed nobody inside until a reload
#[tokio::test]
async fn a_room_that_comes_into_sight_comes_with_the_people_inside() {
    use revolt_database::{
        iso8601_timestamp::Timestamp,
        voice::{create_voice_state, delete_voice_state, UserVoiceChannel},
        VoiceInformation,
    };

    let mut room = channel(HashMap::new(), None);
    if let Channel::TextChannel { id, voice, .. } = &mut room {
        *id = format!("seen-room-{}", std::process::id());
        *voice = Some(VoiceInformation::default());
    }
    let seat = UserVoiceChannel::from_channel(&room);
    create_voice_state(&seat, "inside", Timestamp::now_utc())
        .await
        .unwrap();

    let events = super::r#impl::voice_joins(&room).await;
    delete_voice_state(&seat, "inside").await.ok();

    assert_eq!(events.len(), 1);
    assert!(matches!(
        &events[0],
        EventV1::VoiceChannelJoin { id, state } if id == room.id() && state.id == "inside"
    ));
    // a text channel has nobody to tell of
    assert!(super::r#impl::voice_joins(&channel(HashMap::new(), None))
        .await
        .is_empty());
}

// Ready also brings the members who sit in voice rooms. The session keeps its
// own memberships beside them, or it finds itself changed and starts again,
// over and over (2027-01-01)
#[tokio::test]
async fn people_in_voice_rooms_do_not_replace_ones_own_membership() {
    use revolt_database::{
        iso8601_timestamp::Timestamp,
        voice::{create_voice_state, delete_voice_state, UserVoiceChannel},
        VoiceInformation,
    };

    let db = db().await;
    let mut room = channel(HashMap::new(), None);
    if let Channel::TextChannel { id, voice, .. } = &mut room {
        *id = format!("busy-room-{}", std::process::id());
        *voice = Some(VoiceInformation::default());
    }
    db.insert_channel(&room).await.unwrap();
    let mut server = server(false);
    server.channels = vec![room.id().to_string()];
    db.insert_server(&server).await.unwrap();
    for (who, roles) in [("plain", vec![]), ("talking", vec![STAFF.to_string()])] {
        db.insert_user(&User {
            id: who.to_string(),
            username: who.to_string(),
            ..Default::default()
        })
        .await
        .unwrap();
        db.insert_or_merge_member(&Member {
            id: MemberCompositeKey {
                server: SERVER.to_string(),
                user: who.to_string(),
            },
            roles,
            ..Default::default()
        })
        .await
        .unwrap();
    }

    let seat = UserVoiceChannel::from_channel(&room);
    create_voice_state(&seat, "talking", Timestamp::now_utc())
        .await
        .unwrap();
    let mut state = state("plain", &server, &[]).await;
    let ready = state
        .generate_ready_payload(&db, &revolt_database::events::client::ReadyPayloadFields::default())
        .await;
    let changed = state.rights_changed(&db, true).await;
    delete_voice_state(&seat, "talking").await.ok();

    let text = serde_json::to_string(&ready.expect("ready")).unwrap();
    assert!(text.contains("\"user\":\"talking\""), "the room's people are in Ready: {text}");
    let own = &state.cache.members[SERVER];
    assert_eq!(own.id.user, "plain");
    assert!(own.roles.is_empty());
    assert!(!changed, "nothing changed, so the session stays");
}

// Threads and forum posts follow their server and their parent (permission
// audit 2026-12-06, H-A, H-B, M-A)

const THREAD: &str = "thread";

/// A thread of the test channel, followed as Ready would
async fn follow_thread(state: &mut State, parent: &Channel) {
    let mut thread = parent.clone();
    if let Channel::TextChannel {
        id,
        parent,
        name,
        thread,
        ..
    } = &mut thread
    {
        *id = THREAD.to_string();
        *parent = Some(CHANNEL.to_string());
        *thread = Some(Default::default());
        *name = "a thread".to_string();
    }
    state.cache.channels.insert(THREAD.to_string(), thread);
    state.insert_subscription(THREAD.to_string()).await;
}

fn thread_message() -> EventV1 {
    EventV1::Message(
        serde_json::from_value(serde_json::json!({
            "_id": "message",
            "channel": THREAD,
            "author": OWNER,
            "content": "still here?",
        }))
        .expect("valid message"),
    )
}

#[tokio::test]
async fn a_kicked_member_stops_receiving_the_servers_threads() {
    let db = db().await;
    let server = server(false);
    let mut state = state("member", &server, &[]).await;
    let channel = channel(HashMap::new(), None);
    follow(&mut state, &channel).await;
    follow_thread(&mut state, &channel).await;

    let mut event = EventV1::ServerMemberLeave {
        id: SERVER.to_string(),
        user: "member".to_string(),
        reason: v0::RemovalIntention::Kick,
    };
    state.handle_incoming_event_v1(&db, &mut event, "member!").await;

    assert!(!subscribed(&state, THREAD).await);
    assert!(!subscribed(&state, CHANNEL).await);
    // unsubscribed and gone from the cache: nothing of it arrives any more
    // (a thread still cached is dropped by the second guard, see
    // a_thread_of_a_server_no_longer_cached_is_dropped)
    assert!(!state.cache.channels.contains_key(THREAD));
}

#[tokio::test]
async fn a_deleted_server_takes_its_threads() {
    let db = db().await;
    let server = server(false);
    let mut state = state("member", &server, &[]).await;
    let channel = channel(HashMap::new(), None);
    follow(&mut state, &channel).await;
    follow_thread(&mut state, &channel).await;

    let mut event = EventV1::ServerDelete {
        id: SERVER.to_string(),
    };
    state.handle_incoming_event_v1(&db, &mut event, SERVER).await;

    assert!(!subscribed(&state, THREAD).await);
    assert!(!state.cache.channels.contains_key(THREAD));
}

#[tokio::test]
async fn a_thread_of_a_server_no_longer_cached_is_dropped() {
    let db = db().await;
    let server = server(false);
    let mut state = state("member", &server, &[]).await;
    let channel = channel(HashMap::new(), None);
    follow(&mut state, &channel).await;
    follow_thread(&mut state, &channel).await;
    // as if the leave had been missed: the thread is still cached
    state.cache.servers.remove(SERVER);

    let mut event = thread_message();
    assert!(!state.handle_incoming_event_v1(&db, &mut event, THREAD).await);
}

#[tokio::test]
async fn hiding_a_channel_hides_its_threads() {
    let db = db().await;
    let server = server(true);
    let mut state = state("member", &server, &[STAFF]).await;
    let channel = channel(staff_can_view(), None);
    follow(&mut state, &channel).await;
    follow_thread(&mut state, &channel).await;

    // the staff override is taken away
    let mut event = permissions_update(PartialChannel {
        role_permissions: Some(HashMap::new()),
        ..Default::default()
    });
    assert!(state.handle_incoming_event_v1(&db, &mut event, CHANNEL).await);

    let EventV1::Bulk { v } = &event else {
        panic!("expected a bulk of deletes, got {event:?}");
    };
    let deleted: Vec<&str> = v
        .iter()
        .filter_map(|event| match event {
            EventV1::ChannelDelete { id } => Some(id.as_str()),
            _ => None,
        })
        .collect();
    assert!(deleted.contains(&THREAD));
    assert!(deleted.contains(&CHANNEL));
    assert!(!subscribed(&state, THREAD).await);
    assert!(!state.cache.channels.contains_key(THREAD));
}

#[tokio::test]
async fn a_new_role_order_is_followed() {
    const MUTED: &str = "muted";
    let db = db().await;
    let mut server = server(true);
    server.roles.get_mut(STAFF).unwrap().rank = 1;
    server.roles.insert(
        MUTED.to_string(),
        Role {
            id: MUTED.to_string(),
            name: "Muted".to_string(),
            permissions: OverrideField { a: 0, d: 0 },
            colour: None,
            hoist: false,
            rank: 2,
            icon: None,
            owner: None,
            name_style: None,
        },
    );
    let mut state = state("member", &server, &[STAFF, MUTED]).await;
    // staff may see it, muted may not: the higher role (lower rank) wins
    let mut overrides = staff_can_view();
    overrides.insert(MUTED.to_string(), OverrideField { a: 0, d: view() });
    let channel = channel(overrides, None);
    assert!(state.cache.can_view_channel(&db, &channel).await);
    follow(&mut state, &channel).await;

    let mut event = EventV1::ServerRoleRanksUpdate {
        id: SERVER.to_string(),
        ranks: vec![MUTED.to_string(), STAFF.to_string()],
    };
    state.handle_incoming_event_v1(&db, &mut event, SERVER).await;

    assert_eq!(state.cache.servers[SERVER].roles[MUTED].rank, 0);
    assert!(!subscribed(&state, CHANNEL).await);
}

// Security fixes (26.4.0): what is told after something is lost or hidden

fn presence(online: bool) -> v0::PartialUser {
    v0::PartialUser {
        online: Some(online),
        ..Default::default()
    }
}

fn user_update(id: &str, data: v0::PartialUser) -> EventV1 {
    EventV1::UserUpdate {
        id: id.to_string(),
        data,
        clear: vec![],
        event_id: None,
    }
}

#[tokio::test]
async fn a_blocked_viewer_gets_no_online_changes() {
    let db = db().await;
    let server = server(false);
    let mut state = state("member", &server, &[]).await;
    state.cache.blocked_by.insert(OWNER.to_string());
    for online in [true, false] {
        let mut event = user_update(OWNER, presence(online));
        assert!(!state.handle_incoming_event_v1(&db, &mut event, SERVER).await, "online {online}");
    }
    // a status text is presence too; the rest of a change still arrives
    let mut event = user_update(
        OWNER,
        v0::PartialUser {
            online: Some(true),
            display_name: Some("Layla".to_string()),
            ..Default::default()
        },
    );
    assert!(state.handle_incoming_event_v1(&db, &mut event, SERVER).await);
    let EventV1::UserUpdate { data, .. } = event else {
        unreachable!()
    };
    assert_eq!(data.online, None);
    assert_eq!(data.display_name.as_deref(), Some("Layla"));

    // control: someone not blocked still hears it
    let mut state = state_for_control().await;
    let mut event = user_update(OWNER, presence(true));
    assert!(state.handle_incoming_event_v1(&db, &mut event, SERVER).await);
    let EventV1::UserUpdate { data, .. } = event else {
        unreachable!()
    };
    assert_eq!(data.online, Some(true));
}

async fn state_for_control() -> State {
    state("member", &server(false), &[]).await
}

#[tokio::test]
async fn a_server_update_names_only_the_channels_the_member_sees() {
    let db = db().await;
    let server = server(false);
    let mut state = state("member", &server, &[]).await;
    follow(&mut state, &channel(HashMap::new(), None)).await;
    let mut hidden = channel(HashMap::new(), Some(OverrideField { a: 0, d: view() }));
    if let Channel::TextChannel { id, .. } = &mut hidden {
        *id = "hidden".to_string();
    }
    db.insert_channel(&hidden).await.unwrap();

    let mut event = EventV1::ServerUpdate {
        id: SERVER.to_string(),
        data: v0::PartialServer {
            channels: Some(vec![CHANNEL.to_string(), "hidden".to_string()]),
            ..Default::default()
        },
        clear: vec![],
    };
    assert!(state.handle_incoming_event_v1(&db, &mut event, SERVER).await);
    let EventV1::ServerUpdate { data, .. } = event else {
        panic!("not a ServerUpdate")
    };
    assert_eq!(data.channels, Some(vec![CHANNEL.to_string()]));
    // the connection itself keeps the whole list: permission checks need it
    assert!(state.cache.servers[SERVER].channels.contains(&"hidden".to_string()));
}

fn group(recipients: &[&str]) -> Channel {
    serde_json::from_value(serde_json::json!({
        "channel_type": "Group",
        "_id": "group",
        "name": "friends",
        "owner": recipients[0],
        "recipients": recipients,
    }))
    .expect("valid group")
}

/// A session of "a" in a group with "b" and "c", following all their topics
async fn in_a_group() -> State {
    let server = server(false);
    let mut state = state("a", &server, &[]).await;
    state.cache.channels.insert("group".to_string(), group(&["a", "b", "c"]));
    state.insert_subscription("group".to_string()).await;
    for person in ["b", "c"] {
        state.insert_subscription(person.to_string()).await;
    }
    state
}

#[tokio::test]
async fn someone_who_leaves_a_group_is_no_longer_followed() {
    let db = db().await;
    let mut state = in_a_group().await;
    let mut event = EventV1::ChannelGroupLeave {
        id: "group".to_string(),
        user: "c".to_string(),
    };
    assert!(state.handle_incoming_event_v1(&db, &mut event, "group").await);
    assert!(!subscribed(&state, "c").await);
    assert!(subscribed(&state, "b").await);
}

#[tokio::test]
async fn leaving_a_group_stops_following_the_others() {
    let db = db().await;
    let mut state = in_a_group().await;
    let mut event = EventV1::ChannelGroupLeave {
        id: "group".to_string(),
        user: "a".to_string(),
    };
    assert!(state.handle_incoming_event_v1(&db, &mut event, "group").await);
    for topic in ["group", "b", "c"] {
        assert!(!subscribed(&state, topic).await, "{topic}");
    }
}

#[tokio::test]
async fn a_deleted_group_stops_following_its_people_but_not_friends() {
    let db = db().await;
    let mut state = in_a_group().await;
    // b is also a friend: that is a reason of its own
    state.cache.users.get_mut("a").unwrap().relations = Some(vec![Relationship {
        id: "b".to_string(),
        status: RelationshipStatus::Friend,
        spam: false,
    }]);
    let mut event = EventV1::ChannelDelete {
        id: "group".to_string(),
    };
    assert!(state.handle_incoming_event_v1(&db, &mut event, "group").await);
    assert!(!subscribed(&state, "c").await);
    assert!(subscribed(&state, "b").await);
}

#[tokio::test]
async fn leaving_a_server_stops_following_the_people_of_its_voice_rooms() {
    let db = db().await;
    let server = server(false);
    let mut state = state("a", &server, &[]).await;
    follow(&mut state, &channel(HashMap::new(), None)).await;
    state
        .cache
        .voice_partners
        .insert("p".to_string(), [CHANNEL.to_string()].into());
    state.insert_subscription("p".to_string()).await;

    let mut leave = EventV1::ServerMemberLeave {
        id: SERVER.to_string(),
        user: "a".to_string(),
        reason: v0::RemovalIntention::Leave,
    };
    assert!(state.handle_incoming_event_v1(&db, &mut leave, SERVER).await);
    assert!(!subscribed(&state, "p").await);
}

#[tokio::test]
async fn a_message_does_not_show_an_author_who_blocked_the_viewer_as_online() {
    let db = db().await;
    let server = server(false);
    let mut state = state("member", &server, &[]).await;
    follow(&mut state, &channel(HashMap::new(), None)).await;
    let message = |author: &str| {
        EventV1::Message(
            serde_json::from_value(serde_json::json!({
                "_id": ulid::Ulid::new().to_string(),
                "channel": CHANNEL,
                "author": author,
                "content": "hello",
                "user": {
                    "_id": author,
                    "username": author,
                    "discriminator": "0001",
                    "relationship": "None",
                    "online": true,
                },
            }))
            .expect("valid message"),
        )
    };
    let online = |event: &EventV1| match event {
        EventV1::Message(message) => message.user.as_ref().map(|user| user.online),
        _ => None,
    };
    state.cache.blocked_by.insert("pest".to_string());
    let mut event = message("pest");
    assert!(state.handle_incoming_event_v1(&db, &mut event, CHANNEL).await);
    assert_eq!(online(&event), Some(false));
    // control: an author who did not block shows as online
    let mut event = message("friend");
    assert!(state.handle_incoming_event_v1(&db, &mut event, CHANNEL).await);
    assert_eq!(online(&event), Some(true));
}

// Activities of bots (proposal 0067)

/// The room's activity names user ids next to the numbers a developer sees:
/// people get it, no bot does, whatever its intents
#[tokio::test]
async fn a_bot_never_hears_who_is_who_in_an_activity() {
    let db = db().await;
    let event = |app: bool| {
        let mut activity = serde_json::json!({
            "_id": "session", "kind": if app { "app" } else { "watch" }, "host": "member",
            "people": ["member"], "revision": 1,
        });
        if app {
            activity["app"] = serde_json::json!({
                "app_id": "bot", "name": "Draw", "developer": "Birds", "server": SERVER, "max_people": 4,
                "known_as": { "member": { "id": "42", "name": "Member" } },
            });
        }
        EventV1::RoomActivityUpdate {
            id: CHANNEL.to_string(),
            activity: Some(serde_json::from_value(activity).expect("activity")),
            now: 1,
        }
    };
    let mut bot = bot_state(I::DEFAULT | I::VOICE_STATES).await;
    assert!(bot.handle_incoming_event_v1(&db, &mut event(false), CHANNEL).await);
    assert!(!bot.handle_incoming_event_v1(&db, &mut event(true), CHANNEL).await);
    bot.cache.is_bot = false;
    assert!(bot.handle_incoming_event_v1(&db, &mut event(true), CHANNEL).await);
}

// Two servers: nothing of one reaches a session that is not in it

/// Server `id` with a channel, a thread's worth of names and one member
async fn community(db: &Database, id: &str, member: &str) -> (Server, Channel) {
    let mut home = server(false);
    home.id = id.to_string();
    home.name = format!("{id} name");
    home.owner = format!("{id}-owner");
    home.channels = vec![format!("{id}-channel")];
    let room: Channel = serde_json::from_value(serde_json::json!({
        "channel_type": "TextChannel",
        "_id": format!("{id}-channel"),
        "server": id,
        "name": format!("{id} room"),
    }))
    .expect("a channel");
    db.insert_server(&home).await.expect("server");
    db.insert_channel(&room).await.expect("channel");
    for user in [member, home.owner.as_str()] {
        let user = User { id: user.to_string(), username: user.to_string(), ..Default::default() };
        db.insert_user(&user).await.ok();
        db.insert_or_merge_member(&Member {
            id: MemberCompositeKey { server: id.to_string(), user: user.id },
            ..Default::default()
        })
        .await
        .expect("member");
    }
    (home, room)
}

/// A session as it is right after Ready, and Ready as it goes out
async fn signed_in(db: &Database, user: &str) -> (State, String) {
    let user = db.fetch_user(user).await.expect("user");
    let mut state = State::from(user, "session".to_string(), NonZeroUsize::new(16).unwrap());
    let ready = state
        .generate_ready_payload(db, &revolt_database::events::client::ReadyPayloadFields::default())
        .await
        .expect("ready");
    state.apply_state().await;
    (state, serde_json::to_string(&ready).unwrap())
}

async fn topics_of(state: &State, id: &str) -> Vec<String> {
    state.subscribed.read().await.iter().filter(|topic| topic.starts_with(id)).cloned().collect()
}

/// Events that tell something of server `alpha`
fn telling() -> Vec<EventV1> {
    let id = || "alpha".to_string();
    let channel_id = || "alpha-channel".to_string();
    let key = || v0::MemberCompositeKey { server: id(), user: "alpha-owner".to_string() };
    vec![
        message_in("alpha-channel"),
        EventV1::MessageUpdate { id: "m".into(), channel: channel_id(), data: Default::default(), clear: vec![] },
        EventV1::MessageAppend { id: "m".into(), channel: channel_id(), append: v0::AppendMessage { embeds: None } },
        EventV1::MessageDelete { id: "m".into(), channel: channel_id() },
        EventV1::BulkMessageDelete { ids: vec!["m".into()], channel: channel_id() },
        EventV1::MessageReact { id: "m".into(), channel_id: channel_id(), user_id: "u".into(), emoji_id: "e".into() },
        EventV1::ChannelUpdate { id: channel_id(), data: Default::default(), clear: vec![] },
        EventV1::ChannelStartTyping { id: channel_id(), user: "u".into() },
        EventV1::E2eeCommit { channel: channel_id(), epoch: 1, device: "d".into(), data: "x".into() },
        EventV1::VoiceChannelLeave { id: channel_id(), user: "u".into() },
        EventV1::VoiceStatusUpdate { id: channel_id(), status: Some("s".into()), user: "u".into() },
        EventV1::ServerUpdate { id: id(), data: Default::default(), clear: vec![] },
        EventV1::ServerMemberUpdate { id: key(), data: Default::default(), clear: vec![] },
        EventV1::ServerRoleUpdate { id: id(), role_id: STAFF.into(), data: Default::default(), clear: vec![] },
        EventV1::ServerRoleRanksUpdate { id: id(), ranks: vec![STAFF.into()] },
        EventV1::ApplicationCommandsUpdate { application_id: "a".into(), server_id: id() },
        webhook_event("alpha-channel"),
    ]
}

#[tokio::test]
async fn an_outsider_follows_nothing_of_a_server() {
    let db = db().await;
    community(&db, "alpha", "someone").await;
    community(&db, "beta", "outsider").await;

    for user in ["outsider", "beta-owner"] {
        let (state, ready) = signed_in(&db, user).await;
        assert!(ready.contains("beta-channel"), "{ready}");
        assert!(!ready.contains("alpha"), "{ready}");
        assert!(!topics_of(&state, "beta").await.is_empty());
        assert_eq!(topics_of(&state, "alpha").await, Vec::<String>::new());
        for event in telling() {
            assert!(state.may_replay(&db, &event).await.is_none(), "{event:?}");
        }
    }
}

#[tokio::test]
async fn a_removed_member_follows_nothing_of_the_server_any_more() {
    let db = db().await;
    community(&db, "alpha", "both").await;
    community(&db, "beta", "both").await;

    for reason in [v0::RemovalIntention::Kick, v0::RemovalIntention::Ban, v0::RemovalIntention::Leave] {
        let (mut state, ready) = signed_in(&db, "both").await;
        assert!(ready.contains("alpha-channel"), "{ready}");
        assert!(state.may_replay(&db, &message_in("alpha-channel")).await.is_some());

        let mut leave = EventV1::ServerMemberLeave { id: "alpha".into(), user: "both".into(), reason };
        assert!(state.handle_incoming_event_v1(&db, &mut leave, "alpha").await);
        state.apply_state().await;

        assert_eq!(topics_of(&state, "alpha").await, Vec::<String>::new());
        assert!(!topics_of(&state, "beta").await.is_empty(), "the other server stays");
        for event in telling() {
            assert!(state.may_replay(&db, &event).await.is_none(), "{event:?}");
        }
    }

    // removed while no event could be heard: the next look at the rights says so
    let (state, _) = signed_in(&db, "both").await;
    assert!(!state.rights_changed(&db, true).await);
    let key = MemberCompositeKey { server: "alpha".into(), user: "both".into() };
    db.force_delete_member(&key).await.expect("removed");
    assert!(state.rights_changed(&db, false).await);
    let (state, ready) = signed_in(&db, "both").await;
    assert!(!ready.contains("alpha"), "{ready}");
    assert_eq!(topics_of(&state, "alpha").await, Vec::<String>::new());
}

/// A private thread of the test channel with these people in it, stored
async fn private_thread(db: &Database, parent: &Channel, people: &[&str]) -> Channel {
    let mut thread = parent.clone();
    if let Channel::TextChannel {
        id,
        parent,
        thread,
        member_permissions,
        ..
    } = &mut thread
    {
        *id = THREAD.to_string();
        *parent = Some(CHANNEL.to_string());
        *thread = Some(revolt_database::ThreadInformation {
            owner: "starter".to_string(),
            private: true,
            ..Default::default()
        });
        let people: Vec<String> = people.iter().map(|id| id.to_string()).collect();
        *member_permissions = revolt_database::util::threads::private_members(&people);
    }
    db.insert_channel(&thread).await.expect("stored");
    thread
}

fn people_update(people: &[&str]) -> EventV1 {
    let people: Vec<String> = people.iter().map(|id| id.to_string()).collect();
    EventV1::ChannelUpdate {
        id: THREAD.to_string(),
        data: PartialChannel {
            member_permissions: Some(revolt_database::util::threads::private_members(&people)),
            ..Default::default()
        }
        .into(),
        clear: vec![],
    }
}

fn manage_messages() -> i64 {
    ChannelPermission::ManageMessages as i64
}

#[tokio::test]
async fn a_private_thread_is_announced_to_its_people_and_moderators_only() {
    let db = db().await;
    let mut server = server(false);
    server.roles.get_mut(STAFF).unwrap().permissions.a = manage_messages();
    let channel = channel(HashMap::new(), None);
    let thread = private_thread(&db, &channel, &["inside"]).await;

    for (who, roles, sees) in [
        ("inside", &[][..], true),
        ("outside", &[][..], false),
        ("moderator", &[STAFF][..], true),
        (OWNER, &[][..], true),
    ] {
        let mut state = state(who, &server, roles).await;
        follow(&mut state, &channel).await;
        let mut event = EventV1::ChannelCreate(thread.clone().into());
        assert_eq!(
            state.handle_incoming_event_v1(&db, &mut event, SERVER).await,
            sees,
            "{who}"
        );
        assert_eq!(subscribed(&state, THREAD).await, sees, "{who}");
        assert_eq!(state.cache.channels.contains_key(THREAD), sees, "{who}");
    }
}

#[tokio::test]
async fn an_old_announcement_does_not_let_a_removed_person_back_in() {
    let db = db().await;
    let server = server(false);
    let channel = channel(HashMap::new(), None);
    // the event still names them, the stored thread does not
    let stored = private_thread(&db, &channel, &["starter"]).await;
    let mut old = stored.clone();
    if let Channel::TextChannel {
        member_permissions, ..
    } = &mut old
    {
        *member_permissions =
            revolt_database::util::threads::private_members(&["gone".to_string()]);
    }
    let mut state = state("gone", &server, &[]).await;
    follow(&mut state, &channel).await;
    let mut event = EventV1::ChannelCreate(old.into());
    assert!(!state.handle_incoming_event_v1(&db, &mut event, SERVER).await);
    assert!(!subscribed(&state, THREAD).await);
}

#[tokio::test]
async fn adding_and_removing_somebody_opens_and_closes_a_private_thread() {
    let db = db().await;
    let server = server(false);
    let channel = channel(HashMap::new(), None);
    private_thread(&db, &channel, &["starter", "member"]).await;
    let mut state = state("member", &server, &[]).await;
    follow(&mut state, &channel).await;

    // added: told on their own topic
    let mut event = people_update(&["starter", "member"]);
    assert!(state.handle_incoming_event_v1(&db, &mut event, "member!").await);
    assert!(matches!(event, EventV1::ChannelCreate(_)), "{event:?}");
    assert!(subscribed(&state, THREAD).await);

    // somebody else added: one copy
    let mut event = people_update(&["starter", "member", "other"]);
    assert!(state.handle_incoming_event_v1(&db, &mut event, THREAD).await);

    // removed: closed at once, and nothing about who is left
    db.set_channel_member_permission(THREAD, "member", None).await.unwrap();
    let mut event = people_update(&["starter"]);
    assert!(state.handle_incoming_event_v1(&db, &mut event, "member!").await);
    assert!(matches!(&event, EventV1::ChannelDelete { id } if id == THREAD), "{event:?}");
    assert!(!subscribed(&state, THREAD).await);
    // the second copy says nothing more
    let mut event = people_update(&["starter"]);
    assert!(!state.handle_incoming_event_v1(&db, &mut event, THREAD).await);
    assert!(!state.cache.channels.contains_key(THREAD));
}

#[tokio::test]
async fn a_moderator_by_the_channels_role_loses_its_private_threads_with_it() {
    let db = db().await;
    let server = server(false);
    let moderates =
        HashMap::from([(STAFF.to_string(), OverrideField { a: manage_messages(), d: 0 })]);
    let channel = channel(moderates, None);
    let thread = private_thread(&db, &channel, &["starter"]).await;
    let mut state = state("moderator", &server, &[STAFF]).await;
    follow(&mut state, &channel).await;
    let mut event = EventV1::ChannelCreate(thread.into());
    assert!(state.handle_incoming_event_v1(&db, &mut event, SERVER).await);

    let mut event = permissions_update(PartialChannel {
        role_permissions: Some(HashMap::new()),
        ..Default::default()
    });
    assert!(state.handle_incoming_event_v1(&db, &mut event, CHANNEL).await);
    let EventV1::Bulk { v } = &event else {
        panic!("expected a bulk, got {event:?}");
    };
    assert!(v.iter().any(|e| matches!(e, EventV1::ChannelDelete { id } if id == THREAD)));
    assert!(v.iter().any(|e| matches!(e, EventV1::ChannelUpdate { id, .. } if id == CHANNEL)));
    assert!(!subscribed(&state, THREAD).await);
    // the channel itself stays
    assert!(subscribed(&state, CHANNEL).await);
}

#[tokio::test]
async fn a_reopened_thread_is_new_only_to_who_did_not_follow_it() {
    let db = db().await;
    let server = server(false);
    let channel = channel(HashMap::new(), None);
    let mut follows = state("follows", &server, &[]).await;
    follow(&mut follows, &channel).await;
    follow_thread(&mut follows, &channel).await;
    let thread = follows.cache.channels[THREAD].clone();

    let mut event = EventV1::ChannelCreate(thread.clone().into());
    assert!(!follows.handle_incoming_event_v1(&db, &mut event, SERVER).await);
    assert!(subscribed(&follows, THREAD).await);

    let mut later = state("later", &server, &[]).await;
    follow(&mut later, &channel).await;
    let mut event = EventV1::ChannelCreate(thread.clone().into());
    assert!(later.handle_incoming_event_v1(&db, &mut event, SERVER).await);
    assert!(subscribed(&later, THREAD).await);

    // someone who doesn't see its channel hears nothing
    let mut blind = state("blind", &server, &[]).await;
    let mut event = EventV1::ChannelCreate(thread.into());
    assert!(!blind.handle_incoming_event_v1(&db, &mut event, SERVER).await);
}

#[tokio::test]
async fn ready_holds_a_private_thread_for_its_people_and_moderators_only() {
    let db = db().await;
    let mut server = server(false);
    server.roles.get_mut(STAFF).unwrap().permissions.a = manage_messages();
    db.insert_server(&server).await.unwrap();
    let channel = channel(HashMap::new(), None);
    db.insert_channel(&channel).await.unwrap();
    private_thread(&db, &channel, &["inside"]).await;

    for (who, roles, sees) in [
        ("inside", vec![], true),
        ("outside", vec![], false),
        ("moderator", vec![STAFF.to_string()], true),
        (OWNER, vec![], true),
    ] {
        db.insert_or_merge_member(&Member {
            id: MemberCompositeKey {
                server: SERVER.to_string(),
                user: who.to_string(),
            },
            roles: roles.clone(),
            ..Default::default()
        })
        .await
        .unwrap();
        let mut state = state(who, &server, &[]).await;
        let ready = state
            .generate_ready_payload(&db, &revolt_database::events::client::ReadyPayloadFields::default())
            .await
            .expect("ready");
        let text = serde_json::to_string(&ready).unwrap();
        assert_eq!(text.contains(&format!("\"_id\":\"{THREAD}\"")), sees, "{who}: {text}");
        assert_eq!(state.cache.channels.contains_key(THREAD), sees, "{who}");
    }
}
