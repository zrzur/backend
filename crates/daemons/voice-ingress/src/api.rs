use livekit_api::{access_token::TokenVerifier, webhooks::WebhookReceiver};
use livekit_protocol::{TrackType, WebhookEvent};
use revolt_database::{
    events::client::{EventV1, RingEndReason},
    iso8601_timestamp::{Duration, Timestamp},
    util::reference::Reference,
    voice::{
        capture_after_leave, create_voice_state, delete_channel_voice_state, delete_voice_state,
        get_call_notification_recipients, get_user_moved_from_voice, get_user_moved_to_voice,
        get_user_voice_channels, get_voice_channel_members, get_voice_state,
        is_call_in_progress, is_stale_voice_session, is_voice_reentry_revoked,
        leave_other_voice_channels,
        hand_over_temporary_room, may_join_room, take_out_of_room, was_moved_in,
        set_channel_call_started_system_message, set_voice_session, sync_user_voice_permissions,
        update_voice_state_tracks, RoomMetadata,
        UserVoiceChannel, VoiceClient, announce_ring_end, is_current_ring, mark_call_answered,
        note_ring_deadline, start_ringing, stop_ringing, take_ringing, RING_TIMEOUT_SECS,
    },
    Channel, Database, SystemMessage, AMQP,
};
use revolt_models::v0;
use revolt_result::{ErrorType, Result, ToRevoltError};
use rocket::{post, State};
use rocket_empty::EmptyResponse;
use ulid::Ulid;

use crate::guard::AuthHeader;

/// Nobody who may not be here: out, and tried again until it is done
/// (removals.rs of the database crate), so the webhook can be acknowledged.
/// Fails only when that could not be noted: LiveKit then sends it again.
async fn refuse(
    voice_client: &VoiceClient,
    node: &str,
    user_id: &str,
    channel_id: &str,
    session: Option<&str>,
) -> Result<EmptyResponse> {
    log::info!("{user_id} may not be in the voice room {channel_id}: out");
    take_out_of_room(voice_client, Some(node), channel_id, user_id, session).await?;
    Ok(EmptyResponse)
}

/// The number of pixels of a frame. Wide enough that no size wraps around
/// (a product of two `u32` does, and a wrapped one passes any limit).
fn pixels(width: u32, height: u32) -> u64 {
    u64::from(width) * u64::from(height)
}

#[post("/<node>", data = "<body>")]
pub async fn ingress(
    db: &State<Database>,
    voice_client: &State<VoiceClient>,
    amqp: &State<AMQP>,
    node: &str,
    auth_header: AuthHeader<'_>,
    body: &str,
) -> Result<EmptyResponse> {
    // names, pictures and who talks to whom: never above the finest level
    log::trace!("received event: {body}");

    let config = revolt_config::config().await;

    let node_info = config
        .api
        .livekit
        .nodes
        .get(node)
        .to_internal_error()
        .inspect_err(|_| {
            log::error!("Unknown node {node}, make sure livekit has the correct node name set and matches `hosts.livekit` and `api.livekit.nodes` in the Revolt config.")
        })?;

    let webhook_receiver = WebhookReceiver::new(TokenVerifier::with_api_key(
        &node_info.key,
        &node_info.secret,
    ));

    let event = webhook_receiver
        .receive(body, &auth_header)
        .to_internal_error()?;

    handle(db, voice_client, amqp, node, event).await
}

