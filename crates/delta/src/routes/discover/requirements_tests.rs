//! K34: Discover lists a server or bot only with a picture (icon / avatar),
//! a banner and a description, on the request, at approval and in the
//! public list.

use crate::{rocket, util::test::TestHarness};
use revolt_database::{FieldsServer, PartialBot, PartialServer};
use revolt_models::v0;
use rocket::http::{ContentType, Header, Status};

/// The fields a refused answer names, each with the rule `required`
async fn missing_fields(response: rocket::local::asynchronous::LocalResponse<'_>) -> Vec<String> {
    assert_eq!(response.status(), Status::BadRequest);
    let body: serde_json::Value = response.into_json().await.expect("error body");
    assert_eq!(body["type"], "FailedValidation", "{body}");
    body["fields"]
        .as_array()
        .expect("fields")
        .iter()
        .map(|field| {
            assert_eq!(field["rule"], "required", "{body}");
            field["field"].as_str().unwrap().to_string()
        })
        .collect()
}

async fn ask_server<'a>(harness: &'a TestHarness, token: &str, server: &str) -> rocket::local::asynchronous::LocalResponse<'a> {
    harness
        .client
        .put(format!("/servers/{server}/discover"))
        .header(ContentType::JSON)
        .header(Header::new("x-session-token", token.to_string()))
        .body(r#"{"category":"gaming"}"#)
        .dispatch()
        .await
}

async fn approve<'a>(harness: &'a TestHarness, token: &str, kind: &str, id: &str) -> rocket::local::asynchronous::LocalResponse<'a> {
    harness
        .client
        .post(format!("/discover/requests/{kind}/{id}"))
        .header(ContentType::JSON)
        .header(Header::new("x-session-token", token.to_string()))
        .body(r#"{"decision":"Approve"}"#)
        .dispatch()
        .await
}

async fn public_server_ids(harness: &TestHarness) -> Vec<String> {
    let response = harness.client.get("/discover/servers?limit=100").dispatch().await;
    assert_eq!(response.status(), Status::Ok);
    let cards: Vec<v0::DiscoverServer> = response.into_json().await.expect("cards");
    cards.into_iter().map(|card| card.id).collect()
}

async fn public_bot_ids(harness: &TestHarness) -> Vec<String> {
    let response = harness.client.get("/discover/bots?limit=100").dispatch().await;
    assert_eq!(response.status(), Status::Ok);
    let cards: Vec<v0::DiscoverBot> = response.into_json().await.expect("cards");
    cards.into_iter().map(|card| card.id).collect()
}

#[rocket::async_test]
async fn a_server_request_names_each_missing_item() {
    let harness = TestHarness::new().await;
    let (_, session, owner) = harness.new_user().await;
    let (server, _) = harness.new_server(&owner).await;

    let fields = missing_fields(ask_server(&harness, &session.token, &server.id).await).await;
    assert_eq!(fields, vec!["icon", "banner", "description"]);
    // nothing was queued
    assert!(harness
        .db
        .fetch_discover_request_by_item_id(revolt_database::DiscoverRequestType::Server, &server.id)
        .await
        .is_err());

    // only the banner left
    harness
        .db
        .update_server(
            &server.id,
            &PartialServer {
                icon: Some(TestHarness::listing_picture("icons")),
                description: Some("Readers welcome".to_string()),
                ..Default::default()
            },
            vec![],
        )
        .await
        .unwrap();
    let fields = missing_fields(ask_server(&harness, &session.token, &server.id).await).await;
    assert_eq!(fields, vec!["banner"]);

    harness.complete_listing(&server.id).await;
    let response = ask_server(&harness, &session.token, &server.id).await;
    assert_eq!(response.status(), Status::Ok);
}

