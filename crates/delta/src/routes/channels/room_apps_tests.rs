//! Activities of bots in a voice room: who may open them, that the person is
//! asked first, what the page and the bot get to know, and that everything
//! that takes a right away also ends the session. Seats are written straight
//! into Redis, the way voice-ingress records them.
//! Runs on REFERENCE and MONGODB (TEST_DB).
use revolt_activity_ticket::{open_ticket, person_number, seal_ask, seal_ask_face, Answer, Ask, AskFace, LaunchKey, Place};
use revolt_config::config;
use revolt_database::{
    events::client::EventV1,
    hash_secret, in_seconds,
    iso8601_timestamp::Timestamp,
    voice::{create_voice_state, take_up_review, delete_voice_state, get_room_activity, room_clock, UserVoiceChannel},
    AccountAge, Bot, Channel, Member, OAuthClient, OAuthCode, OAuthGrant, PartialChannel, PartialUser, Server, Session, User,
};
use revolt_models::v0::{
    self, RoomApp, RoomAppAge, RoomAppMapping, RoomAppPermission, RoomAppPermissionAsk, RoomAppPlace, RoomAppPlatform,
    RoomAppProof, RoomAppState, RoomAppVerifiedHost,
};
use rocket::http::{ContentType, Header, Method, Status};
use serde_json::{json, Value};

use crate::util::test::{PubSubTestHelper, TestHarness};

const KEY: &str = "test-activities-key-of-32-characters";

pub(super) struct Setup {
    pub(super) h: TestHarness,
    pub(super) server: Server,
    pub(super) room: Channel,
    /// Owns the server and the bot
    pub(super) a: (User, Session),
    pub(super) b: (User, Session),
    pub(super) bot: Bot,
}

fn activity(state: RoomAppState) -> RoomApp {
    RoomApp {
        state,
        developer: "Bird Games".into(),
        description: "Draw together".into(),
        max_people: 8,
        mappings: vec![RoomAppMapping { prefix: "/".into(), target: "https://draw.birds.org".into() }],
        platforms: vec![RoomAppPlatform::Desktop],
        places: vec![RoomAppPlace::Voice],
        permissions: vec![RoomAppPermissionAsk { id: RoomAppPermission::VoiceRead, reason: "Shows who talks".into() }],
        verified_hosts: vec![RoomAppVerifiedHost { host: "draw.birds.org".into(), method: RoomAppProof::Dns, at: 1, lost_at: None }],
        revision: 1,
        ..Default::default()
    }
}

impl Setup {
    pub(super) async fn new(state: RoomAppState) -> Self {
        let h = TestHarness::new().await;
        let (_, a_session, a) = h.new_user().await;
        let (_, b_session, b) = h.new_user().await;
        let (mut server, _) = h.new_server(&a).await;
        for user in [&a, &b] {
            Member::create(&h.db, &server, user, None).await.expect("member");
        }
        let room = Channel::create_server_channel(
            &h.db,
            &mut server,
            v0::DataCreateServerChannel {
                channel_type: v0::LegacyServerChannelType::Voice,
                name: "Voice".to_string(),
                description: None,
                nsfw: Some(false),
                voice: Some(v0::VoiceInformation { max_users: None, ..Default::default() }),
                announcement: None,
                category: None,
                private: None,
            },
            true,
        )
        .await
        .expect("`Channel`");
        let (bot, _) = h.new_bot(&a).await;
        assert!(h.db.save_room_app(&bot.id, None, Some(&activity(state))).await.unwrap());
        Setup { h, server, room, a: (a, a_session), b: (b, b_session), bot }
    }

    pub(super) async fn switch(&self, body: Value) -> Status {
        self.call(&self.a.1, Method::Patch, &format!("/servers/{}/room_apps", self.server.id), Some(body)).await.0
    }

    pub(super) async fn call(&self, who: &Session, method: Method, path: &str, body: Option<Value>) -> (Status, Value) {
        let header = Header::new("x-session-token", who.token.clone());
        let mut r = self.h.client.req(method, path.to_string()).header(header);
        if let Some(body) = body {
            r = r.header(ContentType::JSON).body(body.to_string());
        }
        let r = r.dispatch().await;
        let status = r.status();
        (status, serde_json::from_str(&r.into_string().await.unwrap_or_default()).unwrap_or(Value::Null))
    }

    pub(super) async fn open(&self, who: &Session, body: Value) -> (Status, Value) {
        let path = format!("/channels/{}/room_apps/{}", self.room.id(), self.bot.id);
        self.call(who, Method::Post, &path, Some(body)).await
    }

    pub(super) async fn list(&self, who: &Session) -> Value {
        self.call(who, Method::Get, &format!("/channels/{}/room_apps", self.room.id()), None).await.1
    }

    pub(super) async fn sit(&self, user: &User) -> UserVoiceChannel {
        let seat = UserVoiceChannel::from_channel(&self.room);
        create_voice_state(&seat, &user.id, Timestamp::now_utc()).await.unwrap();
        seat
    }

    pub(super) async fn set(&self, f: impl FnOnce(&mut RoomApp)) {
        let mut app = self.h.db.fetch_bot(&self.bot.id).await.unwrap().room_app.unwrap();
        let revision = app.revision;
        f(&mut app);
        app.revision += 1;
        assert!(self.h.db.save_room_app(&self.bot.id, Some(revision), Some(&app)).await.unwrap());
    }

    pub(super) async fn born(&self, user: &User, year: i32) {
        let mut account = self.h.db.fetch_account(&user.id).await.unwrap();
        account.age = Some(AccountAge::declare((year, 1)));
        account.save(&self.h.db).await.unwrap();
    }

    /// What the gateway asks while pages are open: how many may stay
    async fn still_there(&self) -> usize {
        let Some(activity) = get_room_activity(self.room.id()).await.unwrap() else { return 0 };
        let sessions = vec![(self.room.id().to_string(), activity.id)];
        let ask = Ask { app: self.bot.id.clone(), sessions, expires: room_clock() / 1000 + 30 };
        let r = self.h.client.post("/activities/still_there").body(seal_ask(KEY, &ask)).dispatch().await;
        assert_eq!(r.status(), Status::Ok);
        r.into_json::<Answer>().await.unwrap().sessions.first().map_or(0, |(_, people)| people.len())
    }

    async fn running(&self) -> bool {
        get_room_activity(self.room.id()).await.unwrap().is_some()
    }
}

/// Friends as numbers, only those who play too and only for who allowed it
#[rocket::async_test]
async fn friends_who_play_it_too() {
    let mut s = Setup::new(RoomAppState::Published).await;
    s.set(|app| app.permissions = vec![RoomAppPermissionAsk { id: RoomAppPermission::FriendsRead, reason: "To play together".into() }]).await;
    s.switch(json!({ "enabled": true })).await;
    let (_, c_session, mut c) = s.h.new_user().await;
    let (_, _, mut d) = s.h.new_user().await;
    for other in [&mut s.b.0, &mut c, &mut d] {
        let mut me = s.h.db.fetch_user(&s.a.0.id).await.unwrap();
        other.add_friend(&s.h.db, &s.h.amqp, &mut me).await.unwrap();
        *other = s.h.db.fetch_user(&other.id).await.unwrap();
        me = s.h.db.fetch_user(&me.id).await.unwrap();
        me.add_friend(&s.h.db, &s.h.amqp, other).await.unwrap();
    }
    s.sit(&s.a.0).await;
    s.sit(&s.b.0).await;
    // c opened it before and allowed it, d opened it and did not
    for (who, allowed) in [(&c, vec![RoomAppPermission::FriendsRead]), (&d, vec![])] {
        let consent = revolt_database::RoomAppConsent {
            id: revolt_database::RoomAppConsent::key(&who.id, &s.bot.id, false), test: false, user: who.id.clone(), app: s.bot.id.clone(), allowed,
            asked: vec![RoomAppPermission::FriendsRead], developer: "Bird Games".into(), signed_in: vec![], at: 1,
        };
        s.h.db.save_room_app_consent(&consent).await.unwrap();
    }
    let ask = async |who: &Session, session: &str| s.call(who, Method::Get, &format!("/channels/{}/room_apps/{}/friends?session={session}", s.room.id(), s.bot.id), None).await;
    let (_, body) = s.open(&s.a.1, json!({ "consents": ["friends.read"] })).await;
    let session = body["session"]["_id"].as_str().unwrap().to_owned();
    // in the same session, and still not named: b did not allow it
    assert_eq!(s.open(&s.b.1, json!({ "consents": [] })).await.1["result"], "opened");
    let (_, body) = ask(&s.a.1, &session).await;
    assert_eq!(body["friends"].as_array().unwrap().len(), 1, "{body}");
    assert_eq!(s.open(&s.b.1, json!({ "consents": ["friends.read"] })).await.1["result"], "opened");
    let (status, body) = ask(&s.a.1, &session).await;
    assert_eq!(status, Status::Ok, "{body}");
    let friends = body["friends"].as_array().unwrap();
    let number = |user: &User| revolt_activity_ticket::person_number(KEY, &s.bot.id, &user.id);
    assert_eq!((friends.len(), &friends[0]["id"], &friends[0]["here"]), (2, &json!(number(&s.b.0)), &json!(true)), "{body}");
    assert_eq!((&friends[1]["id"], &friends[1]["here"]), (&json!(number(&c)), &json!(false)));
    for user in [&s.a.0, &s.b.0, &c, &d] {
        assert!(!body.to_string().contains(&user.id), "a real id: {body}");
    }
    // allowed for somebody else's activity: this one has another developer now
    let mut old = s.h.db.fetch_room_app_consent(&c.id, &s.bot.id, false).await.unwrap().unwrap();
    old.developer = "Somebody else".into();
    s.h.db.save_room_app_consent(&old).await.unwrap();
    let (_, body) = ask(&s.a.1, &session).await;
    assert_eq!(body["friends"].as_array().unwrap().len(), 1, "{body}");
    // who allowed nothing, another session, somebody who is not in it
    assert_eq!(s.open(&s.b.1, json!({ "consents": [] })).await.1["result"], "opened");
    assert_eq!(ask(&s.b.1, &session).await.0, Status::Forbidden);
    assert_eq!(ask(&s.a.1, "01JAAAAAAAAAAAAAAAAAAAAAAA").await.0, Status::NotFound);
    assert_ne!(ask(&c_session, &session).await.0, Status::Ok);
    for _ in 0..2 {
        assert_eq!(ask(&s.a.1, &session).await.0, Status::Ok);
    }
    assert_eq!(ask(&s.a.1, &session).await.0, Status::TooManyRequests);
    // out of the activity but still in the room, while b goes on in it
    assert_eq!(s.call(&s.a.1, Method::Delete, &format!("/channels/{}/activity", s.room.id()), None).await.0, Status::NoContent);
    assert_eq!(ask(&s.a.1, &session).await.0, Status::NotFound);
}