/// What a webhook of a node means, once it is known to be the node's
async fn handle(
    db: &Database,
    voice_client: &VoiceClient,
    amqp: &AMQP,
    node: &str,
    event: WebhookEvent,
) -> Result<EmptyResponse> {
    let channel_id = event.room.as_ref().map(|r| &r.name);
    let user_id = event.participant.as_ref().map(|r| &r.identity);
    let session = event.participant.as_ref().map(|r| r.sid.as_str());
    let room_metadata = if let Some(room) = event.room.as_ref() {
        serde_json::from_str::<RoomMetadata>(&room.metadata).ok()
    } else {
        None
    };

    match event.event.as_str() {
        // User joined a channel
        "participant_joined" => {
            let channel_id = channel_id.to_internal_error()?;
            let user_id = user_id.to_internal_error()?;
            // a helper of the voice server itself (a recorder), not a person
            if event.participant.as_ref().is_some_and(|participant| participant.kind != 0) {
                return Ok(EmptyResponse);
            }

            // A moderator disconnect invalidates the previous token. join_call clears this.
            if is_voice_reentry_revoked(channel_id, user_id).await? {
                return refuse(voice_client, node, user_id, channel_id, session).await;
            }

            // the room was deleted, or the account, after the token was made
            let channel = match Reference::from_unchecked(channel_id).as_channel(db).await {
                Err(error) if matches!(error.error_type, ErrorType::NotFound) => {
                    return refuse(voice_client, node, user_id, channel_id, session).await;
                }
                channel => channel?,
            };
            let voice_channel = UserVoiceChannel::from_channel(&channel);

            let joined_at = Timestamp::UNIX_EPOCH
                .checked_add(Duration::seconds(event.created_at))
                .unwrap();

            let joined_user = match Reference::from_unchecked(user_id).as_user(db).await {
                Err(error) if matches!(error.error_type, ErrorType::NotFound) => {
                    return refuse(voice_client, node, user_id, channel_id, session).await;
                }
                user => user?,
            };
            // what join_call checked when it made the token, again
            let moved_in = was_moved_in(channel_id, user_id).await?;
            if !may_join_room(db, &joined_user, &channel, moved_in).await? {
                return refuse(voice_client, node, user_id, channel_id, session).await;
            }
            let moved_from = get_user_moved_to_voice(channel_id, user_id).await?;

            // One voice room per user (bots excepted). join_call already
            // leaves the previous room, but two tokens issued before either
            // connected, or another tab/device, can still reach LiveKit: the
            // newest participant keeps the seat.
            if joined_user.bot.is_none() {
                for other in get_user_voice_channels(user_id).await? {
                    if other.id == *channel_id {
                        continue;
                    }

                    if get_voice_state(&other, user_id)
                        .await?
                        .is_some_and(|state| state.joined_at > joined_at)
                    {
                        return refuse(voice_client, node, user_id, channel_id, session).await;
                    }
                }

                leave_other_voice_channels(
                    voice_client,
                    user_id,
                    channel_id,
                    moved_from.as_ref().map(|channel| channel.id.as_str()),
                )
                .await?;
            }

            if let Some(participant) = event.participant.as_ref() {
                set_voice_session(channel_id, user_id, &participant.sid).await?;
            }

            // the same person already had a seat here: another device of
            // theirs, or a rejoin after a drop. The call goes on; it is not
            // started again (it posted a second "call started" and rang the
            // others again; owner, 2026-11-29)
            // (a seat left over from an old call that ended without word
            // does not count: no call is going on then, and it rings)
            let already_seated = get_voice_state(&voice_channel, user_id).await?.is_some()
                && is_call_in_progress(channel_id).await.unwrap_or(false);

            let voice_state = create_voice_state(&voice_channel, user_id, joined_at).await?;

            // Tell everyone at once: the voice state is stored, so people who reload already
            // see this user. A later failure must never leave live clients without the join
            // (owner report 2026-11-09: people in a room not shown to others).
            // Only publish one event when a user is moved from one channel to another.
            if let Some(moved_from) = moved_from {
                // to both rooms: people who see only the one left kept the
                // person listed there (the leave from it is not sent)
                let from = moved_from.id;
                EventV1::VoiceChannelMove {
                    user: user_id.to_string(),
                    from: from.clone(),
                    to: channel_id.to_string(),
                    state: voice_state,
                }
                .p_broadcast(vec![from, channel_id.to_string()])
                .await;
            } else {
                EventV1::VoiceChannelJoin {
                    id: channel_id.to_string(),
                    state: voice_state,
                }
                .p(channel_id.to_string())
                .await;
            };

            // Room permissions (speak, video, screen) must match the user's channel
            // permissions. One retry; if it still fails, take the user out of the room rather
            // than leave them with LiveKit's defaults. The leave webhook then clears the state
            // and tells everyone.
            let mut synced = Ok(());
            for attempt in 1..=2 {
                synced = async {
                    let server = if let Some(server_id) = channel.server() {
                        Some(Reference::from_unchecked(server_id).as_server(db).await?)
                    } else {
                        None
                    };
                    sync_user_voice_permissions(
                        db,
                        voice_client,
                        node,
                        &joined_user,
                        &channel,
                        server.as_ref(),
                        None,
                    )
                    .await
                }
                .await;
                match &synced {
                    Ok(()) => break,
                    Err(error) => {
                        log::warn!("voice permission sync failed for {user_id} in {channel_id} (attempt {attempt}): {error:?}");
                        if attempt == 1 {
                            rocket::tokio::time::sleep(std::time::Duration::from_millis(300)).await;
                        }
                    }
                }
            }
            if let Err(error) = synced {
                revolt_config::capture_internal_error!(&error);
                log::error!("removing {user_id} from {channel_id}: voice permissions could not be applied");
                // not taken out now: tried again until it is
                return refuse(voice_client, node, user_id, channel_id, session).await;
            }

            let participants = voice_client.get_room_participants(node, channel_id).await?;
            // other people in the room: the voice server may still list this
            // user's previous session for a moment (a call started again
            // right after one ended), which is not someone else
            let others = participants
                .iter()
                .filter(|participant| participant.identity != *user_id)
                .count();

            // Someone joined a DM or group call that already had people in it:
            // the call is answered, and if they were being rung, that ends
            // (also on their other devices). Best effort: never fail the join.
            if others > 0
                && matches!(channel, Channel::DirectMessage { .. } | Channel::Group { .. })
            {
                if let Err(error) = mark_call_answered(channel_id).await {
                    log::warn!("could not mark {channel_id} answered: {error:?}");
                }
                if stop_ringing(channel_id, user_id).await.unwrap_or(false) {
                    announce_ring_end(
                        Some(amqp),
                        channel_id,
                        None,
                        vec![user_id.clone()],
                        RingEndReason::Answered,
                    )
                    .await;
                }
            }

            // a call log ("started a call that lasted …") only in DMs and
            // groups: in a server's voice room it only filled the chat
            // (owner, 2026-12-12)
            if others == 0
                && !already_seated
                && matches!(channel, Channel::DirectMessage { .. } | Channel::Group { .. })
            {
                let user = Reference::from_unchecked(user_id).as_user(db).await?;
                let message_id = Ulid::from_datetime(
                    Timestamp::UNIX_EPOCH
                        .checked_add(Duration::seconds(event.created_at))
                        .unwrap()
                        .into(),
                )
                .to_string();

                let mut call_started_message = SystemMessage::CallStarted {
                    by: user_id.to_string(),
                    finished_at: None,
                    missed: false,
                }
                .into_message(channel_id.clone());

                call_started_message.id = message_id;

                set_channel_call_started_system_message(channel_id, &call_started_message.id)
                    .await?;

                call_started_message
                    .send(
                        db,
                        Some(amqp),
                        v0::MessageAuthor::System {
                            username: &user.username,
                            avatar: user.avatar.as_ref().map(|file| file.id.as_ref()),
                        },
                        None,
                        None,
                        &channel,
                        false,
                    )
                    .await?;

                if let Channel::DirectMessage { recipients, .. }
                | Channel::Group { recipients, .. } = channel
                {
                    let call_recipients =
                        get_call_notification_recipients(channel_id, user_id).await?;
                    // nobody is rung by someone they ignore (util/ignore.rs):
                    // the call is there when they open the conversation
                    let everyone: Vec<String> = call_recipients
                        .clone()
                        .unwrap_or_else(|| recipients.clone());
                    let reachable = revolt_database::util::ignore::without_ignorers(
                        db, &user.id, &everyone,
                    )
                    .await;
                    let call_recipients = if reachable.len() == everyone.len() {
                        call_recipients
                    } else {
                        Some(reachable)
                    };

                    {
                        let call_recipients = if let Some(user_recipients) = call_recipients.clone()
                        {
                            user_recipients
                                .into_iter()
                                .filter(|user_id| {
                                    recipients.contains(user_id) && user_id != &user.id
                                })
                                .collect::<Vec<_>>()
                        } else {
                            recipients
                                .into_iter()
                                .filter(|user_id| user_id != &user.id)
                                .collect()
                        };

                        // ring them until they answer or decline, the call
                        // ends, or the ring times out
                        let ring_id = call_started_message.id.clone();
                        match start_ringing(channel_id, &ring_id, &user.id, &call_recipients).await {
                            Ok(()) => {
                                // the timer below lives in memory: the
                                // deadline in Redis outlives a restart
                                // (reconcile.rs ends rings past it)
                                if let Err(error) = note_ring_deadline(
                                    channel_id,
                                    &ring_id,
                                    &user.id,
                                    now_millis() + RING_TIMEOUT_SECS as i64 * 1000,
                                )
                                .await
                                {
                                    log::warn!("could not note the ring deadline in {channel_id}: {error:?}");
                                }
                                let amqp = amqp.clone();
                                let channel_id = channel_id.clone();
                                let initiator = user.id.clone();
                                rocket::tokio::spawn(async move {
                                    rocket::tokio::time::sleep(std::time::Duration::from_secs(
                                        RING_TIMEOUT_SECS,
                                    ))
                                    .await;
                                    if !is_current_ring(&channel_id, &ring_id).await.unwrap_or(false) {
                                        return;
                                    }
                                    let users = take_ringing(&channel_id).await.unwrap_or_default();
                                    announce_ring_end(
                                        Some(&amqp),
                                        &channel_id,
                                        Some(&initiator),
                                        users,
                                        RingEndReason::Missed,
                                    )
                                    .await;
                                });
                            }
                            Err(error) => log::warn!("could not ring in {channel_id}: {error:?}"),
                        }

                        EventV1::VoiceCallUpdate {
                            initiator_id: user.id.clone(),
                            channel_id: channel_id.clone(),
                            started_at: Some(joined_at),
                            ended: false,
                        }
                        // each person's own topic: their friends follow the
                        // public one and must not learn who calls them
                        .private_broadcast(call_recipients)
                        .await
                    }

                    if let Err(e) = amqp
                        .dm_call_updated(
                            &user.id,
                            channel_id,
                            Some(&joined_at.format_short()),
                            false,
                            call_recipients,
                        )
                        .await
                    {
                        revolt_config::capture_error(&e);
                    }
                }
            }
        }
        // User left a channel
        "participant_left" => {
            let channel_id = channel_id.to_internal_error()?;
            let user_id = user_id.to_internal_error()?;
            let server_id = resolve_server_id(db, channel_id, room_metadata.as_ref()).await?;
            let voice_channel = UserVoiceChannel {
                id: channel_id.clone(),
                server_id: server_id.clone(),
            };

            // The same user rejoined this room from another tab or device and
            // LiveKit dropped the older session: the seat belongs to the new one.
            let session_id = event
                .participant
                .as_ref()
                .map(|participant| participant.sid.as_str())
                .unwrap_or_default();
            if is_stale_voice_session(channel_id, user_id, session_id).await? {
                return Ok(EmptyResponse);
            }

            // The same person is still in the room from another device:
            // LiveKit replaced the older session, and its leave came before
            // the newer join. A device swap, not a leave: the call went on
            // being "ended" and "missed", then started and rang again (owner,
            // 2026-11-29). When the voice server can't be asked, the leave
            // stands.
            if let Ok(participants) = voice_client.get_room_participants(node, channel_id).await {
                if participants
                    .iter()
                    .any(|participant| participant.identity == *user_id && participant.sid != session_id)
                {
                    return Ok(EmptyResponse);
                }
            }

            delete_voice_state(&voice_channel, user_id).await?;

            // clips and recording: their choice goes with them, a recording
            // they ran ends, and the room is told (never fails the webhook)
            let opt_in = revolt_config::config().await.features.voice_capture.consent
                == revolt_config::VoiceCaptureConsent::OptIn;
            if let Err(error) = capture_after_leave(&voice_channel, user_id, opt_in).await {
                log::warn!("capture state after leave: {error:?}");
            }

            // Dont send leave event when a user is moved
            if get_user_moved_from_voice(channel_id, user_id)
                .await?
                .is_none()
            {
                EventV1::VoiceChannelLeave {
                    id: channel_id.clone(),
                    user: user_id.clone(),
                }
                .p(channel_id.clone())
                .await;
            };

            // // Update CallStarted system message if everyone has left with the end time
            let members = get_voice_channel_members(&voice_channel).await?;

            if members.as_ref().is_some_and(|m| !m.is_empty()) {
                // the member a temporary room was made for left it: the room
                // goes to whoever has been in it longest. Best effort.
                if let Ok(channel) = Reference::from_unchecked(channel_id).as_channel(db).await {
                    if let Err(error) = hand_over_temporary_room(db, &channel, user_id).await {
                        log::warn!("could not hand over the room {channel_id}: {error:?}");
                    }
                }
            }

            if members.is_none_or(|m| m.is_empty()) {
                crate::call_end::end_call(db, Some(amqp), channel_id, user_id).await?;
            }
        }
        // Audio/video track was started/stopped/unmuted/muted
        "track_published" | "track_unpublished" | "track_unmuted" | "track_muted" => {
            // LiveKit delivers a room's webhooks in order and retries failures for
            // ~15s, so an error here would hold back the participant_left queued
            // behind it and leave the user listed in the channel. Track state is
            // best effort: log failures and acknowledge.
            let result: Result<()> = async {
            let channel_id = channel_id.to_internal_error()?;
            let user_id = user_id.to_internal_error()?;
            let track = event.track.as_ref().to_internal_error()?;
            let server_id = resolve_server_id(db, channel_id, room_metadata.as_ref()).await?;
            let channel = UserVoiceChannel {
                id: channel_id.clone(),
                server_id: server_id.clone(),
            };

            // forbid any size which goes over the limit and also limit the aspect ratio to stop people from making too tall or too wide and bypassing the limit.
            // TODO: audio bitrate and video framerate (`voice_bitrate`,
            // `video_framerate` perks) are only enforced by the client:
            // LiveKit's TrackInfo (livekit-protocol 0.7.7) carries no audio
            // bitrate and no framerate (VideoLayer has only a client-declared
            // target bitrate), and token grants carry no media limits. Doing
            // it here needs measured stats from LiveKit (needs validation).

            // Only a new track is checked against the person's limits. A
            // stopped or muted one needs nothing but the update: a failed
            // lookup here used to drop it, and the list kept showing a
            // screen share (or camera) that had ended.
            if event.event == "track_published" {
                let user = Reference::from_unchecked(user_id).as_user(db).await?;

                let mut user_limits = user.limits().await;

                // a supercharged server allows sharper streams for everyone in it
                if let Some(server_id) = server_id.as_deref() {
                    if let Some(resolution) =
                        revolt_database::server_supercharge_video(db, server_id).await
                    {
                        if pixels(resolution[0], resolution[1])
                            > pixels(user_limits.video_resolution[0], user_limits.video_resolution[1])
                        {
                            user_limits.video_resolution = resolution;
                        }
                    }
                }

                // a tournament's commentator shares the game at the quality of
                // the server's level (`tournament_screen_quality`)
                if server_id.is_some() {
                    if let Some(resolution) =
                        revolt_database::commentary_video(db, channel_id, user_id).await
                    {
                        if pixels(resolution[0], resolution[1])
                            > pixels(user_limits.video_resolution[0], user_limits.video_resolution[1])
                        {
                            user_limits.video_resolution = resolution;
                        }
                    }
                }

                let mut disconnect = false;

                if track.r#type == TrackType::Data as i32 {
                    log::debug!("User published data");
                    disconnect = true;
                };

                if track.r#type == TrackType::Video as i32 {
                    if user_limits.video_resolution[0] != 0
                        && user_limits.video_resolution[1] != 0
                        && pixels(track.width, track.height)
                            > pixels(user_limits.video_resolution[0], user_limits.video_resolution[1])
                    {
                        log::debug!("User published video with out of bounds resolution");
                        disconnect = true;
                    };

                    if user_limits.video_aspect_ratio[0] != user_limits.video_aspect_ratio[1]
                        && !(user_limits.video_aspect_ratio[0]..=user_limits.video_aspect_ratio[1])
                            .contains(&(track.width as f32 / track.height as f32))
                    {
                        log::debug!("User published video with out of bounds aspect ratio");
                        disconnect = true;
                    };
                };

                if disconnect {
                    log::debug!("Removing user {user_id} from channel {channel_id} due to forbidden track.");

                    take_out_of_room(voice_client, Some(node), channel_id, user_id, session).await?;
                    delete_voice_state(&channel, user_id).await?;

                    return Ok(());
                };
            };

            let partial = update_voice_state_tracks(
                &channel,
                user_id,
                event.event == "track_published" || event.event == "track_unmuted", // to avoid duplicating this entire case twice
                track.source,
            )
            .await?;

            EventV1::UserVoiceStateUpdate {
                id: user_id.clone(),
                channel_id: channel_id.clone(),
                data: partial,
            }
            .p(channel_id.clone())
            .await;

            Ok(())
            }
            .await;

            if let Err(error) = result {
                log::warn!(
                    "Ignoring failed {} webhook for {:?} in {:?}: {error:?}",
                    event.event,
                    user_id,
                    channel_id
                );
            }
        }
        "room_finished" => {
            let channel_id = channel_id.to_internal_error()?;
            let server_id = resolve_server_id(db, channel_id, room_metadata.as_ref()).await?;
            let channel = UserVoiceChannel {
                id: channel_id.clone(),
                server_id: server_id.clone(),
            };

            // seats LiveKit never said were left (a lost participant_left):
            // their own keys went with the room's before, so a rejoin found
            // "already connected", nobody heard they left, and the call
            // never ended (owner, 2026-11-29)
            let members = get_voice_channel_members(&channel)
                .await?
                .unwrap_or_default();
            delete_channel_voice_state(&channel, &members).await?;
            for member in &members {
                EventV1::VoiceChannelLeave {
                    id: channel_id.clone(),
                    user: member.clone(),
                }
                .p(channel_id.clone())
                .await;
            }
            if let Some(last) = members.last() {
                if let Err(error) =
                    crate::call_end::end_call(db, Some(amqp), channel_id, last).await
                {
                    log::warn!("could not end the call in {channel_id}: {error:?}");
                }
            }
        }
        _ => {}
    };

    Ok(EmptyResponse)
}

