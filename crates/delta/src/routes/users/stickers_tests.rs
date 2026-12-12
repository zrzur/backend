//! A person's own stickers: adding, the limit, sending in any chat, saving
//! one from a message, editing and removing.
use revolt_database::{Channel, File, Member, Metadata, Session, User, UserSticker};
use revolt_result::ErrorType;
use rocket::http::{ContentType, Header, Status};
use serde_json::{json, Value};

use crate::util::test::TestHarness;

async fn send(
    harness: &TestHarness,
    session: &Session,
    method: &str,
    path: String,
    body: Option<Value>,
) -> (Status, Value) {
    let client = &harness.client;
    let mut request = match method {
        "GET" => client.get(path),
        "PUT" => client.put(path),
        "POST" => client.post(path),
        "PATCH" => client.patch(path),
        "DELETE" => client.delete(path),
        _ => unreachable!(),
    }
    .header(Header::new("x-session-token", session.token.clone()));
    if let Some(body) = body {
        request = request.header(ContentType::JSON).body(body.to_string());
    }
    let response = request.dispatch().await;
    let status = response.status();
    let text = response.into_string().await.unwrap_or_default();
    (status, serde_json::from_str(&text).unwrap_or(Value::Null))
}

fn error_type(body: &Value) -> ErrorType {
    serde_json::from_value::<revolt_result::Error>(body.clone())
        .expect("an error")
        .error_type
}

/// A file as autumn stores it after an upload of a sticker
async fn upload(harness: &TestHarness, user: &User) -> String {
    let id = ulid::Ulid::new().to_string();
    harness
        .db
        .insert_attachment(&File {
            id: id.clone(),
            tag: "stickers".to_string(),
            filename: "wave.png".to_string(),
            hash: Some(format!("hash-{id}")),
            uploaded_at: None,
            uploader_id: Some(user.id.clone()),
            used_for: None,
            deleted: None,
            reported: None,
            purged: None,
            metadata: Metadata::Image {
                width: 320,
                height: 320,
                thumbhash: None,
                animated: Some(false),
            },
            content_type: "image/png".to_string(),
            size: 40_000,
            message_id: None,
            user_id: None,
            server_id: None,
            object_id: None,
            forwarded_from: None,
        })
        .await
        .expect("attachment");
    id
}

async fn add_own(harness: &TestHarness, session: &Session, user: &User, name: &str) -> (Status, Value) {
    let file = upload(harness, user).await;
    send(
        harness,
        session,
        "PUT",
        format!("/users/@me/stickers/{file}"),
        Some(json!({ "name": name })),
    )
    .await
}

/// The person's own chat with themself (saved notes)
async fn own_chat(harness: &TestHarness, session: &Session, user: &User) -> String {
    let (status, chat) = send(harness, session, "GET", format!("/users/{}/dm", user.id), None).await;
    assert_eq!(status, Status::Ok, "{chat}");
    chat["_id"].as_str().unwrap().to_string()
}

#[rocket::async_test]
async fn a_person_adds_and_lists_their_own_stickers() {
    let harness = TestHarness::new().await;
    let (_, session, user) = harness.new_user().await;

    let (status, sticker) = add_own(&harness, &session, &user, "  hello  ").await;
    assert_eq!(status, Status::Ok, "{sticker}");
    assert_eq!(sticker["name"], "hello");
    assert_eq!(sticker["owner"], user.id.as_str());

    let (status, list) = send(&harness, &session, "GET", "/users/@me/stickers".to_string(), None).await;
    assert_eq!(status, Status::Ok);
    assert_eq!(list["limit"], 15);
    assert_eq!(list["stickers"].as_array().unwrap().len(), 1);

    // someone else sees none of them
    let (_, other_session, _) = harness.new_user().await;
    let (_, list) = send(&harness, &other_session, "GET", "/users/@me/stickers".to_string(), None).await;
    assert!(list["stickers"].as_array().unwrap().is_empty());
}

#[rocket::async_test]
async fn fifteen_without_plus() {
    let harness = TestHarness::new().await;
    let (_, session, user) = harness.new_user().await;
    for i in 0..15 {
        harness
            .db
            .insert_user_sticker(&UserSticker {
                id: format!("01J0000000000000000000{i:04}"),
                owner: user.id.clone(),
                name: format!("s{i}"),
                description: None,
                emoji: None,
                animated: false,
            })
            .await
            .unwrap();
    }
    let (status, body) = add_own(&harness, &session, &user, "one more").await;
    assert_eq!(status, Status::BadRequest, "{body}");
    assert!(matches!(error_type(&body), ErrorType::TooManyStickers { max: 15 }));
}

#[rocket::async_test]
async fn own_stickers_go_to_any_chat_but_stay_yours() {
    let harness = TestHarness::new().await;
    let (_, session, user) = harness.new_user().await;
    let (_, sticker) = add_own(&harness, &session, &user, "wave").await;
    let id = sticker["_id"].as_str().unwrap();

    // a direct message (here, the chat with yourself)
    let chat = own_chat(&harness, &session, &user).await;
    let (status, message) = send(
        &harness,
        &session,
        "POST",
        format!("/channels/{chat}/messages"),
        Some(json!({ "sticker": id })),
    )
    .await;
    assert_eq!(status, Status::Ok, "{message}");
    assert_eq!(message["sticker"]["name"], "wave");

    // a server's channel
    let (_, channels) = harness.new_server(&user).await;
    let text = channels
        .into_iter()
        .find(|channel| matches!(channel, Channel::TextChannel { .. }))
        .unwrap();
    let (status, message) = send(
        &harness,
        &session,
        "POST",
        format!("/channels/{}/messages", text.id()),
        Some(json!({ "sticker": id })),
    )
    .await;
    assert_eq!(status, Status::Ok, "{message}");

    // nobody else may send it
    let (_, other_session, other_user) = harness.new_user().await;
    let other_chat = own_chat(&harness, &other_session, &other_user).await;
    let (status, _) = send(
        &harness,
        &other_session,
        "POST",
        format!("/channels/{other_chat}/messages"),
        Some(json!({ "sticker": id })),
    )
    .await;
    assert_eq!(status, Status::NotFound);
}