/// Not asked for any more: what was allowed before counts no longer
#[rocket::async_test]
async fn friends_only_while_it_asks_for_them() {
    let s = Setup::new(RoomAppState::Published).await;
    s.set(|app| app.permissions = vec![RoomAppPermissionAsk { id: RoomAppPermission::FriendsRead, reason: "To play together".into() }]).await;
    s.switch(json!({ "enabled": true })).await;
    s.sit(&s.a.0).await;
    let (_, body) = s.open(&s.a.1, json!({ "consents": ["friends.read"] })).await;
    let path = format!("/channels/{}/room_apps/{}/friends?session={}", s.room.id(), s.bot.id, body["session"]["_id"].as_str().unwrap());
    assert_eq!(s.call(&s.a.1, Method::Get, &path, None).await.0, Status::Ok);
    s.set(|app| app.permissions = vec![]).await;
    assert_eq!(s.call(&s.a.1, Method::Get, &path, None).await.0, Status::Forbidden);
}

/// A shared link's words reach the page's ticket, and only plain ones
#[rocket::async_test]
async fn a_shared_link_carries_two_words() {
    let s = Setup::new(RoomAppState::Published).await;
    s.switch(json!({ "enabled": true })).await;
    s.sit(&s.a.0).await;
    let long = "x".repeat(65);
    for bad in [json!({ "custom_id": "" }), json!({ "custom_id": long }), json!({ "custom_id": "a b" }), json!({ "custom_id": "a&lang=x" })] {
        let mut data = bad.clone();
        data["consents"] = json!([]);
        assert_eq!(s.open(&s.a.1, data).await.1["type"], "InvalidProperty", "{bad}");
    }
    s.sit(&s.b.0).await;
    let (_, shared) = s.open(&s.b.1, json!({ "consents": [] })).await;
    let referrer = shared["referrer"].as_str().unwrap();
    assert!(!referrer.contains(shared["person"].as_str().unwrap()), "{referrer}");
    let told = |body: &Value| {
        let ticket = body["open"].as_str().unwrap().split("ticket=").nth(1).unwrap().split('&').next().unwrap();
        revolt_activity_ticket::open_ticket(KEY, ticket, room_clock() / 1000).unwrap().referrer_id
    };
    // made up, a real id, a bare number, somebody else's activity: in without it
    let elsewhere = revolt_activity_ticket::seal_referrer(KEY, "01JAAAAAAAAAAAAAAAAAAAAAAA", "123456789012345678", room_clock() / 1000).unwrap();
    for bad in ["12", s.b.0.id.as_str(), shared["person"].as_str().unwrap(), elsewhere.as_str()] {
        let (_, body) = s.open(&s.a.1, json!({ "consents": [], "referrer_id": bad })).await;
        assert_eq!((&body["result"], told(&body)), (&json!("opened"), None), "{bad}");
    }
    let (_, body) = s.open(&s.a.1, json!({ "consents": [], "custom_id": "level_7.a~b-c", "referrer_id": referrer })).await;
    let ticket = body["open"].as_str().unwrap().split("ticket=").nth(1).unwrap().split('&').next().unwrap();
    let ticket = revolt_activity_ticket::open_ticket(KEY, ticket, room_clock() / 1000).unwrap();
    assert_eq!((ticket.custom_id.as_deref(), ticket.referrer_id.as_deref()), (Some("level_7.a~b-c"), shared["person"].as_str()));
}

/// The owner sees how often, and nobody sees who
#[rocket::async_test]
async fn the_owner_sees_how_often_it_was_played() {
    let s = Setup::new(RoomAppState::Published).await;
    s.switch(json!({ "enabled": true })).await;
    s.sit(&s.a.0).await;
    s.sit(&s.b.0).await;
    for who in [&s.a.1, &s.b.1, &s.b.1] {
        assert_eq!(s.open(who, json!({ "consents": [] })).await.1["result"], "opened");
    }
    let path = format!("/bots/{}/room_app/days", s.bot.id);
    let (status, body) = s.call(&s.a.1, Method::Get, &path, None).await;
    assert_eq!(status, Status::Ok, "{body}");
    let days = body["days"].as_array().unwrap();
    assert_eq!((days.len(), &days[0]["started"], &days[0]["joined"], &days[0]["most_people"]), (1, &json!(1), &json!(2), &json!(2)), "{body}");
    assert!(![&s.a.0.id, &s.b.0.id, &s.server.id].iter().any(|id| body.to_string().contains(id.as_str())));
    assert_eq!(s.call(&s.b.1, Method::Get, &path, None).await.0, Status::NotFound);
    // a test does not count
    s.set(|app| app.state = RoomAppState::Testing).await;
    revolt_database::voice::leave_room_activity(s.room.id(), &s.a.0.id).await.unwrap();
    s.open(&s.a.1, json!({ "consents": [] })).await;
    assert_eq!(s.call(&s.a.1, Method::Get, &path, None).await.1, body);
    s.h.db.delete_room_app_days(&s.bot.id).await.unwrap();
    assert_eq!(s.call(&s.a.1, Method::Get, &path, None).await.1["days"], json!([]));
}

#[rocket::async_test]
async fn asked_first_then_opened_and_joined() {
    let s = Setup::new(RoomAppState::Published).await;
    s.sit(&s.a.0).await;
    s.sit(&s.b.0).await;
    // the server's switch is off
    assert_eq!(s.list(&s.b.1).await["enabled"], false);
    let (_, body) = s.open(&s.b.1, json!({ "consents": [] })).await;
    assert_eq!((body["type"].as_str(), body["feature"].as_str()), (Some("FeatureDisabled"), Some("room_apps")));
    // a member may not switch it on
    let path = format!("/servers/{}/room_apps", s.server.id);
    assert_eq!(s.call(&s.b.1, Method::Patch, &path, Some(json!({ "enabled": true }))).await.0, Status::Forbidden);
    assert_eq!(s.switch(json!({ "enabled": true })).await, Status::Ok);
    let list = s.list(&s.b.1).await;
    assert_eq!((&list["enabled"], &list["apps"][0]["app_id"]), (&json!(true), &json!(s.bot.id)), "{list}");
    assert!(!list.to_string().contains("birds.org"), "no addresses: {list}");

    let mut heard = PubSubTestHelper::new(&format!("{}!", s.bot.id)).await;
    let (status, body) = s.open(&s.b.1, json!({})).await;
    assert_eq!((status, body["result"].as_str()), (Status::Ok, Some("consent_needed")), "{body}");
    assert!(!s.running().await, "asking starts nothing");
    // what it does not ask for cannot be given
    assert_eq!(s.open(&s.b.1, json!({ "consents": ["presence.write"] })).await.1["type"], "InvalidProperty");

    let (status, body) = s.open(&s.b.1, json!({ "consents": ["voice.read"], "platform": "desktop", "lang": "ar" })).await;
    assert_eq!((status, body["result"].as_str()), (Status::Ok, Some("opened")), "{body}");
    let session = body["session"]["_id"].as_str().unwrap().to_string();
    let person = person_number(KEY, &s.bot.id, &s.b.0.id);
    assert_eq!(body["person"], json!(person));
    assert_eq!(body["session"]["app"]["known_as"][&s.b.0.id]["id"], json!(person));

    // the address: this activity's own host, and a ticket without a user id
    let prefix = format!("http://{}.localhost:14710/.zrzur/start?ticket=", s.bot.id.to_ascii_lowercase());
    let sealed = body["open"].as_str().unwrap().strip_prefix(&prefix).expect("its own address");
    let sealed = sealed.strip_suffix("&platform=desktop&lang=ar").expect("the person's language");
    assert_eq!(s.open(&s.b.1, json!({ "lang": "a&x=1" })).await.1["type"], "InvalidProperty");
    let ticket = open_ticket(KEY, sealed, room_clock() / 1000).expect("good");
    assert_eq!((&ticket.app, &ticket.session, &ticket.person), (&s.bot.id, &session, &person));
    assert!(!format!("{ticket:?}").contains(&s.b.0.id));

    // the launch token: checked against the public key at its fixed address
    let token = body["launch_token"].as_str().unwrap();
    let keys: Value = s.h.client.get("/activities/keys").dispatch().await.into_json().await.unwrap();
    let key = LaunchKey::read(&config().await.features.room_activities.launch_key).unwrap();
    assert_eq!(keys, key.jwks());
    let claims = serde_json::to_value(key.open(token).expect("signed with it")).unwrap();
    assert_eq!((&claims["aud"], &claims["sub"], &claims["session"]), (&json!(s.bot.id), &json!(person), &json!(session)));
    assert_eq!(claims["exp"].as_u64().unwrap() - claims["iat"].as_u64().unwrap(), 120);
    assert!(!claims.to_string().contains(&s.b.0.id), "{claims}");

    // a page that loads anew gets another token, only for who is in it
    let path = format!("/channels/{}/room_apps/{}/launch_token", s.room.id(), s.bot.id);
    let (status, fresh) = s.call(&s.b.1, Method::Post, &path, Some(json!({ "session": session }))).await;
    assert_eq!(status, Status::Ok, "{fresh}");
    let again = key.open(fresh["launch_token"].as_str().unwrap()).expect("signed");
    assert_eq!((&again.sub, &again.session), (&person, &session));
    assert_ne!(json!(again.jti), claims["jti"]);
    for (who, wanted) in [(&s.a.1, session.as_str()), (&s.b.1, "over")] {
        assert_eq!(s.call(who, Method::Post, &path, Some(json!({ "session": wanted }))).await.0, Status::NotFound);
    }

    // the bot hears of it, in numbers
    let event = heard.wait_for_event(|e| matches!(e, EventV1::RoomAppSessionStart { session: x } if x.id == session)).await;
    assert!(!format!("{event:?}").contains(&s.b.0.id));

    // the second person: asked too, then in the same session
    let (_, body) = s.open(&s.a.1, json!({ "join": session })).await;
    assert_eq!(body["result"], "consent_needed");
    assert_eq!(s.open(&s.a.1, json!({ "consents": [], "join": "over" })).await.0, Status::NotFound);
    let (_, body) = s.open(&s.a.1, json!({ "consents": [], "join": session })).await;
    assert_eq!((&body["session"]["_id"], &body["allowed"]), (&json!(session), &json!([])), "{body}");
    assert_eq!(body["session"]["people"], json!([s.b.0.id, s.a.0.id]));
    heard.wait_for_event(|e| matches!(e, EventV1::RoomAppSessionUpdate { session: x } if x.people.len() == 2)).await;

    // the bot may ask, with its token; nobody else
    let path = format!("/applications/{}/room_sessions/{session}", s.bot.id);
    let ask = |token: String| s.h.client.get(path.clone()).header(Header::new("x-bot-token", token)).dispatch();
    let bot = s.h.new_bot(&s.a.0).await.0;
    let r = ask(s.bot.token.clone()).await;
    assert_eq!(r.status(), Status::Ok);
    let seen: Value = r.into_json().await.unwrap();
    assert_eq!((&seen["channel_id"], seen["people"].as_array().unwrap().len()), (&json!(s.room.id()), 2));
    assert!(!seen.to_string().contains(&s.b.0.id));
    assert_eq!(ask(bot.token.clone()).await.status(), Status::NotFound, "another bot");
    assert_eq!(s.call(&s.a.1, Method::Get, &path, None).await.0, Status::BadRequest, "not even its owner");

    // leaving the call is leaving; the last one ends it
    let seat = UserVoiceChannel::from_channel(&s.room);
    delete_voice_state(&seat, &s.b.0.id).await.unwrap();
    heard.wait_for_event(|e| matches!(e, EventV1::RoomAppSessionUpdate { session: x } if x.people.len() == 1)).await;
    s.call(&s.a.1, Method::Delete, &format!("/channels/{}/activity", s.room.id()), None).await;
    heard.wait_for_event(|e| matches!(e, EventV1::RoomAppSessionEnd { id, .. } if *id == session)).await;
    assert_eq!(ask(s.bot.token.clone()).await.status(), Status::NotFound);
    delete_voice_state(&seat, &s.a.0.id).await.unwrap();
}

