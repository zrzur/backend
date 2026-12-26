//! Activities in text channels and private chats (proposal 0072): who may
//! start one, that nothing is posted, one at a time, and that a developer learns nothing
//! about a private chat. The seats themselves are tested in the database crate.
use iso8601_timestamp::{Duration, Timestamp};
use revolt_activity_ticket::{seal_ask, Ask, LaunchKey, Place};
use revolt_config::config;
use revolt_database::{
    events::client::EventV1,
    voice::{change_room_activity, get_room_activity, leave_activity_in, room_clock, sweep_activity_seats, ActivityChange},
    Channel, MessageFilter, MessageQuery, MessageTimePeriod, PartialChannel,
};
use revolt_models::v0::{self, RoomAppPlace, RoomAppState};
use rocket::http::{Method, Status};
use serde_json::{json, Value};
use ulid::Ulid;

use super::room_apps_tests::Setup;
use crate::util::test::PubSubTestHelper;

const KEY: &str = "test-activities-key-of-32-characters";

struct Chats {
    s: Setup,
    text: Channel,
    dm: Channel,
}

async fn chats() -> Chats {
    let s = Setup::new(RoomAppState::Published).await;
    s.set(|app| app.places = vec![RoomAppPlace::Voice, RoomAppPlace::Chat, RoomAppPlace::Private]).await;
    s.switch(json!({ "enabled": true })).await;
    let on = json!({ "activities_enabled": true });
    assert_eq!(s.call(&s.a.1, Method::Patch, &format!("/servers/{}", s.server.id), Some(on)).await.0, Status::Ok);
    let text = s.h.new_channel(&s.server).await;
    let dm = dm(&s, None).await;
    Chats { s, text, dm }
}

async fn dm(s: &Setup, request_for: Option<String>) -> Channel {
    let dm = Channel::DirectMessage {
        id: Ulid::new().to_string(),
        active: true,
        recipients: vec![s.a.0.id.clone(), s.b.0.id.clone()],
        last_message_id: None,
        started_by: vec![],
        stopped_by: vec![],
        request_for,
        request_spam: false,
    };
    s.h.db.insert_channel(&dm).await.unwrap();
    dm
}

impl Chats {
    async fn befriend(&self) {
        let (mut a, mut b) = (self.s.a.0.clone(), self.s.b.0.clone());
        a.add_friend(&self.s.h.db, &self.s.h.amqp, &mut b).await.unwrap();
        let (mut a, mut b) = (self.s.h.db.fetch_user(&a.id).await.unwrap(), self.s.h.db.fetch_user(&b.id).await.unwrap());
        b.add_friend(&self.s.h.db, &self.s.h.amqp, &mut a).await.unwrap();
    }

    async fn draw(&self, who: &revolt_database::Session, chat: &Channel) -> (Status, Value) {
        self.s.call(who, Method::Put, &format!("/channels/{}/activity/draw", chat.id()), None).await
    }

    async fn play(&self, who: &revolt_database::Session, chat: &Channel, body: Value) -> (Status, Value) {
        self.s.call(who, Method::Post, &format!("/channels/{}/room_apps/{}", chat.id(), self.s.bot.id), Some(body)).await
    }

    /// No message, and so nothing unread either
    async fn nothing_posted(&self, chat: &Channel) {
        let all = MessageQuery {
            limit: None,
            filter: MessageFilter { channel: Some(chat.id().to_string()), ..Default::default() },
            time_period: MessageTimePeriod::Absolute { before: None, after: None, sort: None },
        };
        assert!(self.s.h.db.fetch_messages(all).await.unwrap().is_empty());
        let last = match self.s.h.db.fetch_channel(chat.id()).await.unwrap() {
            Channel::TextChannel { last_message_id, .. } | Channel::DirectMessage { last_message_id, .. } => last_message_id,
            other => panic!("{other:?}"),
        };
        assert_eq!(last, None);
    }

    async fn people(&self, chat: &Channel) -> Vec<String> {
        get_room_activity(chat.id()).await.unwrap().map(|a| a.people).unwrap_or_default()
    }
}

