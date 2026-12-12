//! Scheduled messages: scheduling, the author's list (private), edits and
//! cancels, limits, and sending as delta's worker does it, with every rule of
//! a send checked again at that moment. Runs on REFERENCE and MONGODB
//! (TEST_DB). One test per process (nextest): the config is overwritten once.

use revolt_config::overwrite_config;
use revolt_database::{Channel, Member, PartialChannel, Server, Session, User, now_ms};
use revolt_permissions::{ChannelPermission, OverrideField};
use rocket::http::{ContentType, Header, Method, Status};
use serde_json::{Value, json};

use crate::util::scheduled_messages::run_once;
use crate::util::test::TestHarness;

const MINUTE: i64 = 60 * 1000;
const DAY: i64 = 24 * 60 * MINUTE;

struct Setup {
    harness: TestHarness,
    owner: User,
    session: Session,
    other_session: Session,
    server: Server,
    open: Channel,
}

async fn setup_config(f: impl FnOnce(&mut revolt_config::Settings) + Send + 'static) -> Setup {
    overwrite_config(f).await;
    let harness = TestHarness::new().await;
    let (_, _, owner) = harness.new_user().await;
    let (_, session, me) = harness.new_user().await;
    let (_, other_session, other) = harness.new_user().await;
    let (server, channels) = harness.new_server(&owner).await;
    for user in [&me, &other] {
        Member::create(&harness.db, &server, user, Some(channels.clone()))
            .await
            .expect("member");
    }
    Setup {
        open: channels[0].clone(),
        harness,
        owner,
        session,
        other_session,
        server,
    }
}

async fn setup() -> Setup {
    setup_config(|_| {}).await
}

async fn call(
    harness: &TestHarness,
    method: Method,
    path: &str,
    session: &Session,
    body: Option<Value>,
) -> (Status, Value) {
    let client = &harness.client;
    let request = match method {
        Method::Get => client.get(path.to_string()),
        Method::Post => client.post(path.to_string()),
        Method::Patch => client.patch(path.to_string()),
        Method::Delete => client.delete(path.to_string()),
        other => panic!("unused method {other}"),
    }
    .header(Header::new("x-session-token", session.token.clone()))
    .header(ContentType::JSON);
    let request = match body {
        Some(body) => request.body(body.to_string()),
        None => request,
    };
    let response = request.dispatch().await;
    let status = response.status();
    let text = response.into_string().await.unwrap_or_default();
    (status, serde_json::from_str(&text).unwrap_or(Value::Null))
}

async fn schedule(s: &Setup, session: &Session, body: Value) -> (Status, Value) {
    call(
        &s.harness,
        Method::Post,
        "/users/@me/scheduled_messages",
        session,
        Some(body),
    )
    .await
}

async fn list(s: &Setup, session: &Session) -> Value {
    let (status, body) = call(
        &s.harness,
        Method::Get,
        "/users/@me/scheduled_messages",
        session,
        None,
    )
    .await;
    assert_eq!(status, Status::Ok, "{body}");
    body
}

async fn messages(s: &Setup, channel: &Channel) -> Vec<Value> {
    // the owner can read every channel of the server
    let (_, owner_session) = s.harness.account_from_user(s.owner.id.clone()).await;
    let (status, body) = call(
        &s.harness,
        Method::Get,
        &format!("/channels/{}/messages?limit=50", channel.id()),
        &owner_session,
        None,
    )
    .await;
    assert_eq!(status, Status::Ok, "{body}");
    body.as_array().cloned().unwrap_or_default()
}

async fn hide(s: &Setup, channel: &Channel) {
    let mut channel = s.harness.db.fetch_channel(channel.id()).await.unwrap();
    channel
        .update(
            &s.harness.db,
            PartialChannel {
                default_permissions: Some(OverrideField {
                    a: 0,
                    d: ChannelPermission::SendMessage as i64,
                }),
                ..Default::default()
            },
            vec![],
        )
        .await
        .expect("hide");
}

fn later(minutes: i64) -> i64 {
    now_ms() + minutes * MINUTE
}