#[rocket::async_test]
async fn only_with_a_seat_and_a_right_to_the_room() {
    let s = Setup::new(RoomAppState::Published).await;
    s.switch(json!({ "enabled": true })).await;
    assert_eq!(s.open(&s.b.1, json!({ "consents": [] })).await.1["type"], "NotConnected");
    let (_, stranger, _) = s.h.new_user().await;
    assert_ne!(s.open(&stranger, json!({ "consents": [] })).await.0, Status::Ok);
    assert_eq!(s.open(&s.b.1, json!({ "platform": "phone" })).await.1["type"], "NotConnected");
    let seat = s.sit(&s.b.0).await;
    assert_eq!(s.open(&s.b.1, json!({ "platform": "phone" })).await.1["type"], "InvalidOperation");
    // while something else runs, it stays
    let edit = json!({ "activities_enabled": true });
    s.call(&s.a.1, Method::Patch, &format!("/servers/{}", s.server.id), Some(edit)).await;
    let base = format!("/channels/{}/activity", s.room.id());
    assert_eq!(s.call(&s.b.1, Method::Put, &format!("{base}/watch"), None).await.0, Status::Ok);
    assert_eq!(s.open(&s.b.1, json!({ "consents": [] })).await.1["type"], "AlreadyConnected");
    // and it is not opened by the way of our own activities
    assert_eq!(s.call(&s.b.1, Method::Put, &format!("{base}/app"), None).await.0, Status::NotFound);
    delete_voice_state(&seat, &s.b.0.id).await.unwrap();
}

#[rocket::async_test]
async fn before_the_review_only_owner_and_testers() {
    for state in [RoomAppState::Testing, RoomAppState::Review] {
        let s = Setup::new(state).await;
        s.switch(json!({ "enabled": true })).await;
        s.sit(&s.a.0).await;
        let seat = s.sit(&s.b.0).await;
        assert_eq!(s.list(&s.b.1).await["apps"], json!([]));
        assert_eq!(s.open(&s.b.1, json!({ "consents": [] })).await.0, Status::NotFound);
        assert_eq!(s.list(&s.a.1).await["apps"][0]["test"], true);
        let (_, body) = s.open(&s.a.1, json!({ "consents": [] })).await;
        assert_eq!(body["session"]["app"]["test"], true, "{body}");
        s.set(|app| app.testers = vec![s.b.0.id.clone()]).await;
        assert_eq!(s.open(&s.b.1, json!({ "consents": [] })).await.0, Status::Ok);
        delete_voice_state(&seat, &s.a.0.id).await.unwrap();
        delete_voice_state(&seat, &s.b.0.id).await.unwrap();
    }
    for state in [RoomAppState::Draft, RoomAppState::Paused] {
        let s = Setup::new(state).await;
        s.switch(json!({ "enabled": true })).await;
        let seat = s.sit(&s.a.0).await;
        assert_eq!(s.list(&s.a.1).await["apps"], json!([]));
        assert_eq!(s.open(&s.a.1, json!({ "consents": [] })).await.0, Status::NotFound, "not even its owner");
        delete_voice_state(&seat, &s.a.0.id).await.unwrap();
    }
}

#[rocket::async_test]
async fn too_young_is_refused_and_not_offered() {
    let mut s = Setup::new(RoomAppState::Published).await;
    s.switch(json!({ "enabled": true })).await;
    let seat = s.sit(&s.b.0).await;
    let year = Timestamp::now_utc().year();
    // without a declared age the API refuses the person before this
    s.set(|app| app.age = RoomAppAge::Sixteen).await;
    for (born, good) in [(year - 14, false), (year - 17, true)] {
        s.born(&s.b.0, born).await;
        assert_eq!(s.list(&s.b.1).await["apps"].as_array().unwrap().len(), good as usize, "{born:?}");
        let (_, body) = s.open(&s.b.1, json!({ "consents": [] })).await;
        assert_eq!(body["type"] == "AgeRestricted", !good, "{born:?} {body}");
        assert_eq!(s.running().await, good);
    }
    s.call(&s.b.1, Method::Delete, &format!("/channels/{}/activity", s.room.id()), None).await;

    // 18: a declared adult, and an age-restricted room
    s.set(|app| app.age = RoomAppAge::Adult).await;
    s.born(&s.b.0, year - 30).await;
    assert_eq!(s.open(&s.b.1, json!({ "consents": [] })).await.1["type"], "AgeRestricted", "an ordinary room");
    s.room.update(&s.h.db, PartialChannel { nsfw: Some(true), ..Default::default() }, vec![]).await.unwrap();
    let (status, body) = s.open(&s.b.1, json!({ "consents": [] })).await;
    assert_eq!(status, Status::Ok, "{body}");
    s.call(&s.b.1, Method::Delete, &format!("/channels/{}/activity", s.room.id()), None).await;
    // the room alone keeps the young out, whatever the activity says
    s.set(|app| app.age = RoomAppAge::All).await;
    s.born(&s.b.0, year - 17).await;
    assert_eq!(s.open(&s.b.1, json!({ "consents": [] })).await.1["type"], "AgeRestricted");
    delete_voice_state(&seat, &s.b.0.id).await.unwrap();
}

#[rocket::async_test]
async fn asked_again_only_for_something_new() {
    let s = Setup::new(RoomAppState::Published).await;
    s.switch(json!({ "enabled": true })).await;
    let seat = s.sit(&s.b.0).await;
    s.open(&s.b.1, json!({ "consents": ["voice.read"] })).await;
    let (_, body) = s.open(&s.b.1, json!({})).await;
    assert_eq!((&body["result"], &body["allowed"]), (&json!("opened"), &json!(["voice.read"])), "{body}");
    // the others' apps may pass on that this person speaks, as long as they allow it
    let heard = async || {
        let known = get_room_activity(s.room.id()).await.unwrap().unwrap().app.unwrap().known_as;
        serde_json::to_value(&known[&s.b.0.id]).unwrap()["voice"].clone()
    };
    assert_eq!(heard().await, json!(true));
    s.open(&s.b.1, json!({ "consents": [] })).await;
    assert_eq!(heard().await, Value::Null, "taken back while in it");
    s.open(&s.b.1, json!({ "consents": ["voice.read"] })).await;
    assert_eq!(heard().await, json!(true));
    s.set(|app| app.permissions.push(RoomAppPermissionAsk { id: RoomAppPermission::PlaceRead, reason: "Shows the room".into() })).await;
    let (_, body) = s.open(&s.b.1, json!({})).await;
    assert_eq!((&body["result"], &body["allowed"]), (&json!("consent_needed"), &json!(["voice.read"])), "{body}");
    let (_, body) = s.open(&s.b.1, json!({ "consents": ["voice.read"] })).await;
    assert_eq!(body["allowed"], json!(["voice.read"]), "no is an answer");
    let (_, list) = s.call(&s.b.1, Method::Get, "/users/@me/room_apps", None).await;
    assert_eq!((&list[0]["asked"], &list[0]["allowed"]), (&json!(["voice.read", "place.read"]), &json!(["voice.read"])));
    assert_eq!(s.open(&s.b.1, json!({})).await.1["result"], "opened");
    // no longer asked for, no longer given
    s.set(|app| app.permissions.remove(0).reason.clear()).await;
    assert_eq!(s.open(&s.b.1, json!({})).await.1["allowed"], json!([]));
    // somebody else runs it now
    s.set(|app| app.developer = "Fox Games".into()).await;
    assert_eq!(s.open(&s.b.1, json!({})).await.1["result"], "consent_needed");
    s.open(&s.b.1, json!({ "consents": [] })).await;

    // taking it back: out of the session, and asked the next time
    let (_, list) = s.call(&s.b.1, Method::Get, "/users/@me/room_apps", None).await;
    assert_eq!((&list[0]["app_id"], &list[0]["developer"]), (&json!(s.bot.id), &json!("Fox Games")), "{list}");
    assert_eq!(list[0]["asked"], json!(["place.read"]), "what it asked then");
    assert!(s.running().await);
    let path = format!("/users/@me/room_apps/{}", s.bot.id);
    assert_eq!(s.call(&s.b.1, Method::Delete, &path, None).await.0, Status::NoContent);
    assert!(!s.running().await);
    assert_eq!(s.open(&s.b.1, json!({})).await.1["result"], "consent_needed");
    delete_voice_state(&seat, &s.b.0.id).await.unwrap();
}