#[rocket::async_test]
async fn an_activity_in_a_text_channel() {
    let mut c = chats().await;
    let path = format!("/channels/{}/activity", c.text.id());
    let (status, info) = c.s.call(&c.s.b.1, Method::Get, &path, None).await;
    assert_eq!((status, &info["available"]), (Status::Ok, &json!(["app", "watch", "draw"])), "{info}");

    let (status, body) = c.draw(&c.s.b.1, &c.text).await;
    assert_eq!((status, &body["activity"]["place"]), (Status::Ok, &json!("chat")), "{body}");
    assert!(body["open"].as_str().unwrap().contains("/.zrzur/start?ticket="));
    let session = body["activity"]["_id"].as_str().unwrap().to_string();

    // the second person: the same one
    let (_, body) = c.draw(&c.s.a.1, &c.text).await;
    assert_eq!(body["activity"]["people"], json!([c.s.b.0.id, c.s.a.0.id]), "{body}");
    // for an app that starts
    let list = format!("/servers/{}/activities", c.s.server.id);
    let (_, all) = c.s.call(&c.s.a.1, Method::Get, &list, None).await;
    assert_eq!(all["activities"][c.text.id()]["_id"], json!(session), "{all}");
    let (_, stranger, _) = c.s.h.new_user().await;
    assert_ne!(c.s.call(&stranger, Method::Get, &list, None).await.0, Status::Ok);

    // over, and nothing was ever posted because somebody played
    c.s.call(&c.s.a.1, Method::Delete, &path, None).await;
    c.s.call(&c.s.b.1, Method::Delete, &path, None).await;
    let (_, info) = c.s.call(&c.s.b.1, Method::Get, &path, None).await;
    assert!(info["activity"]["ends_at"].as_u64().unwrap() > room_clock() && info["activity"]["people"] == json!([]), "{info}");
    change_room_activity(c.text.id(), |_| Ok(ActivityChange::To(None))).await.unwrap();
    sweep_activity_seats(room_clock()).await.unwrap();
    c.nothing_posted(&c.text).await;

    // a forum itself is no chat, and one that nobody may write in has none
    c.text.update(&c.s.h.db, PartialChannel { forum: Some(Default::default()), ..Default::default() }, vec![]).await.unwrap();
    assert_eq!(c.draw(&c.s.b.1, &c.text).await.1["type"], "NotAVoiceChannel");
}

#[rocket::async_test]
async fn whoever_may_not_write_may_not_play() {
    let mut c = chats().await;
    let quiet = revolt_permissions::OverrideField { a: 0, d: revolt_permissions::ChannelPermission::SendMessage as i64 };
    c.text.update(&c.s.h.db, PartialChannel { default_permissions: Some(quiet), ..Default::default() }, vec![]).await.unwrap();
    assert_eq!(c.draw(&c.s.b.1, &c.text).await.1["type"], "MissingPermission");
    assert_eq!(c.play(&c.s.b.1, &c.text, json!({ "consents": [] })).await.1["type"], "MissingPermission");
    assert!(get_room_activity(c.text.id()).await.unwrap().is_none());

    // a start is no message: the slowmode of the chat neither holds it back
    // nor starts with it
    let mut room = c.s.h.new_channel(&c.s.server).await;
    room.update(&c.s.h.db, PartialChannel { slowmode: Some(60), ..Default::default() }, vec![]).await.unwrap();
    assert_eq!(c.draw(&c.s.b.1, &room).await.0, Status::Ok);
    change_room_activity(room.id(), |_| Ok(ActivityChange::To(None))).await.unwrap();
    assert_eq!(c.draw(&c.s.b.1, &room).await.0, Status::Ok);
    let text = Some(json!({ "content": "hello" }));
    assert_eq!(c.s.call(&c.s.b.1, Method::Post, &format!("/channels/{}/messages", room.id()), text).await.0, Status::Ok);
}

/// Everybody left: another one starts at once, and that counts as a start
#[rocket::async_test]
async fn an_empty_one_is_in_nobodys_way() {
    let c = chats().await;
    let (one, two) = (&c.s.a, &c.s.b);
    let out = async |who| c.s.call(who, Method::Delete, &format!("/channels/{}/activity", c.text.id()), None).await.0;
    let play = json!({ "consents": [] });
    assert_eq!(c.play(&one.1, &c.text, play.clone()).await.0, Status::Ok);
    assert_eq!(c.draw(&two.1, &c.text).await.1["type"], "AlreadyConnected", "somebody is in it");
    assert_eq!(out(&one.1).await, Status::NoContent);
    let before = get_room_activity(c.text.id()).await.unwrap().unwrap().id;
    // back into the same one within its time, then another one
    assert_eq!(c.play(&one.1, &c.text, play.clone()).await.1["session"]["_id"], json!(before));
    out(&one.1).await;
    let (status, body) = c.draw(&one.1, &c.text).await;
    assert_eq!((status, &body["activity"]["kind"]), (Status::Ok, &json!("draw")), "{body}");
    assert_ne!(body["activity"]["_id"], json!(before));
    // to and fro is no way around the limit
    let mut said = vec![];
    for n in 0..4 {
        out(&one.1).await;
        said.push(if n % 2 == 0 { c.play(&one.1, &c.text, play.clone()).await } else { c.draw(&one.1, &c.text).await });
    }
    assert!(said[..3].iter().all(|(status, _)| *status == Status::Ok), "{said:?}");
    assert_eq!(said[3].1["type"], "RateLimited", "{said:?}");
}

