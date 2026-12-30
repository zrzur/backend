//! The status line of a voice room: one short line under its name that says
//! what the people in it are doing.
use revolt_database::{
    events::client::EventV1,
    util::{
        automod::{check_message, Check},
        permissions::DatabasePermissionQuery,
        reference::Reference,
        validation::validation_failed,
    },
    voice::{clear_voice_status, is_in_voice_channel, is_stage_channel, set_voice_status, UserVoiceChannel},
    Channel, Database, User,
};
use revolt_models::v0;
use revolt_permissions::{calculate_channel_permissions, ChannelPermission};
use revolt_result::{create_error, Result};
use rocket::{serde::json::Json, State};
use rocket_empty::EmptyResponse;
use validator::Validate;

/// # Set Voice Status
///
/// Set or clear the status line of a server's voice room. The people in the
/// room who may speak there change it, and anyone with Manage Channel. It goes
/// when the last person leaves; stages have a topic instead.
#[openapi(tag = "Voice")]
#[put("/<target>/voice_status", data = "<data>")]
pub async fn set_status(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
    data: Json<v0::DataVoiceStatus>,
) -> Result<EmptyResponse> {
    let data = data.into_inner();
    data.validate().map_err(|error| validation_failed(&error))?;

    let channel = target.as_channel(db).await?;
    let mut query = DatabasePermissionQuery::new(db, &user).channel(&channel);
    let permissions = calculate_channel_permissions(&mut query).await;
    permissions.throw_if_lacking_channel_permission(ChannelPermission::ViewChannel)?;

    let (Channel::TextChannel { voice: Some(_), .. }, Some(server_id)) = (&channel, channel.server()) else {
        return Err(create_error!(InvalidOperation));
    };
    if is_stage_channel(&channel) {
        return Err(create_error!(InvalidOperation));
    }
    if !permissions.has(ChannelPermission::ManageChannel as u64) {
        if !is_in_voice_channel(&user.id, &UserVoiceChannel::from_channel(&channel)).await? {
            return Err(create_error!(NotConnected));
        }
        permissions.throw_if_lacking_channel_permission(ChannelPermission::Speak)?;
    }

    // one line, whatever was pasted
    let status = data.status.unwrap_or_default().split_whitespace().collect::<Vec<_>>().join(" ");
    let status = (!status.is_empty()).then_some(status);
    if let Some(status) = &status {
        // everyone who sees the room reads it, like a message
        if revolt_database::check_platform_words(db, status).await?.is_some() {
            return Err(create_error!(InvalidOperation));
        }
        let server = db.fetch_server(server_id).await?;
        let member = db.fetch_member(server_id, &user.id).await.ok();
        check_message(db, &server, channel.id(), &user, member.as_ref(), status, Check::Edit).await?;
        if !set_voice_status(channel.id(), status).await? {
            return Err(create_error!(NotConnected));
        }
    } else {
        clear_voice_status(channel.id()).await?;
    }

    EventV1::VoiceStatusUpdate {
        id: channel.id().to_string(),
        status,
        user: user.id,
    }
    .p(channel.id().to_string())
    .await;
    Ok(EmptyResponse)
}

#[cfg(test)]
mod test {
    use crate::{
        rocket,
        util::test::{PubSubTestHelper, TestHarness},
    };
    use revolt_database::{
        events::client::EventV1,
        iso8601_timestamp::Timestamp,
        voice::{create_voice_state, delete_voice_state, get_channel_voice_state, get_voice_status, UserVoiceChannel},
        Channel, Member,
    };
    use revolt_models::v0;
    use rocket::http::{ContentType, Header, Status};

    #[rocket::async_test]
    async fn a_rooms_status_belongs_to_its_call() {
        let harness = TestHarness::new().await;
        let (_, owner_session, owner) = harness.new_user().await;
        let (_, session, member) = harness.new_user().await;
        let (mut server, _) = harness.new_server(&owner).await;
        Member::create(&harness.db, &server, &member, None).await.expect("member");
        let room = Channel::create_server_channel(
            &harness.db,
            &mut server,
            v0::DataCreateServerChannel {
                channel_type: v0::LegacyServerChannelType::Voice,
                name: "Voice".to_string(),
                description: None,
                nsfw: Some(false),
                voice: Some(v0::VoiceInformation::default()),
                announcement: None,
                category: None,
                private: None,
            },
            true,
        )
        .await
        .expect("room");
        let call = UserVoiceChannel::from_channel(&room);
        let put = |token: &str, status: &str| {
            harness
                .client
                .put(format!("/channels/{}/voice_status", room.id()))
                .header(ContentType::JSON)
                .header(Header::new("x-session-token", token.to_string()))
                .body(serde_json::json!({ "status": status }).to_string())
        };

        // nobody is in the room: not even its owner writes one
        for token in [&session.token, &owner_session.token] {
            let response = put(token, "Ranked").dispatch().await;
            assert_ne!(response.status(), Status::NoContent);
        }
        assert_eq!(get_voice_status(room.id()).await.unwrap(), None);

        create_voice_state(&call, &member.id, Timestamp::now_utc()).await.unwrap();
        let mut events = PubSubTestHelper::new(room.id()).await;
        let response = put(&session.token, "  Ranked,\n one seat left ").dispatch().await;
        assert_eq!(response.status(), Status::NoContent);
        let event = events
            .wait_for_event(|event| matches!(event, EventV1::VoiceStatusUpdate { .. }))
            .await;
        let EventV1::VoiceStatusUpdate { status, user, .. } = event else {
            unreachable!()
        };
        assert_eq!(status.as_deref(), Some("Ranked, one seat left"));
        assert_eq!(user, member.id);
        // who comes later reads it with the room
        let state = get_channel_voice_state(&call).await.unwrap().unwrap();
        assert_eq!(state.status.as_deref(), Some("Ranked, one seat left"));

        let response = put(&session.token, &"a".repeat(101)).dispatch().await;
        assert_eq!(response.status(), Status::BadRequest);

        // the owner is not in the call and may still clear it
        let response = put(&owner_session.token, "").dispatch().await;
        assert_eq!(response.status(), Status::NoContent);
        assert_eq!(get_voice_status(room.id()).await.unwrap(), None);

        // the last one out takes it along
        put(&owner_session.token, "Film night").dispatch().await;
        assert!(get_voice_status(room.id()).await.unwrap().is_some());
        delete_voice_state(&call, &member.id).await.unwrap();
        assert_eq!(get_voice_status(room.id()).await.unwrap(), None);
    }
}