#[rocket::async_test]
async fn it_ends_when_the_right_to_it_ends() {
    let s = Setup::new(RoomAppState::Published).await;
    s.switch(json!({ "enabled": true })).await;
    let seat = s.sit(&s.b.0).await;
    let start = || async {
        let (status, body) = s.open(&s.b.1, json!({ "consents": [] })).await;
        assert_eq!(status, Status::Ok, "{body}");
        assert!(s.running().await);
    };
    // the server blocks it, then switches all of them off
    start().await;
    assert_eq!(s.switch(json!({ "blocked": ["not an id"] })).await, Status::BadRequest);
    assert!(s.running().await);
    assert_eq!(s.switch(json!({ "blocked": [s.bot.id] })).await, Status::Ok);
    assert!(!s.running().await);
    assert_eq!(s.open(&s.b.1, json!({ "consents": [] })).await.0, Status::NotFound);
    assert_eq!(s.list(&s.b.1).await["apps"], json!([]));
    s.switch(json!({ "blocked": [] })).await;
    start().await;
    let mut heard = PubSubTestHelper::new(&format!("{}!", s.bot.id)).await;
    s.switch(json!({ "enabled": false })).await;
    heard.wait_for_event(|e| matches!(e, EventV1::RoomAppSessionEnd { .. })).await;
    assert!(!s.running().await);
    s.switch(json!({ "enabled": true })).await;
    assert!(!s.running().await, "it does not come back by itself");

    // its owner changes the address: a new review, and nobody stays in
    start().await;
    let path = format!("/bots/{}/room_app", s.bot.id);
    let mut data = json!({
        "developer": "Bird Games", "description": "Draw together", "max_people": 6,
        "mappings": [{ "prefix": "/", "target": "https://draw.birds.org" }],
        "platforms": ["desktop"], "places": ["voice"],
        "permissions": [{ "id": "voice.read", "reason": "Shows who talks" }],
    });
    let (_, body) = s.call(&s.a.1, Method::Put, &path, Some(data.clone())).await;
    assert_eq!(body["app"]["state"], "published", "{body}");
    assert!(s.running().await, "another number of players disturbs nobody");
    for (field, value) in [("description", json!("New words")), ("mappings", json!([{ "prefix": "/", "target": "https://draw.birds.org/two" }]))] {
        s.set(|app| app.state = RoomAppState::Published).await;
        start().await;
        data[field] = value;
        let (_, body) = s.call(&s.a.1, Method::Put, &path, Some(data.clone())).await;
        assert_eq!(body["app"]["state"], "testing", "{body}");
        assert!(!s.running().await, "{field}");
    }

    // the bot is deleted
    s.set(|app| app.state = RoomAppState::Published).await;
    start().await;
    s.h.db.fetch_bot(&s.bot.id).await.unwrap().delete(&s.h.db).await.unwrap();
    assert!(!s.running().await);
    delete_voice_state(&seat, &s.b.0.id).await.unwrap();
}

#[rocket::async_test]
async fn every_sign_of_life_looks_again() {
    let mut s = Setup::new(RoomAppState::Published).await;
    s.switch(json!({ "enabled": true })).await;
    let year = Timestamp::now_utc().year();
    s.sit(&s.a.0).await;
    let seat = s.sit(&s.b.0).await;
    for who in [&s.a.1, &s.b.1] {
        let (status, body) = s.open(who, json!({ "consents": [] })).await;
        assert_eq!(status, Status::Ok, "{body}");
    }
    assert_eq!(s.still_there().await, 2);
    // the rating goes up while they are in it: the one below it is out
    s.born(&s.a.0, year - 30).await;
    s.born(&s.b.0, year - 14).await;
    s.set(|app| app.age = RoomAppAge::Sixteen).await;
    assert_eq!(s.still_there().await, 1);
    let left = get_room_activity(s.room.id()).await.unwrap().unwrap().people;
    assert_eq!(left, [s.a.0.id.clone()], "out of the session too, not only of the page");
    // the room becomes age-restricted: 14 may not open it, 30 may stay
    s.set(|app| app.age = RoomAppAge::All).await;
    assert_eq!(s.open(&s.b.1, json!({ "consents": [] })).await.0, Status::Ok);
    assert_eq!(s.still_there().await, 2);
    s.room.update(&s.h.db, PartialChannel { nsfw: Some(true), ..Default::default() }, vec![]).await.unwrap();
    assert_eq!(s.still_there().await, 1);
    // a member in timeout keeps the seat, but not the activity
    s.room.update(&s.h.db, PartialChannel { nsfw: Some(false), ..Default::default() }, vec![]).await.unwrap();
    assert_eq!(s.open(&s.b.1, json!({ "consents": [] })).await.0, Status::Ok);
    assert_eq!(s.still_there().await, 2);
    let path = format!("/servers/{}/members/{}", s.server.id, s.b.0.id);
    let until = Timestamp::now_utc() + std::time::Duration::from_secs(600);
    let (status, body) = s.call(&s.a.1, Method::Patch, &path, Some(json!({ "timeout": until }))).await;
    assert_eq!(status, Status::Ok, "{body}");
    assert_eq!(s.open(&s.b.1, json!({ "consents": [] })).await.1["type"], "MissingPermission");
    assert_eq!(s.still_there().await, 1);
    // back to testing: only its owner stays; paused: nobody
    s.set(|app| app.state = RoomAppState::Testing).await;
    assert_eq!(s.still_there().await, 1);
    s.set(|app| app.state = RoomAppState::Paused).await;
    assert_eq!(s.still_there().await, 0);
    assert!(!s.running().await);
    delete_voice_state(&seat, &s.a.0.id).await.unwrap();
    delete_voice_state(&seat, &s.b.0.id).await.unwrap();
}

#[rocket::async_test]
async fn only_our_service_learns_where_it_leads() {
    let s = Setup::new(RoomAppState::Published).await;
    s.switch(json!({ "enabled": true })).await;
    let seat = s.sit(&s.a.0).await;
    let (_, body) = s.open(&s.a.1, json!({ "consents": [] })).await;
    let session = body["session"]["_id"].as_str().unwrap().to_string();
    let ask = |key: &'static str, app: &str, session: &str| {
        let sessions = vec![(s.room.id().to_string(), session.to_string())];
        let sealed = seal_ask(key, &Ask { app: app.to_string(), sessions, expires: room_clock() / 1000 + 30 });
        s.h.client.post("/activities/place").body(sealed).dispatch()
    };
    let place: Place = ask(KEY, &s.bot.id, &session).await.into_json().await.unwrap();
    assert_eq!(place, Place { server: s.server.id.clone(), room: None, files: place.files.clone(), ways: vec![("/".into(), "https://draw.birds.org".into())] });
    assert_ne!(ask("another-key-for-tests-32-characters", &s.bot.id, &session).await.status(), Status::Ok);
    assert_eq!(ask(KEY, &s.bot.id, "over").await.status(), Status::NotFound);
    assert_eq!(ask(KEY, &s.a.0.id, &session).await.status(), Status::NotFound, "another activity");
    let files = place.files;
    // a test address counts only while it is tried
    s.set(|app| app.test_target = Some("https://try.birds.org".into())).await;
    let place: Place = ask(KEY, &s.bot.id, &session).await.into_json().await.unwrap();
    assert_eq!(place.ways[0].1, "https://draw.birds.org");
    s.set(|app| app.state = RoomAppState::Testing).await;
    let place: Place = ask(KEY, &s.bot.id, &session).await.into_json().await.unwrap();
    assert_eq!(place.ways, [("/".to_string(), "https://try.birds.org".to_string())]);
    assert!(files.len() == 32 && place.files != files, "other files now");
    // in review everybody sees what would be published
    s.set(|app| app.state = RoomAppState::Review).await;
    let place: Place = ask(KEY, &s.bot.id, &session).await.into_json().await.unwrap();
    assert_eq!(place.ways, [("/".to_string(), "https://draw.birds.org".to_string())]);
    delete_voice_state(&seat, &s.a.0.id).await.unwrap();
}

#[rocket::async_test]
async fn only_as_many_as_it_takes() {
    let s = Setup::new(RoomAppState::Published).await;
    s.switch(json!({ "enabled": true })).await;
    s.set(|app| app.max_people = 1).await;
    s.sit(&s.a.0).await;
    let seat = s.sit(&s.b.0).await;
    assert_eq!(s.open(&s.b.1, json!({ "consents": [] })).await.0, Status::Ok);
    assert_eq!(s.open(&s.a.1, json!({ "consents": [] })).await.1["type"], "GroupTooLarge");
    assert_eq!(s.open(&s.b.1, json!({})).await.1["result"], "opened", "who is in it may open it again");
    delete_voice_state(&seat, &s.a.0.id).await.unwrap();
    delete_voice_state(&seat, &s.b.0.id).await.unwrap();
}

#[rocket::async_test]
async fn it_ends_with_its_room_and_its_server() {
    for whole_server in [false, true] {
        let s = Setup::new(RoomAppState::Published).await;
        s.switch(json!({ "enabled": true })).await;
        let seat = s.sit(&s.b.0).await;
        assert_eq!(s.open(&s.b.1, json!({ "consents": [] })).await.0, Status::Ok);
        let mut bot = PubSubTestHelper::new(&format!("{}!", s.bot.id)).await;
        let mut room = PubSubTestHelper::new(s.room.id()).await;
        if whole_server {
            s.h.db.fetch_server(&s.server.id).await.unwrap().delete(&s.h.db).await.unwrap();
        } else {
            s.room.delete(&s.h.db).await.unwrap();
        }
        // at once, not when the service asks the next time
        assert!(!s.running().await);
        bot.wait_for_event(|e| matches!(e, EventV1::RoomAppSessionEnd { .. })).await;
        room.wait_for_event(|e| matches!(e, EventV1::RoomActivityUpdate { activity: None, .. })).await;
        assert_eq!(s.still_there().await, 0);
        assert_ne!(s.open(&s.b.1, json!({ "consents": [] })).await.0, Status::Ok);
        delete_voice_state(&seat, &s.b.0.id).await.unwrap();
    }
}

#[rocket::async_test]
async fn the_owner_pauses_it() {
    let s = Setup::new(RoomAppState::Published).await;
    s.switch(json!({ "enabled": true })).await;
    let seat = s.sit(&s.b.0).await;
    assert_eq!(s.open(&s.b.1, json!({ "consents": [] })).await.0, Status::Ok);
    let path = format!("/bots/{}/room_app/pause", s.bot.id);
    assert_eq!(s.call(&s.b.1, Method::Post, &path, Some(json!({ "paused": true }))).await.0, Status::NotFound, "not theirs");
    assert!(s.running().await);
    let mut bot = PubSubTestHelper::new(&format!("{}!", s.bot.id)).await;
    let (status, body) = s.call(&s.a.1, Method::Post, &path, Some(json!({ "paused": true }))).await;
    assert_eq!((status, &body["app"]["state"]), (Status::Ok, &json!("paused")), "{body}");
    assert!(!s.running().await);
    bot.wait_for_event(|e| matches!(e, EventV1::RoomAppSessionEnd { .. })).await;
    for who in [&s.a.1, &s.b.1] {
        assert_eq!(s.list(who).await["apps"], json!([]));
    }
    assert_eq!(s.open(&s.b.1, json!({ "consents": [] })).await.0, Status::NotFound);
    let (_, body) = s.call(&s.a.1, Method::Post, &path, Some(json!({ "paused": false }))).await;
    assert_eq!(body["app"]["state"], "published", "{body}");
    assert_eq!(s.open(&s.b.1, json!({ "consents": [] })).await.0, Status::Ok);
    delete_voice_state(&seat, &s.b.0.id).await.unwrap();
}

