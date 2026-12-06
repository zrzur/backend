//! A reply points at a message of the same channel (or the message a thread
//! was started from): one in another channel would show its author and
//! words, and ping them, where they can't be seen (review 2026-12-06).

use crate::{rocket, util::test::TestHarness};
use revolt_database::Member;
use rocket::http::{ContentType, Header, Status};
use serde_json::{json, Value};

async fn send(harness: &TestHarness, token: &str, channel: &str, body: Value) -> (Status, Value) {
    let response = harness
        .client
        .post(format!("/channels/{channel}/messages"))
        .header(ContentType::JSON)
        .header(Header::new("x-session-token", token.to_string()))
        .body(body.to_string())
        .dispatch()
        .await;
    let status = response.status();
    (status, response.into_json().await.unwrap_or(Value::Null))
}

#[rocket::async_test]
async fn a_reply_stays_in_its_channel() {
    let harness = TestHarness::new().await;
    let (_, owner, owner_user) = harness.new_user().await;
    let (server, channels) = harness.new_server(&owner_user).await;
    let general = channels[0].id().to_string();
    let other = harness.new_channel(&server).await.id().to_string();
    let (_, member, member_user) = harness.new_user().await;
    let server = harness.db.fetch_server(&server.id).await.unwrap();
    Member::create(&harness.db, &server, &member_user, None).await.unwrap();

    let (status, elsewhere) =
        send(&harness, &owner.token, &other, json!({ "content": "elsewhere" })).await;
    assert_eq!(status, Status::Ok, "{elsewhere}");
    let (status, here) = send(&harness, &owner.token, &general, json!({ "content": "here" })).await;
    assert_eq!(status, Status::Ok, "{here}");

    // another channel's message is not found
    let reply = |id: &Value, fail: bool| {
        json!({
            "content": "reply",
            "replies": [{ "id": id, "mention": true, "fail_if_not_exists": fail }],
        })
    };
    let (status, body) = send(&harness, &member.token, &general, reply(&elsewhere["_id"], true)).await;
    assert_eq!(status, Status::NotFound, "{body}");

    // asked not to fail: sent without the reply, and nobody is pinged
    let (status, body) = send(&harness, &member.token, &general, reply(&elsewhere["_id"], false)).await;
    assert_eq!(status, Status::Ok, "{body}");
    assert!(body.get("replies").is_none(), "{body}");
    assert!(body.get("mentions").is_none(), "{body}");

    // the same channel works as before
    let (status, body) = send(&harness, &member.token, &general, reply(&here["_id"], true)).await;
    assert_eq!(status, Status::Ok, "{body}");
    assert_eq!(body["replies"], json!([here["_id"]]));
}
