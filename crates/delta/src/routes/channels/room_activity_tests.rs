//! Activities in voice rooms: who may open and join them, that everybody is
//! told the same, and that losing the voice seat ends it. Seats are written
//! straight into Redis, the way voice-ingress records them.
use revolt_activity_ticket::{open_ticket, seal_ask, Answer, Ask};
use revolt_database::{
    events::client::EventV1,
    iso8601_timestamp::Timestamp,
    voice::{create_voice_state, delete_voice_state, get_room_activity, room_clock, UserVoiceChannel},
    Channel, File, FileUsedFor, FileUsedForType, Member, Message, Metadata, PartialChannel, PartialServer, Server, Session, User,
};
use revolt_models::v0::{self, RoomActivityInfo, RoomActivityKind};
use revolt_result::ErrorType;
use rocket::http::{ContentType, Header, Status};
use serde_json::{json, Value};

use super::room_activity::{own_file_id, youtube_id};
use crate::util::test::{PubSubTestHelper, TestHarness};

const KEY: &str = "test-activities-key-of-32-characters";

struct Setup {
    h: TestHarness,
    server: Server,
    a: (User, Session),
    b: (User, Session),
    room: Channel,
}

async fn voice_channel(h: &TestHarness, server: &mut Server, stage: bool) -> Channel {
    Channel::create_server_channel(
        &h.db,
        server,
        v0::DataCreateServerChannel {
            channel_type: v0::LegacyServerChannelType::Voice,
            name: "Voice".to_string(),
            description: None,
            nsfw: Some(false),
            voice: Some(v0::VoiceInformation {
                max_users: None,
                stage,
                ..Default::default()
            }),
            announcement: None,
            category: None,
            private: None,
        },
        true,
    )
    .await
    .expect("`Channel`")
}

async fn setup(on: bool) -> Setup {
    let h = TestHarness::new().await;
    let (_, a_session, a) = h.new_user().await;
    let (_, b_session, b) = h.new_user().await;
    let (mut server, _) = h.new_server(&a).await;
    Member::create(&h.db, &server, &b, None).await.expect("member");
    let room = voice_channel(&h, &mut server, false).await;
    if on {
        let change = PartialServer { activities_enabled: Some(true), ..Default::default() };
        server.update(&h.db, change, vec![]).await.unwrap();
    }
    Setup { h, server, a: (a, a_session), b: (b, b_session), room }
}

async fn sit(channel: &Channel, user: &User) -> UserVoiceChannel {
    let seat = UserVoiceChannel::from_channel(channel);
    create_voice_state(&seat, &user.id, Timestamp::now_utc()).await.unwrap();
    seat
}

async fn call(h: &TestHarness, who: &Session, method: &str, path: &str, body: Option<Value>) -> Result<Option<RoomActivityInfo>, ErrorType> {
    let c = &h.client;
    let mut r = match method {
        "GET" => c.get(path),
        "PUT" => c.put(path),
        "POST" => c.post(path),
        "PATCH" => c.patch(path),
        _ => c.delete(path),
    }
    .header(Header::new("x-session-token", who.token.clone()));
    if let Some(body) = body {
        r = r.header(ContentType::JSON).body(body.to_string());
    }
    let r = r.dispatch().await;
    let good = r.status().class().is_success();
    let text = r.into_string().await.unwrap_or_default();
    if good {
        Ok(serde_json::from_str(&text).ok())
    } else {
        Err(serde_json::from_str::<revolt_result::Error>(&text).expect("an error").error_type)
    }
}

