use revolt_config::config;
use revolt_database::{
    util::{message_requests, permissions::perms, reference::Reference},
    voice::{
        clear_voice_reentry, finish_closing, get_channel_node, get_voice_channel_members,
        is_voice_reentry_revoked, is_voice_seat_taken_over, leave_other_voice_channels,
        claim_channel_node, raise_if_in_voice, set_call_notification_recipients,
        voice_room_limit, UserVoiceChannel, VoiceClient, VOICE_ROOM_MAX_USERS,
    },
    Channel, Database, User,
};
use revolt_models::v0;
use revolt_permissions::{calculate_channel_permissions, ChannelPermission};
use revolt_result::{create_error, Result};
use validator::Validate;

use rocket::{serde::json::Json, State};

/// An end-to-end encrypted chat's call (proposal 0029): the instance
/// offers encrypted calls and this DM or group has an MLS group. Clients
/// then encrypt every frame or refuse to join; they never fall back to plain.
pub async fn call_is_encrypted(db: &Database, channel: &Channel) -> Result<bool> {
    let config = config().await;
    if !config.features.e2ee.enabled || !config.features.e2ee.calls {
        return Ok(false);
    }
    if !matches!(channel, Channel::DirectMessage { .. } | Channel::Group { .. }) {
        return Ok(false);
    }
    Ok(db.fetch_e2ee_epoch(channel.id()).await? > 0)
}

