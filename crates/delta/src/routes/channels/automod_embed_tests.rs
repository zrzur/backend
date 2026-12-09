//! AutoMod reads what the embeds of a member's message say, as it does for
//! the text and for webhooks.

use crate::{rocket, util::test::TestHarness};
use revolt_database::{Member, PartialServer, Server, Session};
use revolt_models::v0;
use rocket::http::{ContentType, Header, Status};
use serde_json::{json, Value};

struct Setup {
    harness: TestHarness,
    channel: String,
    session: Session,
}

async fn setup() -> Setup {
    let harness = TestHarness::new().await;
    let (_, _, owner) = harness.new_user().await;
    let (_, session, member) = harness.new_user().await;
    let (server, channels) = harness.new_server(&owner).await;
    Member::create(&harness.db, &server, &member, None).await.unwrap();
    let rule: v0::AutoModRule = serde_json::from_value(json!({
        "id": "rule",
        "name": "House rules",
        "enabled": true,
        "trigger": { "type": "Keywords", "words": ["forbidden"] },
        "actions": { "block": true },
    }))
    .unwrap();
    let mut server: Server = harness.db.fetch_server(&server.id).await.unwrap();
    server
        .update(
            &harness.db,
            PartialServer {
                automod: Some(vec![rule]),
                ..Default::default()
            },
            vec![],
        )
        .await
        .unwrap();
    Setup {
        channel: channels[0].id().to_string(),
        harness,
        session,
    }
}

impl Setup {
    async fn send(&self, body: Value) -> (Status, String) {
        let response = self
            .harness
            .client
            .post(format!("/channels/{}/messages", self.channel))
            .header(ContentType::JSON)
            .header(Header::new("x-session-token", self.session.token.clone()))
            .body(body.to_string())
            .dispatch()
            .await;
        let status = response.status();
        (status, response.into_string().await.unwrap_or_default())
    }

    async fn edit(&self, message: &str, body: Value) -> (Status, String) {
        let response = self
            .harness
            .client
            .patch(format!("/channels/{}/messages/{}", self.channel, message))
            .header(ContentType::JSON)
            .header(Header::new("x-session-token", self.session.token.clone()))
            .body(body.to_string())
            .dispatch()
            .await;
        let status = response.status();
        (status, response.into_string().await.unwrap_or_default())
    }
}

fn embeds() -> Vec<Value> {
    vec![
        json!([{ "description": "this is forbidden" }]),
        json!([{ "title": "forbidden" }]),
        json!([{ "description": "fine", "fields": [{ "name": "a", "value": "forbidden" }] }]),
        json!([{ "description": "fine", "footer": { "text": "forbidden" } }]),
        json!([{ "description": "fine", "author": { "name": "forbidden" } }]),
    ]
}

#[rocket::async_test]
async fn a_banned_word_in_an_embed_is_blocked_on_send() {
    let setup = setup().await;
    let (status, body) = setup.send(json!({ "content": "forbidden" })).await;
    assert_eq!(status, Status::Forbidden, "control: {body}");

    for embed in embeds() {
        let (status, body) = setup.send(json!({ "content": "ok", "embeds": embed })).await;
        assert_eq!(status, Status::Forbidden, "{embed}: {body}");
        assert!(body.contains("AutoModBlocked"), "{embed}: {body}");
    }

    let (status, body) = setup
        .send(json!({ "content": "ok", "embeds": [{ "description": "a fine embed" }] }))
        .await;
    assert_eq!(status, Status::Ok, "{body}");
}

#[rocket::async_test]
async fn a_banned_word_in_an_embed_is_blocked_on_edit() {
    let setup = setup().await;
    let (status, body) = setup.send(json!({ "content": "hello" })).await;
    assert_eq!(status, Status::Ok, "{body}");
    let message: v0::Message = serde_json::from_str(&body).unwrap();

    for embed in embeds() {
        // with new text, and with the embed alone
        for edit in [json!({ "content": "still ok", "embeds": embed }), json!({ "embeds": embed })] {
            let (status, body) = setup.edit(&message.id, edit.clone()).await;
            assert_eq!(status, Status::Forbidden, "{edit}: {body}");
        }
    }

    let (status, body) = setup
        .edit(&message.id, json!({ "embeds": [{ "description": "a fine embed" }] }))
        .await;
    assert_eq!(status, Status::Ok, "{body}");
}
