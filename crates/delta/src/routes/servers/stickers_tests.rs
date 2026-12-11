//! Stickers: listing, adding (limits, files, emoji), editing, removing, who
//! may do what, and sending one in a message.
use revolt_database::{
    events::client::EventV1, Channel, File, Member, Metadata, Server, Session, User,
};
use revolt_permissions::ChannelPermission;
use revolt_result::ErrorType;
use rocket::http::{ContentType, Header, Status};
use serde_json::{json, Value};

use crate::util::test::{PubSubTestHelper, TestHarness};

struct Setup {
    harness: TestHarness,
    owner: User,
    owner_session: Session,
    member: User,
    member_session: Session,
    server: Server,
    text: Channel,
}

async fn setup() -> Setup {
    let harness = TestHarness::new().await;
    let (_, owner_session, owner) = harness.new_user().await;
    let (_, member_session, member) = harness.new_user().await;
    let (server, channels) = harness.new_server(&owner).await;
    Member::create(&harness.db, &server, &member, None)
        .await
        .expect("member");
    let text = channels
        .into_iter()
        .find(|channel| matches!(channel, Channel::TextChannel { .. }))
        .expect("a text channel");
    let server = harness.db.fetch_server(&server.id).await.unwrap();
    Setup {
        harness,
        owner,
        owner_session,
        member,
        member_session,
        server,
        text,
    }
}

