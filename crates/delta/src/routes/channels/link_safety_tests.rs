//! Zrzur Shield: messages with links to known scam and phishing sites are
//! refused everywhere (`features.link_safety`). 101nitro.com is on the
//! built-in list; the tests add their own domains to the downloaded set.

use crate::{rocket, util::test::TestHarness};
use redis_kiss::{get_connection, redis};
use revolt_database::{
    util::link_safety::DOMAINS_KEY, Channel, Member, RelationshipStatus, Session,
};
use rocket::http::{ContentType, Header, Status};
use serde_json::{json, Value};

async fn send(harness: &TestHarness, session: &Session, channel: &str, body: Value) -> (Status, Value) {
    let response = harness
        .client
        .post(format!("/channels/{channel}/messages"))
        .header(ContentType::JSON)
        .header(Header::new("x-session-token", session.token.clone()))
        .body(body.to_string())
        .dispatch()
        .await;
    let status = response.status();
    let text = response.into_string().await.unwrap_or_default();
    (status, serde_json::from_str(&text).unwrap_or(Value::Null))
}

fn refused(reply: &(Status, Value)) -> bool {
    if reply.0 == Status::Ok {
        return false;
    }
    assert_eq!(reply.0, Status::BadRequest, "{}", reply.1);
    assert_eq!(reply.1["type"], json!("BlockedLink"), "{}", reply.1);
    true
}

#[rocket::async_test]
async fn a_known_scam_link_is_refused_in_servers_and_direct_messages() {
    let harness = TestHarness::new().await;
    let (_, owner, mut owner_user) = harness.new_user().await;
    let (server, channels) = harness.new_server(&owner_user).await;
    let general = channels[0].id().to_string();
    let (_, member, mut member_user) = harness.new_user().await;
    Member::create(&harness.db, &server, &member_user, None).await.unwrap();

    for content in [
        "free nitro https://101nitro.com/claim",
        "https://login.101nitro.com",
        "HTTPS://101NITRO.COM",
    ] {
        let reply = send(&harness, &member, &general, json!({ "content": content })).await;
        assert!(refused(&reply), "{content}");
        assert_eq!(reply.1["domain"].as_str().map(|d| d.ends_with("101nitro.com")), Some(true));
    }
    // the owner too, and in an embed or a poll
    assert!(refused(&send(&harness, &owner, &general, json!({ "content": "https://101nitro.com" })).await));
    assert!(refused(
        &send(&harness, &owner, &general, json!({ "embeds": [{ "url": "https://101nitro.com" }] })).await
    ));

    // zrzur's own sites, the allow list and everyday links pass
    for content in [
        "https://zrzur.com/download",
        "https://app.zrzur.cc/invite/x",
        "https://discord.com/blog",
        "https://101nitro.com.zrzur.com/",
        "see https://example.com/101nitro.com",
        "101nitro is not a link",
    ] {
        let reply = send(&harness, &member, &general, json!({ "content": content })).await;
        assert!(!refused(&reply), "{content}");
    }

    // a direct message between friends
    #[allow(clippy::disallowed_methods)]
    member_user
        .apply_relationship(
            &harness.db,
            &mut owner_user,
            RelationshipStatus::Friend,
            RelationshipStatus::Friend,
        )
        .await
        .unwrap();
    let dm = Channel::DirectMessage {
        id: ulid::Ulid::new().to_string(),
        active: true,
        recipients: vec![member_user.id.clone(), owner_user.id.clone()],
        last_message_id: None,
        started_by: vec![],
        stopped_by: vec![],
        request_for: None,
        request_spam: false,
    };
    harness.db.insert_channel(&dm).await.unwrap();
    assert!(refused(&send(&harness, &member, dm.id(), json!({ "content": "https://101nitro.com" })).await));
    assert!(!refused(&send(&harness, &member, dm.id(), json!({ "content": "https://zrzur.com" })).await));
}

#[rocket::async_test]
async fn the_downloaded_list_is_checked_and_edits_too() {
    let harness = TestHarness::new().await;
    let (_, owner, owner_user) = harness.new_user().await;
    let (_, channels) = harness.new_server(&owner_user).await;
    let general = channels[0].id().to_string();

    // what crond would have downloaded
    let listed = format!("scam-{}.example", ulid::Ulid::new().to_string().to_lowercase());
    let mut conn = get_connection().await.unwrap().into_inner();
    redis::cmd("SADD")
        .arg(DOMAINS_KEY)
        .arg(&listed)
        .query_async::<_, ()>(&mut conn)
        .await
        .unwrap();

    let link = format!("https://www.{listed}/login");
    assert!(refused(&send(&harness, &owner, &general, json!({ "content": link })).await));

    let (status, message) = send(&harness, &owner, &general, json!({ "content": "hello" })).await;
    assert_eq!(status, Status::Ok, "{message}");
    let response = harness
        .client
        .patch(format!("/channels/{general}/messages/{}", message["_id"].as_str().unwrap()))
        .header(ContentType::JSON)
        .header(Header::new("x-session-token", owner.token.clone()))
        .body(json!({ "content": format!("now see https://{listed}") }).to_string())
        .dispatch()
        .await;
    assert_eq!(response.status(), Status::BadRequest);
    let body = response.into_string().await.unwrap_or_default();
    assert!(body.contains("BlockedLink"), "{body}");

    redis::cmd("SREM")
        .arg(DOMAINS_KEY)
        .arg(&listed)
        .query_async::<_, ()>(&mut conn)
        .await
        .unwrap();
    assert!(!refused(&send(&harness, &owner, &general, json!({ "content": link })).await));
}

/// Every link an embed shows is checked, not only its title link
#[rocket::async_test]
async fn a_known_scam_link_is_refused_in_any_part_of_an_embed() {
    let harness = TestHarness::new().await;
    let (_, owner, owner_user) = harness.new_user().await;
    let (_, channels) = harness.new_server(&owner_user).await;
    let general = channels[0].id().to_string();

    for embed in [
        json!({ "title": "t", "author": { "name": "x", "url": "https://101nitro.com" } }),
        json!({ "title": "t", "author": { "name": "x", "icon_url": "https://101nitro.com/a.png" } }),
        json!({ "title": "t", "fields": [{ "name": "n", "value": "[go](https://101nitro.com)" }] }),
        json!({ "title": "t", "footer": { "text": "https://101nitro.com" } }),
        json!({ "title": "t", "image_url": "https://101nitro.com/a.png" }),
    ] {
        let reply = send(&harness, &owner, &general, json!({ "embeds": [embed.clone()] })).await;
        assert!(refused(&reply), "{embed}");
    }

    // a clean embed with the same parts passes
    let reply = send(
        &harness,
        &owner,
        &general,
        json!({ "embeds": [{ "title": "t", "author": { "name": "x", "url": "https://zrzur.com" },
            "fields": [{ "name": "n", "value": "v" }], "footer": { "text": "f" } }] }),
    )
    .await;
    assert!(!refused(&reply), "{}", reply.1);
}