#[rocket::async_test]
async fn pictures_only_of_people_in_the_session() {
    let s = Setup::new(RoomAppState::Published).await;
    s.switch(json!({ "enabled": true })).await;
    let seat = s.sit(&s.b.0).await;
    let (_, body) = s.open(&s.b.1, json!({ "consents": [] })).await;
    let session = body["session"]["_id"].as_str().unwrap().to_string();
    let ask = |key: &'static str, session: &str, person: String| {
        let ask = AskFace { app: s.bot.id.clone(), channel: s.room.id().into(), session: session.into(), person, expires: room_clock() / 1000 + 30 };
        let sealed = seal_ask_face(key, &ask);
        async { s.h.client.post("/activities/avatar").body(sealed).dispatch().await.status() }
    };
    let number = |user: &User| person_number(KEY, &s.bot.id, &user.id);
    assert_eq!(ask("another-key-for-tests-32-characters", &session, number(&s.b.0)).await, Status::Unauthorized);
    assert_eq!(ask(KEY, "over", number(&s.b.0)).await, Status::NotFound);
    assert_eq!(ask(KEY, &session, number(&s.a.0)).await, Status::NotFound, "on the server, not in the session");
    assert_eq!(ask(KEY, &session, number(&s.b.0)).await, Status::NotFound, "has no picture");
    // with one it is fetched (there is no file server here), but not any more
    // when the person takes their yes back
    let avatar = Some(TestHarness::listing_picture("avatars"));
    s.b.0.clone().update(&s.h.db, PartialUser { avatar, ..Default::default() }, vec![]).await.unwrap();
    assert_ne!(ask(KEY, &session, number(&s.b.0)).await, Status::NotFound);
    s.h.db.delete_room_app_consent(&s.b.0.id, &s.bot.id).await.unwrap();
    assert_eq!(ask(KEY, &session, number(&s.b.0)).await, Status::NotFound, "no consent, no picture");
    delete_voice_state(&seat, &s.b.0.id).await.unwrap();
}

/// Which number belongs to whom is for the people in it only
#[rocket::async_test]
async fn who_looks_on_gets_no_numbers() {
    let s = Setup::new(RoomAppState::Published).await;
    s.switch(json!({ "enabled": true })).await;
    let seat = s.sit(&s.b.0).await;
    let mut room = PubSubTestHelper::new(s.room.id()).await;
    let mut own = PubSubTestHelper::new(&format!("{}!", s.b.0.id)).await;
    let (_, body) = s.open(&s.b.1, json!({ "consents": [] })).await;
    let number = person_number(KEY, &s.bot.id, &s.b.0.id);
    assert!(body.to_string().contains(&number));
    let of = |event: &EventV1| match event {
        EventV1::RoomActivityUpdate { activity: Some(a), .. } => Some((a.people.clone(), a.app.clone().unwrap().known_as)),
        _ => None,
    };
    let everybody = room.wait_for_event(|e| of(e).is_some()).await;
    assert!(!serde_json::to_string(&everybody).unwrap().contains(&number));
    assert_eq!(of(&everybody).unwrap().0, [s.b.0.id.clone()], "who is there is no secret");
    let inside = own.wait_for_event(|e| of(e).is_some()).await;
    assert_eq!(of(&inside).unwrap().1[&s.b.0.id].id, number);

    for path in ["activity", "room_apps"] {
        let path = format!("/channels/{}/{path}", s.room.id());
        let (_, outside) = s.call(&s.a.1, Method::Get, &path, None).await;
        assert_eq!(outside["activity"]["app"]["app_id"], json!(s.bot.id), "{outside}");
        assert!(!outside.to_string().contains(&number), "{path}: {outside}");
        assert!(s.call(&s.b.1, Method::Get, &path, None).await.1.to_string().contains(&number), "{path}");
    }
    delete_voice_state(&seat, &s.b.0.id).await.unwrap();
}

/// When the database or Redis fails, nobody loses their place by it
#[rocket::async_test]
async fn a_fault_puts_nobody_out() {
    let s = Setup::new(RoomAppState::Published).await;
    s.switch(json!({ "enabled": true })).await;
    let seat = s.sit(&s.b.0).await;
    let (_, body) = s.open(&s.b.1, json!({ "consents": [] })).await;
    let session = body["session"]["_id"].as_str().unwrap().to_string();
    let number = person_number(KEY, &s.bot.id, &s.b.0.id);
    let ask = async || {
        let sessions = vec![("broken-room".to_string(), "x".to_string()), (s.room.id().to_string(), session.clone())];
        let ask = Ask { app: s.bot.id.clone(), sessions, expires: room_clock() / 1000 + 30 };
        let r = s.h.client.post("/activities/still_there").body(seal_ask(KEY, &ask)).dispatch().await;
        assert_eq!(r.status(), Status::Ok);
        r.into_json::<Answer>().await.unwrap()
    };
    // Redis has something else where the first room's state should be
    use redis_kiss::AsyncCommands as _;
    let mut redis = redis_kiss::get_connection().await.unwrap().into_inner();
    let _: () = redis.del("room_activity:broken-room").await.unwrap();
    let _: () = redis.lpush("room_activity:broken-room", "odd").await.unwrap();
    let answer = ask().await;
    assert_eq!(answer.failed, ["x"]);
    assert_eq!(answer.sessions, [(session.clone(), vec![number.clone()])]);

    // a record that cannot be read is a fault too, not a person who is gone
    // (only the account: a debug build panics on every other broken record)
    if let revolt_database::Database::MongoDb(db) = &s.h.db {
        use revolt_database::mongodb::bson::{doc, Document};
        let (accounts, own) = (db.col::<Document>("accounts"), doc! { "_id": &s.b.0.id });
        let good = accounts.find_one(own.clone()).await.unwrap().unwrap();
        accounts.update_one(own.clone(), doc! { "$set": { "email": { "odd": true } } }).await.unwrap();
        let answer = ask().await;
        accounts.replace_one(own, good).await.unwrap();
        assert!(answer.failed.contains(&session), "{answer:?}");
        assert_eq!(ask().await.sessions, [(session.clone(), vec![number.clone()])]);
    }
    // a real no still is one
    s.switch(json!({ "blocked": [s.bot.id] })).await;
    let answer = ask().await;
    assert!(answer.sessions.is_empty() && answer.failed == ["x"]);
    let _: () = redis.del("room_activity:broken-room").await.unwrap();
    delete_voice_state(&seat, &s.b.0.id).await.unwrap();
}

/// What the database says is a no only when it answered
#[test]
fn a_fault_is_told_from_a_no() {
    use super::room_apps::there;
    use revolt_result::create_error;
    let database = create_error!(DatabaseError { operation: "find_one".into(), collection: "bots".into() });
    assert!(there::<()>(Err(database)).is_err());
    assert!(there::<()>(Err(create_error!(InternalError))).is_err());
    for no in [create_error!(NotFound), create_error!(UnknownUser), create_error!(AgeRestricted)] {
        assert!(matches!(there::<()>(Err(no)), Ok(None)));
    }
    assert!(matches!(there(Ok(1)), Ok(Some(1))));
}

/// A reviewer needs no friendship with the owner, and sees one revision only
#[rocket::async_test]
async fn a_reviewer_opens_what_they_took_up() {
    let s = Setup::new(RoomAppState::Review).await;
    s.switch(json!({ "enabled": true })).await;
    let seat = s.sit(&s.b.0).await;
    let open = async || s.open(&s.b.1, json!({ "consents": [] })).await.0;
    let revision = async || s.h.db.fetch_bot(&s.bot.id).await.unwrap().room_app.unwrap().revision;
    assert_eq!(open().await, Status::NotFound);
    assert_eq!(s.list(&s.b.1).await["apps"], json!([]));
    take_up_review(&s.b.0.id, &s.bot.id, revision().await - 1).await.unwrap();
    assert_eq!(open().await, Status::NotFound, "another revision");
    take_up_review(&s.b.0.id, &s.bot.id, revision().await).await.unwrap();
    let list = s.list(&s.b.1).await;
    assert_eq!((&list["apps"][0]["app_id"], &list["apps"][0]["test"]), (&json!(s.bot.id), &json!(true)), "{list}");
    assert_eq!(open().await, Status::Ok);
    assert_eq!(s.still_there().await, 1);
    // changed under their eyes: over
    s.set(|app| app.max_people = 9).await;
    assert_eq!(s.still_there().await, 0);
    assert_eq!(open().await, Status::NotFound);
    // and it is for the review, not for what the owner tries afterwards
    s.set(|app| app.state = RoomAppState::Testing).await;
    take_up_review(&s.b.0.id, &s.bot.id, revision().await).await.unwrap();
    assert_eq!(open().await, Status::NotFound);
    delete_voice_state(&seat, &s.b.0.id).await.unwrap();
}

/// A name or a picture they do not show here does not get out by a fault
/// The data of the published activity, as its owner sends it
fn as_sent(testers: &[&str], test_target: Option<&str>) -> Value {
    json!({
        "developer": "Bird Games", "description": "Draw together", "max_people": 8,
        "mappings": [{ "prefix": "/", "target": "https://draw.birds.org" }],
        "platforms": ["desktop"], "places": ["voice", "chat"], "testers": testers, "test_target": test_target,
        "permissions": [{ "id": "voice.read", "reason": "Shows who talks" }],
    })
}

/// Published, with a new version at an address of its own that `a` (its owner)
/// and `b` may try
async fn with_a_test_version() -> Setup {
    let s = Setup::new(RoomAppState::Published).await;
    s.switch(json!({ "enabled": true })).await;
    let b = s.b.0.id.clone();
    s.set(|app| {
        app.places = vec![RoomAppPlace::Voice, RoomAppPlace::Chat];
        app.testers = vec![b];
        app.test_target = Some("https://try.birds.org".into());
        app.verified_hosts.push(RoomAppVerifiedHost { host: "try.birds.org".into(), method: RoomAppProof::Dns, at: 1, lost_at: None });
    })
    .await;
    for user in [&s.a.0, &s.b.0] {
        s.sit(user).await;
    }
    s
}

impl Setup {
    /// A member who is no tester, in the same room
    async fn stranger(&self) -> (User, Session) {
        let (_, session, user) = self.h.new_user().await;
        Member::create(&self.h.db, &self.server, &user, None).await.expect("member");
        self.sit(&user).await;
        (user, session)
    }

