//! The delivery service end to end over HTTP, with synthetic accounts

use crate::{rocket, util::test::TestHarness};
use revolt_config::overwrite_config;
use revolt_database::{Channel, MFATicket, Session, User};
use rocket::http::{ContentType, Header, Status};
use serde_json::Value;

/// 8 bytes of "ciphertext"
const BLOB: &str = "AAECAwQFBgc=";

async fn harness() -> TestHarness {
    overwrite_config(|config| config.features.e2ee.enabled = true).await;
    TestHarness::new().await
}

async fn call(
    harness: &TestHarness,
    method: &str,
    path: &str,
    session: &Session,
    body: Option<Value>,
    ticket: Option<&str>,
) -> (Status, Value) {
    let client = &harness.client;
    let mut request = match method {
        "GET" => client.get(path.to_string()),
        "PUT" => client.put(path.to_string()),
        "POST" => client.post(path.to_string()),
        _ => unreachable!(),
    }
    .header(Header::new("X-Session-Token", session.token.clone()));
    if let Some(ticket) = ticket {
        request = request.header(Header::new("X-MFA-Ticket", ticket.to_string()));
    }
    if let Some(body) = body {
        request = request.header(ContentType::JSON).body(body.to_string());
    }
    let response = request.dispatch().await;
    let status = response.status();
    let text = response.into_string().await.unwrap_or_default();
    (status, serde_json::from_str(&text).unwrap_or(Value::Null))
}

/// Save a first state, so the session is a device
async fn register(harness: &TestHarness, session: &Session) {
    let (status, body) = call(
        harness,
        "PUT",
        "/e2ee/devices/@me/state",
        session,
        Some(json!({ "state": BLOB, "if_version": 0 })),
        None,
    )
    .await;
    assert_eq!(status, Status::Ok);
    assert_eq!(body["version"], 1);
}

async fn dm(harness: &TestHarness, a: &User, b: &User) -> String {
    Channel::create_dm_with_request(&harness.db, a, b, None)
        .await
        .unwrap()
        .id()
        .to_string()
}

#[rocket::async_test]
async fn the_bundle_is_saved_once_then_changed_only_with_a_ticket() {
    let harness = harness().await;
    let (account, session, _) = harness.new_user().await;

    let (status, _) = call(&harness, "GET", "/e2ee/bundle", &session, None, None).await;
    assert_eq!(status, Status::NotFound);

    let wraps = json!({ "wraps": [
        { "kind": "passkey", "credential_id": "cred-1", "data": BLOB },
        { "kind": "recovery", "data": BLOB }
    ] });
    let (status, _) = call(&harness, "PUT", "/e2ee/bundle", &session, Some(wraps.clone()), None).await;
    assert_eq!(status, Status::NoContent);

    let (status, body) = call(&harness, "GET", "/e2ee/bundle", &session, None, None).await;
    assert_eq!(status, Status::Ok);
    assert_eq!(body["wraps"].as_array().unwrap().len(), 2);
    assert_eq!(body["wraps"][0]["credential_id"], "cred-1");

    // replacing the wraps: a session alone is not enough
    let (status, _) = call(&harness, "PUT", "/e2ee/bundle", &session, Some(wraps.clone()), None).await;
    assert_ne!(status, Status::NoContent);

    let ticket = MFATicket::new(account.id.clone(), true);
    ticket.save(&harness.db).await.unwrap();
    let (status, _) = call(&harness, "PUT", "/e2ee/bundle", &session, Some(wraps), Some(&ticket.token)).await;
    assert_eq!(status, Status::NoContent);
}

#[rocket::async_test]
async fn malformed_wraps_are_refused() {
    let harness = harness().await;
    let (_, session, _) = harness.new_user().await;

    for wraps in [
        json!({ "wraps": [] }),
        json!({ "wraps": [{ "kind": "passkey", "data": BLOB }] }),
        json!({ "wraps": [{ "kind": "recovery", "credential_id": "x", "data": BLOB }] }),
        json!({ "wraps": [{ "kind": "recovery", "data": BLOB }, { "kind": "recovery", "data": BLOB }] }),
        json!({ "wraps": [{ "kind": "password", "data": BLOB }] }),
    ] {
        let (status, _) = call(&harness, "PUT", "/e2ee/bundle", &session, Some(wraps), None).await;
        assert_eq!(status, Status::BadRequest);
    }
}