#[rocket::async_test]
async fn nobody_starts_many() {
    let c = chats().await;
    let mut last = Value::Null;
    for n in 0..6 {
        let (status, body) = c.draw(&c.s.a.1, &c.text).await;
        assert_eq!(status == Status::Ok, n < 5, "{n} {body}");
        change_room_activity(c.text.id(), |now| Ok(if now.is_some() { ActivityChange::To(None) } else { ActivityChange::Same })).await.unwrap();
        last = body;
    }
    assert_eq!(last["type"], "RateLimited");
}

#[rocket::async_test]
async fn a_private_chat_stays_private() {
    let c = chats().await;
    c.befriend().await;
    let mut heard = PubSubTestHelper::new(&format!("{}!", c.s.bot.id)).await;
    let (status, body) = c.play(&c.s.a.1, &c.dm, json!({ "consents": [], "lang": "ar" })).await;
    assert_eq!((status, &body["result"]), (Status::Ok, &json!("opened")), "{body}");
    let (session, app) = (body["session"]["_id"].as_str().unwrap().to_string(), &body["session"]["app"]);
    assert!(app.get("server").is_none(), "{app}");
    let known = app["room"].as_str().unwrap().to_string();
    assert_ne!(&known, c.dm.id());

    // the launch token and the bot hear the number, never the chat
    let key = LaunchKey::read(&config().await.features.room_activities.launch_key).unwrap();
    let claims = key.open(body["launch_token"].as_str().unwrap()).unwrap();
    assert_eq!(claims.room, known);
    let event = heard.wait_for_event(|e| matches!(e, EventV1::RoomAppSessionStart { session: x } if x.id == session)).await;
    let EventV1::RoomAppSessionStart { session: said } = &event else { unreachable!() };
    assert_eq!((&said.channel_id, &said.server_id), (&known, &None));
    let event = format!("{event:?}");
    for secret in [c.dm.id(), &c.s.a.0.id, &c.s.b.0.id] {
        assert!(!event.contains(secret), "{event}");
    }
    let ask = Ask { app: c.s.bot.id.clone(), sessions: vec![(c.dm.id().to_string(), session.clone())], expires: room_clock() / 1000 + 30 };
    let place: Place = c.s.h.client.post("/activities/place").body(seal_ask(KEY, &ask)).dispatch().await.into_json().await.unwrap();
    assert_eq!((place.server.as_str(), place.room.as_deref()), ("", Some(known.as_str())));

    // the friend sees it, in the list too, without the number
    let (_, all) = c.s.call(&c.s.b.1, Method::Get, "/users/@me/activities", None).await;
    let seen = &all["activities"][c.dm.id()];
    assert_eq!((&seen["_id"], &seen["people"], seen["app"].get("room")), (&json!(session), &json!([c.s.a.0.id]), None), "{all}");
    let (_, body) = c.play(&c.s.b.1, &c.dm, json!({ "consents": [], "join": session })).await;
    assert_eq!(body["session"]["people"], json!([c.s.a.0.id, c.s.b.0.id]), "{body}");

    c.nothing_posted(&c.dm).await;
    // a block ends it at once for both
    let block = format!("/users/{}/block", c.s.a.0.id);
    assert_eq!(c.s.call(&c.s.b.1, Method::Put, &block, None).await.0, Status::Ok);
    assert!(get_room_activity(c.dm.id()).await.unwrap().is_none(), "over with the answer, not with the next round");
    heard.wait_for_event(|e| matches!(e, EventV1::RoomAppSessionEnd { id, server_id: None, .. } if *id == session)).await;
    assert_ne!(c.play(&c.s.b.1, &c.dm, json!({ "consents": [] })).await.0, Status::Ok);
    assert_ne!(c.play(&c.s.a.1, &c.dm, json!({ "consents": [] })).await.0, Status::Ok);
}

