//! The chat beside a voice room (`voice.chat`): who may link a text channel,
//! which channels can be linked, clearing it, and what happens when the
//! linked channel is deleted or a room maker makes a room.
use std::{collections::HashMap, time::Duration};

use revolt_database::{
    events::client::EventV1, Channel, Member, PartialChannel, Server, Session, User,
};
use revolt_models::v0;
use revolt_permissions::{ChannelPermission, OverrideField};
use rocket::http::{ContentType, Header, Status};
use serde_json::json;

use crate::util::test::{PubSubTestHelper, TestHarness};

struct Setup {
    harness: TestHarness,
    server: Server,
    owner_session: Session,
    member: User,
    member_session: Session,
    room: Channel,
    text: Channel,
}

/// A voice channel; the server is read again so the channel list stays whole
async fn voice_channel(harness: &TestHarness, server: &Server, maker: bool) -> Channel {
    Channel::create_server_channel(
        &harness.db,
        &mut harness.db.fetch_server(&server.id).await.unwrap(),
        v0::DataCreateServerChannel {
            channel_type: v0::LegacyServerChannelType::Voice,
            name: "Voice".to_string(),
            description: None,
            nsfw: Some(false),
            voice: Some(v0::VoiceInformation {
                maker,
                ..Default::default()
            }),
            announcement: None,
            category: None,
            private: None,
        },
        true,
    )
    .await
    .expect("`Channel`")
}

/// An owner and a member of a server with a voice room and a text channel
async fn setup() -> Setup {
    let harness = TestHarness::new().await;
    let (_, owner_session, owner) = harness.new_user().await;
    let (_, member_session, member) = harness.new_user().await;
    let (server, _) = harness.new_server(&owner).await;
    Member::create(&harness.db, &server, &member, None)
        .await
        .unwrap();
    let room = voice_channel(&harness, &server, false).await;
    let text = harness
        .new_channel(&harness.db.fetch_server(&server.id).await.unwrap())
        .await;
    Setup {
        harness,
        server,
        owner_session,
        member,
        member_session,
        room,
        text,
    }
}

async fn set_chat(
    harness: &TestHarness,
    session: &Session,
    room: &Channel,
    chat: &str,
) -> (Status, String) {
    let response = harness
        .client
        .patch(format!("/channels/{}", room.id()))
        .header(ContentType::JSON)
        .header(Header::new("x-session-token", session.token.to_string()))
        .body(json!({ "voice": { "chat": chat } }).to_string())
        .dispatch()
        .await;
    let status = response.status();
    (status, response.into_string().await.unwrap_or_default())
}

async fn stored_chat(harness: &TestHarness, channel: &Channel) -> Option<String> {
    let stored = harness.db.fetch_channel(channel.id()).await.unwrap();
    stored.voice().and_then(|voice| voice.chat.clone())
}

#[rocket::async_test]
async fn the_owner_links_a_text_channel_and_clears_it_again() {
    let s = setup().await;
    let mut pubsub = PubSubTestHelper::new(s.room.id()).await;

    let (status, body) = set_chat(&s.harness, &s.owner_session, &s.room, s.text.id()).await;
    assert_eq!(status, Status::Ok, "{body}");
    let answer: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(answer["voice"]["chat"], json!(s.text.id()));
    assert_eq!(
        stored_chat(&s.harness, &s.room).await.as_deref(),
        Some(s.text.id())
    );

    // everyone in the server hears of it as `data.voice.chat`
    let text_id = s.text.id().to_string();
    let event = tokio::time::timeout(
        Duration::from_secs(10),
        pubsub.wait_for_event(|event| {
            matches!(event, EventV1::ChannelUpdate { data, .. }
                if data.voice.as_ref().and_then(|voice| voice.chat.as_deref()) == Some(text_id.as_str()))
        }),
    )
    .await
    .expect("a ChannelUpdate with voice.chat");
    let EventV1::ChannelUpdate { id, .. } = event else {
        unreachable!()
    };
    assert_eq!(id, s.room.id());

    // an empty text goes back to the room's own messages
    let (status, body) = set_chat(&s.harness, &s.owner_session, &s.room, "").await;
    assert_eq!(status, Status::Ok, "{body}");
    let answer: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert!(answer["voice"].get("chat").is_none(), "{body}");
    assert_eq!(stored_chat(&s.harness, &s.room).await, None);
}

#[rocket::async_test]
async fn a_member_without_manage_channel_is_refused() {
    let s = setup().await;
    let (status, body) = set_chat(&s.harness, &s.member_session, &s.room, s.text.id()).await;
    assert_eq!(status, Status::Forbidden, "{body}");
    assert!(body.contains("MissingPermission"), "{body}");
    assert_eq!(stored_chat(&s.harness, &s.room).await, None);
}

#[rocket::async_test]
async fn a_channel_of_another_server_or_none_at_all_is_unknown() {
    let s = setup().await;
    let (_, _, stranger) = s.harness.new_user().await;
    let (_, other_channels) = s.harness.new_server(&stranger).await;

    let (status, body) = set_chat(
        &s.harness,
        &s.owner_session,
        &s.room,
        other_channels[0].id(),
    )
    .await;
    assert_eq!(status, Status::NotFound, "{body}");
    assert!(body.contains("NotFound"), "{body}");

    let (status, body) = set_chat(
        &s.harness,
        &s.owner_session,
        &s.room,
        "01ARZ3NDEKTSV4RRFFQ69G5FAV",
    )
    .await;
    assert_eq!(status, Status::NotFound, "{body}");
    assert_eq!(stored_chat(&s.harness, &s.room).await, None);
}

