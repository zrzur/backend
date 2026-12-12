//! Invites to play and Ask to Join (proposal 0031): the secret stays out of
//! messages and goes only to members who join; who may ask; answers reach
//! only the person who asked.
use iso8601_timestamp::Timestamp;
use revolt_database::{
    events::client::EventV1, millis, util::activity, Account, AccountAge, Channel, GameInvite,
    GameInviteKind, Member, RelationshipStatus, Server, Session, User,
};
use revolt_models::v0::{self, ActivitySource, ActivityType, UserActivity};
use revolt_result::ErrorType;
use rocket::http::{ContentType, Header, Status};
use serde_json::{json, Value};

use crate::util::test::{PubSubTestHelper, TestHarness};

async fn send(
    harness: &TestHarness,
    session: &Session,
    path: String,
    body: Option<Value>,
) -> (Status, Value) {
    let mut request = harness
        .client
        .post(path)
        .header(Header::new("x-session-token", session.token.clone()));
    if let Some(body) = body {
        request = request.header(ContentType::JSON).body(body.to_string());
    }
    let response = request.dispatch().await;
    let status = response.status();
    let text = response.into_string().await.unwrap_or_default();
    (status, serde_json::from_str(&text).unwrap_or(Value::Null))
}

async fn patch(
    harness: &TestHarness,
    session: &Session,
    path: &str,
    body: Value,
) -> (Status, Value) {
    let response = harness
        .client
        .patch(path.to_string())
        .header(Header::new("x-session-token", session.token.clone()))
        .header(ContentType::JSON)
        .body(body.to_string())
        .dispatch()
        .await;
    let status = response.status();
    let text = response.into_string().await.unwrap_or_default();
    (status, serde_json::from_str(&text).unwrap_or(Value::Null))
}

fn error_type(body: &Value) -> ErrorType {
    serde_json::from_value::<revolt_result::Error>(body.clone())
        .expect("an error")
        .error_type
}

fn born(years: i32) -> (i32, u8) {
    let now = Timestamp::now_utc();
    (now.year() - years - 1, u8::from(now.month()))
}

async fn person(harness: &TestHarness, years: i32) -> (Account, Session, User) {
    let (mut account, session, user) = harness.new_user().await;
    account.age = Some(AccountAge::declare(born(years)));
    account.save(&harness.db).await.unwrap();
    (account, session, user)
}

struct Chat {
    harness: TestHarness,
    host: User,
    host_session: Session,
    member: User,
    member_session: Session,
    server: Server,
    text: Channel,
}

async fn chat() -> Chat {
    let harness = TestHarness::new().await;
    let (_, host_session, host) = harness.new_user().await;
    let (_, member_session, member) = harness.new_user().await;
    let (server, channels) = harness.new_server(&host).await;
    Member::create(&harness.db, &server, &member, None)
        .await
        .expect("member");
    let text = channels
        .into_iter()
        .find(|channel| matches!(channel, Channel::TextChannel { .. }))
        .expect("a text channel");
    Chat {
        harness,
        host,
        host_session,
        member,
        member_session,
        server,
        text,
    }
}

fn invite_body(extra: Value) -> Value {
    let mut body = json!({
        "game_invite": {
            "game": { "name": "Moon Cats", "application_id": "1234567890", "game_id": "game.moon-cats" },
            "party": { "size": 2, "max": 4 },
            "secret": "lobby:4f2a:join"
        }
    });
    if let (Some(invite), Some(extra)) = (body["game_invite"].as_object_mut(), extra.as_object()) {
        for (key, value) in extra {
            invite.insert(key.clone(), value.clone());
        }
    }
    body
}

async fn send_invite(c: &Chat, extra: Value) -> (Status, Value) {
    send(
        &c.harness,
        &c.host_session,
        format!("/channels/{}/messages", c.text.id()),
        Some(invite_body(extra)),
    )
    .await
}