/// # Join Call
///
/// Asks the voice server for a token to join the call.
#[openapi(tag = "Voice")]
#[post("/<target>/join_call", data = "<data>")]
pub async fn call(
    db: &State<Database>,
    voice_client: &State<VoiceClient>,
    user: User,
    target: Reference<'_>,
    data: Json<v0::DataJoinCall>,
) -> Result<Json<v0::CreateVoiceUserResponse>> {
    if !voice_client.is_enabled() {
        return Err(create_error!(LiveKitUnavailable));
    }

    // the list goes to Redis as it is: not unbounded
    data.validate()
        .map_err(|error| revolt_database::util::validation::validation_failed(&error))?;
    let v0::DataJoinCall {
        node,
        force_disconnect,
        recipients,
        previous_session,
    } = data.into_inner();

    if user.bot.is_some() && force_disconnect == Some(true) {
        return Err(create_error!(IsBot));
    }

    let channel = target.as_channel(db).await?;

    let Some(voice_info) = channel.voice() else {
        return Err(create_error!(NotAVoiceChannel));
    };

    // A message request the other person has not accepted: no call. It
    // rang them and pushed a call notification past the request, which is
    // there to shield them from strangers (owner, 2026-11-29). Said before
    // the permission check, so the sender learns why and not "no Connect".
    if matches!(
        &channel,
        revolt_database::Channel::DirectMessage { request_for: Some(_), .. }
    ) && !message_requests::is_request_for(&channel, &user.id)
    {
        return Err(create_error!(NotFriends));
    }

    let mut permissions = perms(db, &user).channel(&channel);

    let current_permissions = calculate_channel_permissions(&mut permissions).await;
    current_permissions.throw_if_lacking_channel_permission(ChannelPermission::Connect)?;

    // Mature channels are for adults only
    revolt_database::util::age::assert_can_view_channel(db, &user, &channel).await?;

    // The server's verification level (members without a role)
    revolt_database::util::verification::assert_can_talk(db, &user, &channel).await?;

    // The person the request is for may call: that accepts it, as a reply
    // does, once the checks above have let them in
    if message_requests::is_request_for(&channel, &user.id) {
        message_requests::accept_on_reply(db, &channel, &user).await;
    }

    // A device rejoining after a network drop must not push out the tab or
    // device the user joined from meanwhile. LiveKit would otherwise accept
    // its old token and replace the newer session of the same identity.
    // Nor may it undo a moderator disconnect/move or a switch to another
    // room that happened while it was offline (those revoke re-entry).
    if let Some(previous_session) = &previous_session {
        if is_voice_seat_taken_over(&user.id, previous_session).await? {
            return Err(create_error!(AlreadyConnected));
        }
        if is_voice_reentry_revoked(channel.id(), &user.id).await? {
            return Err(create_error!(NotConnected));
        }
    }

    let user_voice_channel = UserVoiceChannel::from_channel(&channel);

    // Occupancy is Redis `vc_members` (updated by voice-ingress on LiveKit
    // participant_joined). Exclude this user so a reconnect is not blocked by
    // their own seat. As on Discord, members with Move Members in this channel
    // may exceed the limit; the server owner and Administrators hold it
    // through GrantAllSafe.
    // in a tournament's commentary room: the commentator's screen share
    // limits, and whether a listener takes the screen share
    let mut commentary = revolt_database::CommentaryJoin::default();
    {
        let others: Vec<String> = get_voice_channel_members(&user_voice_channel)
            .await?
            .unwrap_or_default()
            .into_iter()
            .filter(|id| id.as_str() != user.id)
            .collect();
        let occupancy = others.len();

        // a tournament's commentary room holds a set number of listeners
        if channel.server().is_some() {
            commentary = revolt_database::check_commentary_listener(
                db,
                channel.id(),
                &user,
                &others,
                None,
            )
            .await?;
        }

        // a room never holds more than VOICE_ROOM_MAX_USERS, for anyone
        if occupancy >= VOICE_ROOM_MAX_USERS {
            return Err(create_error!(CannotJoinCall));
        }
        // a temporary room's owner always gets into their own room
        if occupancy >= voice_room_limit(voice_info.max_users)
            && !current_permissions.has(ChannelPermission::MoveMembers as u64)
            && voice_info.temporary.as_deref() != Some(user.id.as_str())
        {
            return Err(create_error!(CannotJoinCall));
        }
    }

    let config = config().await;

    let node = match get_channel_node(channel.id()).await? {
        Some(existing) => existing,
        None => {
            let wanted = node.ok_or_else(|| create_error!(UnknownNode))?;
            if !config.hosts.livekit.contains_key(&wanted) {
                return Err(create_error!(UnknownNode));
            }
            // the first join picks the node, once (see claim_channel_node)
            claim_channel_node(channel.id(), &wanted).await?
        }
    };

    let node_host = config
        .hosts
        .livekit
        .get(&node)
        .ok_or_else(|| create_error!(UnknownNode))?
        .clone();

    if force_disconnect == Some(true) {
        // Joining a channel leaves the previous one, in any server, DM or
        // group, also when it was joined from another tab or device. A
        // rejoin of the same channel keeps its seat: LiveKit replaces the
        // older session of the same identity itself.
        leave_other_voice_channels(voice_client, &user.id, channel.id(), None).await?;
    } else {
        raise_if_in_voice(&user, &user_voice_channel).await?;
    }

    let e2ee = call_is_encrypted(db, &channel).await?;

    let token = voice_client
        .create_token(&node, db, &user, current_permissions, &channel)
        .await?;

    // the room of before still has to close: first that
    finish_closing(voice_client, channel.id()).await?;
    let room = voice_client.create_room(&node, &channel).await?;

    // A moderator disconnect revokes the previous token. An authorized join_call
    // is the supported way back in, and is not a cooldown: after everything
    // above that can refuse.
    clear_voice_reentry(channel.id(), &user.id).await?;

    log::debug!("Created room {}", room.name);

    // a commentator in: the broadcast starts now (only once the join went
    // through, so a refused join never puts a room on air)
    revolt_database::commentary_joined(db, &commentary).await;

    if let Some(recipients) = recipients {
        if room.num_participants == 0 && !recipients.is_empty() {
            set_call_notification_recipients(channel.id(), &user.id, &recipients).await?;
        }
    }

    Ok(Json(v0::CreateVoiceUserResponse {
        token,
        url: node_host.clone(),
        screen_quality: commentary.screen_quality,
        screen_max_bitrate: commentary.screen_max_bitrate,
        video: commentary.video,
        e2ee: e2ee.then_some(true),
    }))
}

#[cfg(test)]
mod test {
    use crate::{
        rocket,
        util::test::{PubSubTestHelper, TestHarness},
    };
    use revolt_database::{
        Channel, Member, Message, PartialMember, Server, Session,
        events::client::EventV1,
        iso8601_timestamp::Timestamp,
        voice::{
            UserVoiceChannel, create_voice_state, delete_voice_state, get_user_voice_channels,
            get_voice_state, is_voice_reentry_revoked, revoke_voice_reentry, set_channel_node,
            set_voice_session,
        },
    };
    use revolt_models::v0;
    use revolt_permissions::{ChannelPermission, OverrideField};
    use rocket::http::{ContentType, Header, Status};

