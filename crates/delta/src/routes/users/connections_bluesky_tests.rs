//! Bluesky handle proof (P7-15). DNS and HTTP answers are set in-process
//! (`ownership_probe::set_test_answer`): no network.

use revolt_models::v0;
use rocket::http::{ContentType, Header, Status};
use serde_json::json;

use crate::util::{ownership_probe::set_test_answer, test::TestHarness};

const PLC: &str = "https://plc.test.invalid";
const APPVIEW: &str = "https://appview.test.invalid";

fn new_did() -> String {
    // 24 characters of base32 (a-z, 2-7), fresh for every test
    let alphabet: Vec<char> = "abcdefghijklmnopqrstuvwxyz234567".chars().collect();
    let id: String = (0..24).map(|_| alphabet[rand::random::<usize>() % 32]).collect();
    format!("did:plc:{id}")
}

fn new_handle() -> String {
    format!("p{}.example.test", nanoid::nanoid!(8, &"abcdefghijklmnopqrstuvwxyz0123456789".chars().collect::<Vec<_>>()))
}

/// The handle points to the DID and the DID names the handle back
fn publish_identity(handle: &str, did: &str) {
    set_test_answer(&format!("dns:_atproto.{handle}"), vec![format!("did={did}")]);
    set_test_answer(
        &format!("json:{PLC}/{did}"),
        vec![json!({ "id": did, "alsoKnownAs": [format!("at://{handle}")] }).to_string()],
    );
}

async fn post(h: &TestHarness, token: &str, path: &str, handle: &str) -> (Status, String) {
    let response = h
        .client
        .post(format!("/users/@me/connections/bluesky/{path}"))
        .header(ContentType::JSON)
        .header(Header::new("x-session-token", token.to_string()))
        .body(json!({ "handle": handle }).to_string())
        .dispatch()
        .await;
    (response.status(), response.into_string().await.unwrap_or_default())
}

#[rocket::async_test]
async fn a_dns_record_proves_the_handle() {
    let h = TestHarness::new().await;
    let (_, session, user) = h.new_user().await;
    let (handle, did) = (new_handle(), new_did());

    let (status, body) = post(&h, &session.token, "start", &format!("@{}", handle.to_uppercase())).await;
    assert_eq!(status, Status::Ok, "{body}");
    let challenge: v0::BlueskyChallenge = serde_json::from_str(&body).unwrap();
    assert_eq!(challenge.handle, handle);
    assert_eq!(challenge.dns_name, format!("_zrzur.{handle}"));
    assert_eq!(challenge.code, format!("zrzur-verify={}", user.id));

    // the handle does not resolve yet
    assert_eq!(post(&h, &session.token, "finish", &handle).await.0, Status::BadRequest);
    publish_identity(&handle, &did);
    // resolves, but no code anywhere
    assert_eq!(post(&h, &session.token, "finish", &handle).await.0, Status::BadRequest);

    set_test_answer(&format!("dns:_zrzur.{handle}"), vec![challenge.code.clone()]);
    set_test_answer(
        &format!("json:{APPVIEW}/xrpc/app.bsky.actor.getProfile?actor={did}"),
        vec![json!({ "displayName": "Maher", "avatar": "https://cdn.bsky.app/img/avatar/x.jpg" }).to_string()],
    );
    let (status, body) = post(&h, &session.token, "finish", &handle).await;
    assert_eq!(status, Status::Ok, "{body}");
    let account: v0::ServiceAccount = serde_json::from_str(&body).unwrap();
    assert_eq!(account.service, "bluesky");
    assert_eq!(account.display_name, "Maher");
    assert_eq!(account.profile_url, format!("https://bsky.app/profile/{handle}"));
    assert!(!account.shown);
    let stored = h.db.fetch_linked_account(&user.id, "bluesky").await.unwrap().unwrap();
    assert_eq!(stored.external_id, did);

    // someone else cannot take the same identity, even with their own code up
    let (_, other_session, other) = h.new_user().await;
    set_test_answer(&format!("dns:_zrzur.{handle}"), vec![format!("zrzur-verify={}", other.id)]);
    assert_eq!(post(&h, &other_session.token, "finish", &handle).await.0, Status::Conflict);

    // disconnect
    let response = h.client.delete("/users/@me/connections/bluesky")
        .header(Header::new("x-session-token", session.token.clone()))
        .dispatch().await;
    assert_eq!(response.status(), Status::NoContent);
    assert!(h.db.fetch_linked_account(&user.id, "bluesky").await.unwrap().is_none());
}

#[rocket::async_test]
async fn a_borrowed_handle_or_a_code_in_the_profile() {
    let h = TestHarness::new().await;
    let (_, session, user) = h.new_user().await;
    let (handle, did) = (new_handle(), new_did());

    // the handle points to a DID that does not name it back
    set_test_answer(&format!("dns:_atproto.{handle}"), vec![format!("did={did}")]);
    set_test_answer(
        &format!("json:{PLC}/{did}"),
        vec![json!({ "alsoKnownAs": ["at://someone.else.test"] }).to_string()],
    );
    set_test_answer(&format!("dns:_zrzur.{handle}"), vec![format!("zrzur-verify={}", user.id)]);
    assert_eq!(post(&h, &session.token, "finish", &handle).await.0, Status::BadRequest);

    // a hosted handle (no DNS of their own): the code in the profile text
    let (handle, did) = (new_handle(), new_did());
    set_test_answer(&format!("web:{handle}/.well-known/atproto-did"), vec![did.clone()]);
    set_test_answer(
        &format!("json:{PLC}/{did}"),
        vec![json!({ "alsoKnownAs": [format!("at://{handle}")] }).to_string()],
    );
    set_test_answer(
        &format!("json:{APPVIEW}/xrpc/app.bsky.actor.getProfile?actor={did}"),
        vec![json!({ "description": format!("hello zrzur-verify={} bye", user.id) }).to_string()],
    );
    let (status, body) = post(&h, &session.token, "finish", &handle).await;
    assert_eq!(status, Status::Ok, "{body}");
    let account: v0::ServiceAccount = serde_json::from_str(&body).unwrap();
    // no display name at Bluesky: the handle
    assert_eq!(account.display_name, handle);

    // not a domain name
    for bad in ["localhost", "10.0.0.1", "a_b.test"] {
        assert_eq!(post(&h, &session.token, "start", bad).await.0, Status::BadRequest, "{bad}");
    }
}