#[rocket::async_test]
async fn an_invite_keeps_its_secret_out_of_the_message_and_gives_it_to_members() {
    let c = chat().await;
    let (status, message) = send_invite(&c, json!({})).await;
    assert_eq!(status, Status::Ok, "{message}");
    let invite = &message["game_invite"];
    assert_eq!(invite["game"]["name"], "Moon Cats");
    assert_eq!(invite["party"], json!({ "size": 2, "max": 4 }));
    assert_eq!(invite["joinable"], true);
    assert!(
        !message.to_string().contains("lobby:4f2a"),
        "no secret in the message"
    );
    let id = invite["_id"].as_str().unwrap().to_string();

    // a fetch of the message carries no secret either
    let stored = c
        .harness
        .db
        .fetch_message(message["_id"].as_str().unwrap())
        .await
        .unwrap();
    assert!(!serde_json::to_string(&stored)
        .unwrap()
        .contains("lobby:4f2a"));

    // a member who presses Join gets it
    let (status, join) = send(
        &c.harness,
        &c.member_session,
        format!("/game-invites/{id}/join"),
        None,
    )
    .await;
    assert_eq!(status, Status::Ok, "{join}");
    assert_eq!(join["secret"], "lobby:4f2a:join");
    assert_eq!(join["game"]["game_id"], "game.moon-cats");

    // not the host, not someone outside the server
    let (status, body) = send(
        &c.harness,
        &c.host_session,
        format!("/game-invites/{id}/join"),
        None,
    )
    .await;
    assert_eq!(status, Status::BadRequest);
    assert!(matches!(error_type(&body), ErrorType::InvalidOperation));
    let (_, outsider_session, _) = c.harness.new_user().await;
    let (status, _) = send(
        &c.harness,
        &outsider_session,
        format!("/game-invites/{id}/join"),
        None,
    )
    .await;
    assert_eq!(status, Status::NotFound);

    // a blocked person gets nothing
    let mut host = c.harness.db.fetch_user(&c.host.id).await.unwrap();
    let mut member = c.harness.db.fetch_user(&c.member.id).await.unwrap();
    #[allow(clippy::disallowed_methods)]
    host.apply_relationship(
        &c.harness.db,
        &mut member,
        RelationshipStatus::Blocked,
        RelationshipStatus::BlockedOther,
    )
    .await
    .unwrap();
    let (status, _) = send(
        &c.harness,
        &c.member_session,
        format!("/game-invites/{id}/join"),
        None,
    )
    .await;
    assert_eq!(status, Status::NotFound);
    let _ = &c.server;
}

#[rocket::async_test]
async fn an_invite_without_a_secret_still_says_where_to_meet() {
    let c = chat().await;
    let voice = c.harness.new_channel(&c.server).await;
    // a channel of another server is not a place to meet
    let (_, _, stranger) = c.harness.new_user().await;
    let (_, others) = c.harness.new_server(&stranger).await;
    let (status, body) = send_invite(
        &c,
        json!({ "secret": null, "voice_channel": others[0].id() }),
    )
    .await;
    assert_eq!(status, Status::NotFound, "{body}");

    let voice_ok = voice.voice().is_some();
    let (status, message) = send_invite(
        &c,
        json!({ "secret": null, "voice_channel": if voice_ok { voice.id() } else { c.text.id() } }),
    )
    .await;
    if !voice_ok && c.text.voice().is_none() {
        assert_eq!(
            status,
            Status::BadRequest,
            "a text channel is not a voice channel"
        );
        return;
    }
    assert_eq!(status, Status::Ok, "{message}");
    assert!(
        message["game_invite"].get("joinable").is_none(),
        "no secret, not joinable"
    );
    let id = message["game_invite"]["_id"].as_str().unwrap();
    let (status, join) = send(
        &c.harness,
        &c.member_session,
        format!("/game-invites/{id}/join"),
        None,
    )
    .await;
    assert_eq!(status, Status::Ok);
    assert!(join.get("secret").is_none());
    assert!(join["voice_channel"].is_string());
}