    /// A DM with an MLS group, a DM without one, and a server channel with a
    /// group by mistake; `enabled` and `calls` as given (0029)
    async fn encrypted_call_setup(
        enabled: Option<bool>,
        calls: Option<bool>,
    ) -> (TestHarness, Channel, Channel, Channel) {
        use revolt_database::E2eeCommit;
        if enabled.is_some() || calls.is_some() {
            revolt_config::overwrite_config(move |config| {
                if let Some(enabled) = enabled {
                    config.features.e2ee.enabled = enabled;
                }
                if let Some(calls) = calls {
                    config.features.e2ee.calls = calls;
                }
            })
            .await;
        }
        let harness = TestHarness::new().await;
        let (_, _, a) = harness.new_user().await;
        let (_, _, b) = harness.new_user().await;
        let dm = |id: String| Channel::DirectMessage {
            id,
            active: true,
            recipients: vec![a.id.clone(), b.id.clone()],
            last_message_id: None,
            started_by: vec![],
            stopped_by: vec![],
            request_for: None,
            request_spam: false,
        };
        let encrypted = dm(ulid::Ulid::new().to_string());
        let plain = dm(ulid::Ulid::new().to_string());
        harness.db.insert_channel(&encrypted).await.unwrap();
        harness.db.insert_channel(&plain).await.unwrap();
        let (_, mut channels) = harness.new_server(&a).await;
        let server_channel = channels.remove(0);
        for channel in [encrypted.id(), server_channel.id()] {
            let commit = E2eeCommit {
                id: ulid::Ulid::new().to_string(),
                channel: channel.to_string(),
                epoch: 0,
                device: "device".into(),
                data: "AA==".into(),
                created_at: 0,
            };
            assert!(harness.db.accept_e2ee_commit(&commit, None).await.unwrap());
        }
        (harness, encrypted, plain, server_channel)
    }

    #[rocket::async_test]
    async fn encrypted_calls_are_off_by_default() {
        let (harness, encrypted, _, _) = encrypted_call_setup(None, None).await;
        assert!(!super::call_is_encrypted(&harness.db, &encrypted).await.unwrap());
    }

    #[rocket::async_test]
    async fn encrypted_messages_alone_do_not_encrypt_calls() {
        let (harness, encrypted, _, _) = encrypted_call_setup(Some(true), None).await;
        assert!(!super::call_is_encrypted(&harness.db, &encrypted).await.unwrap());
    }

    #[rocket::async_test]
    async fn calls_need_encryption_switched_on() {
        let (harness, encrypted, _, _) = encrypted_call_setup(Some(false), Some(true)).await;
        assert!(!super::call_is_encrypted(&harness.db, &encrypted).await.unwrap());
    }

    #[rocket::async_test]
    async fn only_an_encrypted_dm_or_group_has_an_encrypted_call() {
        let (harness, encrypted, plain, server_channel) =
            encrypted_call_setup(Some(true), Some(true)).await;
        assert!(super::call_is_encrypted(&harness.db, &encrypted).await.unwrap());
        // nobody encrypted this DM yet (no MLS group): a plain call
        assert!(!super::call_is_encrypted(&harness.db, &plain).await.unwrap());
        // a server channel never is, even with a group by mistake
        assert!(!super::call_is_encrypted(&harness.db, &server_channel).await.unwrap());
    }

    async fn voice_channel(harness: &TestHarness, server: &mut Server) -> Channel {
        limited_voice_channel(harness, server, None).await
    }

    async fn limited_voice_channel(
        harness: &TestHarness,
        server: &mut Server,
        max_users: Option<usize>,
    ) -> Channel {
        Channel::create_server_channel(
            &harness.db,
            server,
            v0::DataCreateServerChannel {
                channel_type: v0::LegacyServerChannelType::Voice,
                name: "Voice".to_string(),
                description: None,
                nsfw: Some(false),
                voice: Some(v0::VoiceInformation { max_users, stage: false, ..Default::default() }),
                announcement: None,
                category: None,
                private: None,
            },
            true,
        )
        .await
        .expect("`Channel`")
    }

    async fn join(harness: &TestHarness, session: &Session, channel: &Channel) -> Status {
        rejoin(harness, session, channel, None).await.0
    }

    async fn rejoin(
        harness: &TestHarness,
        session: &Session,
        channel: &Channel,
        previous_session: Option<&str>,
    ) -> (Status, String) {
        let response = harness
            .client
            .post(format!("/channels/{}/join_call", channel.id()))
            .header(ContentType::JSON)
            .header(Header::new("x-session-token", session.token.to_string()))
            .body(
                json!({
                    "node": "voicetest",
                    "force_disconnect": true,
                    "previous_session": previous_session,
                })
                .to_string(),
            )
            .dispatch()
            .await;
        let status = response.status();
        let body = response.into_string().await.unwrap_or_default();
        if status != Status::Ok {
            eprintln!("join_call: {body}");
        }
        (status, body)
    }