#[rocket::async_test]
async fn off_until_a_manager_switches_it_on() {
    let s = setup(false).await;
    let base = format!("/channels/{}/activity", s.room.id());
    sit(&s.room, &s.a.0).await;
    let info = call(&s.h, &s.a.1, "GET", &base, None).await.unwrap().unwrap();
    assert!(info.available.is_empty() && info.activity.is_none());
    let refused = call(&s.h, &s.a.1, "PUT", &format!("{base}/watch"), None).await;
    assert!(matches!(refused, Err(ErrorType::FeatureDisabled { .. })));
    // a member may not switch it on, the owner may
    let edit = format!("/servers/{}", s.server.id);
    let on = json!({ "activities_enabled": true });
    assert!(matches!(call(&s.h, &s.b.1, "PATCH", &edit, Some(on.clone())).await, Err(ErrorType::MissingPermission { .. })));
    call(&s.h, &s.a.1, "PATCH", &edit, Some(on)).await.unwrap();
    let info = call(&s.h, &s.a.1, "GET", &base, None).await.unwrap().unwrap();
    assert_eq!(info.available, [RoomActivityKind::Watch, RoomActivityKind::Draw]);
    delete_voice_state(&UserVoiceChannel::from_channel(&s.room), &s.a.0.id).await.unwrap();
}

#[rocket::async_test]
async fn only_people_in_the_room_and_everybody_hears_it() {
    let s = setup(true).await;
    let id = s.room.id().to_string();
    let base = format!("/channels/{id}/activity");
    let mut heard = PubSubTestHelper::new(&id).await;
    let mut inside = PubSubTestHelper::new(&format!("{}!", s.b.0.id)).await;
    assert!(matches!(call(&s.h, &s.b.1, "PUT", &format!("{base}/watch"), None).await, Err(ErrorType::NotConnected)));
    let seat = sit(&s.room, &s.a.0).await;
    sit(&s.room, &s.b.0).await;
    call(&s.h, &s.a.1, "PUT", &format!("{base}/watch"), None).await.unwrap();
    let info = call(&s.h, &s.b.1, "PUT", &format!("{base}/watch"), None).await.unwrap().unwrap();
    assert_eq!(info.activity.unwrap().people, [s.a.0.id.clone(), s.b.0.id.clone()]);
    assert!(info.open.is_none(), "no page to open");
    // another kind waits until this one is over
    assert!(call(&s.h, &s.b.1, "PUT", &format!("{base}/draw"), None).await.is_err());

    let watch = format!("{base}/watch");
    for bad in ["https://evil.example/a.mp4", "http://127.0.0.1/x", "javascript:alert(1)", "", "https://youtube.com/watch?v=short"] {
        let r = call(&s.h, &s.b.1, "POST", &watch, Some(json!({ "do": "add", "link": bad }))).await;
        assert!(matches!(r, Err(ErrorType::InvalidProperty)), "{bad}");
    }
    let info = call(&s.h, &s.b.1, "POST", &watch, Some(json!({ "do": "add", "link": "https://youtu.be/dQw4w9WgXcQ?t=3" }))).await.unwrap().unwrap();
    let state = info.activity.unwrap().watch.unwrap();
    assert!(state.playing && state.current.unwrap().media == "dQw4w9WgXcQ");
    call(&s.h, &s.a.1, "POST", &watch, Some(json!({ "do": "pause", "position_ms": 4000 }))).await.unwrap();
    // the others in the room see who is in it, not what is on
    heard
        .wait_for_event(|e| match e {
            EventV1::RoomActivityUpdate { activity: Some(a), .. } => {
                assert!(a.watch.is_none());
                a.revision >= 4
            }
            _ => false,
        })
        .await;
    inside
        .wait_for_event(|e| matches!(e, EventV1::RoomActivityUpdate { activity: Some(a), .. } if a.watch.as_ref().is_some_and(|w| !w.playing && w.position_ms == 4000)))
        .await;

    // out of the call is out of the activity, and the host's place moves on
    delete_voice_state(&seat, &s.a.0.id).await.unwrap();
    let left = get_room_activity(&id).await.unwrap().unwrap();
    assert_eq!((left.host.as_str(), left.people.len()), (s.b.0.id.as_str(), 1));
    let seen = call(&s.h, &s.a.1, "GET", &base, None).await.unwrap().unwrap().activity.unwrap();
    assert!(seen.watch.is_none() && seen.people == left.people);
    call(&s.h, &s.b.1, "DELETE", &base, None).await.unwrap();
    assert!(get_room_activity(&id).await.unwrap().is_none());
    heard.wait_for_event(|e| matches!(e, EventV1::RoomActivityUpdate { activity: None, .. })).await;
    delete_voice_state(&seat, &s.b.0.id).await.unwrap();
}