    async fn tests(&self, who: &Session) -> Value {
        self.list(who).await.get("tests").cloned().unwrap_or(json!([]))
    }

    async fn ask_place(&self, slot: &str, session: &str) -> (Status, Option<Place>) {
        let ask = Ask { app: self.bot.id.clone(), sessions: vec![(slot.into(), session.into())], expires: room_clock() / 1000 + 30 };
        let r = self.h.client.post("/activities/place").body(seal_ask(KEY, &ask)).dispatch().await;
        (r.status(), r.into_json().await)
    }

    async fn stays(&self, slot: &str, session: &str) -> usize {
        let ask = Ask { app: self.bot.id.clone(), sessions: vec![(slot.into(), session.into())], expires: room_clock() / 1000 + 30 };
        let r = self.h.client.post("/activities/still_there").body(seal_ask(KEY, &ask)).dispatch().await;
        r.into_json::<Answer>().await.unwrap().sessions.first().map_or(0, |(_, people)| people.len())
    }
}

/// A new version is tried beside the published one: who may, what they get,
/// and that neither ever is the other
#[rocket::async_test]
async fn a_test_version_runs_beside_the_published_one() {
    let s = with_a_test_version().await;
    let (c, c_session) = s.stranger().await;
    let key = LaunchKey::read(&config().await.features.room_activities.launch_key).unwrap();
    let slot = format!("{}~{}", s.room.id(), s.bot.id);

    // who may see that there is one
    for (who, may) in [(&s.a.1, true), (&s.b.1, true), (&c_session, false)] {
        let list = s.list(who).await;
        assert_eq!((list["apps"][0].get("can_test"), list["apps"].as_array().unwrap().len()), (may.then_some(&json!(true)), 1), "{list}");
        assert!(list["apps"][0].get("test").is_none(), "{list}");
        let (_, card) = s.call(who, Method::Get, &format!("/room_apps/{}", s.bot.id), None).await;
        assert_eq!(card.get("can_test"), may.then_some(&json!(true)), "{card}");
    }
    assert_eq!(s.open(&c_session, json!({ "test": true, "consents": [] })).await.0, Status::NotFound);

    // everybody's, and the owner tries the new one, at once in one room
    let (_, public) = s.open(&c_session, json!({ "consents": [] })).await;
    let mut of_c = PubSubTestHelper::new(&format!("{}!", c.id)).await;
    let mut of_b = PubSubTestHelper::new(&format!("{}!", s.b.0.id)).await;
    let mut of_bot = PubSubTestHelper::new(&format!("{}!", s.bot.id)).await;
    let mut of_room = PubSubTestHelper::new(s.room.id()).await;
    let (_, asked) = s.open(&s.a.1, json!({ "test": true })).await;
    assert_eq!((&asked["result"], &asked["app"]["test"]), (&json!("consent_needed"), &json!(true)), "{asked}");
    let (status, test) = s.open(&s.a.1, json!({ "test": true, "consents": [] })).await;
    assert_eq!((status, &test["session"]["app"]["test"]), (Status::Ok, &json!(true)), "{test}");
    let id = |body: &Value| body["session"]["_id"].as_str().unwrap().to_owned();
    let (public_id, test_id) = (id(&public), id(&test));
    assert_ne!(public_id, test_id);
    assert_eq!(get_room_activity(s.room.id()).await.unwrap().unwrap().people, [c.id.clone()]);

    // the word in the launch token, and the room by its real name
    let of = |body: &Value| key.open(body["launch_token"].as_str().unwrap()).unwrap();
    assert_eq!((of(&public).test, of(&test).test), (false, true));
    assert_eq!((of(&test).room.as_str(), of(&public).room.as_str()), (s.room.id(), s.room.id()));
    let again = format!("/channels/{}/room_apps/{}/launch_token", s.room.id(), s.bot.id);
    let (_, fresh) = s.call(&s.a.1, Method::Post, &again, Some(json!({ "session": test_id }))).await;
    assert_eq!((of(&fresh).test, of(&fresh).session), (true, test_id.clone()));
    let (_, fresh) = s.call(&c_session, Method::Post, &again, Some(json!({ "session": public_id }))).await;
    assert!(!of(&fresh).test);
    assert_eq!(s.call(&c_session, Method::Post, &again, Some(json!({ "session": test_id }))).await.0, Status::NotFound);

    // where each of them leads
    let (_, place) = s.ask_place(&slot, &test_id).await;
    let place = place.unwrap();
    assert_eq!((place.ways[0].1.as_str(), place.room.as_deref()), ("https://try.birds.org", Some(s.room.id())));
    let (_, open) = s.ask_place(s.room.id(), &public_id).await;
    let open = open.unwrap();
    assert_eq!((open.ways[0].1.as_str(), open.room), ("https://draw.birds.org", None));
    assert_ne!(open.files, place.files);
    assert_eq!(s.ask_place(s.room.id(), &test_id).await.0, Status::NotFound);
    assert_eq!(s.ask_place(&slot, &public_id).await.0, Status::NotFound);

    // who hears of it: the other tester at once, the bot, and nobody else
    let event = of_b.wait_for_event(|e| matches!(e, EventV1::RoomTestActivityUpdate { .. })).await;
    let EventV1::RoomTestActivityUpdate { id: channel, app_id, activity: Some(seen), .. } = event else { panic!("{event:?}") };
    assert_eq!((channel.as_str(), &app_id, seen.id.as_str()), (s.room.id(), &s.bot.id, test_id.as_str()));
    assert!(seen.app.unwrap().known_as.is_empty(), "not in it yet: no numbers");
    let event = of_bot.wait_for_event(|e| matches!(e, EventV1::RoomAppSessionStart { .. })).await;
    let EventV1::RoomAppSessionStart { session } = event else { unreachable!() };
    assert_eq!((session.test, session.channel_id.as_str()), (true, s.room.id()));
    assert_eq!((s.tests(&s.b.1).await[0]["_id"].clone(), s.tests(&c_session).await), (json!(test_id), json!([])));
    let (_, info) = s.call(&s.b.1, Method::Get, &format!("/channels/{}/activity", s.room.id()), None).await;
    assert_eq!((&info["activity"]["_id"], &info["tests"][0]["_id"]), (&json!(public_id), &json!(test_id)), "{info}");

    // the tester joins; a stranger does not, also not with its id
    let (status, body) = s.open(&s.b.1, json!({ "test": true, "join": test_id, "consents": [] })).await;
    assert_eq!((status, id(&body)), (Status::Ok, test_id.clone()), "{body}");
    for body in [json!({ "test": true, "join": test_id, "consents": [] }), json!({ "join": test_id, "consents": [] })] {
        assert_eq!(s.open(&c_session, body).await.0, Status::NotFound);
    }
    assert_eq!((s.stays(&slot, &test_id).await, s.stays(s.room.id(), &public_id).await), (2, 1));
    // one activity at a time: over to the public one, out of the other
    let (_, body) = s.open(&s.b.1, json!({ "consents": [] })).await;
    assert_eq!((id(&body), s.stays(&slot, &test_id).await, s.stays(s.room.id(), &public_id).await), (public_id.clone(), 1, 2));

    // counted is only what everybody opens
    let (_, days) = s.call(&s.a.1, Method::Get, &format!("/bots/{}/room_app/days", s.bot.id), None).await;
    assert_eq!((&days["days"][0]["started"], &days["days"][0]["joined"]), (&json!(1), &json!(2)), "{days}");

    // leaving works as ever, and the last one ends it
    s.call(&s.a.1, Method::Delete, &format!("/channels/{}/activity", s.room.id()), None).await;
    of_b.wait_for_event(|e| matches!(e, EventV1::RoomTestActivityUpdate { activity: None, .. })).await;
    assert_eq!((s.tests(&s.a.1).await, s.running().await), (json!([]), true));
    // neither the room nor the stranger heard a word of it
    of_room.wait_for_event(|e| {
        assert!(!format!("{e:?}").contains(&test_id), "{e:?}");
        matches!(e, EventV1::RoomActivityUpdate { activity: Some(a), .. } if a.people.len() == 2)
    }).await;
    s.call(&c_session, Method::Delete, &format!("/channels/{}/activity", s.room.id()), None).await;
    s.open(&c_session, json!({ "consents": [] })).await;
    of_c.wait_for_event(|e| {
        assert!(!matches!(e, EventV1::RoomTestActivityUpdate { .. }), "{e:?}");
        matches!(e, EventV1::RoomActivityUpdate { activity: Some(a), .. } if a.people.last() == Some(&c.id))
    }).await;
}