    async fn member_in_voice_server(harness: &TestHarness) -> (Session, String, Channel) {
        let (_, session, user) = harness.new_user().await;
        let (mut server, _) = harness.new_server(&user).await;
        let channel = voice_channel(harness, &mut server).await;
        Member::create(&harness.db, &server, &user, None)
            .await
            .unwrap();
        sit_in(&channel, &user.id).await;
        (session, user.id, channel)
    }

    #[rocket::async_test]
    async fn rejoin_after_drop_keeps_own_seat() {
        let harness = TestHarness::new().await;
        let (session, user_id, channel) = member_in_voice_server(&harness).await;
        set_voice_session(channel.id(), &user_id, "PA_this_device")
            .await
            .unwrap();

        let (status, body) = rejoin(&harness, &session, &channel, Some("PA_this_device")).await;
        assert_eq!(status, Status::Ok, "{body}");
    }

    #[rocket::async_test]
    async fn rejoin_after_drop_does_not_push_out_newer_device() {
        let harness = TestHarness::new().await;
        let (session, user_id, channel) = member_in_voice_server(&harness).await;
        // another tab/device joined while this one was offline
        set_voice_session(channel.id(), &user_id, "PA_newer_device")
            .await
            .unwrap();

        let (status, body) = rejoin(&harness, &session, &channel, Some("PA_old_device")).await;
        assert_ne!(status, Status::Ok);
        assert!(body.contains("AlreadyConnected"), "{body}");
        // the newer device keeps its seat
        assert_eq!(
            get_user_voice_channels(&user_id).await.unwrap(),
            vec![UserVoiceChannel::from_channel(&channel)]
        );
    }

    #[rocket::async_test]
    async fn rejoin_after_drop_respects_moderator_disconnect() {
        let harness = TestHarness::new().await;
        let (session, user_id, channel) = member_in_voice_server(&harness).await;
        delete_voice_state(&UserVoiceChannel::from_channel(&channel), &user_id)
            .await
            .unwrap();
        revoke_voice_reentry(channel.id(), &user_id).await.unwrap();

        let (status, body) = rejoin(&harness, &session, &channel, Some("PA_old_device")).await;
        assert_ne!(status, Status::Ok);
        assert!(body.contains("NotConnected"), "{body}");
        // still revoked: the stale token stays useless
        assert!(
            is_voice_reentry_revoked(channel.id(), &user_id)
                .await
                .unwrap()
        );

        // an explicit join is still the way back in
        assert_eq!(join(&harness, &session, &channel).await, Status::Ok);
    }

    async fn sit_in(channel: &Channel, user_id: &str) -> UserVoiceChannel {
        let seat = UserVoiceChannel::from_channel(channel);
        set_channel_node(channel.id(), "voicetest").await.unwrap();
        create_voice_state(&seat, user_id, Timestamp::now_utc())
            .await
            .unwrap();
        seat
    }

    #[rocket::async_test]
    async fn joining_leaves_voice_channel_in_other_server() {
        let harness = TestHarness::new().await;
        let (_, session, user) = harness.new_user().await;
        let (mut first, _) = harness.new_server(&user).await;
        let (mut second, _) = harness.new_server(&user).await;
        let old = voice_channel(&harness, &mut first).await;
        let new = voice_channel(&harness, &mut second).await;
        Member::create(&harness.db, &second, &user, None)
            .await
            .unwrap();

        sit_in(&old, &user.id).await;
        let mut pubsub = PubSubTestHelper::new(old.id()).await;

        assert_eq!(join(&harness, &session, &new).await, Status::Ok);

        assert!(
            get_user_voice_channels(&user.id)
                .await
                .unwrap()
                .iter()
                .all(|channel| channel.id != old.id())
        );
        // the old tab's LiveKit reconnect must not take the seat back
        assert!(is_voice_reentry_revoked(old.id(), &user.id).await.unwrap());
        assert!(!is_voice_reentry_revoked(new.id(), &user.id).await.unwrap());

        pubsub
            .wait_for_event(|event| {
                matches!(event, EventV1::VoiceChannelLeave { id, user: left }
                    if id == old.id() && left == &user.id)
            })
            .await;
    }