#[rocket::async_test]
async fn the_game_gets_a_ticket_and_no_user_id() {
    let s = setup(true).await;
    let id = s.room.id().to_string();
    let seat = sit(&s.room, &s.a.0).await;
    let info = call(&s.h, &s.a.1, "PUT", &format!("/channels/{id}/activity/draw"), None).await.unwrap().unwrap();
    let open = info.open.unwrap();
    let sealed = open.strip_prefix("http://draw.localhost:14710/.zrzur/start?ticket=").expect("the game's address");
    let ticket = open_ticket(KEY, sealed, room_clock() / 1000).expect("good");
    let session = info.activity.unwrap().id;
    assert_eq!((ticket.channel.as_str(), ticket.session.as_str()), (id.as_str(), session.as_str()));
    assert!(!format!("{ticket:?}").contains(&s.a.0.id));
    // others see that it runs, never the address
    let seen = call(&s.h, &s.b.1, "GET", &format!("/channels/{id}/activity"), None).await.unwrap().unwrap();
    assert!(seen.open.is_none() && seen.activity.is_some());

    let ask = |key: &str| seal_ask(key, &Ask { app: "draw".into(), sessions: vec![(id.clone(), session.clone()), ("x".into(), "y".into())], expires: room_clock() / 1000 + 30 });
    let r = s.h.client.post("/activities/still_there").body(ask(KEY)).dispatch().await;
    let answer: Answer = r.into_json().await.unwrap();
    assert_eq!(answer.sessions, [(session.clone(), vec![ticket.person])]);
    let r = s.h.client.post("/activities/still_there").body(ask("another-key-for-tests-32-characters")).dispatch().await;
    assert_ne!(r.status(), Status::Ok);
    delete_voice_state(&seat, &s.a.0.id).await.unwrap();
    let r = s.h.client.post("/activities/still_there").body(ask(KEY)).dispatch().await;
    assert!(r.into_json::<Answer>().await.unwrap().sessions.is_empty());
}

#[rocket::async_test]
async fn switched_off_ends_what_runs() {
    let s = setup(true).await;
    let id = s.room.id().to_string();
    let seat = sit(&s.room, &s.b.0).await;
    call(&s.h, &s.b.1, "PUT", &format!("/channels/{id}/activity/watch"), None).await.unwrap();
    let mut heard = PubSubTestHelper::new(&id).await;
    let edit = |on: bool| (format!("/servers/{}", s.server.id), Some(json!({ "activities_enabled": on })));
    let (path, body) = edit(false);
    call(&s.h, &s.a.1, "PATCH", &path, body).await.unwrap();
    heard.wait_for_event(|e| matches!(e, EventV1::RoomActivityUpdate { activity: None, .. })).await;
    let (path, body) = edit(true);
    call(&s.h, &s.a.1, "PATCH", &path, body).await.unwrap();
    assert!(get_room_activity(&id).await.unwrap().is_none(), "nothing of before is left");
    delete_voice_state(&seat, &s.b.0.id).await.unwrap();
}