#[rocket::async_test]
async fn a_sticker_seen_in_a_message_is_kept_and_outlives_the_original() {
    let harness = TestHarness::new().await;
    let (_, owner_session, owner) = harness.new_user().await;
    let (_, member_session, member) = harness.new_user().await;
    let (server, channels) = harness.new_server(&owner).await;
    Member::create(&harness.db, &server, &member, None)
        .await
        .unwrap();
    let text = channels
        .into_iter()
        .find(|channel| matches!(channel, Channel::TextChannel { .. }))
        .unwrap();

    let file = upload(&harness, &owner).await;
    let (status, sticker) = send(
        &harness,
        &owner_session,
        "PUT",
        format!("/servers/{}/stickers/{file}", server.id),
        Some(json!({ "name": "party" })),
    )
    .await;
    assert_eq!(status, Status::Ok, "{sticker}");
    let (status, message) = send(
        &harness,
        &owner_session,
        "POST",
        format!("/channels/{}/messages", text.id()),
        Some(json!({ "sticker": file })),
    )
    .await;
    assert_eq!(status, Status::Ok, "{message}");
    let message_id = message["_id"].as_str().unwrap();

    // someone who can't read the message can't take its sticker
    let (_, stranger_session, _) = harness.new_user().await;
    let (status, _) = send(
        &harness,
        &stranger_session,
        "PUT",
        format!("/users/@me/stickers/from/{message_id}"),
        None,
    )
    .await;
    assert_eq!(status, Status::NotFound);

    let (status, kept) = send(
        &harness,
        &member_session,
        "PUT",
        format!("/users/@me/stickers/from/{message_id}"),
        None,
    )
    .await;
    assert_eq!(status, Status::Ok, "{kept}");
    assert_eq!(kept["name"], "party");
    let kept_id = kept["_id"].as_str().unwrap().to_string();
    assert_ne!(kept_id, file, "its own copy of the picture");

    // the server removes its sticker; the kept one still works
    let (status, _) = send(
        &harness,
        &owner_session,
        "DELETE",
        format!("/servers/{}/stickers/{file}", server.id),
        None,
    )
    .await;
    assert_eq!(status, Status::NoContent);
    let chat = own_chat(&harness, &member_session, &member).await;
    let (status, message) = send(
        &harness,
        &member_session,
        "POST",
        format!("/channels/{chat}/messages"),
        Some(json!({ "sticker": kept_id })),
    )
    .await;
    assert_eq!(status, Status::Ok, "{message}");

    // a message without a sticker has nothing to keep
    let (_, plain) = send(
        &harness,
        &owner_session,
        "POST",
        format!("/channels/{}/messages", text.id()),
        Some(json!({ "content": "hi" })),
    )
    .await;
    let (status, _) = send(
        &harness,
        &member_session,
        "PUT",
        format!("/users/@me/stickers/from/{}", plain["_id"].as_str().unwrap()),
        None,
    )
    .await;
    assert_eq!(status, Status::NotFound);
}

#[rocket::async_test]
async fn own_stickers_are_renamed_and_removed_by_their_owner_only() {
    let harness = TestHarness::new().await;
    let (_, session, user) = harness.new_user().await;
    let (_, sticker) = add_own(&harness, &session, &user, "wave").await;
    let id = sticker["_id"].as_str().unwrap();

    let (_, other_session, _) = harness.new_user().await;
    let (status, _) = send(
        &harness,
        &other_session,
        "PATCH",
        format!("/users/@me/stickers/{id}"),
        Some(json!({ "name": "mine now" })),
    )
    .await;
    assert_eq!(status, Status::NotFound);
    let (status, _) = send(&harness, &other_session, "DELETE", format!("/users/@me/stickers/{id}"), None).await;
    assert_eq!(status, Status::NotFound);

    let (status, edited) = send(
        &harness,
        &session,
        "PATCH",
        format!("/users/@me/stickers/{id}"),
        Some(json!({ "name": "hello", "description": "a hand waving" })),
    )
    .await;
    assert_eq!(status, Status::Ok, "{edited}");
    assert_eq!(edited["name"], "hello");
    assert_eq!(edited["description"], "a hand waving");
    let (_, edited) = send(
        &harness,
        &session,
        "PATCH",
        format!("/users/@me/stickers/{id}"),
        Some(json!({ "remove": ["Description"] })),
    )
    .await;
    assert!(edited.get("description").is_none(), "{edited}");
    let (_, list) = send(&harness, &session, "GET", "/users/@me/stickers".to_string(), None).await;
    assert_eq!(list["stickers"][0]["name"], "hello");
    assert!(list["stickers"][0].get("description").is_none());

    let (status, _) = send(&harness, &session, "DELETE", format!("/users/@me/stickers/{id}"), None).await;
    assert_eq!(status, Status::NoContent);
    let (_, list) = send(&harness, &session, "GET", "/users/@me/stickers".to_string(), None).await;
    assert!(list["stickers"].as_array().unwrap().is_empty());
    // the picture stays for the messages that already carried it
    let file = harness
        .db
        .fetch_attachment("stickers", id)
        .await
        .expect("file kept");
    assert!(file.deleted.is_none());
}