#[rocket::async_test]
async fn a_voice_room_or_the_room_itself_cannot_be_the_chat() {
    let s = setup().await;
    let other_room = voice_channel(&s.harness, &s.server, false).await;

    let (status, body) = set_chat(&s.harness, &s.owner_session, &s.room, other_room.id()).await;
    assert_eq!(status, Status::BadRequest, "{body}");
    assert!(body.contains("InvalidOperation"), "{body}");

    let (status, body) = set_chat(&s.harness, &s.owner_session, &s.room, s.room.id()).await;
    assert_eq!(status, Status::BadRequest, "{body}");
    assert!(body.contains("InvalidOperation"), "{body}");
    assert_eq!(stored_chat(&s.harness, &s.room).await, None);
}

#[rocket::async_test]
async fn a_channel_the_editor_cannot_see_cannot_be_the_chat() {
    let mut s = setup().await;
    // the member manages the room, but the text channel is hidden from them
    s.room
        .update(
            &s.harness.db,
            PartialChannel {
                member_permissions: Some(HashMap::from([(
                    s.member.id.clone(),
                    OverrideField {
                        a: ChannelPermission::ManageChannel as i64,
                        d: 0,
                    },
                )])),
                ..Default::default()
            },
            vec![],
        )
        .await
        .unwrap();
    s.text
        .update(
            &s.harness.db,
            PartialChannel {
                default_permissions: Some(OverrideField {
                    a: 0,
                    d: ChannelPermission::ViewChannel as i64,
                }),
                ..Default::default()
            },
            vec![],
        )
        .await
        .unwrap();

    let (status, body) = set_chat(&s.harness, &s.member_session, &s.room, s.text.id()).await;
    assert_eq!(status, Status::Forbidden, "{body}");
    assert!(body.contains("ViewChannel"), "{body}");
    assert_eq!(stored_chat(&s.harness, &s.room).await, None);
}

#[rocket::async_test]
async fn deleting_the_linked_channel_clears_the_chat() {
    let s = setup().await;
    let (status, body) = set_chat(&s.harness, &s.owner_session, &s.room, s.text.id()).await;
    assert_eq!(status, Status::Ok, "{body}");

    let mut pubsub = PubSubTestHelper::new(s.room.id()).await;
    let response = s
        .harness
        .client
        .delete(format!("/channels/{}", s.text.id()))
        .header(Header::new(
            "x-session-token",
            s.owner_session.token.to_string(),
        ))
        .dispatch()
        .await;
    assert_eq!(response.status(), Status::NoContent);
    drop(response);

    assert_eq!(stored_chat(&s.harness, &s.room).await, None);
    // still a voice room, only without the chat
    let stored = s.harness.db.fetch_channel(s.room.id()).await.unwrap();
    assert!(stored.voice().is_some());

    let room_id = s.room.id().to_string();
    tokio::time::timeout(
        Duration::from_secs(10),
        pubsub.wait_for_event(|event| {
            matches!(event, EventV1::ChannelUpdate { id, data, .. }
                if id == &room_id
                    && data.voice.as_ref().is_some_and(|voice| voice.chat.is_none()))
        }),
    )
    .await
    .expect("a ChannelUpdate without voice.chat");
}

#[rocket::async_test]
async fn a_room_made_by_a_maker_gets_the_makers_chat() {
    let s = setup().await;
    let maker = voice_channel(&s.harness, &s.server, true).await;
    let (status, body) = set_chat(&s.harness, &s.owner_session, &maker, s.text.id()).await;
    assert_eq!(status, Status::Ok, "{body}");

    let response = s
        .harness
        .client
        .post(format!("/channels/{}/rooms", maker.id()))
        .header(Header::new(
            "x-session-token",
            s.member_session.token.to_string(),
        ))
        .dispatch()
        .await;
    assert_eq!(response.status(), Status::Ok);
    let made: v0::Channel = response.into_json().await.unwrap();
    let made: Channel = made.into();
    assert_eq!(
        stored_chat(&s.harness, &made).await.as_deref(),
        Some(s.text.id())
    );

    // a temporary room follows its maker: nobody sets it there
    let (status, body) = set_chat(&s.harness, &s.owner_session, &made, "").await;
    assert_eq!(status, Status::BadRequest, "{body}");
    assert!(body.contains("InvalidOperation"), "{body}");
    let (status, body) = set_chat(&s.harness, &s.member_session, &made, "").await;
    assert_eq!(status, Status::Forbidden, "{body}");
}

#[rocket::async_test]
async fn a_new_channel_cannot_bring_its_own_chat() {
    let s = setup().await;
    let response = s
        .harness
        .client
        .post(format!("/servers/{}/channels", s.server.id))
        .header(ContentType::JSON)
        .header(Header::new(
            "x-session-token",
            s.owner_session.token.to_string(),
        ))
        .body(
            json!({ "type": "Voice", "name": "Room", "voice": { "chat": s.text.id() } })
                .to_string(),
        )
        .dispatch()
        .await;
    assert_eq!(response.status(), Status::Ok);
    let made: v0::Channel = response.into_json().await.unwrap();
    let made: Channel = made.into();
    assert_eq!(stored_chat(&s.harness, &made).await, None);
}