#[rocket::async_test]
async fn schedule_list_edit_cancel() {
    let s = setup().await;
    let send_at = later(30);
    let (status, made) = schedule(
        &s,
        &s.session,
        json!({ "channel": s.open.id(), "content": "later", "send_at": send_at, "silent": true }),
    )
    .await;
    assert_eq!(status, Status::Ok, "{made}");
    assert_eq!(made["state"], "Pending");
    assert_eq!(made["silent"], true);
    let id = made["_id"].as_str().unwrap().to_string();

    let mine = list(&s, &s.session).await;
    assert_eq!(mine["scheduled"].as_array().unwrap().len(), 1);
    assert_eq!(mine["max_pending"], 20);
    // nobody else sees it, edits it or cancels it
    assert!(
        list(&s, &s.other_session).await["scheduled"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let path = format!("/users/@me/scheduled_messages/{id}");
    let (status, _) = call(
        &s.harness,
        Method::Patch,
        &path,
        &s.other_session,
        Some(json!({ "content": "x" })),
    )
    .await;
    assert_eq!(status, Status::NotFound);
    let (status, _) = call(&s.harness, Method::Delete, &path, &s.other_session, None).await;
    assert_eq!(status, Status::NotFound);

    let (status, edited) = call(
        &s.harness,
        Method::Patch,
        &path,
        &s.session,
        Some(json!({ "content": "changed", "send_at": later(60), "silent": false })),
    )
    .await;
    assert_eq!(status, Status::Ok, "{edited}");
    assert_eq!(edited["content"], "changed");
    assert_eq!(edited["silent"], false);

    let (status, _) = call(&s.harness, Method::Delete, &path, &s.session, None).await;
    assert_eq!(status, Status::NoContent);
    assert!(
        list(&s, &s.session).await["scheduled"]
            .as_array()
            .unwrap()
            .is_empty()
    );
}

#[rocket::async_test]
async fn times_text_and_access_are_checked() {
    let s = setup().await;
    for send_at in [now_ms(), later(-5), now_ms() + 31 * DAY] {
        let (status, _) = schedule(
            &s,
            &s.session,
            json!({ "channel": s.open.id(), "content": "x", "send_at": send_at }),
        )
        .await;
        assert_eq!(status, Status::BadRequest, "time {send_at}");
    }
    let (status, _) = schedule(
        &s,
        &s.session,
        json!({ "channel": s.open.id(), "content": "   ", "send_at": later(10) }),
    )
    .await;
    assert_eq!(status, Status::BadRequest);
    let (status, _) = schedule(
        &s,
        &s.session,
        json!({ "channel": "01NOTACHANNEL0000000000000", "content": "x", "send_at": later(10) }),
    )
    .await;
    assert_eq!(status, Status::NotFound);

    // no sending right: no scheduling either
    hide(&s, &s.open).await;
    let (status, body) = schedule(
        &s,
        &s.session,
        json!({ "channel": s.open.id(), "content": "x", "send_at": later(10) }),
    )
    .await;
    assert_eq!(status, Status::Forbidden, "{body}");
}

#[rocket::async_test]
async fn waiting_messages_are_limited() {
    let s = setup_config(|config| config.features.scheduled_messages.max_pending = 2).await;
    for i in 0..2 {
        let (status, _) = schedule(
            &s,
            &s.session,
            json!({ "channel": s.open.id(), "content": format!("m{i}"), "send_at": later(10 + i) }),
        )
        .await;
        assert_eq!(status, Status::Ok);
    }
    let (status, body) = schedule(
        &s,
        &s.session,
        json!({ "channel": s.open.id(), "content": "one too many", "send_at": later(20) }),
    )
    .await;
    assert_eq!(status, Status::BadRequest);
    assert_eq!(body["type"], "TooManyScheduledMessages");
    assert_eq!(body["max"], 2);
}

#[rocket::async_test]
async fn scheduling_per_day_is_limited() {
    let s = setup_config(|config| config.features.scheduled_messages.per_day = 1).await;
    let (status, made) = schedule(
        &s,
        &s.session,
        json!({ "channel": s.open.id(), "content": "a", "send_at": later(10) }),
    )
    .await;
    assert_eq!(status, Status::Ok);
    // cancelling does not give the day's place back
    let path = format!(
        "/users/@me/scheduled_messages/{}",
        made["_id"].as_str().unwrap()
    );
    call(&s.harness, Method::Delete, &path, &s.session, None).await;
    let (status, body) = schedule(
        &s,
        &s.session,
        json!({ "channel": s.open.id(), "content": "b", "send_at": later(10) }),
    )
    .await;
    assert_eq!(status, Status::BadRequest);
    assert_eq!(body["type"], "TooManyScheduledMessages");
}

#[rocket::async_test]
async fn due_messages_are_sent_once_and_silently() {
    let s = setup().await;
    let send_at = later(5);
    let (_, made) = schedule(
        &s,
        &s.session,
        json!({ "channel": s.open.id(), "content": "good morning", "send_at": send_at, "silent": true }),
    )
    .await;
    assert_eq!(made["state"], "Pending", "{made}");

    // not yet due: nothing happens
    let report = run_once(&s.harness.db, &s.harness.amqp, send_at - MINUTE)
        .await
        .unwrap();
    assert_eq!(report.sent, 0);

    let report = run_once(&s.harness.db, &s.harness.amqp, send_at)
        .await
        .unwrap();
    assert_eq!(report.sent, 1, "{report:?}");
    // a second pass (another delta) finds nothing to send
    let report = run_once(&s.harness.db, &s.harness.amqp, send_at + MINUTE)
        .await
        .unwrap();
    assert_eq!(report.sent, 0);

    let sent: Vec<Value> = messages(&s, &s.open)
        .await
        .into_iter()
        .filter(|m| m["content"] == "good morning")
        .collect();
    assert_eq!(sent.len(), 1);
    // silent: the SuppressNotifications flag (bit 1)
    assert_eq!(sent[0]["flags"].as_u64().unwrap_or(0) & 2, 2);
    assert!(
        list(&s, &s.session).await["scheduled"]
            .as_array()
            .unwrap()
            .is_empty()
    );
}

#[rocket::async_test]
async fn lost_access_fails_and_an_edit_retries() {
    let s = setup().await;
    let send_at = later(5);
    let (_, made) = schedule(
        &s,
        &s.session,
        json!({ "channel": s.open.id(), "content": "will fail", "send_at": send_at }),
    )
    .await;
    let id = made["_id"].as_str().unwrap().to_string();

    hide(&s, &s.open).await;
    let report = run_once(&s.harness.db, &s.harness.amqp, send_at)
        .await
        .unwrap();
    assert_eq!(report.failed, 1, "{report:?}");
    let mine = list(&s, &s.session).await;
    let entry = &mine["scheduled"][0];
    assert_eq!(entry["state"], "Failed");
    assert_eq!(entry["error"], "MissingPermission");
    assert!(
        messages(&s, &s.open)
            .await
            .iter()
            .all(|m| m["content"] != "will fail")
    );

    // editing a failed one makes it wait again (with a time ahead)
    let path = format!("/users/@me/scheduled_messages/{id}");
    let (status, edited) = call(
        &s.harness,
        Method::Patch,
        &path,
        &s.session,
        Some(json!({ "send_at": later(10) })),
    )
    .await;
    assert_eq!(status, Status::Ok, "{edited}");
    assert_eq!(edited["state"], "Pending");
    assert!(edited.get("error").is_none() || edited["error"].is_null());
}

#[rocket::async_test]
async fn a_deleted_channel_fails() {
    let s = setup().await;
    let send_at = later(5);
    let (_, made) = schedule(
        &s,
        &s.session,
        json!({ "channel": s.open.id(), "content": "nowhere", "send_at": send_at }),
    )
    .await;
    assert_eq!(made["state"], "Pending");
    let channel = s.harness.db.fetch_channel(s.open.id()).await.unwrap();
    channel.delete(&s.harness.db).await.expect("delete channel");

    let report = run_once(&s.harness.db, &s.harness.amqp, send_at)
        .await
        .unwrap();
    assert_eq!(report.failed, 1, "{report:?}");
    let mine = list(&s, &s.session).await;
    assert_eq!(mine["scheduled"][0]["state"], "Failed");
    assert_eq!(mine["scheduled"][0]["error"], "NotFound");
    let _ = &s.server;
}

#[rocket::async_test]
async fn a_claim_is_taken_once_and_stuck_ones_fail() {
    let s = setup().await;
    let send_at = later(5);
    let (_, made) = schedule(
        &s,
        &s.session,
        json!({ "channel": s.open.id(), "content": "once", "send_at": send_at }),
    )
    .await;
    let id = made["_id"].as_str().unwrap();
    let db = &s.harness.db;
    assert!(
        db.claim_scheduled_message(id, send_at)
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        db.claim_scheduled_message(id, send_at)
            .await
            .unwrap()
            .is_none()
    );
    // while it is being sent it can be neither edited nor cancelled
    let path = format!("/users/@me/scheduled_messages/{id}");
    let (status, _) = call(&s.harness, Method::Delete, &path, &s.session, None).await;
    assert_eq!(status, Status::NotFound);

    // a worker that stopped mid-send: failed after five minutes, never resent
    let report = run_once(db, &s.harness.amqp, send_at + 6 * MINUTE)
        .await
        .unwrap();
    assert_eq!(report.stuck, 1);
    assert_eq!(report.sent, 0);
    assert_eq!(
        list(&s, &s.session).await["scheduled"][0]["error"],
        "Unknown"
    );
}

#[rocket::async_test]
async fn feature_off_refuses() {
    let s = setup_config(|config| config.features.scheduled_messages.enabled = false).await;
    let (status, body) = schedule(
        &s,
        &s.session,
        json!({ "channel": s.open.id(), "content": "x", "send_at": later(10) }),
    )
    .await;
    assert_eq!(status, Status::BadRequest, "{body}");
    assert_eq!(body["type"], "FeatureDisabled");
}