#[rocket::async_test]
async fn only_where_it_was_made_for() {
    let c = chats().await;
    c.befriend().await;
    c.s.set(|app| app.places = vec![RoomAppPlace::Chat]).await;
    assert_eq!(c.play(&c.s.b.1, &c.text, json!({ "consents": [] })).await.0, Status::Ok);
    assert_eq!(c.play(&c.s.a.1, &c.dm, json!({ "consents": [] })).await.0, Status::NotFound);
    let shelf = |chat: &Channel| format!("/room_apps/shelf?channel={}", chat.id());
    let (_, body) = c.s.call(&c.s.b.1, Method::Get, &shelf(&c.text), None).await;
    assert_eq!((&body["place"], &body["can_start"], body["apps"].as_array().map(Vec::len)), (&json!("chat"), &json!(true), Some(1)), "{body}");
    assert_eq!(body["ours"].as_array().unwrap().len(), 2);
    let (_, body) = c.s.call(&c.s.b.1, Method::Get, &shelf(&c.dm), None).await;
    assert_eq!((&body["place"], &body["can_start"], body["apps"].as_array().map(Vec::len)), (&json!("private"), &json!(true), Some(0)), "{body}");
    let (_, body) = c.s.call(&c.s.b.1, Method::Get, &shelf(&c.s.room), None).await;
    assert_eq!(body["apps"], json!([]), "{body}");

    // no longer for chats: whoever is in it is out with the next look
    let session = get_room_activity(c.text.id()).await.unwrap().unwrap().id;
    c.s.set(|app| app.places = vec![RoomAppPlace::Private]).await;
    let ask = Ask { app: c.s.bot.id.clone(), sessions: vec![(c.text.id().to_string(), session)], expires: room_clock() / 1000 + 30 };
    c.s.h.client.post("/activities/still_there").body(seal_ask(KEY, &ask)).dispatch().await;
    assert!(c.people(&c.text).await.is_empty());

    // a conversation the other one has not taken up yet
    let waiting = dm(&c.s, Some(c.s.b.0.id.clone())).await;
    assert_ne!(c.draw(&c.s.a.1, &waiting).await.0, Status::Ok);
}

#[rocket::async_test]
async fn one_at_a_time_and_out_when_kicked() {
    let c = chats().await;
    c.befriend().await;
    let (me, them) = (&c.s.b, &c.s.a);
    c.draw(&me.1, &c.text).await;
    assert_eq!(c.people(&c.text).await, [me.0.id.clone()]);
    assert_eq!(c.draw(&me.1, &c.dm).await.0, Status::Ok);
    assert!(c.people(&c.text).await.is_empty(), "out of the first");
    assert_eq!(c.people(&c.dm).await, [me.0.id.clone()]);
    leave_activity_in(&c.s.server.channels, &me.0.id).await.unwrap();
    assert_eq!(c.people(&c.dm).await, [me.0.id.clone()], "another chat's business");

    // a timeout, then a kick
    let member = format!("/servers/{}/members/{}", c.s.server.id, me.0.id);
    assert_eq!(c.draw(&me.1, &c.text).await.0, Status::Ok);
    let until = json!({ "timeout": Timestamp::now_utc() + Duration::hours(1) });
    let (status, body) = c.s.call(&them.1, Method::Patch, &member, Some(until)).await;
    assert_eq!(status, Status::Ok, "{body}");
    assert!(c.people(&c.text).await.is_empty());
    assert_ne!(c.draw(&me.1, &c.text).await.0, Status::Ok);
    c.s.call(&them.1, Method::Patch, &member, Some(json!({ "remove": ["Timeout"] }))).await;
    assert_eq!(c.draw(&me.1, &c.text).await.0, Status::Ok);
    assert_eq!(c.s.call(&them.1, Method::Delete, &member, None).await.0, Status::NoContent);
    assert!(c.people(&c.text).await.is_empty());
}

/// A test version in a chat: the same sign of life keeps the seat, and
/// without it the seat runs out
#[rocket::async_test]
async fn a_test_version_in_a_chat_needs_a_sign_of_life() {
    use revolt_database::voice::{still_here, test_slot};
    let c = chats().await;
    c.s.set(|app| {
        app.test_target = Some("https://try.birds.org".into());
        app.verified_hosts.push(v0::RoomAppVerifiedHost { host: "try.birds.org".into(), method: v0::RoomAppProof::Dns, at: 1, lost_at: None });
    })
    .await;
    let (status, body) = c.play(&c.s.a.1, &c.text, json!({ "test": true, "consents": [] })).await;
    assert_eq!((status, &body["session"]["app"]["test"], &body["session"]["place"]), (Status::Ok, &json!(true), &json!("chat")), "{body}");
    let (session, slot) = (body["session"]["_id"].as_str().unwrap().to_string(), test_slot(c.text.id(), &c.s.bot.id));
    let people = async || get_room_activity(&slot).await.unwrap().map(|a| a.people.len());
    let start = room_clock();
    // the app says the channel, as ever; it counts for where the person is
    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    still_here(c.text.id(), &session, &c.s.a.0.id).await.unwrap();
    sweep_activity_seats(start + 76_000).await.unwrap();
    assert_eq!(people().await, Some(1));
    sweep_activity_seats(room_clock() + 76_000).await.unwrap();
    assert_eq!(people().await, Some(0));
    assert_eq!(get_room_activity(c.text.id()).await.unwrap(), None);
    c.nothing_posted(&c.text).await;
}