#[rocket::async_test]
async fn a_timeout_ends_it_for_that_person() {
    let s = setup(true).await;
    let id = s.room.id().to_string();
    let base = format!("/channels/{id}/activity");
    for kind in ["draw", "watch"] {
        let seat = sit(&s.room, &s.a.0).await;
        sit(&s.room, &s.b.0).await;
        let edit = format!("/servers/{}/members/{}", s.server.id, s.b.0.id);
        call(&s.h, &s.a.1, "PATCH", &edit, Some(json!({ "remove": ["Timeout"] }))).await.unwrap();
        for who in [&s.a.1, &s.b.1] {
            call(&s.h, who, "PUT", &format!("{base}/{kind}"), None).await.unwrap();
        }
        let until = Timestamp::now_utc() + std::time::Duration::from_secs(600);
        call(&s.h, &s.a.1, "PATCH", &edit, Some(json!({ "timeout": until }))).await.unwrap();
        let running = get_room_activity(&id).await.unwrap().unwrap();
        assert_eq!(running.people, [s.a.0.id.clone()]);
        let r = call(&s.h, &s.b.1, "PUT", &format!("{base}/{kind}"), None).await;
        assert!(matches!(r, Err(ErrorType::MissingPermission { .. })), "{r:?}");
        let r = call(&s.h, &s.b.1, "POST", &format!("{base}/watch"), Some(json!({ "do": "pause", "position_ms": 1 }))).await;
        assert!(matches!(r, Err(ErrorType::MissingPermission { .. })), "{r:?}");
        if kind == "draw" {
            let ask = seal_ask(KEY, &Ask { app: "draw".into(), sessions: vec![("broken-draw".into(), "x".into()), (id.clone(), running.id.clone())], expires: room_clock() / 1000 + 30 });
            // Redis has something else where the first room's state should
            // be: nothing is said about that one, the other is answered
            use redis_kiss::AsyncCommands as _;
            let mut redis = redis_kiss::get_connection().await.unwrap().into_inner();
            let _: () = redis.del("room_activity:broken-draw").await.unwrap();
            let _: () = redis.lpush("room_activity:broken-draw", "odd").await.unwrap();
            let r = s.h.client.post("/activities/still_there").body(ask).dispatch().await;
            let _: () = redis.del("room_activity:broken-draw").await.unwrap();
            let answer = r.into_json::<Answer>().await.unwrap();
            assert_eq!(answer.sessions[0].1.len(), 1);
            assert_eq!(answer.failed, ["x"]);
        }
        for who in [&s.a.0, &s.b.0] {
            delete_voice_state(&seat, &who.id).await.unwrap();
        }
    }
}

#[rocket::async_test]
async fn a_closed_room_ends_it() {
    let s = setup(true).await;
    let id = s.room.id().to_string();
    let seat = sit(&s.room, &s.b.0).await;
    call(&s.h, &s.b.1, "PUT", &format!("/channels/{id}/activity/watch"), None).await.unwrap();
    let mut heard = PubSubTestHelper::new(&id).await;
    revolt_database::voice::delete_channel_voice_state(&seat, std::slice::from_ref(&s.b.0.id)).await.unwrap();
    heard.wait_for_event(|e| matches!(e, EventV1::RoomActivityUpdate { activity: None, .. })).await;
    assert!(get_room_activity(&id).await.unwrap().is_none());
}

#[rocket::async_test]
async fn nothing_on_a_stage() {
    let mut s = setup(true).await;
    let stage = voice_channel(&s.h, &mut s.server, true).await;
    let seat = sit(&stage, &s.a.0).await;
    let refused = call(&s.h, &s.a.1, "PUT", &format!("/channels/{}/activity/watch", stage.id()), None).await;
    assert!(matches!(refused, Err(ErrorType::FeatureDisabled { .. })));
    delete_voice_state(&seat, &s.a.0.id).await.unwrap();
}

/// A video sent by `who` in `channel`; its address
async fn film(s: &Setup, channel: &Channel, who: &User) -> String {
    let id = ulid::Ulid::new().to_string();
    let message = Message { id: ulid::Ulid::new().to_string(), channel: channel.id().to_string(), author: who.id.clone(), ..Default::default() };
    s.h.db.insert_message(&message).await.unwrap();
    s.h.db
        .insert_attachment(&File {
            id: id.clone(),
            tag: "attachments".to_string(),
            filename: "film.mp4".to_string(),
            hash: None,
            uploaded_at: Some(Timestamp::now_utc()),
            uploader_id: Some(who.id.clone()),
            used_for: Some(FileUsedFor { object_type: FileUsedForType::Message, id: message.id.clone() }),
            deleted: None,
            reported: None,
            purged: None,
            metadata: Metadata::File,
            content_type: "video/mp4".to_string(),
            size: 100,
            message_id: None,
            user_id: None,
            server_id: None,
            object_id: None,
            forwarded_from: None,
        })
        .await
        .unwrap();
    format!("{}/attachments/{id}/film.mp4", revolt_config::config().await.hosts.autumn)
}