/// What takes the right to it away also ends it, and leaves the published one
/// alone wherever that may go on
#[rocket::async_test]
async fn a_test_version_ends_with_its_right() {
    let s = with_a_test_version().await;
    let (_, c_session) = s.stranger().await;
    let slot = format!("{}~{}", s.room.id(), s.bot.id);
    let path = format!("/bots/{}/room_app", s.bot.id);
    let try_it = async || {
        s.open(&c_session, json!({ "consents": [] })).await;
        let (status, body) = s.open(&s.a.1, json!({ "test": true, "consents": [] })).await;
        assert_eq!(status, Status::Ok, "{body}");
        s.open(&s.b.1, json!({ "test": true, "consents": [] })).await;
        let id = body["session"]["_id"].as_str().unwrap().to_owned();
        assert_eq!(s.stays(&slot, &id).await, 2);
        id
    };
    let public = async || get_room_activity(s.room.id()).await.unwrap().map(|a| a.id);

    // no tester any more, in the middle of it: out at once, the owner goes on
    let id = try_it().await;
    let before = public().await;
    assert!(before.is_some());
    let (status, body) = s.call(&s.a.1, Method::Put, &path, Some(as_sent(&[], Some("https://try.birds.org")))).await;
    assert_eq!((status, &body["app"]["state"]), (Status::Ok, &json!("published")), "{body}");
    assert_eq!(get_room_activity(&slot).await.unwrap().unwrap().people, [s.a.0.id.clone()]);
    assert_eq!(s.open(&s.b.1, json!({ "test": true, "consents": [] })).await.0, Status::NotFound);
    assert_eq!((public().await, s.tests(&s.b.1).await), (before.clone(), json!([])));
    // the same if nobody said so but the gateway asks
    let b = s.b.0.id.clone();
    s.set(|app| app.testers = vec![b]).await;
    s.open(&s.b.1, json!({ "test": true, "consents": [] })).await;
    s.set(|app| app.testers = vec![]).await;
    assert_eq!(s.stays(&slot, &id).await, 1);

    // another address: over, also the page; the public one goes on
    let (_, body) = s.call(&s.a.1, Method::Put, &path, Some(as_sent(&[], Some("https://new.birds.org")))).await;
    assert_eq!((&body["app"]["state"], &body["unproved_hosts"]), (&json!("published"), &json!(["new.birds.org"])), "{body}");
    assert_eq!((get_room_activity(&slot).await.unwrap(), s.ask_place(&slot, &id).await.0), (None, Status::NotFound));
    // not proved: no test version, and the published one opens as ever
    assert_eq!(s.open(&s.a.1, json!({ "test": true, "consents": [] })).await.0, Status::NotFound);
    assert_eq!(public().await, before);

    let again = async || {
        let b = s.b.0.id.clone();
        s.set(|app| {
            app.state = RoomAppState::Published;
            app.testers = vec![b];
            app.test_target = Some("https://try.birds.org".into());
            app.verified_hosts = ["draw.birds.org", "try.birds.org"].map(|host| RoomAppVerifiedHost { host: host.into(), method: RoomAppProof::Dns, at: 1, lost_at: None }).into();
        })
        .await;
    };
    // the team stops it: both are over, and neither opens
    again().await;
    let id = try_it().await;
    s.set(|app| {
        app.stopped = true;
        app.state = RoomAppState::Paused;
    })
    .await;
    assert_eq!(s.stays(&slot, &id).await, 0);
    for test in [true, false] {
        assert_eq!(s.open(&s.a.1, json!({ "test": test, "consents": [] })).await.0, Status::NotFound);
    }
    s.set(|app| app.stopped = false).await;
    // its owner pauses it
    again().await;
    try_it().await;
    s.call(&s.a.1, Method::Post, &format!("{path}/pause"), Some(json!({ "paused": true }))).await;
    assert_eq!((get_room_activity(&slot).await.unwrap(), public().await), (None, None));
    // the server blocks it
    again().await;
    try_it().await;
    s.switch(json!({ "blocked": [s.bot.id] })).await;
    assert_eq!((get_room_activity(&slot).await.unwrap(), public().await), (None, None));
    s.switch(json!({ "blocked": [] })).await;
    // out of the call, out of it
    try_it().await;
    for user in [&s.a.0, &s.b.0] {
        delete_voice_state(&UserVoiceChannel::from_channel(&s.room), &user.id).await.unwrap();
    }
    assert_eq!((get_room_activity(&slot).await.unwrap(), public().await.is_some()), (None, true));
    // the room is deleted
    s.sit(&s.a.0).await;
    s.open(&s.a.1, json!({ "test": true, "consents": [] })).await;
    assert!(get_room_activity(&slot).await.unwrap().is_some());
    s.room.delete(&s.h.db).await.unwrap();
    assert_eq!((get_room_activity(&slot).await.unwrap(), public().await), (None, None));
}

#[rocket::async_test]
async fn a_fault_shows_no_other_name() {
    use super::room_apps::own_here;
    use revolt_result::create_error;
    let database = || Err(create_error!(DatabaseError { operation: "find_one".into(), collection: "server_members".into() }));
    assert!(own_here(database(), |member| member.nickname).is_err());
    assert_eq!(own_here(Err(create_error!(NotFound)), |member| member.nickname).unwrap(), None);
    let s = Setup::new(RoomAppState::Draft).await;
    let member = Member { nickname: Some("Lark".into()), ..s.h.db.fetch_member(&s.server.id, &s.b.0.id).await.unwrap() };
    assert_eq!(own_here(Ok(member), |member| member.nickname).unwrap().as_deref(), Some("Lark"));
}

/// Not a test: how long the question takes for 2,000 people. By hand:
/// `PEOPLE_IN_ONE=200 AT_ONCE=4 cargo test measure_ -- --ignored --nocapture`
#[rocket::async_test]
#[ignore]
async fn measure_who_is_still_there() {
    use revolt_database::voice::{change_room_activity, ActivityChange};
    let number = |name: &str, or: usize| std::env::var(name).ok().and_then(|n| n.parse().ok()).unwrap_or(or);
    let (in_one, at_once) = (number("PEOPLE_IN_ONE", 200), number("AT_ONCE", 4));
    let s = Setup::new(RoomAppState::Published).await;
    s.switch(json!({ "enabled": true })).await;
    let mut people = vec![];
    for i in 0..2000 {
        let user = User { id: ulid::Ulid::new().to_string(), username: format!("measure{i}"), discriminator: "0001".into(), ..Default::default() };
        s.h.db.insert_user(&user).await.unwrap();
        Member::create(&s.h.db, &s.server, &user, None).await.unwrap();
        let account = revolt_database::Account { id: user.id.clone(), email: format!("{}@zrzur.cc", user.id), email_normalised: format!("{}@zrzur.cc", user.id), ..s.h.db.fetch_account(&s.a.0.id).await.unwrap() };
        s.h.db.save_account(&account).await.unwrap();
        people.push(user.id);
    }
    let mut server = s.h.db.fetch_server(&s.server.id).await.unwrap();
    let mut sessions = vec![];
    for part in people.chunks(50) {
        let data = v0::DataCreateServerChannel {
            channel_type: v0::LegacyServerChannelType::Voice,
            name: "Voice".to_string(),
            description: None,
            nsfw: Some(false),
            voice: Some(v0::VoiceInformation::default()),
            announcement: None,
            category: None,
            private: None,
        };
        let room = Channel::create_server_channel(&s.h.db, &mut server, data, true).await.unwrap();
        let app = v0::RoomActivityApp {
            app_id: s.bot.id.clone(),
            name: "Draw".into(),
            developer: "Birds".into(),
            cover: None,
            icon: None,
            colour: None,
            server: Some(s.server.id.clone()),
            room: None,
            max_people: 99,
            test: false,
            known_as: part.iter().map(|id| (id.clone(), v0::RoomAppPerson { id: person_number(KEY, &s.bot.id, id), name: "x".into(), voice: false })).collect(),
        };
        let id = ulid::Ulid::new().to_string();
        let activity = v0::RoomActivity { id: id.clone(), place: None, ends_at: None, kind: v0::RoomActivityKind::App, host: part[0].clone(), people: part.to_vec(), revision: 0, watch: None, app: Some(app) };
        change_room_activity(room.id(), |_| Ok(ActivityChange::To(Some(activity.clone())))).await.unwrap();
        sessions.push((room.id().to_string(), id));
    }
    for round in 0..3 {
        let began = std::time::Instant::now();
        let one = |part: Vec<(String, String)>| {
            let s = &s;
            async move {
                let began = std::time::Instant::now();
                let count = part.len();
                let ask = Ask { app: s.bot.id.clone(), sessions: part, expires: room_clock() / 1000 + 30 };
                let r = s.h.client.post("/activities/still_there").body(seal_ask(KEY, &ask)).dispatch().await;
                let answer = r.into_json::<Answer>().await.unwrap();
                assert_eq!((answer.sessions.len(), answer.sessions[0].1.len()), (count, 50));
                began.elapsed().as_millis()
            }
        };
        use futures::StreamExt as _;
        let parts: Vec<Vec<_>> = sessions.chunks(in_one / 50).map(<[_]>::to_vec).collect();
        let each: Vec<u128> = futures::stream::iter(parts.into_iter().map(one)).buffer_unordered(at_once).collect().await;
        println!("MEASURE round {round}: {} questions of {in_one} people, {at_once} at once: all {} ms, longest question {} ms", each.len(), began.elapsed().as_millis(), each.iter().max().unwrap());
    }
}

// ---- signing in to the activity's own server (OAuth2 inside a session)

/// RFC 7636, appendix B
const VERIFIER: &str = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
const CHALLENGE: &str = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";
const SECRET: &str = "a-secret-of-the-test-only";

impl Setup {
    async fn authorize(&self, who: &Session, session: &str, body: Value) -> (Status, Value) {
        let path = format!("/channels/{}/room_apps/{}/authorize", self.room.id(), self.bot.id);
        let mut all = json!({ "session": session, "scopes": ["identify"] });
        all.as_object_mut().unwrap().extend(body.as_object().unwrap().clone());
        self.call(who, Method::Post, &path, Some(all)).await
    }

    async fn code(&self, who: &Session, session: &str, challenge: Option<&str>) -> String {
        let (status, body) = self.authorize(who, session, json!({ "approve": true, "code_challenge": challenge })).await;
        assert_eq!((status, &body["result"]), (Status::Ok, &json!("code")), "{body}");
        body["code"].as_str().unwrap().to_string()
    }

    async fn exchange(&self, code: &str, more: &[(&str, &str)]) -> (Status, Value) {
        let mut form = vec![("grant_type", "authorization_code"), ("client_id", &self.bot.id), ("code", code)];
        form.extend(more);
        let body = url::form_urlencoded::Serializer::new(String::new()).extend_pairs(form).finish();
        let r = self.h.client.post("/oauth2/token").header(ContentType::Form).body(body).dispatch().await;
        (r.status(), r.into_json().await.unwrap_or(Value::Null))
    }

    async fn me(&self, token: &str, path: &str) -> (Status, Value) {
        let bearer = Header::new("Authorization", format!("Bearer {token}"));
        let r = self.h.client.get(format!("/oauth2/@me{path}")).header(bearer).dispatch().await;
        (r.status(), r.into_json().await.unwrap_or(Value::Null))
    }

    async fn authenticate(&self, who: &Session, session: &str, token: &str) -> (Status, Value) {
        let path = format!("/channels/{}/room_apps/{}/authenticate", self.room.id(), self.bot.id);
        self.call(who, Method::Post, &path, Some(json!({ "session": session, "access_token": token }))).await
    }

    async fn secret(&self, secret: Option<&str>) {
        let client = OAuthClient {
            id: self.bot.id.clone(),
            redirect_uris: vec!["https://birds.org/back".into()],
            client_secret_hash: secret.map(hash_secret),
            secret_created_at: None,
        };
        self.h.db.save_oauth_client(&client).await.unwrap();
    }

    /// Switched on, both in the room and in the activity: the session's id
    async fn both_in(&self) -> String {
        self.switch(json!({ "enabled": true })).await;
        for (user, session) in [&self.a, &self.b] {
            self.sit(user).await;
            assert_eq!(self.open(session, json!({ "consents": [] })).await.0, Status::Ok);
        }
        get_room_activity(self.room.id()).await.unwrap().unwrap().id
    }
}