    #[rocket::async_test]
    async fn joining_server_voice_leaves_group_call() {
        let harness = TestHarness::new().await;
        let (_, session, user) = harness.new_user().await;
        let group = Channel::create_group(
            &harness.db,
            v0::DataCreateGroup {
                ..Default::default()
            },
            user.id.clone(),
        )
        .await
        .unwrap();
        let (mut server, _) = harness.new_server(&user).await;
        let new = voice_channel(&harness, &mut server).await;
        Member::create(&harness.db, &server, &user, None)
            .await
            .unwrap();

        sit_in(&group, &user.id).await;

        assert_eq!(join(&harness, &session, &new).await, Status::Ok);
        assert!(get_user_voice_channels(&user.id).await.unwrap().is_empty());
    }

    #[rocket::async_test]
    async fn late_leave_of_previous_channel_keeps_current_state() {
        let harness = TestHarness::new().await;
        let (_, _, user) = harness.new_user().await;
        let (mut server, _) = harness.new_server(&user).await;
        let old = voice_channel(&harness, &mut server).await;
        let new = voice_channel(&harness, &mut server).await;

        let old_seat = sit_in(&old, &user.id).await;
        let new_seat = sit_in(&new, &user.id).await;

        // participant_left for the old room arrives after the new join
        delete_voice_state(&old_seat, &user.id).await.unwrap();

        assert!(
            get_voice_state(&new_seat, &user.id)
                .await
                .unwrap()
                .is_some()
        );
        assert_eq!(
            get_user_voice_channels(&user.id).await.unwrap(),
            vec![new_seat.clone()]
        );

        delete_voice_state(&new_seat, &user.id).await.unwrap();
        assert!(
            get_voice_state(&new_seat, &user.id)
                .await
                .unwrap()
                .is_none()
        );
    }

    // owner, 2026-11-29: a stranger's message request rang the person it
    // was for, with a call notification, past the request
    #[rocket::async_test]
    async fn a_message_request_cannot_ring_the_person_it_is_for() {
        let harness = TestHarness::new().await;
        let (_, sender_session, sender) = harness.new_user().await;
        let (_, _, recipient) = harness.new_user().await;
        let dm = Channel::create_dm_with_request(
            &harness.db,
            &sender,
            &recipient,
            Some(recipient.id.clone()),
        )
        .await
        .unwrap();

        let (status, body) = rejoin(&harness, &sender_session, &dm, None).await;
        assert_eq!(status, Status::Forbidden, "{body}");
        assert!(body.contains("NotFriends"), "{body}");
    }

    #[rocket::async_test]
    async fn the_person_a_request_is_for_may_call_and_that_accepts_it() {
        let harness = TestHarness::new().await;
        let (_, _, sender) = harness.new_user().await;
        let (_, recipient_session, recipient) = harness.new_user().await;
        let dm = Channel::create_dm_with_request(
            &harness.db,
            &sender,
            &recipient,
            Some(recipient.id.clone()),
        )
        .await
        .unwrap();
        // a request is made by writing: the sender's message is what lets
        // the person it is for answer, by message or by call
        harness
            .db
            .insert_message(&Message {
                id: ulid::Ulid::new().to_string(),
                channel: dm.id().to_string(),
                author: sender.id.clone(),
                content: Some("hello".to_string()),
                ..Default::default()
            })
            .await
            .unwrap();

        let (status, body) = rejoin(&harness, &recipient_session, &dm, None).await;
        assert_eq!(status, Status::Ok, "{body}");
        let dm = harness.db.fetch_channel(dm.id()).await.unwrap();
        assert!(
            matches!(dm, Channel::DirectMessage { request_for: None, .. }),
            "{dm:?}"
        );
    }

    // owner, 2026-11-29: a person blocked during a call kept talking
    #[rocket::async_test]
    async fn blocking_someone_takes_both_out_of_your_call() {
        let harness = TestHarness::new().await;
        let (_, session, user) = harness.new_user().await;
        let (_, _, other) = harness.new_user().await;
        let dm = Channel::create_dm(&harness.db, &user, &other).await.unwrap();
        let seat = sit_in(&dm, &user.id).await;
        sit_in(&dm, &other.id).await;

        let response = harness
            .client
            .put(format!("/users/{}/block", other.id))
            .header(Header::new("x-session-token", session.token.to_string()))
            .dispatch()
            .await;
        assert_eq!(response.status(), Status::Ok);

        assert!(get_voice_state(&seat, &other.id).await.unwrap().is_none());
        assert!(get_voice_state(&seat, &user.id).await.unwrap().is_none());
        assert!(is_voice_reentry_revoked(dm.id(), &other.id).await.unwrap());
    }