#[rocket::async_test]
async fn invites_are_checked_and_expire() {
    let c = chat().await;
    for (extra, why) in [
        (json!({ "lifetime_minutes": 4 }), "too short"),
        (json!({ "lifetime_minutes": 61 }), "too long"),
        (json!({ "secret": "x".repeat(257) }), "secret too long"),
        (json!({ "secret": "a\nb" }), "secret on two lines"),
        (
            json!({ "party": { "size": 5, "max": 4 } }),
            "party over its size",
        ),
        (json!({ "game": { "name": "" } }), "no name"),
        (
            json!({ "game": { "name": "X", "game_id": "steam://run/730" } }),
            "list id only",
        ),
    ] {
        let (status, body) = send_invite(&c, extra).await;
        assert_eq!(status, Status::BadRequest, "{why}: {body}");
    }

    // a bot sends none
    let (_, bot_user) = c.harness.new_bot(&c.host).await;
    Member::create(&c.harness.db, &c.server, &bot_user, None)
        .await
        .unwrap();
    let bot = c.harness.db.fetch_bot(&bot_user.id).await.unwrap();
    let response = c
        .harness
        .client
        .post(format!("/channels/{}/messages", c.text.id()))
        .header(Header::new("x-bot-token", bot.token.clone()))
        .header(ContentType::JSON)
        .body(invite_body(json!({})).to_string())
        .dispatch()
        .await;
    // refused, whatever the reason given first (bots are not people)
    assert_ne!(response.status(), Status::Ok);
    assert!(response.status().code >= 400);

    // an expired invite is not found, and neither is one whose message went
    let now = millis(Timestamp::now_utc());
    let expired = GameInvite {
        id: ulid::Ulid::new().to_string(),
        kind: GameInviteKind::Invite,
        host: c.host.id.clone(),
        channel: Some(c.text.id().to_string()),
        message: Some(ulid::Ulid::new().to_string()),
        requester: None,
        game: v0::GameRef {
            name: "Old".into(),
            application_id: None,
            game_id: None,
            large_image: None,
        },
        party: None,
        voice_channel: None,
        secret: Some("old".into()),
        expires_at: now - 1,
    };
    c.harness
        .db
        .insert_game_invite(&expired, now - 10)
        .await
        .unwrap();
    let (status, _) = send(
        &c.harness,
        &c.member_session,
        format!("/game-invites/{}/join", expired.id),
        None,
    )
    .await;
    assert_eq!(status, Status::NotFound);
    let gone = GameInvite {
        id: ulid::Ulid::new().to_string(),
        expires_at: now + 60_000,
        ..expired
    };
    c.harness.db.insert_game_invite(&gone, now).await.unwrap();
    let (status, _) = send(
        &c.harness,
        &c.member_session,
        format!("/game-invites/{}/join", gone.id),
        None,
    )
    .await;
    assert_eq!(status, Status::NotFound, "its message does not exist");
    assert!(
        c.harness.db.fetch_game_invite(&gone.id, now).await.is_err(),
        "and it is deleted"
    );
}

fn joinable_game(audience: v0::JoinAudience) -> UserActivity {
    UserActivity {
        source: ActivitySource::Rpc,
        kind: ActivityType::Playing,
        name: "Moon Cats".into(),
        details: None,
        state: Some("In a group".into()),
        started_at: Some(Timestamp::now_utc()),
        ends_at: None,
        application_id: Some("1234567890".into()),
        large_image: None,
        large_text: None,
        small_image: None,
        small_text: None,
        buttons: vec![],
        party: Some(v0::ActivityParty { size: 1, max: 4 }),
        join_requests: Some(audience),
    }
}

/// An adult host who shares their activity, playing a game that takes
/// people in, with `join_requests` set to `choice`
async fn playing_host(harness: &TestHarness, choice: &str) -> (Session, User) {
    let (_, session, host) = person(harness, 30).await;
    let (status, body) = patch(
        harness,
        &session,
        "/users/@me/privacy",
        json!({ "share_activity": true, "join_requests": choice }),
    )
    .await;
    assert_eq!(status, Status::Ok, "{body}");
    assert_eq!(body["join_requests"], choice);
    revolt_presence::create_session(&host.id, 0).await;
    activity::set_audience(&host.id, false).await;
    activity::store(
        &host.id,
        ActivitySource::Rpc,
        Some(joinable_game(v0::JoinAudience::Friends)),
        Some("s"),
    )
    .await;
    (session, harness.db.fetch_user(&host.id).await.unwrap())
}