#[rocket::async_test]
async fn a_person_signs_in_to_the_activity() {
    let s = Setup::new(RoomAppState::Published).await;
    let session = s.both_in().await;

    // nobody is asked for more than who they are and where
    for scopes in [json!(["bot.install"]), json!(["identify", "applications.commands"]), json!(["email"]), json!([])] {
        let body = json!({ "scopes": scopes, "approve": true, "code_challenge": CHALLENGE });
        assert_eq!(s.authorize(&s.b.1, &session, body).await.0, Status::BadRequest);
    }
    // asked first
    let body = json!({ "code_challenge": CHALLENGE });
    let (_, asked) = s.authorize(&s.b.1, &session, body.clone()).await;
    assert_eq!(asked, json!({ "result": "consent_needed", "scopes": ["identify"] }));
    let code = s.code(&s.b.1, &session, Some(CHALLENGE)).await;
    // and then not again, but for something new
    assert_eq!(s.authorize(&s.b.1, &session, body).await.1["result"], "code");
    let more = json!({ "scopes": ["identify", "servers.read"], "code_challenge": CHALLENGE });
    assert_eq!(s.authorize(&s.b.1, &session, more).await.1["result"], "consent_needed");

    // no secret and no saved settings are needed with PKCE
    let (status, body) = s.exchange(&code, &[("code_verifier", VERIFIER)]).await;
    assert_eq!(status, Status::Ok, "{body}");
    assert!(body.get("refresh_token").is_none());
    assert_eq!(body["scope"], "identify");
    let token = body["access_token"].as_str().unwrap().to_string();
    assert_eq!(s.exchange(&code, &[("code_verifier", VERIFIER)]).await.0, Status::BadRequest, "a code works once");
    assert_eq!(s.me(&token, "").await.1["_id"], json!(s.b.0.id));
    assert_eq!(s.me(&token, "/servers").await.0, Status::Forbidden);

    // the page shows it to the app of the person it is for
    let (status, body) = s.authenticate(&s.b.1, &session, &token).await;
    assert_eq!(status, Status::Ok, "{body}");
    assert_eq!((&body["user"]["_id"], &body["scopes"]), (&json!(s.b.0.id), &json!(["identify"])));
    assert!(body["expires_at"].as_i64().unwrap() > room_clock() as i64);
    assert_eq!(s.authenticate(&s.a.1, &session, &token).await.0, Status::NotFound, "somebody else's");
    assert_eq!(s.authenticate(&s.b.1, "01J0000000000000000000000A", &token).await.0, Status::NotFound);
    assert_eq!(s.authenticate(&s.b.1, &session, "zat_nothing").await.0, Status::NotFound);

    // what they allowed is listed, and stays when they open it again
    assert_eq!(s.open(&s.b.1, json!({ "consents": ["voice.read"] })).await.0, Status::Ok);
    let (_, list) = s.call(&s.b.1, Method::Get, "/users/@me/room_apps", None).await;
    assert_eq!(list[0]["signed_in"], json!(["identify"]));

    // who leaves is signed out; the other person is not
    let code = s.code(&s.a.1, &session, Some(CHALLENGE)).await;
    let (_, body) = s.exchange(&code, &[("code_verifier", VERIFIER)]).await;
    let other = body["access_token"].as_str().unwrap().to_string();
    assert_eq!(s.authenticate(&s.a.1, &session, &token).await.0, Status::NotFound, "still somebody else's");
    let unused = s.code(&s.b.1, &session, Some(CHALLENGE)).await;
    let path = format!("/channels/{}/activity", s.room.id());
    s.call(&s.b.1, Method::Delete, &path, None).await;
    assert_eq!(s.me(&token, "").await.0, Status::Unauthorized);
    assert_eq!(s.exchange(&unused, &[("code_verifier", VERIFIER)]).await.0, Status::BadRequest, "the session is over for them");
    assert_eq!(s.authorize(&s.b.1, &session, json!({ "code_challenge": CHALLENGE })).await.0, Status::NotFound);
    assert_eq!(s.me(&other, "").await.0, Status::Ok);

    // taking it back ends it, and it is asked anew
    s.call(&s.a.1, Method::Delete, &format!("/users/@me/room_apps/{}", s.bot.id), None).await;
    assert_eq!(s.me(&other, "").await.0, Status::Unauthorized);
}

/// Which kind a code is decides how it is exchanged, never what is left out
#[rocket::async_test]
async fn two_kinds_of_codes_are_never_mixed_up() {
    let s = Setup::new(RoomAppState::Published).await;
    let session = s.both_in().await;
    let website = |code: &str| OAuthCode {
        code_hash: hash_secret(code),
        application_id: s.bot.id.clone(),
        user_id: s.b.0.id.clone(),
        redirect_uri: "https://birds.org/back".into(),
        scopes: vec!["identify".into()],
        code_challenge: CHALLENGE.into(),
        session: None,
        expires_at: in_seconds(60),
    };

    // without a secret: PKCE or nothing
    s.secret(None).await;
    let plain = json!({ "approve": true });
    assert_eq!(s.authorize(&s.b.1, &session, plain.clone()).await.0, Status::BadRequest);
    // with one, a page that knows no PKCE gets a code too
    s.secret(Some(SECRET)).await;
    let code = s.code(&s.b.1, &session, None).await;
    s.secret(None).await;
    assert_eq!(s.exchange(&code, &[]).await.1["error"], "invalid_grant", "neither secret nor PKCE");
    s.secret(Some(SECRET)).await;
    let code = s.code(&s.b.1, &session, None).await;
    assert_eq!(s.exchange(&code, &[]).await.0, Status::Unauthorized);
    assert_eq!(s.exchange(&code, &[("client_secret", SECRET)]).await.0, Status::Ok, "as Discord's library does it");

    // each kind with each part missing or wrong
    let whole = [("client_secret", SECRET), ("code_verifier", VERIFIER), ("redirect_uri", "https://birds.org/back")];
    let wrong = "a".repeat(43);
    for (without, with, website_ok, activity_ok) in [
        (None, None, true, true),
        (Some("redirect_uri"), None, false, true),
        (Some("code_verifier"), None, false, false),
        (Some("code_verifier"), Some(("code_verifier", wrong.as_str())), false, false),
        (Some("client_secret"), None, false, false),
    ] {
        let form: Vec<_> = whole.iter().copied().filter(|(name, _)| Some(*name) != without).chain(with).collect();
        let code = format!("web-{without:?}-{}", with.is_some());
        s.h.db.insert_oauth_code(&website(&code)).await.unwrap();
        assert_eq!(s.exchange(&code, &form).await.0 == Status::Ok, website_ok, "website without {without:?}");
        let code = s.code(&s.b.1, &session, Some(CHALLENGE)).await;
        assert_eq!(s.exchange(&code, &form).await.0 == Status::Ok, activity_ok, "activity without {without:?}");
    }

    // a yes on a website is none here
    let grant = OAuthGrant {
        id: OAuthGrant::key(&s.a.0.id, &s.bot.id),
        user_id: s.a.0.id.clone(),
        application_id: s.bot.id.clone(),
        scopes: vec!["identify".into()],
        created_at: Timestamp::now_utc(),
        updated_at: Timestamp::now_utc(),
    };
    s.h.db.save_oauth_grant(&grant).await.unwrap();
    assert_eq!(s.authorize(&s.a.1, &session, json!({})).await.1["result"], "consent_needed");
}

/// A yes to the published activity is none to the version nobody reviewed,
/// nor the other way round
#[rocket::async_test]
async fn the_test_version_asks_for_itself() {
    let s = with_a_test_version().await;
    s.set(|app| app.permissions = vec![RoomAppPermissionAsk { id: RoomAppPermission::VoiceRead, reason: "Shows who talks".into() }]).await;
    let b = &s.b.1;
    let said = async |body: Value| s.open(b, body).await.1;
    assert_eq!(said(json!({ "consents": ["voice.read"] })).await["result"], "opened");
    let asked = said(json!({ "test": true })).await;
    assert_eq!((&asked["result"], &asked["app"]["test"], &asked["allowed"]), (&json!("consent_needed"), &json!(true), &json!([])), "{asked}");
    let test = said(json!({ "test": true, "consents": [] })).await;
    assert_eq!((&test["result"], &test["allowed"]), (&json!("opened"), &json!([])), "{test}");
    // each keeps its own answer from then on
    for (body, allowed) in [(json!({ "test": true }), json!([])), (json!({}), json!(["voice.read"]))] {
        let again = said(body).await;
        assert_eq!((&again["result"], &again["allowed"]), (&json!("opened"), &allowed), "{again}");
    }
    // both are shown, and taking it back takes both
    let mine = async || s.call(b, Method::Get, "/users/@me/room_apps", None).await.1;
    let list = mine().await;
    let tests: Vec<bool> = list.as_array().unwrap().iter().map(|one| one["test"] == json!(true)).collect();
    assert_eq!(tests, [false, true], "{list}");
    s.call(b, Method::Delete, &format!("/users/@me/room_apps/{}", s.bot.id), None).await;
    assert_eq!(mine().await, json!([]));
    for body in [json!({ "test": true }), json!({})] {
        assert_eq!(said(body).await["result"], "consent_needed");
    }
}

/// Whoever may no longer be in the channel hears no longer who tries it, also
/// if they never went in
#[rocket::async_test]
async fn a_test_version_is_heard_of_only_with_the_channel() {
    let s = with_a_test_version().await;
    let slot = format!("{}~{}", s.room.id(), s.bot.id);
    let heard = async || {
        let mut conn = redis_kiss::get_connection().await.unwrap().into_inner();
        let mut ids: Vec<String> = redis_kiss::redis::cmd("SMEMBERS").arg(format!("room_activity:tests:{slot}:watchers")).query_async(&mut conn).await.unwrap();
        ids.sort();
        ids
    };
    let mut both = vec![s.a.0.id.clone(), s.b.0.id.clone()];
    both.sort();
    let (_, body) = s.open(&s.a.1, json!({ "test": true, "consents": [] })).await;
    let id = body["session"]["_id"].as_str().unwrap().to_owned();
    assert_eq!(heard().await, both);

    // kicked: at once
    let server = s.h.db.fetch_server(&s.server.id).await.unwrap();
    let member = s.h.db.fetch_member(&server.id, &s.b.0.id).await.unwrap();
    member.remove(&s.h.db, &server, revolt_database::RemovalIntention::Kick, true).await.unwrap();
    assert_eq!(heard().await, [s.a.0.id.clone()]);

    // back again, then without a right to the room and nobody says so: the
    // next question of the gateway looks again
    Member::create(&s.h.db, &server, &s.b.0, None).await.expect("member");
    assert_eq!(s.stays(&slot, &id).await, 1);
    assert_eq!(heard().await, both);
    s.h.db.soft_delete_member(&member.id).await.unwrap();
    assert_eq!(heard().await, both, "nothing told us");
    assert_eq!(s.stays(&slot, &id).await, 1);
    assert_eq!(heard().await, [s.a.0.id.clone()]);
}