#[rocket::async_test]
async fn device_state_saves_refuse_a_stale_version() {
    let harness = harness().await;
    let (_, session, _) = harness.new_user().await;

    let (status, body) = call(&harness, "GET", "/e2ee/devices/@me/state", &session, None, None).await;
    assert_eq!(status, Status::Ok);
    assert_eq!(body["version"], 0);
    assert!(body.get("state").is_none());

    register(&harness, &session).await;

    // a second tab that still thinks nothing was saved
    let (status, body) = call(
        &harness,
        "PUT",
        "/e2ee/devices/@me/state",
        &session,
        Some(json!({ "state": BLOB, "if_version": 0 })),
        None,
    )
    .await;
    assert_eq!(status, Status::Conflict);
    assert_eq!(body["type"], "E2eeConflict");

    let (status, body) = call(
        &harness,
        "PUT",
        "/e2ee/devices/@me/state",
        &session,
        Some(json!({ "state": "AQID", "if_version": 1 })),
        None,
    )
    .await;
    assert_eq!(status, Status::Ok);
    assert_eq!(body["version"], 2);

    let (_, body) = call(&harness, "GET", "/e2ee/devices/@me/state", &session, None, None).await;
    assert_eq!(body["state"], "AQID");
    assert_eq!(body["version"], 2);

    // not base64
    let (status, _) = call(
        &harness,
        "PUT",
        "/e2ee/devices/@me/state",
        &session,
        Some(json!({ "state": "not base64!", "if_version": 2 })),
        None,
    )
    .await;
    assert_eq!(status, Status::BadRequest);
}

#[rocket::async_test]
async fn key_packages_are_claimed_once_each() {
    let harness = harness().await;
    let (_, alice_session, alice) = harness.new_user().await;
    let (_, bob_session, bob) = harness.new_user().await;
    dm(&harness, &alice, &bob).await;

    let upload = json!({ "key_packages": [BLOB, BLOB] });

    // not a device yet
    let (status, _) =
        call(&harness, "POST", "/e2ee/devices/@me/key_packages", &alice_session, Some(upload.clone()), None).await;
    assert_eq!(status, Status::BadRequest);

    register(&harness, &alice_session).await;
    register(&harness, &bob_session).await;
    let (status, body) =
        call(&harness, "POST", "/e2ee/devices/@me/key_packages", &alice_session, Some(upload), None).await;
    assert_eq!(status, Status::Ok);
    assert_eq!(body["count"], 2);

    let claim = json!({ "users": [alice.id.clone()] });
    for expected in [1, 1, 0] {
        let (status, body) =
            call(&harness, "POST", "/e2ee/key_packages/claim", &bob_session, Some(claim.clone()), None).await;
        assert_eq!(status, Status::Ok);
        let packages = body["key_packages"].as_array().unwrap();
        assert_eq!(packages.len(), expected);
        if expected == 1 {
            assert_eq!(packages[0]["device"], alice_session.id.as_str());
            assert_eq!(packages[0]["user"], alice.id.as_str());
        }
    }

    // nobody can upload past the limit
    let many: Vec<&str> = vec![BLOB; 101];
    let (status, _) = call(
        &harness,
        "POST",
        "/e2ee/devices/@me/key_packages",
        &bob_session,
        Some(json!({ "key_packages": many })),
        None,
    )
    .await;
    assert_eq!(status, Status::BadRequest);
}

#[rocket::async_test]
async fn your_own_session_is_left_out_of_a_claim() {
    let harness = harness().await;
    let (_, session, user) = harness.new_user().await;
    register(&harness, &session).await;
    call(
        &harness,
        "POST",
        "/e2ee/devices/@me/key_packages",
        &session,
        Some(json!({ "key_packages": [BLOB] })),
        None,
    )
    .await;

    let (status, body) = call(
        &harness,
        "POST",
        "/e2ee/key_packages/claim",
        &session,
        Some(json!({ "users": [user.id] })),
        None,
    )
    .await;
    assert_eq!(status, Status::Ok);
    assert!(body["key_packages"].as_array().unwrap().is_empty());

    let (status, _) = call(
        &harness,
        "POST",
        "/e2ee/key_packages/claim",
        &session,
        Some(json!({ "users": ["01NOSUCHUSER0000000000000"] })),
        None,
    )
    .await;
    assert_eq!(status, Status::NotFound);
}