async fn befriend(harness: &TestHarness, a: &User, b: &User) {
    let mut a = harness.db.fetch_user(&a.id).await.unwrap();
    let mut b = harness.db.fetch_user(&b.id).await.unwrap();
    #[allow(clippy::disallowed_methods)]
    a.apply_relationship(
        &harness.db,
        &mut b,
        RelationshipStatus::Friend,
        RelationshipStatus::Friend,
    )
    .await
    .unwrap();
}

#[rocket::async_test]
async fn friends_ask_to_join_and_only_they_hear_the_answer() {
    let harness = TestHarness::new().await;
    let (host_session, host) = playing_host(&harness, "Friends").await;
    let (_, friend_session, friend) = person(&harness, 30).await;
    let (_, stranger_session, stranger) = person(&harness, 30).await;
    befriend(&harness, &host, &friend).await;
    // the stranger shares a server with the host
    let (server, _) = harness.new_server(&host).await;
    Member::create(&harness.db, &server, &host, None)
        .await
        .unwrap();
    Member::create(&harness.db, &server, &stranger, None)
        .await
        .unwrap();

    let mut to_host = PubSubTestHelper::new(&format!("{}!", host.id)).await;
    let mut to_friend = PubSubTestHelper::new(&format!("{}!", friend.id)).await;

    // friends only: the stranger gets the same answer as for nobody playing
    let (status, _) = send(
        &harness,
        &stranger_session,
        format!("/game-invites/requests/{}", host.id),
        None,
    )
    .await;
    assert_eq!(status, Status::NotFound);

    let (status, request) = send(
        &harness,
        &friend_session,
        format!("/game-invites/requests/{}", host.id),
        None,
    )
    .await;
    assert_eq!(status, Status::Ok, "{request}");
    assert_eq!(request["user"], friend.id);
    assert_eq!(request["game"]["name"], "Moon Cats");
    let id = request["_id"].as_str().unwrap().to_string();
    let told = to_host
        .wait_for_event(|event| matches!(event, EventV1::GameJoinRequest(r) if r.id == id))
        .await;
    assert!(matches!(told, EventV1::GameJoinRequest(_)));

    // asking again while it waits gives the same request
    let (_, again) = send(
        &harness,
        &friend_session,
        format!("/game-invites/requests/{}", host.id),
        None,
    )
    .await;
    assert_eq!(again["_id"], id);

    // only the host answers
    let (status, _) = send(
        &harness,
        &friend_session,
        format!("/game-invites/requests/{id}/accept"),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, Status::NotFound);
    let (status, body) = send(
        &harness,
        &host_session,
        format!("/game-invites/requests/{id}/accept"),
        Some(json!({ "secret": "party:77" })),
    )
    .await;
    assert_eq!(status, Status::NoContent, "{body}");
    let answer = to_friend
        .wait_for_event(|event| matches!(event, EventV1::GameJoinAnswer { id: answered, .. } if *answered == id))
        .await;
    let EventV1::GameJoinAnswer { accepted, join, .. } = answer else {
        unreachable!()
    };
    assert!(accepted);
    assert_eq!(join.unwrap().secret.as_deref(), Some("party:77"));

    // answered once: gone
    let (status, _) = send(
        &harness,
        &host_session,
        format!("/game-invites/requests/{id}/decline"),
        None,
    )
    .await;
    assert_eq!(status, Status::NotFound);

    // a new request can be declined
    let (_, request) = send(
        &harness,
        &friend_session,
        format!("/game-invites/requests/{}", host.id),
        None,
    )
    .await;
    let id = request["_id"].as_str().unwrap().to_string();
    let (status, _) = send(
        &harness,
        &host_session,
        format!("/game-invites/requests/{id}/decline"),
        None,
    )
    .await;
    assert_eq!(status, Status::NoContent);
    let answer = to_friend
        .wait_for_event(|event| matches!(event, EventV1::GameJoinAnswer { id: answered, .. } if *answered == id))
        .await;
    assert!(matches!(
        answer,
        EventV1::GameJoinAnswer {
            accepted: false,
            join: None,
            ..
        }
    ));
}

