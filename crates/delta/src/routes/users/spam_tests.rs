//! Spam folders and automatic limits on requests (`util::dm_spam`). Each
//! test changes the config once, so they run one per process (nextest).

use revolt_config::overwrite_config;
use revolt_database::{Member, User};
use revolt_models::v0::SafetyActionKind;
use rocket::http::{ContentType, Header, Status};
use serde_json::Value;

use crate::{rocket, util::test::TestHarness};

/// Spam folders and limits on, no captcha; `hard` new requests a day at most
async fn switch_on(hard: usize) {
    overwrite_config(|config| {
        let spam = &mut config.features.dm_spam;
        spam.enabled = true;
        spam.dm_daily_hard = hard;
        spam.friend_daily_hard = hard;
        config.api.security.captcha.turnstile_secret = String::new();
    })
    .await;
}

fn token(session: &revolt_database::Session) -> Header<'static> {
    Header::new("x-session-token", session.token.clone())
}

/// A server everyone in `people` is a member of (so they may write to each
/// other)
async fn shared_server(harness: &TestHarness, people: &[&User]) {
    let (_, _, owner) = harness.new_user().await;
    let (server, _) = harness.new_server(&owner).await;
    for person in people {
        Member::create(&harness.db, &server, person, None).await.unwrap();
    }
}

async fn open_dm(harness: &TestHarness, session: &revolt_database::Session, target: &str) -> (Status, Value) {
    let response = harness
        .client
        .get(format!("/users/{target}/dm"))
        .header(token(session))
        .dispatch()
        .await;
    let status = response.status();
    (status, response.into_json().await.unwrap_or(Value::Null))
}

async fn fetch_channel(harness: &TestHarness, session: &revolt_database::Session, id: &str) -> Value {
    harness
        .client
        .get(format!("/channels/{id}"))
        .header(token(session))
        .dispatch()
        .await
        .into_json()
        .await
        .expect("channel")
}

async fn spam_folder(harness: &TestHarness, session: &revolt_database::Session) -> Vec<String> {
    harness
        .client
        .get("/users/@me/friend_requests/spam")
        .header(token(session))
        .dispatch()
        .await
        .into_json()
        .await
        .expect("ids")
}

#[rocket::async_test]
async fn a_young_accounts_message_request_goes_to_spam_until_accepted() {
    switch_on(50).await;
    let harness = TestHarness::new().await;
    let (_, sender_session, sender) = harness.new_user().await;
    let (_, recipient_session, recipient) = harness.new_user().await;
    shared_server(&harness, &[&sender, &recipient]).await;

    let (status, channel) = open_dm(&harness, &sender_session, &recipient.id).await;
    assert_eq!(status, Status::Ok, "{channel}");
    assert_eq!(channel["request_for"], recipient.id.as_str());
    assert_eq!(channel["request_spam"], true);
    let id = channel["_id"].as_str().unwrap().to_string();

    let response = harness
        .client
        .post(format!("/channels/{id}/accept_request"))
        .header(token(&recipient_session))
        .dispatch()
        .await;
    assert!(response.status().code < 300, "{:?}", response.status());
    let channel = fetch_channel(&harness, &recipient_session, &id).await;
    assert!(channel.get("request_for").is_none(), "{channel}");
    assert!(channel.get("request_spam").is_none(), "{channel}");
}

#[rocket::async_test]
async fn an_older_account_goes_to_spam_only_with_a_link_while_young() {
    switch_on(50).await;
    let harness = TestHarness::new().await;
    // five days old: past the 72 hours, inside the 7 days for links
    let sender = harness.genuine_person(5, 0).await;
    let (_, sender_session) = harness.account_from_user(sender.id.clone()).await;
    let (_, recipient_session, recipient) = harness.new_user().await;
    shared_server(&harness, &[&sender, &recipient]).await;

    let (status, channel) = open_dm(&harness, &sender_session, &recipient.id).await;
    assert_eq!(status, Status::Ok, "{channel}");
    assert!(channel.get("request_spam").is_none(), "{channel}");
    let id = channel["_id"].as_str().unwrap().to_string();

    let send = |content: &'static str| {
        harness
            .client
            .post(format!("/channels/{id}/messages"))
            .header(token(&sender_session))
            .header(ContentType::JSON)
            .body(json!({ "content": content }).to_string())
            .dispatch()
    };
    assert_eq!(send("hello there").await.status(), Status::Ok);
    let channel = fetch_channel(&harness, &recipient_session, &id).await;
    assert!(channel.get("request_spam").is_none(), "{channel}");

    assert_eq!(send("look at https://example.com/offer").await.status(), Status::Ok);
    let channel = fetch_channel(&harness, &recipient_session, &id).await;
    assert_eq!(channel["request_spam"], true, "{channel}");
}