#[rocket::async_test]
async fn approval_is_refused_when_the_server_lost_an_item() {
    let harness = TestHarness::new().await;
    let (_, session, owner) = harness.new_user().await;
    let (server, _) = harness.new_server(&owner).await;
    harness.complete_listing(&server.id).await;
    let response = ask_server(&harness, &session.token, &server.id).await;
    assert_eq!(response.status(), Status::Ok);
    drop(response);

    // the banner goes while the request waits
    harness
        .db
        .update_server(&server.id, &PartialServer::default(), vec![FieldsServer::Banner])
        .await
        .unwrap();

    let (_, mod_session, moderator) = harness.new_user().await;
    harness.make_privileged(&moderator.id).await;
    let fields = missing_fields(approve(&harness, &mod_session.token, "server", &server.id).await).await;
    assert_eq!(fields, vec!["banner"]);
    assert!(!harness.db.fetch_server(&server.id).await.unwrap().discoverable);

    harness.complete_listing(&server.id).await;
    let response = approve(&harness, &mod_session.token, "server", &server.id).await;
    assert_eq!(response.status(), Status::NoContent);
    drop(response);
    assert!(harness.db.fetch_server(&server.id).await.unwrap().discoverable);
    assert!(public_server_ids(&harness).await.contains(&server.id));
}

#[rocket::async_test]
async fn a_listed_server_without_an_item_drops_out_until_fixed() {
    let harness = TestHarness::new().await;
    let (_, _, owner) = harness.new_user().await;
    let (server, _) = harness.new_server(&owner).await;
    // listed before K34, with an icon and a description but no banner
    harness
        .db
        .update_server(
            &server.id,
            &PartialServer {
                discoverable: Some(true),
                icon: Some(TestHarness::listing_picture("icons")),
                description: Some("Readers welcome".to_string()),
                ..Default::default()
            },
            vec![],
        )
        .await
        .unwrap();

    assert!(!public_server_ids(&harness).await.contains(&server.id));
    let page = harness
        .client
        .get(format!("/discover/servers/{}", server.id))
        .dispatch()
        .await;
    assert_eq!(page.status(), Status::NotFound);
    drop(page);

    harness.complete_listing(&server.id).await;
    assert!(public_server_ids(&harness).await.contains(&server.id));
}

#[rocket::async_test]
async fn a_bot_needs_an_avatar_a_banner_and_a_description() {
    let harness = TestHarness::new().await;
    let (_, session, owner) = harness.new_user().await;
    let (bot, _) = harness.new_bot(&owner).await;
    harness
        .db
        .update_bot(
            &bot.id,
            &PartialBot {
                public: Some(true),
                ..Default::default()
            },
            vec![],
        )
        .await
        .unwrap();

    let ask = || {
        harness
            .client
            .put(format!("/bots/{}/discover", bot.id))
            .header(ContentType::JSON)
            .header(Header::new("x-session-token", session.token.clone()))
            .body("{}")
            .dispatch()
    };
    // `new_bot` gives the profile a description
    assert_eq!(missing_fields(ask().await).await, vec!["avatar", "banner"]);

    harness.complete_bot_listing(&bot.id).await;
    let response = ask().await;
    assert_eq!(response.status(), Status::Ok);
    drop(response);

    let (_, mod_session, moderator) = harness.new_user().await;
    harness.make_privileged(&moderator.id).await;
    let response = approve(&harness, &mod_session.token, "bot", &bot.id).await;
    assert_eq!(response.status(), Status::NoContent);
    drop(response);
    assert!(public_bot_ids(&harness).await.contains(&bot.id));
}

#[rocket::async_test]
async fn a_listed_bot_without_a_banner_drops_out() {
    let harness = TestHarness::new().await;
    let (_, _, owner) = harness.new_user().await;
    let (bot, _) = harness.new_bot(&owner).await;
    harness
        .db
        .update_bot(
            &bot.id,
            &PartialBot {
                public: Some(true),
                discoverable: Some(true),
                ..Default::default()
            },
            vec![],
        )
        .await
        .unwrap();

    assert!(!public_bot_ids(&harness).await.contains(&bot.id));
    let card = harness
        .client
        .get(format!("/discover/bots/{}", bot.id))
        .dispatch()
        .await;
    assert_eq!(card.status(), Status::NotFound);
    drop(card);

    harness.complete_bot_listing(&bot.id).await;
    assert!(public_bot_ids(&harness).await.contains(&bot.id));
}