/// A file as autumn stores it after an upload to `tag`
async fn upload(harness: &TestHarness, user: &User, tag: &str, animated: bool) -> String {
    let id = ulid::Ulid::new().to_string();
    harness
        .db
        .insert_attachment(&File {
            id: id.clone(),
            tag: tag.to_string(),
            filename: if animated { "wave.gif" } else { "wave.png" }.to_string(),
            hash: None,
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
                animated: Some(animated),
            },
            content_type: if animated { "image/gif" } else { "image/png" }.to_string(),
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

async fn add_sticker(
    s: &Setup,
    session: &Session,
    uploader: &User,
    body: Value,
) -> (Status, Value) {
    let file = upload(&s.harness, uploader, "stickers", false).await;
    send(
        &s.harness,
        session,
        "PUT",
        format!("/servers/{}/stickers/{file}", s.server.id),
        Some(body),
    )
    .await
}

async fn owner_adds(s: &Setup, name: &str) -> Value {
    let (status, body) = add_sticker(s, &s.owner_session, &s.owner, json!({ "name": name })).await;
    assert_eq!(status, Status::Ok, "{body}");
    body
}

/// Give the member a role with these rights
async fn grant(s: &Setup, allow: u64) {
    let (status, role) = send(
        &s.harness,
        &s.owner_session,
        "POST",
        format!("/servers/{}/roles", s.server.id),
        Some(json!({ "name": "Helpers" })),
    )
    .await;
    assert_eq!(status, Status::Ok, "{role}");
    let role_id = role["id"].as_str().unwrap().to_string();
    let (status, body) = send(
        &s.harness,
        &s.owner_session,
        "PUT",
        format!("/servers/{}/permissions/{role_id}", s.server.id),
        Some(json!({ "permissions": { "allow": allow, "deny": 0 } })),
    )
    .await;
    assert_eq!(status, Status::Ok, "{body}");
    let (status, body) = send(
        &s.harness,
        &s.owner_session,
        "PATCH",
        format!("/servers/{}/members/{}", s.server.id, s.member.id),
        Some(json!({ "roles": [role_id] })),
    )
    .await;
    assert_eq!(status, Status::Ok, "{body}");
}

#[rocket::async_test]
async fn members_see_the_stickers_and_their_limit() {
    let s = setup().await;
    let (status, body) = send(
        &s.harness,
        &s.member_session,
        "GET",
        format!("/servers/{}/stickers", s.server.id),
        None,
    )
    .await;
    assert_eq!(status, Status::Ok);
    assert_eq!(body, json!({ "stickers": [], "limit": 5 }));

    // someone outside the server sees nothing
    let (_, outsider, _) = s.harness.new_user().await;
    let (status, _) = send(
        &s.harness,
        &outsider,
        "GET",
        format!("/servers/{}/stickers", s.server.id),
        None,
    )
    .await;
    assert_eq!(status, Status::NotFound);
}

#[rocket::async_test]
async fn the_owner_adds_a_sticker_and_the_server_hears_of_it() {
    let s = setup().await;
    let mut events = PubSubTestHelper::new(&s.server.id).await;

    let (status, body) = add_sticker(
        &s,
        &s.owner_session,
        &s.owner,
        json!({ "name": " Wave ", "description": " A hand waving ", "emoji": "👋" }),
    )
    .await;
    assert_eq!(status, Status::Ok, "{body}");
    assert_eq!(body["name"], "Wave");
    assert_eq!(body["description"], "A hand waving");
    assert_eq!(body["emoji"], "👋");
    assert_eq!(body["creator_id"], s.owner.id.as_str());
    assert!(body.get("animated").is_none(), "a still picture: {body}");

    let event = events
        .wait_for_event(|event| matches!(event, EventV1::StickerCreate(_)))
        .await;
    let EventV1::StickerCreate(sticker) = event else {
        unreachable!()
    };
    assert_eq!(sticker.server, s.server.id);

    let (_, list) = send(
        &s.harness,
        &s.member_session,
        "GET",
        format!("/servers/{}/stickers", s.server.id),
        None,
    )
    .await;
    assert_eq!(list["stickers"].as_array().unwrap().len(), 1);
}

#[rocket::async_test]
async fn an_animated_file_makes_an_animated_sticker() {
    let s = setup().await;
    let file = upload(&s.harness, &s.owner, "stickers", true).await;
    let (status, body) = send(
        &s.harness,
        &s.owner_session,
        "PUT",
        format!("/servers/{}/stickers/{file}", s.server.id),
        Some(json!({ "name": "dance", "animated": false })),
    )
    .await;
    assert_eq!(status, Status::Ok, "{body}");
    assert_eq!(body["animated"], true);
}

#[rocket::async_test]
async fn members_without_the_right_cannot_add() {
    let s = setup().await;
    let (status, body) =
        add_sticker(&s, &s.member_session, &s.member, json!({ "name": "mine" })).await;
    assert_eq!(status, Status::Forbidden);
    assert!(matches!(
        error_type(&body),
        ErrorType::MissingPermission { .. }
    ));
}

#[rocket::async_test]
async fn manage_stickers_alone_is_enough() {
    let s = setup().await;
    grant(&s, ChannelPermission::ManageStickers as u64).await;
    let (status, body) =
        add_sticker(&s, &s.member_session, &s.member, json!({ "name": "mine" })).await;
    assert_eq!(status, Status::Ok, "{body}");
}

#[rocket::async_test]
async fn emoji_managers_manage_stickers_too() {
    let s = setup().await;
    grant(&s, ChannelPermission::ManageCustomisation as u64).await;
    let (status, body) =
        add_sticker(&s, &s.member_session, &s.member, json!({ "name": "mine" })).await;
    assert_eq!(status, Status::Ok, "{body}");
}

#[test]
fn manage_stickers_is_never_a_default_and_server_only() {
    let default = *revolt_permissions::DEFAULT_PERMISSION_SERVER;
    assert_eq!(default & ChannelPermission::ManageStickers as u64, 0);
    assert_ne!(
        *revolt_permissions::SERVER_ONLY_PERMISSIONS & ChannelPermission::ManageStickers as u64,
        0
    );
    // inside the bits a "grant all safe" covers
    assert_ne!(
        ChannelPermission::GrantAllSafe as u64 & ChannelPermission::ManageStickers as u64,
        0
    );
}

#[rocket::async_test]
async fn only_files_of_the_stickers_tag() {
    let s = setup().await;
    let emoji_file = upload(&s.harness, &s.owner, "emojis", false).await;
    let (status, _) = send(
        &s.harness,
        &s.owner_session,
        "PUT",
        format!("/servers/{}/stickers/{emoji_file}", s.server.id),
        Some(json!({ "name": "wrong" })),
    )
    .await;
    assert_ne!(status, Status::Ok);

    // a file is used once
    let file = upload(&s.harness, &s.owner, "stickers", false).await;
    let put = format!("/servers/{}/stickers/{file}", s.server.id);
    let (status, _) = send(
        &s.harness,
        &s.owner_session,
        "PUT",
        put.clone(),
        Some(json!({ "name": "one" })),
    )
    .await;
    assert_eq!(status, Status::Ok);
    let (status, _) = send(
        &s.harness,
        &s.owner_session,
        "PUT",
        put,
        Some(json!({ "name": "two" })),
    )
    .await;
    assert_ne!(status, Status::Ok);
}

#[rocket::async_test]
async fn names_and_emoji_are_checked() {
    let s = setup().await;
    for body in [
        json!({ "name": "a" }),
        json!({ "name": "  a  " }),
        json!({ "name": "x".repeat(31) }),
        json!({ "name": "ok", "description": "d".repeat(101) }),
        json!({ "name": "ok", "emoji": "not an emoji" }),
        json!({ "name": "ok", "emoji": "01J00000000000000000000000" }),
    ] {
        let (status, response) = add_sticker(&s, &s.owner_session, &s.owner, body.clone()).await;
        assert_eq!(status, Status::BadRequest, "{body} -> {response}");
    }
}

#[rocket::async_test]
async fn a_server_without_wings_has_five_stickers() {
    let s = setup().await;
    for n in 0..5 {
        owner_adds(&s, &format!("s{n}")).await;
    }
    let (status, body) =
        add_sticker(&s, &s.owner_session, &s.owner, json!({ "name": "six" })).await;
    assert_eq!(status, Status::BadRequest);
    assert!(matches!(
        error_type(&body),
        ErrorType::TooManyStickers { max: 5 }
    ));
}

#[rocket::async_test]
async fn managers_edit_clear_and_remove_stickers() {
    let s = setup().await;
    let mut events = PubSubTestHelper::new(&s.server.id).await;
    let (_, sticker) = add_sticker(
        &s,
        &s.owner_session,
        &s.owner,
        json!({ "name": "wave", "description": "hi", "emoji": "👋" }),
    )
    .await;
    let id = sticker["_id"].as_str().unwrap().to_string();
    let path = format!("/servers/{}/stickers/{id}", s.server.id);

    let (status, body) = send(
        &s.harness,
        &s.owner_session,
        "PATCH",
        path.clone(),
        Some(json!({ "name": "hello", "remove": ["Description", "Emoji"] })),
    )
    .await;
    assert_eq!(status, Status::Ok, "{body}");
    assert_eq!(body["name"], "hello");
    assert!(body.get("description").is_none(), "{body}");
    assert!(body.get("emoji").is_none(), "{body}");
    events
        .wait_for_event(
            |event| matches!(event, EventV1::StickerUpdate(sticker) if sticker.name == "hello"),
        )
        .await;
    let stored = s.harness.db.fetch_sticker(&id).await.unwrap();
    assert_eq!(stored.description, None);
    assert_eq!(stored.emoji, None);

    // a member without the right can neither change nor remove it
    let (status, _) = send(
        &s.harness,
        &s.member_session,
        "PATCH",
        path.clone(),
        Some(json!({ "name": "mine" })),
    )
    .await;
    assert_eq!(status, Status::Forbidden);
    let (status, _) = send(&s.harness, &s.member_session, "DELETE", path.clone(), None).await;
    assert_eq!(status, Status::Forbidden);

    let (status, _) = send(&s.harness, &s.owner_session, "DELETE", path, None).await;
    assert_eq!(status, Status::NoContent);
    events
        .wait_for_event(
            |event| matches!(event, EventV1::StickerDelete { id: gone, .. } if *gone == id),
        )
        .await;
    assert!(s.harness.db.fetch_sticker(&id).await.is_err());
    // its file goes with it
    let file = s.harness.db.fetch_attachment("stickers", &id).await;
    assert!(file.map_or(true, |file| file.deleted == Some(true)));
}

#[rocket::async_test]
async fn a_sticker_of_another_server_cannot_be_changed_here() {
    let s = setup().await;
    let sticker = owner_adds(&s, "wave").await;
    let id = sticker["_id"].as_str().unwrap();
    let (other, _) = s.harness.new_server(&s.owner).await;
    let (status, _) = send(
        &s.harness,
        &s.owner_session,
        "DELETE",
        format!("/servers/{}/stickers/{id}", other.id),
        None,
    )
    .await;
    assert_eq!(status, Status::NotFound);
}

#[rocket::async_test]
async fn adding_and_removing_a_sticker_is_in_the_audit_log() {
    let s = setup().await;
    let sticker = owner_adds(&s, "wave").await;
    let id = sticker["_id"].as_str().unwrap();
    let (status, _) = send(
        &s.harness,
        &s.owner_session,
        "DELETE",
        format!("/servers/{}/stickers/{id}", s.server.id),
        None,
    )
    .await;
    assert_eq!(status, Status::NoContent);

    let (status, log) = send(
        &s.harness,
        &s.owner_session,
        "GET",
        format!("/servers/{}/audit_logs", s.server.id),
        None,
    )
    .await;
    assert_eq!(status, Status::Ok, "{log}");
    let kinds: Vec<String> = log["audit_logs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| {
            entry["action"]["type"]
                .as_str()
                .unwrap_or_default()
                .to_string()
        })
        .collect();
    assert!(kinds.contains(&"StickerCreate".to_string()), "{kinds:?}");
    assert!(kinds.contains(&"StickerDelete".to_string()), "{kinds:?}");
}

#[rocket::async_test]
async fn a_member_sends_a_sticker_of_this_server() {
    let s = setup().await;
    let sticker = owner_adds(&s, "wave").await;
    let id = sticker["_id"].as_str().unwrap();

    let (status, message) = send(
        &s.harness,
        &s.member_session,
        "POST",
        format!("/channels/{}/messages", s.text.id()),
        Some(json!({ "sticker": id })),
    )
    .await;
    assert_eq!(status, Status::Ok, "{message}");
    assert_eq!(message["sticker"], json!({ "_id": id, "name": "wave" }));
    assert!(message.get("content").is_none());

    // the name stays in the message after the sticker is gone
    let message_id = message["_id"].as_str().unwrap();
    let (status, _) = send(
        &s.harness,
        &s.owner_session,
        "DELETE",
        format!("/servers/{}/stickers/{id}", s.server.id),
        None,
    )
    .await;
    assert_eq!(status, Status::NoContent);
    let (status, fetched) = send(
        &s.harness,
        &s.member_session,
        "GET",
        format!("/channels/{}/messages/{message_id}", s.text.id()),
        None,
    )
    .await;
    assert_eq!(status, Status::Ok);
    assert_eq!(fetched["sticker"]["name"], "wave");

    // and a removed sticker can't be sent again
    let (status, _) = send(
        &s.harness,
        &s.member_session,
        "POST",
        format!("/channels/{}/messages", s.text.id()),
        Some(json!({ "sticker": id })),
    )
    .await;
    assert_eq!(status, Status::NotFound);
}

#[rocket::async_test]
async fn a_sticker_stays_in_its_own_server() {
    let s = setup().await;
    let sticker = owner_adds(&s, "wave").await;
    let id = sticker["_id"].as_str().unwrap();

    let (_, channels) = s.harness.new_server(&s.member).await;
    let elsewhere = channels
        .into_iter()
        .find(|channel| matches!(channel, Channel::TextChannel { .. }))
        .unwrap();
    let (status, _) = send(
        &s.harness,
        &s.member_session,
        "POST",
        format!("/channels/{}/messages", elsewhere.id()),
        Some(json!({ "sticker": id })),
    )
    .await;
    assert_eq!(status, Status::NotFound);

    // nor in a message to yourself
    let (status, saved) = send(
        &s.harness,
        &s.member_session,
        "GET",
        "/users/@me/dm".to_string(),
        None,
    )
    .await;
    if status == Status::Ok {
        if let Some(saved_id) = saved["_id"].as_str() {
            let (status, _) = send(
                &s.harness,
                &s.member_session,
                "POST",
                format!("/channels/{saved_id}/messages"),
                Some(json!({ "sticker": id })),
            )
            .await;
            assert_ne!(status, Status::Ok);
        }
    }

    // an unknown id
    let (status, _) = send(
        &s.harness,
        &s.member_session,
        "POST",
        format!("/channels/{}/messages", s.text.id()),
        Some(json!({ "sticker": "01J00000000000000000000000" })),
    )
    .await;
    assert_eq!(status, Status::NotFound);
}

#[rocket::async_test]
async fn a_sticker_may_come_with_text() {
    let s = setup().await;
    let sticker = owner_adds(&s, "wave").await;
    let id = sticker["_id"].as_str().unwrap();
    let (status, message) = send(
        &s.harness,
        &s.member_session,
        "POST",
        format!("/channels/{}/messages", s.text.id()),
        Some(json!({ "sticker": id, "content": "hi all" })),
    )
    .await;
    assert_eq!(status, Status::Ok, "{message}");
    assert_eq!(message["content"], "hi all");
    assert_eq!(message["sticker"]["_id"], id);
}

#[rocket::async_test]
async fn two_uploads_at_once_cannot_pass_the_limit() {
    let s = setup().await;
    for n in 0..4 {
        owner_adds(&s, &format!("s{n}")).await;
    }
    // one place left, two managers add a sticker at the same moment
    let first = upload(&s.harness, &s.owner, "stickers", false).await;
    let second = upload(&s.harness, &s.owner, "stickers", false).await;
    let put = |file: String| {
        let harness = &s.harness;
        let session = &s.owner_session;
        let server = s.server.id.clone();
        async move {
            send(
                harness,
                session,
                "PUT",
                format!("/servers/{server}/stickers/{file}"),
                Some(json!({ "name": "race" })),
            )
            .await
            .0
        }
    };
    let (a, b) = futures::join!(put(first), put(second));
    let ok = [a, b]
        .iter()
        .filter(|status| **status == Status::Ok)
        .count();
    assert!(ok <= 1, "both took the last place: {a} {b}");
    let count = s.harness.db.count_stickers(&s.server.id).await.unwrap();
    assert_eq!(count, 5, "a: {a}, b: {b}");
}
