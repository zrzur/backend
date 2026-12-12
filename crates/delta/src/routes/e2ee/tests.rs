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
        "PATCH" => client.patch(path.to_string()),
        "DELETE" => client.delete(path.to_string()),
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

/// A private group of the two, owned by `a`
async fn group(harness: &TestHarness, a: &User, b: &User) -> String {
    let group = Channel::Group {
        id: ulid::Ulid::new().to_string(),
        name: "Trip".to_string(),
        owner: a.id.clone(),
        description: None,
        recipients: vec![a.id.clone(), b.id.clone()],
        icon: None,
        last_message_id: None,
        permissions: None,
        nsfw: false,
    };
    harness.db.insert_channel(&group).await.unwrap();
    group.id().to_string()
}

async fn dm(harness: &TestHarness, a: &User, b: &User) -> String {
    Channel::create_dm_with_request(&harness.db, a, b, None)
        .await
        .unwrap()
        .id()
        .to_string()
}

#[rocket::async_test]
async fn the_bundle_is_saved_and_changed_only_with_a_ticket() {
    let harness = harness().await;
    let (account, session, _) = harness.new_user().await;

    let (status, _) = call(&harness, "GET", "/e2ee/bundle", &session, None, None).await;
    assert_eq!(status, Status::NotFound);

    let wraps = json!({ "wraps": [
        { "kind": "passkey", "credential_id": "cred-1", "data": BLOB },
        { "kind": "recovery", "data": BLOB }
    ] });
    // the first wraps too: a stolen session alone can't set them
    let (status, _) = call(&harness, "PUT", "/e2ee/bundle", &session, Some(wraps.clone()), None).await;
    assert_ne!(status, Status::NoContent);
    let (status, _) = call(&harness, "GET", "/e2ee/bundle", &session, None, None).await;
    assert_eq!(status, Status::NotFound);

    let first = MFATicket::new(account.id.clone(), true);
    first.save(&harness.db).await.unwrap();
    let (status, _) = call(&harness, "PUT", "/e2ee/bundle", &session, Some(wraps.clone()), Some(&first.token)).await;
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
async fn a_block_ends_claims_and_one_person_takes_only_so_many() {
    let harness = harness().await;
    let (_, alice_session, alice) = harness.new_user().await;
    let (_, bob_session, bob) = harness.new_user().await;
    let (_, carol_session, carol) = harness.new_user().await;
    dm(&harness, &alice, &bob).await;
    dm(&harness, &alice, &carol).await;
    for session in [&alice_session, &bob_session, &carol_session] {
        register(&harness, session).await;
    }
    let many: Vec<&str> = vec![BLOB; 30];
    let (status, _) = call(
        &harness,
        "POST",
        "/e2ee/devices/@me/key_packages",
        &alice_session,
        Some(json!({ "key_packages": many })),
        None,
    )
    .await;
    assert_eq!(status, Status::Ok);

    // Bob takes 20 in an hour; after that Alice's device is left out
    let claim = json!({ "users": [alice.id.clone()] });
    for round in 0..21 {
        let (status, body) =
            call(&harness, "POST", "/e2ee/key_packages/claim", &bob_session, Some(claim.clone()), None).await;
        assert_eq!(status, Status::Ok);
        let expected = if round < 20 { 1 } else { 0 };
        assert_eq!(body["key_packages"].as_array().unwrap().len(), expected, "round {round}");
        assert_eq!(body["devices"].as_array().unwrap().len(), 1);
    }
    // someone else still gets one of what is left
    let (_, body) = call(&harness, "POST", "/e2ee/key_packages/claim", &carol_session, Some(claim.clone()), None).await;
    assert_eq!(body["key_packages"].as_array().unwrap().len(), 1);

    // a block ends it, though they still share a chat
    let (status, _) = call(&harness, "PUT", &format!("/users/{}/block", carol.id), &alice_session, None, None).await;
    assert_eq!(status, Status::Ok);
    let (status, _) = call(&harness, "POST", "/e2ee/key_packages/claim", &carol_session, Some(claim), None).await;
    assert_eq!(status, Status::NotFound);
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

    // Bob raced for the same epoch and lost; the Welcome he sent with it is
    // not left behind (Welcomes are stored before the commit is accepted)
    let late = json!({
        "epoch": 0,
        "commit": BLOB,
        "welcomes": [{ "device": alice_session.id.clone(), "data": BLOB }]
    });
    let (status, body) = call(&harness, "POST", &commit_path, &bob_session, Some(late), None).await;
    assert_eq!(status, Status::Conflict);
    assert_eq!(body["type"], "E2eeConflict");
    let (status, body) = call(&harness, "GET", "/e2ee/welcomes", &alice_session, None, None).await;
    assert_eq!(status, Status::Ok);
    assert!(body.as_array().unwrap().is_empty(), "{body}");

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

    // the Welcome waits for Bob's session only, until he acknowledges it
    let (_, body) = call(&harness, "GET", "/e2ee/welcomes", &alice_session, None, None).await;
    assert!(body.as_array().unwrap().is_empty());
    let (status, body) = call(&harness, "GET", "/e2ee/welcomes", &bob_session, None, None).await;
    assert_eq!(status, Status::Ok);
    assert_eq!(body.as_array().unwrap().len(), 1);
    assert_eq!(body[0]["channel"], channel.as_str());
    let welcome = body[0]["id"].as_str().unwrap().to_string();
    let (_, body) = call(&harness, "GET", "/e2ee/welcomes", &bob_session, None, None).await;
    assert_eq!(body.as_array().unwrap().len(), 1, "a tab that closed before joining finds it again");
    let path = format!("/e2ee/welcomes/{welcome}");
    let (status, _) = call(&harness, "DELETE", &path, &alice_session, None, None).await;
    assert_eq!(status, Status::NotFound, "only its device acknowledges a Welcome");
    let (status, _) = call(&harness, "DELETE", &path, &bob_session, None, None).await;
    assert_eq!(status, Status::NoContent);
    let (_, body) = call(&harness, "GET", "/e2ee/welcomes", &bob_session, None, None).await;
    assert!(body.as_array().unwrap().is_empty());
}

#[rocket::async_test]
async fn the_latest_group_info_lets_a_new_session_join() {
    let harness = harness().await;
    let (_, alice_session, alice) = harness.new_user().await;
    let (_, bob_session, bob) = harness.new_user().await;
    let (_, eve_session, _) = harness.new_user().await;
    let channel = dm(&harness, &alice, &bob).await;
    register(&harness, &alice_session).await;
    let info_path = format!("/channels/{channel}/e2ee/group_info");

    let (status, body) = call(&harness, "GET", &info_path, &bob_session, None, None).await;
    assert_eq!(status, Status::Ok);
    assert_eq!(body["epoch"], 0);
    assert!(body.get("group_info").is_none());

    let commit_path = format!("/channels/{channel}/e2ee/commit");
    let first = json!({ "epoch": 0, "commit": BLOB, "group_info": "AQID" });
    let (status, _) = call(&harness, "POST", &commit_path, &alice_session, Some(first), None).await;
    assert_eq!(status, Status::NoContent);
    // a commit without one keeps the last
    register(&harness, &bob_session).await;
    let (status, _) =
        call(&harness, "POST", &commit_path, &bob_session, Some(json!({ "epoch": 1, "commit": BLOB })), None).await;
    assert_eq!(status, Status::NoContent);

    let (_, body) = call(&harness, "GET", &info_path, &bob_session, None, None).await;
    assert_eq!(body["epoch"], 2);
    assert_eq!(body["group_info"], "AQID");
    let (status, _) = call(&harness, "GET", &info_path, &eve_session, None, None).await;
    assert_eq!(status, Status::NotFound);
}

#[rocket::async_test]
async fn a_claim_skips_devices_the_chat_has_and_lists_every_device() {
    let harness = harness().await;
    let (_, alice_session, alice) = harness.new_user().await;
    let (bob_account, bob_session, bob) = harness.new_user().await;
    dm(&harness, &alice, &bob).await;
    let bob_tab = bob_account.create_session(&harness.db, String::new()).await.unwrap();
    for session in [&alice_session, &bob_session, &bob_tab] {
        register(&harness, session).await;
        call(
            &harness,
            "POST",
            "/e2ee/devices/@me/key_packages",
            session,
            Some(json!({ "key_packages": [BLOB, BLOB] })),
            None,
        )
        .await;
    }

    let claim = json!({ "users": [bob.id.clone()], "have": [bob_session.id.clone()] });
    let (status, body) = call(&harness, "POST", "/e2ee/key_packages/claim", &alice_session, Some(claim), None).await;
    assert_eq!(status, Status::Ok);
    let packages = body["key_packages"].as_array().unwrap();
    assert_eq!(packages.len(), 1);
    assert_eq!(packages[0]["device"], bob_tab.id.as_str());
    let mut devices: Vec<&str> = body["devices"]
        .as_array()
        .unwrap()
        .iter()
        .map(|device| device["device"].as_str().unwrap())
        .collect();
    devices.sort();
    let mut expected = vec![bob_session.id.as_str(), bob_tab.id.as_str()];
    expected.sort();
    assert_eq!(devices, expected);
    // the skipped device kept its KeyPackages
    assert_eq!(harness.db.count_e2ee_key_packages(&bob_session.id).await.unwrap(), 2);

    // a dry run lists the devices and claims nothing
    let dry = json!({ "users": [bob.id.clone()], "dry_run": true });
    let (_, body) = call(&harness, "POST", "/e2ee/key_packages/claim", &alice_session, Some(dry), None).await;
    assert!(body["key_packages"].as_array().unwrap().is_empty());
    assert_eq!(body["devices"].as_array().unwrap().len(), 2);
    assert_eq!(harness.db.count_e2ee_key_packages(&bob_tab.id).await.unwrap(), 1);
}

#[rocket::async_test]
async fn encrypted_messages_their_archive_edits_and_deletes() {
    let harness = harness().await;
    let (_, alice_session, alice) = harness.new_user().await;
    let (_, bob_session, bob) = harness.new_user().await;
    let (_, eve_session, _) = harness.new_user().await;
    let channel = group(&harness, &alice, &bob).await;
    register(&harness, &alice_session).await;
    let messages = format!("/channels/{channel}/messages");

    // before the chat is encrypted, readable text still goes
    let (status, _) = call(&harness, "POST", &messages, &alice_session, Some(json!({ "content": "hi" })), None).await;
    assert_eq!(status, Status::Ok);

    let (status, _) = call(
        &harness,
        "POST",
        &format!("/channels/{channel}/e2ee/commit"),
        &alice_session,
        Some(json!({ "epoch": 0, "commit": BLOB })),
        None,
    )
    .await;
    assert_eq!(status, Status::NoContent);

    // now it is refused, so nobody sends readable text by mistake
    let (status, body) =
        call(&harness, "POST", &messages, &alice_session, Some(json!({ "content": "oops" })), None).await;
    assert_eq!(status, Status::BadRequest);
    assert_eq!(body["type"], "E2eeRequired");

    // nor is readable text stored to be sent later
    let later = json!({ "channel": channel.clone(), "content": "later", "send_at": revolt_database::now_ms() + 3_600_000 });
    let (status, body) =
        call(&harness, "POST", "/users/@me/scheduled_messages", &alice_session, Some(later), None).await;
    assert_eq!(status, Status::BadRequest, "{body}");
    assert_eq!(body["type"], "E2eeRequired");

    let sealed = json!({ "e2ee": { "epoch": 1, "device": alice_session.id.clone(), "data": BLOB } });
    let (status, body) = call(&harness, "POST", &messages, &alice_session, Some(sealed), None).await;
    assert_eq!(status, Status::Ok);
    let message = body["_id"].as_str().unwrap().to_string();
    assert!(body.get("content").is_none());
    assert_eq!(body["e2ee"]["data"], BLOB);

    // the archive: the sender keeps what she wrote, nobody outside can
    let entry = json!({ "entries": [{ "message": message.clone(), "data": "AQID" }] });
    let (status, _) = call(&harness, "PUT", "/e2ee/archive", &alice_session, Some(entry.clone()), None).await;
    assert_eq!(status, Status::NoContent);
    let (status, _) = call(&harness, "PUT", "/e2ee/archive", &eve_session, Some(entry), None).await;
    assert_eq!(status, Status::NotFound);
    let fetch = json!({ "messages": [message.clone(), "01NOSUCHMESSAGE0000000000"] });
    let (_, body) = call(&harness, "POST", "/e2ee/archive/fetch", &alice_session, Some(fetch.clone()), None).await;
    assert_eq!(body["entries"].as_array().unwrap().len(), 1);
    assert_eq!(body["entries"][0]["data"], "AQID");
    let (_, body) = call(&harness, "POST", "/e2ee/archive/fetch", &bob_session, Some(fetch.clone()), None).await;
    assert!(body["entries"].as_array().unwrap().is_empty(), "each person has their own archive");

    // an edit replaces the ciphertext and drops the stale archived text
    let path = format!("{messages}/{message}");
    let (status, _) = call(&harness, "PATCH", &path, &alice_session, Some(json!({ "content": "plain" })), None).await;
    assert_eq!(status, Status::Forbidden, "an encrypted message never turns readable");
    let edit = json!({ "e2ee": { "epoch": 1, "device": alice_session.id.clone(), "data": "AQID" } });
    let (status, body) = call(&harness, "PATCH", &path, &alice_session, Some(edit), None).await;
    assert_eq!(status, Status::Ok);
    assert_eq!(body["e2ee"]["data"], "AQID");
    let (_, body) = call(&harness, "POST", "/e2ee/archive/fetch", &alice_session, Some(fetch.clone()), None).await;
    assert!(body["entries"].as_array().unwrap().is_empty());

    // deleting the message deletes it from every archive
    let entry = json!({ "entries": [{ "message": message.clone(), "data": "AQID" }] });
    call(&harness, "PUT", "/e2ee/archive", &alice_session, Some(entry), None).await;
    let (status, _) = call(&harness, "DELETE", &path, &alice_session, None, None).await;
    assert_eq!(status, Status::NoContent);
    assert!(harness
        .db
        .fetch_e2ee_archive(&alice.id, std::slice::from_ref(&message))
        .await
        .unwrap()
        .is_empty());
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

#[rocket::async_test]
async fn a_session_can_drop_its_device_and_start_again() {
    let harness = harness().await;
    let (_, session, _) = harness.new_user().await;
    let (_, other_session, _) = harness.new_user().await;
    register(&harness, &session).await;
    register(&harness, &other_session).await;
    call(
        &harness,
        "POST",
        "/e2ee/devices/@me/key_packages",
        &session,
        Some(json!({ "key_packages": [BLOB, BLOB] })),
        None,
    )
    .await;

    let (status, _) = call(&harness, "DELETE", "/e2ee/devices/@me", &session, None, None).await;
    assert_eq!(status, Status::NoContent);
    assert!(harness.db.fetch_e2ee_device(&session.id).await.unwrap().is_none());
    assert_eq!(harness.db.count_e2ee_key_packages(&session.id).await.unwrap(), 0);
    // only its own device goes
    assert!(harness.db.fetch_e2ee_device(&other_session.id).await.unwrap().is_some());

    // the session is a new device with its next first save
    register(&harness, &session).await;
}

/// A device id the device chose, as new apps send it
const ALICE_DEVICE: &str = "D0123456789ABCDEFGHJKMNPQRS";

#[rocket::async_test]
async fn a_chosen_device_id_hides_the_session_and_the_last_resort_stays() {
    let harness = harness().await;
    let (account, alice_session, alice) = harness.new_user().await;
    let (_, bob_session, bob) = harness.new_user().await;
    dm(&harness, &alice, &bob).await;
    register(&harness, &bob_session).await;

    // an id that is not one a device may choose is refused
    for wrong in ["D012", "X0123456789ABCDEFGHJKMNPQRS", "D0123456789ABCDEFGHJKMNPQRI", alice_session.id.as_str()] {
        let (status, _) = call(
            &harness,
            "PUT",
            "/e2ee/devices/@me/state",
            &alice_session,
            Some(json!({ "state": BLOB, "if_version": 0, "device": wrong })),
            None,
        )
        .await;
        assert_eq!(status, Status::BadRequest, "{wrong}");
    }

    let (status, body) = call(
        &harness,
        "PUT",
        "/e2ee/devices/@me/state",
        &alice_session,
        Some(json!({ "state": BLOB, "if_version": 0, "device": ALICE_DEVICE })),
        None,
    )
    .await;
    assert_eq!(status, Status::Ok);
    assert_eq!(body["device"], ALICE_DEVICE);
    let (_, body) = call(&harness, "GET", "/e2ee/devices/@me/state", &alice_session, None, None).await;
    assert_eq!(body["device"], ALICE_DEVICE);
    assert_eq!(body["version"], 1);

    // a later save keeps the id, whatever it names
    let (status, body) = call(
        &harness,
        "PUT",
        "/e2ee/devices/@me/state",
        &alice_session,
        Some(json!({ "state": BLOB, "if_version": 1, "device": "D9999999999999999999999999" })),
        None,
    )
    .await;
    assert_eq!(status, Status::Ok);
    assert_eq!(body["device"], ALICE_DEVICE);

    // nobody else can take the id
    let (_, carol_session, _) = harness.new_user().await;
    let (status, _) = call(
        &harness,
        "PUT",
        "/e2ee/devices/@me/state",
        &carol_session,
        Some(json!({ "state": BLOB, "if_version": 0, "device": ALICE_DEVICE })),
        None,
    )
    .await;
    assert_eq!(status, Status::Conflict);

    // one regular KeyPackage and a last-resort one
    let (status, body) = call(
        &harness,
        "POST",
        "/e2ee/devices/@me/key_packages",
        &alice_session,
        Some(json!({ "key_packages": [BLOB], "last_resort": "AQEBAQ==" })),
        None,
    )
    .await;
    assert_eq!(status, Status::Ok);
    assert_eq!(body["count"], 1);
    assert_eq!(body["last_resort"], true);

    // the regular one first, then the last-resort one, again and again
    let claim = json!({ "users": [alice.id.clone()] });
    for expected in [BLOB, "AQEBAQ==", "AQEBAQ=="] {
        let (status, body) =
            call(&harness, "POST", "/e2ee/key_packages/claim", &bob_session, Some(claim.clone()), None).await;
        assert_eq!(status, Status::Ok);
        let packages = body["key_packages"].as_array().unwrap();
        assert_eq!(packages.len(), 1);
        assert_eq!(packages[0]["data"], expected);
        // others see the chosen id, never the session id
        assert_eq!(packages[0]["device"], ALICE_DEVICE);
        assert_eq!(body["devices"][0]["device"], ALICE_DEVICE);
        assert!(!body.to_string().contains(alice_session.id.as_str()));
    }

    // a new last-resort one replaces the one before; only it counts as one
    let (_, body) = call(
        &harness,
        "POST",
        "/e2ee/devices/@me/key_packages",
        &alice_session,
        Some(json!({ "last_resort": "AgICAg==" })),
        None,
    )
    .await;
    assert_eq!(body["count"], 0);
    let (_, body) = call(&harness, "POST", "/e2ee/key_packages/claim", &bob_session, Some(claim), None).await;
    assert_eq!(body["key_packages"][0]["data"], "AgICAg==");

    // Alice's own session is still left out of her claims
    let (_, body) = call(
        &harness,
        "POST",
        "/e2ee/key_packages/claim",
        &alice_session,
        Some(json!({ "users": [alice.id.clone()] })),
        None,
    )
    .await;
    assert!(body["key_packages"].as_array().unwrap().is_empty());

    // a commit names the chosen id; a message may name it (or, from older
    // apps, the session) as its sender, but no one else's device
    let channel = group(&harness, &alice, &bob).await;
    let (status, _) = call(
        &harness,
        "POST",
        &format!("/channels/{channel}/e2ee/commit"),
        &alice_session,
        Some(json!({ "epoch": 0, "commit": BLOB })),
        None,
    )
    .await;
    assert_eq!(status, Status::NoContent);
    let (_, body) = call(&harness, "GET", &format!("/channels/{channel}/e2ee/commits?from=0"), &bob_session, None, None).await;
    assert_eq!(body["commits"][0]["device"], ALICE_DEVICE);
    let bobs = harness.db.fetch_e2ee_device(&bob_session.id).await.unwrap().unwrap().id;
    for (device, ok) in [(ALICE_DEVICE, true), (alice_session.id.as_str(), true), (bobs.as_str(), false)] {
        let (status, _) = call(
            &harness,
            "POST",
            &format!("/channels/{channel}/messages"),
            &alice_session,
            Some(json!({ "e2ee": { "epoch": 1, "device": device, "data": BLOB } })),
            None,
        )
        .await;
        assert_eq!(status == Status::Ok, ok, "{device}: {status}");
    }

    // signing out removes the device, found by its session
    let other = account.create_session(&harness.db, String::new()).await.unwrap();
    account.delete_all_sessions(&harness.db, Some(other.id.clone())).await.unwrap();
    assert!(harness.db.fetch_e2ee_device(ALICE_DEVICE).await.unwrap().is_none());
    assert!(!harness.db.has_e2ee_last_resort(ALICE_DEVICE).await.unwrap());
}