/// Server the voice room belongs to (None for DMs and groups).
///
/// LiveKit only includes room metadata in some webhooks (track events arrive
/// without it), so fall back to looking the channel up.
async fn resolve_server_id(
    db: &Database,
    channel_id: &str,
    metadata: Option<&RoomMetadata>,
) -> Result<Option<String>> {
    if let Some(metadata) = metadata {
        return Ok(metadata.server.clone());
    }

    let channel = Reference::from_unchecked(channel_id).as_channel(db).await?;
    Ok(channel.server().map(ToString::to_string))
}

/// Milliseconds since the epoch, as the ring deadlines count them
pub fn now_millis() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as i64)
        .unwrap_or_default()
}

#[cfg(test)]
mod pixel_tests {
    use super::pixels;

    #[test]
    fn a_huge_frame_does_not_wrap_to_a_small_one() {
        // what the product of two u32 gave before: 0, under every limit
        assert_eq!(std::hint::black_box(65536u32).wrapping_mul(65536), 0);
        let limit = pixels(1920, 1080);
        // 65536 x 65536 is 2^32 pixels: in 32 bits that is 0
        assert!(pixels(65536, 65536) > limit);
        assert!(pixels(u32::MAX, u32::MAX) > limit);
        assert!(pixels(1920, 1081) > limit);
        assert!(pixels(1920, 1080) <= limit);
    }
}

#[cfg(test)]
#[path = "api_tests.rs"]
mod tests;