#[rocket::async_test]
async fn one_commit_per_epoch_and_welcomes_reach_their_device() {
    let harness = harness().await;
    let (_, alice_session, alice) = harness.new_user().await;
    let (_, bob_session, bob) = harness.new_user().await;
    let channel = dm(&harness, &alice, &bob).await;
    register(&harness, &alice_session).await;
    register(&harness, &bob_session).await;

    let commit_path = format!("/channels/{channel}/e2ee/commit");
    let first = json!({
        "epoch": 0,
        "commit": BLOB,
        "welcomes": [{ "device": bob_session.id.clone(), "data": BLOB }]
    });
    let (status, _) = call(&harness, "POST", &commit_path, &alice_session, Some(first), None).await;
    assert_eq!(status, Status::NoContent);

    // Bob raced for the same epoch and lost
    let late = json!({ "epoch": 0, "commit": BLOB });
    let (status, body) = call(&harness, "POST", &commit_path, &bob_session, Some(late), None).await;
    assert_eq!(status, Status::Conflict);
    assert_eq!(body["type"], "E2eeConflict");

    // he catches up, then commits the next epoch
    let (status, body) = call(
        &harness,
        "GET",
        &format!("/channels/{channel}/e2ee/commits?from=0"),
        &bob_session,
        None,
        None,
    )
    .await;
    assert_eq!(status, Status::Ok);
    assert_eq!(body["epoch"], 1);
    assert_eq!(body["commits"].as_array().unwrap().len(), 1);
    assert_eq!(body["commits"][0]["device"], alice_session.id.as_str());

    let next = json!({ "epoch": 1, "commit": BLOB });
    let (status, _) = call(&harness, "POST", &commit_path, &bob_session, Some(next), None).await;
    assert_eq!(status, Status::NoContent);

    let (_, body) = call(
        &harness,
        "GET",
        &format!("/channels/{channel}/e2ee/commits?from=1"),
        &alice_session,
        None,
        None,
    )
    .await;
    assert_eq!(body["epoch"], 2);
    assert_eq!(body["commits"].as_array().unwrap().len(), 1);

    // the Welcome is handed out once, to Bob's session only
    let (_, body) = call(&harness, "GET", "/e2ee/welcomes", &alice_session, None, None).await;
    assert!(body.as_array().unwrap().is_empty());
    let (status, body) = call(&harness, "GET", "/e2ee/welcomes", &bob_session, None, None).await;
    assert_eq!(status, Status::Ok);
    assert_eq!(body.as_array().unwrap().len(), 1);
    assert_eq!(body[0]["channel"], channel.as_str());
    let (_, body) = call(&harness, "GET", "/e2ee/welcomes", &bob_session, None, None).await;
    assert!(body.as_array().unwrap().is_empty());
}

#[rocket::async_test]
async fn outsiders_and_server_channels_are_refused() {
    let harness = harness().await;
    let (_, alice_session, alice) = harness.new_user().await;
    let (_, bob_session, bob) = harness.new_user().await;
    let (_, eve_session, eve) = harness.new_user().await;
    let channel = dm(&harness, &alice, &bob).await;
    register(&harness, &alice_session).await;
    register(&harness, &eve_session).await;
    let commit_path = format!("/channels/{channel}/e2ee/commit");

    // someone outside the chat can neither commit nor read its commits
    let (status, _) =
        call(&harness, "POST", &commit_path, &eve_session, Some(json!({ "epoch": 0, "commit": BLOB })), None).await;
    assert_eq!(status, Status::NotFound);
    let (status, _) = call(
        &harness,
        "GET",
        &format!("/channels/{channel}/e2ee/commits"),
        &eve_session,
        None,
        None,
    )
    .await;
    assert_eq!(status, Status::NotFound);

    // nobody can welcome a device of someone outside the chat
    let welcome_eve = json!({
        "epoch": 0,
        "commit": BLOB,
        "welcomes": [{ "device": eve_session.id.clone(), "data": BLOB }]
    });
    let (status, _) = call(&harness, "POST", &commit_path, &alice_session, Some(welcome_eve), None).await;
    assert_eq!(status, Status::BadRequest);

    // a session that is not a device yet cannot commit
    let (status, _) =
        call(&harness, "POST", &commit_path, &bob_session, Some(json!({ "epoch": 0, "commit": BLOB })), None).await;
    assert_eq!(status, Status::BadRequest);

    // server channels are never encrypted (K15a)
    let (_, channels) = harness.new_server(&alice).await;
    let (status, _) = call(
        &harness,
        "POST",
        &format!("/channels/{}/e2ee/commit", channels[0].id()),
        &alice_session,
        Some(json!({ "epoch": 0, "commit": BLOB })),
        None,
    )
    .await;
    assert_eq!(status, Status::BadRequest);
    let _ = eve;
}

#[rocket::async_test]
async fn signing_out_removes_the_device() {
    let harness = harness().await;
    let (account, session, _) = harness.new_user().await;
    register(&harness, &session).await;
    call(
        &harness,
        "POST",
        "/e2ee/devices/@me/key_packages",
        &session,
        Some(json!({ "key_packages": [BLOB] })),
        None,
    )
    .await;

    // a second session of the same account, also a device
    let other = account.create_session(&harness.db, String::new()).await.unwrap();
    register(&harness, &other).await;

    // "sign out everywhere else" keeps only the asking session's device
    account.delete_all_sessions(&harness.db, Some(other.id.clone())).await.unwrap();
    assert!(harness.db.fetch_e2ee_device(&session.id).await.unwrap().is_none());
    assert_eq!(harness.db.count_e2ee_key_packages(&session.id).await.unwrap(), 0);
    assert!(harness.db.fetch_e2ee_device(&other.id).await.unwrap().is_some());

    // signing out removes the last one
    other.clone().delete(&harness.db).await.unwrap();
    assert!(harness.db.fetch_e2ee_device(&other.id).await.unwrap().is_none());
}