    /// A voice channel limited to one person, with someone else already in
    /// it, and the server's owner (who is also a member).
    async fn full_voice_channel(harness: &TestHarness) -> (Server, Channel, Session) {
        let (_, owner_session, owner) = harness.new_user().await;
        let (mut server, _) = harness.new_server(&owner).await;
        let channel = limited_voice_channel(harness, &mut server, Some(1)).await;
        let server = harness.db.fetch_server(&server.id).await.unwrap();
        Member::create(&harness.db, &server, &owner, None)
            .await
            .unwrap();

        let (_, _, sitting) = harness.new_user().await;
        Member::create(&harness.db, &server, &sitting, None)
            .await
            .unwrap();
        sit_in(&channel, &sitting.id).await;

        (server, channel, owner_session)
    }

    /// A new member of the server, holding one role that allows `allow`
    async fn member_with_role(
        harness: &TestHarness,
        server: &Server,
        allow: Option<ChannelPermission>,
    ) -> Session {
        let (_, session, user) = harness.new_user().await;
        let (mut member, _) = Member::create(&harness.db, server, &user, None)
            .await
            .unwrap();

        if let Some(allow) = allow {
            let role = harness
                .new_role(
                    server,
                    1,
                    Some(OverrideField {
                        a: allow as i64,
                        d: 0,
                    }),
                )
                .await;
            member
                .update(
                    &harness.db,
                    PartialMember {
                        roles: Some(vec![role.id.clone()]),
                        ..Default::default()
                    },
                    vec![],
                )
                .await
                .unwrap();
        }

        session
    }

    #[rocket::async_test]
    async fn full_channel_refuses_a_normal_member() {
        let harness = TestHarness::new().await;
        let (server, channel, _) = full_voice_channel(&harness).await;
        let session = member_with_role(&harness, &server, None).await;

        let (status, body) = rejoin(&harness, &session, &channel, None).await;
        assert_ne!(status, Status::Ok);
        assert!(body.contains("CannotJoinCall"), "{body}");
    }

    #[rocket::async_test]
    async fn a_refused_join_does_not_undo_a_disconnect() {
        let harness = TestHarness::new().await;
        let (server, channel, _) = full_voice_channel(&harness).await;
        let session = member_with_role(&harness, &server, None).await;
        revoke_voice_reentry(channel.id(), &session.user_id).await.unwrap();

        let (status, body) = rejoin(&harness, &session, &channel, None).await;
        assert!(status != Status::Ok && body.contains("CannotJoinCall"), "{body}");
        assert!(is_voice_reentry_revoked(channel.id(), &session.user_id).await.unwrap());
    }

    #[rocket::async_test]
    async fn full_channel_refuses_a_channel_manager_without_move_members() {
        let harness = TestHarness::new().await;
        let (server, channel, _) = full_voice_channel(&harness).await;
        let session =
            member_with_role(&harness, &server, Some(ChannelPermission::ManageChannel)).await;

        let (status, body) = rejoin(&harness, &session, &channel, None).await;
        assert_ne!(status, Status::Ok);
        assert!(body.contains("CannotJoinCall"), "{body}");
    }

    #[rocket::async_test]
    async fn full_channel_admits_the_server_owner() {
        let harness = TestHarness::new().await;
        let (_, channel, owner_session) = full_voice_channel(&harness).await;

        let (status, body) = rejoin(&harness, &owner_session, &channel, None).await;
        assert_eq!(status, Status::Ok, "{body}");
    }

    #[rocket::async_test]
    async fn full_channel_admits_a_member_with_move_members() {
        let harness = TestHarness::new().await;
        let (server, channel, _) = full_voice_channel(&harness).await;
        let session =
            member_with_role(&harness, &server, Some(ChannelPermission::MoveMembers)).await;

        let (status, body) = rejoin(&harness, &session, &channel, None).await;
        assert_eq!(status, Status::Ok, "{body}");
    }

    #[rocket::async_test]
    async fn full_channel_admits_an_administrator() {
        let harness = TestHarness::new().await;
        let (server, channel, _) = full_voice_channel(&harness).await;
        let session =
            member_with_role(&harness, &server, Some(ChannelPermission::Administrator)).await;

        let (status, body) = rejoin(&harness, &session, &channel, None).await;
        assert_eq!(status, Status::Ok, "{body}");
    }
}