#[rocket::async_test]
async fn a_young_accounts_friend_request_waits_in_the_spam_folder() {
    switch_on(50).await;
    let harness = TestHarness::new().await;
    let (_, sender_session, sender) = harness.new_user().await;
    let (_, recipient_session, recipient) = harness.new_user().await;
    let old = harness.genuine_person(30, 0).await;
    let (_, old_session) = harness.account_from_user(old.id.clone()).await;

    for session in [&sender_session, &old_session] {
        let response = harness
            .client
            .put(format!("/users/{}/friend", recipient.id))
            .header(token(session))
            .dispatch()
            .await;
        assert_eq!(response.status(), Status::Ok);
    }
    assert_eq!(spam_folder(&harness, &recipient_session).await, vec![sender.id.clone()]);

    // accepting takes it out of the folder
    let response = harness
        .client
        .put(format!("/users/{}/friend", sender.id))
        .header(token(&recipient_session))
        .dispatch()
        .await;
    assert_eq!(response.status(), Status::Ok);
    assert!(spam_folder(&harness, &recipient_session).await.is_empty());
}

#[rocket::async_test]
async fn too_many_requests_limit_the_account_with_a_statement() {
    switch_on(2).await;
    let harness = TestHarness::new().await;
    let sender = harness.genuine_person(30, 0).await;
    let (_, sender_session) = harness.account_from_user(sender.id.clone()).await;
    let mut people = vec![];
    for _ in 0..4 {
        people.push(harness.new_user().await.2);
    }
    let mut members: Vec<&User> = people.iter().collect();
    members.push(&sender);
    shared_server(&harness, &members).await;

    for person in &people[..2] {
        let (status, body) = open_dm(&harness, &sender_session, &person.id).await;
        assert_eq!(status, Status::Ok, "{body}");
    }
    // an existing conversation opens again and is not counted
    let (status, body) = open_dm(&harness, &sender_session, &people[0].id).await;
    assert_eq!(status, Status::Ok, "{body}");

    let (status, body) = open_dm(&harness, &sender_session, &people[2].id).await;
    assert_eq!(status, Status::Forbidden, "{body}");
    assert_eq!(body["type"], "ContactLimited", "{body}");
    let until = body["until"].as_i64().expect("until");

    // an automatic, appealable action with a statement, not a strike
    let actions = harness.db.fetch_safety_actions_for_user(&sender.id).await.unwrap();
    let action = actions
        .iter()
        .find(|action| action.kind == SafetyActionKind::LimitContact)
        .expect("limited access");
    assert!(action.automated_decision && action.appealable);
    assert_eq!(action.expires_at, Some(until));
    assert!(!action.facts.is_empty());

    // friend requests are paused too, writing to an open conversation is not
    let response = harness
        .client
        .put(format!("/users/{}/friend", people[3].id))
        .header(token(&sender_session))
        .dispatch()
        .await;
    assert_eq!(response.status(), Status::Forbidden);
    let (status, _) = open_dm(&harness, &sender_session, &people[1].id).await;
    assert_eq!(status, Status::Ok);

    // staff lift it: requests work again
    let mut lifted = action.clone();
    lifted.revoked = Some(revolt_models::v0::SafetyRevocation {
        actor_id: "staff".to_string(),
        reason: "mistake".to_string(),
        at: revolt_database::safety_now(),
    });
    harness.db.save_safety_action(&lifted).await.unwrap();
    // the requests before the lift do not bring it straight back
    let (status, body) = open_dm(&harness, &sender_session, &people[3].id).await;
    assert_eq!(status, Status::Ok, "{body}");
}

#[rocket::async_test]
async fn off_by_default_nothing_is_marked_or_limited() {
    let harness = TestHarness::new().await;
    let (_, sender_session, sender) = harness.new_user().await;
    let (_, _, recipient) = harness.new_user().await;
    shared_server(&harness, &[&sender, &recipient]).await;
    let (status, channel) = open_dm(&harness, &sender_session, &recipient.id).await;
    assert_eq!(status, Status::Ok, "{channel}");
    assert_eq!(channel["request_for"], recipient.id.as_str());
    assert!(channel.get("request_spam").is_none(), "{channel}");
}