#[rocket::async_test]
async fn a_mature_video_stays_in_mature_rooms() {
    let mut s = setup(true).await;
    let mature = |on| PartialChannel { nsfw: Some(on), ..Default::default() };
    let mut source = s.h.new_channel(&s.server).await;
    let link = film(&s, &source, &s.a.0).await;
    let base = format!("/channels/{}/activity", s.room.id());
    let add = json!({ "do": "add", "link": link });
    let watch = format!("{base}/watch");
    let seat = sit(&s.room, &s.a.0).await;
    sit(&s.room, &s.b.0).await;
    for who in [&s.a.1, &s.b.1] {
        call(&s.h, who, "PUT", &watch, None).await.unwrap();
    }
    call(&s.h, &s.b.1, "POST", &watch, Some(add.clone())).await.expect("an ordinary channel");

    source.update(&s.h.db, mature(true), vec![]).await.unwrap();
    let r = call(&s.h, &s.a.1, "POST", &watch, Some(add.clone())).await;
    assert!(matches!(r, Err(ErrorType::ForwardMatureContent)), "{r:?}");
    s.room.update(&s.h.db, mature(true), vec![]).await.unwrap();
    call(&s.h, &s.a.1, "POST", &watch, Some(add.clone())).await.expect("adults among themselves");

    // someone who is sixteen: neither from there nor in here
    let mut account = s.h.db.fetch_account(&s.b.0.id).await.unwrap();
    let now = Timestamp::now_utc();
    account.age = Some(revolt_database::AccountAge::declare((now.year() - 16, u8::from(now.month()))));
    account.save(&s.h.db).await.unwrap();
    for room_is_mature in [true, false] {
        s.room.update(&s.h.db, mature(room_is_mature), vec![]).await.unwrap();
        let r = call(&s.h, &s.b.1, "POST", &watch, Some(add.clone())).await;
        assert!(matches!(r, Err(ErrorType::AgeRestricted)), "{r:?}");
    }
    for who in [&s.a.0, &s.b.0] {
        delete_voice_state(&seat, &who.id).await.unwrap();
    }
}

#[test]
fn links() {
    let id = Some("dQw4w9WgXcQ".to_string());
    for good in [
        "https://www.youtube.com/watch?v=dQw4w9WgXcQ&list=x",
        "https://youtu.be/dQw4w9WgXcQ",
        " https://m.youtube.com/shorts/dQw4w9WgXcQ ",
        "https://music.youtube.com/watch?v=dQw4w9WgXcQ",
        "https://youtube.com/live/dQw4w9WgXcQ?feature=share",
    ] {
        assert_eq!(youtube_id(good), id, "{good}");
    }
    for bad in ["https://youtube.com.evil.example/watch?v=dQw4w9WgXcQ", "https://youtu.be/dQw4w9WgXc\"", "https://youtube.com/@name", "ftp://youtu.be/dQw4w9WgXcQ"] {
        assert_eq!(youtube_id(bad), None, "{bad}");
    }
    let files = "https://files.example";
    assert_eq!(own_file_id("https://files.example/attachments/AbC-1_/film.mp4", files).as_deref(), Some("AbC-1_"));
    for bad in ["https://files.example.evil/attachments/a/b", "https://files.example/avatars/a", "https://files.example/attachments//x", "https://files.example/attachments/../x"] {
        assert_eq!(own_file_id(bad, files), None, "{bad}");
    }
}