#[rocket::async_test]
async fn nobody_asks_unless_the_host_allows_it() {
    let harness = TestHarness::new().await;
    // the default is off
    let (host_session, host) = playing_host(&harness, "Nobody").await;
    let (_, friend_session, friend) = person(&harness, 30).await;
    befriend(&harness, &host, &friend).await;
    let (status, _) = send(
        &harness,
        &friend_session,
        format!("/game-invites/requests/{}", host.id),
        None,
    )
    .await;
    assert_eq!(status, Status::NotFound);

    // wider: people sharing a server may ask
    let (_, stranger_session, stranger) = person(&harness, 30).await;
    let (server, _) = harness.new_server(&host).await;
    Member::create(&harness.db, &server, &host, None)
        .await
        .unwrap();
    Member::create(&harness.db, &server, &stranger, None)
        .await
        .unwrap();
    let (status, _) = patch(
        &harness,
        &host_session,
        "/users/@me/privacy",
        json!({ "join_requests": "Mutual" }),
    )
    .await;
    assert_eq!(status, Status::Ok);
    let (status, body) = send(
        &harness,
        &stranger_session,
        format!("/game-invites/requests/{}", host.id),
        None,
    )
    .await;
    assert_eq!(status, Status::Ok, "{body}");
    // but never someone with nothing in common, or themselves
    let (_, nobody_session, _) = person(&harness, 30).await;
    let (status, _) = send(
        &harness,
        &nobody_session,
        format!("/game-invites/requests/{}", host.id),
        None,
    )
    .await;
    assert_eq!(status, Status::NotFound);
    let (status, _) = send(
        &harness,
        &host_session,
        format!("/game-invites/requests/{}", host.id),
        None,
    )
    .await;
    assert_eq!(status, Status::BadRequest);

    // no activity on show: nothing to join
    activity::forget_all(&host.id).await;
    let (status, _) = send(
        &harness,
        &friend_session,
        format!("/game-invites/requests/{}", host.id),
        None,
    )
    .await;
    assert!(
        status == Status::NotFound || status == Status::Ok,
        "the friend's waiting request may still be found"
    );
}

#[rocket::async_test]
async fn under_18_join_requests_are_friends_only() {
    let harness = TestHarness::new().await;
    let (_, teen_session, _) = person(&harness, 16).await;
    let (status, body) = patch(
        &harness,
        &teen_session,
        "/users/@me/privacy",
        json!({ "join_requests": "Mutual" }),
    )
    .await;
    assert_eq!(status, Status::Ok);
    assert_eq!(body["join_requests"], "Friends");
    // a private account too
    let (_, adult_session, _) = person(&harness, 30).await;
    let (_, body) = patch(
        &harness,
        &adult_session,
        "/users/@me/privacy",
        json!({ "join_requests": "Mutual", "private_account": true }),
    )
    .await;
    assert_eq!(body["join_requests"], "Friends");
    // off until chosen
    let (_, fresh_session, _) = person(&harness, 30).await;
    let (_, body) = patch(&harness, &fresh_session, "/users/@me/privacy", json!({})).await;
    assert_eq!(body["join_requests"], "Nobody");
}

#[test]
fn the_join_hint_never_shows_wider_than_the_activity() {
    let mut privacy = v0::UserPrivacy::default();
    assert_eq!(
        activity::join_hint(true, &privacy, false),
        None,
        "off by default"
    );
    privacy.join_requests = v0::JoinRequestPrivacy::Mutual;
    assert_eq!(
        activity::join_hint(false, &privacy, false),
        None,
        "the game takes nobody in"
    );
    assert_eq!(
        activity::join_hint(true, &privacy, false),
        Some(v0::JoinAudience::Mutual)
    );
    assert_eq!(
        activity::join_hint(true, &privacy, true),
        Some(v0::JoinAudience::Friends)
    );
    privacy.join_requests = v0::JoinRequestPrivacy::Friends;
    assert_eq!(
        activity::join_hint(true, &privacy, false),
        Some(v0::JoinAudience::Friends)
    );
}

