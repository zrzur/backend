use std::fmt::{Display, Write};

use crate::{
    events::client::EventV1,
    models::{Channel, User},
    util::{permissions::DatabasePermissionQuery, reference::Reference},
    Database, Server,
};
use futures::StreamExt;
use iso8601_timestamp::{Duration, Timestamp};
use livekit_protocol::ParticipantPermission;
use redis_kiss::{
    get_connection as _get_connection,
    redis::{cmd, FromRedisValue, Pipeline, RedisError, RedisWrite, ToRedisArgs, Value},
    AsyncCommands, Conn,
};
use revolt_config::FeaturesLimits;
use revolt_models::v0::{self, PartialUserVoiceState, UserVoiceState};
use revolt_permissions::{calculate_channel_permissions, ChannelPermission, PermissionValue};
use revolt_result::{create_error, Result, ToRevoltError};

mod access;
mod activity;
mod capture;
mod preview;
mod removals;
mod ring;
mod activity_seats;
mod room_app;
mod rooms;
mod stage;
mod status;
mod voice_client;
pub use access::*;
pub use activity::*;
pub use activity_seats::*;
pub use room_app::*;
pub use capture::*;
pub use preview::*;
pub use removals::*;
pub use ring::*;
pub use rooms::*;
pub use stage::*;
pub use status::*;
pub use voice_client::{VoiceClient, JOIN_TOKEN_SECS};

/// The most people one voice room holds, whatever its own limit says and
/// whoever joins (owner, 2026-12-06). A room's limit can be lower.
pub const VOICE_ROOM_MAX_USERS: usize = 99;

/// The limit a room really has: its own, never above the hard maximum
pub fn voice_room_limit(max_users: Option<usize>) -> usize {
    max_users.map_or(VOICE_ROOM_MAX_USERS, |m| m.min(VOICE_ROOM_MAX_USERS))
}

#[cfg(test)]
mod room_limit_tests {
    use super::*;

    #[test]
    fn a_room_holds_99_at_most() {
        assert_eq!(voice_room_limit(None), 99);
        assert_eq!(voice_room_limit(Some(5)), 5);
        assert_eq!(voice_room_limit(Some(99)), 99);
        assert_eq!(voice_room_limit(Some(500)), 99);
    }
}

async fn get_connection() -> Result<Conn> {
    _get_connection()
        .await
        .map_err(|_| create_error!(InternalError))
}

pub async fn raise_if_in_voice(user: &User, _channel: &UserVoiceChannel) -> Result<()> {
    let mut conn = get_connection().await?;

    if user.bot.is_some() {
        // Bots may sit in many voice channels at once, and joining a channel
        // they are already in is how they reconnect after a crash or restart:
        // LiveKit replaces the older session of the same identity. Refusing it
        // left a bot locked out while a stale seat was still recorded.
        return Ok(());
    }
    if conn
        .scard::<_, u32>(format!("vc:{}", &user.id)) // check if the current vc set is empty
        .await
        .to_internal_error()?
        > 0
    {
        return Err(create_error!(AlreadyConnected));
    };

    Ok(())
}

pub async fn set_channel_node(channel_id: &str, node: &str) -> Result<()> {
    get_connection()
        .await?
        .set(format!("node:{channel_id}"), node)
        .await
        .to_internal_error()
}

/// The voice node of a channel, claimed by the first join: two first joins
/// at the same moment with different nodes would otherwise split one room
/// across two voice servers (each hearing only half). Returns the node the
/// channel is on, the given one or the one that was there first.
pub async fn claim_channel_node(channel_id: &str, node: &str) -> Result<String> {
    let mut conn = get_connection().await?;
    let key = format!("node:{channel_id}");
    let _: bool = conn.set_nx(&key, node).await.to_internal_error()?;
    let stored: Option<String> = conn.get(&key).await.to_internal_error()?;
    Ok(stored.unwrap_or_else(|| node.to_string()))
}

pub async fn get_channel_node(channel_id: &str) -> Result<Option<String>> {
    get_connection()
        .await?
        .get(format!("node:{channel_id}"))
        .await
        .to_internal_error()
}

pub async fn delete_channel_node(channel_id: &str) -> Result<()> {
    get_connection()
        .await?
        .del(format!("node:{channel_id}"))
        .await
        .to_internal_error()
}

pub async fn get_user_voice_channels(user_id: &str) -> Result<Vec<UserVoiceChannel>> {
    get_connection()
        .await?
        .smembers(format!("vc:{user_id}"))
        .await
        .to_internal_error()
}

pub async fn set_user_moved_from_voice(
    old_channel_id: &str,
    new_channel: &UserVoiceChannel,
    user_id: &str,
) -> Result<()> {
    get_connection()
        .await?
        .set_ex(
            format!("moved_from:{user_id}:{old_channel_id}"),
            new_channel,
            10,
        )
        .await
        .to_internal_error()
}

pub async fn get_user_moved_from_voice(channel_id: &str, user_id: &str) -> Result<Option<String>> {
    get_connection()
        .await?
        .get_del(format!("moved_from:{user_id}:{channel_id}"))
        .await
        .to_internal_error()
}

pub async fn set_user_moved_to_voice(
    new_channel_id: &str,
    old_channel: &UserVoiceChannel,
    user_id: &str,
) -> Result<()> {
    get_connection()
        .await?
        .set_ex(
            format!("moved_to:{user_id}:{new_channel_id}"),
            old_channel,
            10,
        )
        .await
        .to_internal_error()
}

pub async fn get_user_moved_to_voice(
    channel_id: &str,
    user_id: &str,
) -> Result<Option<UserVoiceChannel>> {
    get_connection()
        .await?
        .get_del(format!("moved_to:{user_id}:{channel_id}"))
        .await
        .to_internal_error()
}

pub async fn is_in_voice_channel(user_id: &str, channel: &UserVoiceChannel) -> Result<bool> {
    get_connection()
        .await?
        .sismember(format!("vc:{user_id}"), channel)
        .await
        .to_internal_error()
}

/// Every room of a server this person sits in. People sit in one, a bot may
/// sit in several: whoever loses the server loses all of them.
pub async fn get_user_voice_channels_in_server(
    user_id: &str,
    server_id: &str,
) -> Result<Vec<UserVoiceChannel>> {
    let mut seats = get_user_voice_channels(user_id).await?;
    seats.retain(|seat| seat.server_id.as_deref() == Some(server_id));
    Ok(seats)
}

/// The room of a server this person joined last, if they sit in one
pub async fn get_user_voice_channel_in_server(
    user_id: &str,
    server_id: &str,
) -> Result<Option<String>> {
    let mut last: Option<(Timestamp, String)> = None;
    for seat in get_user_voice_channels_in_server(user_id, server_id).await? {
        if let Some(state) = get_voice_state(&seat, user_id).await? {
            if last.as_ref().is_none_or(|(at, _)| state.joined_at >= *at) {
                last = Some((state.joined_at, seat.id));
            }
        }
    }
    Ok(last.map(|(_, id)| id))
}

pub fn get_allowed_sources(
    limits: &FeaturesLimits,
    permissions: PermissionValue,
    server_can_publish: bool,
) -> Vec<&'static str> {
    let mut allowed_sources = Vec::new();

    // Server mute blocks the microphone only. Camera and screen share stay on Video.
    if server_can_publish && permissions.has(ChannelPermission::Speak as u64) {
        allowed_sources.push("microphone")
    };

    if permissions.has(ChannelPermission::Video as u64) && limits.video {
        allowed_sources.extend(["camera", "screen_share", "screen_share_audio"]);
    };

    allowed_sources
}

pub fn track_source_ids(sources: &[&str]) -> Vec<i32> {
    sources
        .iter()
        .filter_map(|source| {
            Some(match *source {
                "microphone" => livekit_protocol::TrackSource::Microphone as i32,
                "camera" => livekit_protocol::TrackSource::Camera as i32,
                "screen_share" => livekit_protocol::TrackSource::ScreenShare as i32,
                "screen_share_audio" => livekit_protocol::TrackSource::ScreenShareAudio as i32,
                _ => return None,
            })
        })
        .collect()
}

/// Whether a channel is a stage (speakers and an audience)
pub fn is_stage_channel(channel: &Channel) -> bool {
    channel.voice().is_some_and(|voice| voice.stage)
}

/// Member voice flags. Non-server channels have no server mute/deafen.
pub async fn member_voice_flags(
    db: &Database,
    channel: &Channel,
    user_id: &str,
) -> Result<(bool, bool)> {
    let Some(server_id) = channel.server() else {
        return Ok((true, true));
    };

    let member = Reference::from_unchecked(user_id)
        .as_member(db, server_id)
        .await?;
    Ok((member.can_publish, member.can_receive))
}

fn voice_reentry_key(channel_id: &str, user_id: &str) -> String {
    format!("vc_revoked:{channel_id}:{user_id}")
}

/// Marks an existing join token for this channel as stale.
/// A later `join_call` clears it. This is not a voice ban.
/// Kept longer than any token lives, also one the voice server renewed.
pub async fn revoke_voice_reentry(channel_id: &str, user_id: &str) -> Result<()> {
    get_connection()
        .await?
        .set_ex::<_, _, ()>(voice_reentry_key(channel_id, user_id), "1", 6 * 60 * 60)
        .await
        .to_internal_error()?;
    get_connection()
        .await?
        .del(moved_in_key(channel_id, user_id))
        .await
        .to_internal_error()
}

fn moved_in_key(channel_id: &str, user_id: &str) -> String {
    format!("vc_moved_in:{channel_id}:{user_id}")
}

/// A moderator brought this person into the room: for as long as their join
/// token lives, a full room does not refuse them
pub async fn note_moved_in(channel_id: &str, user_id: &str) -> Result<()> {
    get_connection()
        .await?
        .set_ex(moved_in_key(channel_id, user_id), "1", JOIN_TOKEN_SECS as usize)
        .await
        .to_internal_error()
}

pub async fn was_moved_in(channel_id: &str, user_id: &str) -> Result<bool> {
    get_connection()
        .await?
        .exists(moved_in_key(channel_id, user_id))
        .await
        .to_internal_error()
}

/// They may come back in. A removal still being tried (removals.rs) goes on:
/// it is about the session of before, not the one they come back with.
pub async fn clear_voice_reentry(channel_id: &str, user_id: &str) -> Result<()> {
    get_connection()
        .await?
        .del(voice_reentry_key(channel_id, user_id))
        .await
        .to_internal_error()
}

pub async fn is_voice_reentry_revoked(channel_id: &str, user_id: &str) -> Result<bool> {
    let value: Option<String> = get_connection()
        .await?
        .get(voice_reentry_key(channel_id, user_id))
        .await
        .to_internal_error()?;
    Ok(value.is_some())
}

/// The state of a seat is kept per person and room. Before, a server's rooms
/// shared one state per person, and a bot in two of them lost the state of
/// one with the seat in the other.
fn seat_key(channel: &UserVoiceChannel, user_id: &str) -> String {
    format!("{user_id}:{}", channel.id)
}

/// The shared key of before. Still written, and read where a seat has nothing
/// of its own, so that services of both versions can run beside each other
/// during an update. It holds the id of the room it speaks of.
fn shared_seat_key(channel: &UserVoiceChannel, user_id: &str) -> String {
    format!("{user_id}:{}", channel.server_id.as_ref().unwrap_or(&channel.id))
}

/// What a seat's state is made of, after the key that names its room
const SEAT_FIELDS: [&str; 6] = [
    "joined_at",
    "is_publishing",
    "is_receiving",
    "screensharing",
    "camera",
    "watching",
];

/// The names a seat's state is written under (one for a DM or group)
fn seat_keys(channel: &UserVoiceChannel, user_id: &str) -> Vec<String> {
    let mut keys = vec![seat_key(channel, user_id), shared_seat_key(channel, user_id)];
    keys.dedup();
    keys
}

pub async fn create_voice_state(
    channel: &UserVoiceChannel,
    user_id: &str,
    joined_at: Timestamp,
) -> Result<UserVoiceState> {
    let voice_state = new_voice_state(user_id, joined_at);

    let mut pipeline = Pipeline::new();
    pipeline
        .sadd(format!("vc_members:{}", &channel.id), user_id)
        .sadd(format!("vc:{user_id}"), channel);
    for key in seat_keys(channel, user_id) {
        pipeline
            .set(&key, &channel.id)
            .set(
                format!("joined_at:{key}"),
                joined_at
                    .duration_since(Timestamp::UNIX_EPOCH)
                    .whole_milliseconds() as i64,
            )
            .set(format!("is_publishing:{key}"), voice_state.is_publishing)
            .set(format!("is_receiving:{key}"), voice_state.is_receiving)
            .set(format!("screensharing:{key}"), voice_state.screensharing)
            .set(format!("camera:{key}"), voice_state.camera)
            .del(format!("watching:{key}"));
    }
    pipeline
        .query_async::<_, ()>(&mut get_connection().await?.into_inner())
        .await
        .to_internal_error()?;

    Ok(voice_state)
}

/// Somebody who just sat down: hears, and sends nothing yet
fn new_voice_state(user_id: &str, joined_at: Timestamp) -> UserVoiceState {
    UserVoiceState {
        joined_at,
        id: user_id.to_string(),
        is_receiving: true,
        is_publishing: false,
        screensharing: false,
        camera: false,
        watching: vec![],
    }
}

/// The seat's own keys go with it. The shared ones (`user:server`) are only
/// cleared while they still point at this channel: a late leave of the
/// previous channel must not wipe the state of the channel the user is in now.
const DELETE_VOICE_STATE_SCRIPT: &str = r"
redis.call('SREM', KEYS[1], ARGV[1])
redis.call('SREM', KEYS[2], ARGV[2])
redis.call('DEL', KEYS[3])
local speaker = redis.call('SREM', KEYS[4], ARGV[1])
local hand = redis.call('ZREM', KEYS[5], ARGV[1])
redis.call('DEL', KEYS[6], KEYS[7])
if redis.call('SCARD', KEYS[1]) == 0 then redis.call('DEL', KEYS[8]) end
redis.call('DEL', unpack(KEYS, 9, 15))
if redis.call('GET', KEYS[16]) == ARGV[3] then
    redis.call('DEL', unpack(KEYS, 16, 22))
end
return speaker * 2 + hand
";

/// Takes a seat's `joined_at` (read and deleted in one step, so two leaves
/// count once) and adds its time to the server's pending voice time, split
/// over the hours it covered (field "hour:user") and at most `ARGV[4]`
/// seconds; crond moves it into the server's insights. The shared time counts
/// for a seat without its own, only while it speaks of this channel.
/// ARGV: channel id, now (ms), server id, cap (s), user id
const NOTE_VOICE_SECONDS_SCRIPT: &str = r"
local joined = redis.call('GETDEL', KEYS[5])
if redis.call('GET', KEYS[1]) == ARGV[1] then
    local shared = redis.call('GETDEL', KEYS[2])
    joined = joined or shared
end
if not joined then return 0 end
local now = math.floor(tonumber(ARGV[2]) / 1000)
local from = math.max(math.floor(tonumber(joined) / 1000), now - tonumber(ARGV[4]))
if now <= from then return 0 end
local total = 0
local at = from
while at < now do
    local hour = math.floor(at / 3600)
    local upto = math.min((hour + 1) * 3600, now)
    redis.call('HINCRBY', KEYS[3], hour .. ':' .. ARGV[5], upto - at)
    total = total + upto - at
    at = upto
end
redis.call('SADD', KEYS[4], ARGV[3])
return total
";

/// Every way out of a server voice seat (leave, kick, move, reconcile,
/// stale state) goes through `delete_voice_state`, and a whole room through
/// `delete_channel_voice_state`; both count here. A failure only loses the
/// time, never the delete.
pub async fn note_voice_seconds(channel: &UserVoiceChannel, user_id: &str) {
    let Some(server) = channel.server_id.as_deref() else {
        return;
    };
    let Ok(connection) = get_connection().await else {
        return;
    };
    let shared = shared_seat_key(channel, user_id);
    let now = Timestamp::now_utc()
        .duration_since(Timestamp::UNIX_EPOCH)
        .whole_milliseconds() as i64;
    let _ = cmd("EVAL")
        .arg(NOTE_VOICE_SECONDS_SCRIPT)
        .arg(5)
        .arg(&shared)
        .arg(format!("joined_at:{shared}"))
        .arg(crate::voice_pending_key(server))
        .arg(crate::VOICE_PENDING_SERVERS)
        .arg(format!("joined_at:{}", seat_key(channel, user_id)))
        .arg(&channel.id)
        .arg(now)
        .arg(server)
        .arg(crate::VOICE_SEAT_CAP_SECONDS)
        .arg(user_id)
        .query_async::<_, i64>(&mut connection.into_inner())
        .await;
}

pub async fn delete_voice_state(channel: &UserVoiceChannel, user_id: &str) -> Result<()> {
    note_voice_seconds(channel, user_id).await;
    let left = delete_voice_seat(channel, user_id).await?;
    // whoever leaves the room leaves its activity
    leave_voice_activity(&channel.id, user_id).await?;
    // the stage follows at once: no speaker who already left stays listed
    if left > 0 {
        EventV1::StageUpdate {
            id: channel.id.clone(),
            data: v0::StageChange {
                speakers_removed: if left & 2 != 0 { vec![user_id.to_string()] } else { vec![] },
                hands_lowered: if left & 1 != 0 { vec![user_id.to_string()] } else { vec![] },
                ..Default::default()
            },
        }
        .p(channel.id.clone())
        .await;
    }
    Ok(())
}

/// Drop the seat; bit 2: was a stage speaker, bit 1: had a hand raised
async fn delete_voice_seat(channel: &UserVoiceChannel, user_id: &str) -> Result<i64> {
    let mut script = cmd("EVAL");
    script
        .arg(DELETE_VOICE_STATE_SCRIPT)
        .arg(22)
        .arg(format!("vc_members:{}", &channel.id))
        .arg(format!("vc:{user_id}"))
        .arg(voice_session_key(&channel.id, user_id))
        // a stage seat (speaker or raised hand) goes with the voice seat
        .arg(stage::speakers_key(&channel.id))
        .arg(stage::hands_key(&channel.id))
        // and so does the preview of their screen share
        .arg(preview::preview_key(&channel.id, user_id))
        .arg(preview::cooldown_key(&channel.id, user_id))
        // the last one out takes the room's status line along
        .arg(status::status_key(&channel.id));
    for key in [seat_key(channel, user_id), shared_seat_key(channel, user_id)] {
        script.arg(&key);
        for field in SEAT_FIELDS {
            script.arg(format!("{field}:{key}"));
        }
    }
    script
        .arg(user_id)
        .arg(channel)
        .arg(&channel.id)
        .query_async(&mut get_connection().await?.into_inner())
        .await
        .to_internal_error()
}

fn voice_session_key(channel_id: &str, user_id: &str) -> String {
    format!("vc_session:{user_id}:{channel_id}")
}

/// Remembers which LiveKit participant session holds the user's seat in a
/// channel, so the leave of an older session (another tab rejoining the same
/// room) is not mistaken for the user leaving.
pub async fn set_voice_session(channel_id: &str, user_id: &str, session_id: &str) -> Result<()> {
    get_connection()
        .await?
        .set_ex(
            voice_session_key(channel_id, user_id),
            session_id,
            24 * 60 * 60,
        )
        .await
        .to_internal_error()
}

/// The session that holds someone's seat in a channel
async fn get_voice_session(channel_id: &str, user_id: &str) -> Result<Option<String>> {
    get_connection()
        .await?
        .get(voice_session_key(channel_id, user_id))
        .await
        .to_internal_error()
}

/// True when the user's voice seat (in any channel) is held by a LiveKit
/// session other than `session_id`: another tab or device joined while this
/// one was offline.
pub async fn is_voice_seat_taken_over(user_id: &str, session_id: &str) -> Result<bool> {
    for channel in get_user_voice_channels(user_id).await? {
        if is_stale_voice_session(&channel.id, user_id, session_id).await? {
            return Ok(true);
        }
    }

    Ok(false)
}

/// True when another, newer participant session holds the seat.
pub async fn is_stale_voice_session(
    channel_id: &str,
    user_id: &str,
    session_id: &str,
) -> Result<bool> {
    let current = get_voice_session(channel_id, user_id).await?;

    Ok(current.is_some_and(|current| !session_id.is_empty() && current != session_id))
}

pub async fn delete_channel_voice_state(
    channel: &UserVoiceChannel,
    user_ids: &[String],
) -> Result<()> {
    // the room is gone (finished, channel deleted): its seats' time counts
    for user_id in user_ids {
        note_voice_seconds(channel, user_id).await;
        delete_voice_seat(channel, user_id).await?;
    }

    let mut pipeline = Pipeline::new();
    pipeline.del(format!("vc_members:{}", &channel.id));
    pipeline.del(format!("node:{}", &channel.id));
    pipeline.del(status::status_key(&channel.id));
    // the room is gone: so is its stage
    pipeline.del(stage::topic_key(&channel.id));
    pipeline.del(stage::speakers_key(&channel.id));
    pipeline.del(stage::hands_key(&channel.id));
    // and its clips, recording and the choices people made
    pipeline.del(capture::clips_key(&channel.id));
    pipeline.del(capture::recording_key(&channel.id));
    pipeline.del(capture::ever_key(&channel.id));
    pipeline.del(capture::yes_key(&channel.id));
    pipeline.del(capture::no_key(&channel.id));

    let () = pipeline
        .query_async(&mut get_connection().await?.into_inner())
        .await
        .to_internal_error()?;

    // its activity is over, and everybody in it hears so; after the seats, so
    // that somebody joining at this moment finds no seat any more
    for slot in activity::all_slots(&channel.id).await? {
        change_room_activity(&slot, |before| {
            // one in a private chat has nothing to do with the call there
            Ok(if before.is_some_and(|a| a.place.is_none()) { ActivityChange::To(None) } else { ActivityChange::Same })
        })
        .await?;
    }
    Ok(())
}

pub async fn update_voice_state_tracks(
    channel: &UserVoiceChannel,
    user_id: &str,
    added: bool,
    track: i32,
) -> Result<PartialUserVoiceState> {
    let partial = match track {
        /* TrackSource::Unknown */ 0 => PartialUserVoiceState::default(),
        /* TrackSource::Camera */
        1 => PartialUserVoiceState {
            camera: Some(added),
            ..Default::default()
        },
        /* TrackSource::Microphone */
        // a microphone the person muted stays shown as muted, also when the
        // voice server's late "published" arrives after the mute (the
        // server reports no mute itself)
        2 => PartialUserVoiceState {
            is_publishing: Some(added && !is_self_muted(channel, user_id).await?),
            ..Default::default()
        },
        /* TrackSource::ScreenShare */
        3 => PartialUserVoiceState {
            screensharing: Some(added),
            ..Default::default()
        },
        /* TrackSource::ScreenShareAudio */
        // only the picture says whether someone is sharing: the share's
        // sound starts, stops and mutes on its own, and a late event for
        // it (after the picture stopped) left the share icon on for good
        4 => PartialUserVoiceState::default(),
        _ => unreachable!(),
    };

    update_voice_state(channel, user_id, &partial).await?;

    Ok(partial)
}

pub async fn update_voice_state(
    channel: &UserVoiceChannel,
    user_id: &str,
    partial: &PartialUserVoiceState,
) -> Result<()> {
    let mut pipeline = Pipeline::new();

    for key in seat_keys(channel, user_id) {
        if let Some(camera) = &partial.camera {
            pipeline.set(format!("camera:{key}"), camera);
        };

        if let Some(is_publishing) = &partial.is_publishing {
            pipeline.set(format!("is_publishing:{key}"), is_publishing);
        }

        if let Some(is_receiving) = &partial.is_receiving {
            pipeline.set(format!("is_receiving:{key}"), is_receiving);
        }

        if let Some(watching) = &partial.watching {
            // user ids hold no comma; the seat's own list is written empty
            // too, or the shared one would be read instead
            if watching.is_empty() && key != seat_key(channel, user_id) {
                pipeline.del(format!("watching:{key}"));
            } else {
                pipeline.set(format!("watching:{key}"), watching.join(","));
            }
        }

        if let Some(screensharing) = &partial.screensharing {
            pipeline.set(format!("screensharing:{key}"), screensharing);
        }
    }

    // a share that stopped has no preview
    if partial.screensharing == Some(false) {
        pipeline.del(&[
            preview::preview_key(&channel.id, user_id),
            preview::cooldown_key(&channel.id, user_id),
        ]);
    }

    pipeline
        .query_async(&mut get_connection().await?.into_inner())
        .await
        .to_internal_error()
}

pub async fn get_voice_channel_members(channel: &UserVoiceChannel) -> Result<Option<Vec<String>>> {
    get_connection()
        .await?
        .smembers::<_, Option<Vec<String>>>(format!("vc_members:{}", &channel.id))
        .await
        .to_internal_error()
        .map(|opt| opt.and_then(|v| if v.is_empty() { None } else { Some(v) }))
}

/// Listeners of a commentary room who were given the screen share
fn commentary_viewers_key(channel: &str) -> String {
    format!("commentary_video:{channel}")
}

/// Note whether a listener of a commentary room gets the screen share
pub async fn set_commentary_viewer(channel: &str, user_id: &str, video: bool) -> Result<()> {
    let mut connection = get_connection().await?;
    if video {
        connection
            .sadd::<_, _, ()>(commentary_viewers_key(channel), user_id)
            .await
            .to_internal_error()
    } else {
        connection
            .srem::<_, _, ()>(commentary_viewers_key(channel), user_id)
            .await
            .to_internal_error()
    }
}

/// Seats held for listeners joining a commentary room (scored by when, ms)
fn commentary_seats_key(channel: &str) -> String {
    format!("commentary_seats:{channel}")
}

/// People let into a commentary room as listeners
fn commentary_listeners_key(channel: &str) -> String {
    format!("commentary_listen:{channel}")
}

/// A seat is held this long for a listener on the way in
const SEAT_HOLD_MS: i64 = 30_000;

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Hold a seat for a listener joining a commentary room now (noted as a
/// listener too); returns everyone holding a seat now, this person included
pub async fn hold_commentary_seat(channel: &str, user_id: &str) -> Result<Vec<String>> {
    let now = now_ms();
    let key = commentary_seats_key(channel);
    let mut connection = get_connection().await?;
    connection
        .zrembyscore::<_, _, _, ()>(&key, 0, now - SEAT_HOLD_MS)
        .await
        .to_internal_error()?;
    connection
        .zadd::<_, _, _, ()>(&key, user_id, now)
        .await
        .to_internal_error()?;
    connection
        .expire::<_, ()>(&key, 120)
        .await
        .to_internal_error()?;
    connection
        .sadd::<_, _, ()>(commentary_listeners_key(channel), user_id)
        .await
        .to_internal_error()?;
    connection
        .zrange::<_, Vec<String>>(&key, 0, -1)
        .await
        .to_internal_error()
}

/// Give a seat back (the join was refused)
pub async fn release_commentary_seat(channel: &str, user_id: &str) -> Result<()> {
    let mut connection = get_connection().await?;
    connection
        .zrem::<_, _, ()>(commentary_seats_key(channel), user_id)
        .await
        .to_internal_error()?;
    connection
        .srem::<_, _, ()>(commentary_listeners_key(channel), user_id)
        .await
        .to_internal_error()
}

/// Listeners of a commentary room who are in it or on the way in (a seat
/// held in the last seconds)
pub async fn get_commentary_listeners(channel: &UserVoiceChannel) -> Result<Vec<String>> {
    let mut connection = get_connection().await?;
    let noted: Vec<String> = connection
        .smembers::<_, Option<Vec<String>>>(commentary_listeners_key(&channel.id))
        .await
        .to_internal_error()?
        .unwrap_or_default();
    let held: Vec<String> = connection
        .zrangebyscore::<_, _, _, Vec<String>>(
            commentary_seats_key(&channel.id),
            now_ms() - SEAT_HOLD_MS,
            "+inf",
        )
        .await
        .to_internal_error()?;
    let present = get_voice_channel_members(channel).await?.unwrap_or_default();
    Ok(noted
        .into_iter()
        .filter(|id| present.contains(id) || held.contains(id))
        .collect())
}

/// Listeners of a commentary room given the screen share who are still in it
pub async fn get_commentary_viewers(channel: &UserVoiceChannel) -> Result<Vec<String>> {
    let given: Vec<String> = get_connection()
        .await?
        .smembers::<_, Option<Vec<String>>>(commentary_viewers_key(&channel.id))
        .await
        .to_internal_error()?
        .unwrap_or_default();
    let present = get_voice_channel_members(channel).await?.unwrap_or_default();
    Ok(given.into_iter().filter(|id| present.contains(id)).collect())
}

/// A seat without a time of its own gets one, while it is still a seat
const HEAL_SEAT_SCRIPT: &str = r"
if redis.call('SISMEMBER', KEYS[1], ARGV[1]) == 0 then return false end
redis.call('SET', KEYS[2], ARGV[2], 'NX')
return redis.call('GET', KEYS[2])
";

/// The state of someone's seat; None: they do not sit there
pub async fn get_voice_state(
    channel: &UserVoiceChannel,
    user_id: &str,
) -> Result<Option<UserVoiceState>> {
    let (own, shared) = (seat_key(channel, user_id), shared_seat_key(channel, user_id));
    let mut keys = vec![shared.clone()];
    for key in [&own, &shared] {
        keys.extend(SEAT_FIELDS.iter().map(|field| format!("{field}:{key}")));
    }
    let mut found: Vec<Option<String>> = get_connection()
        .await?
        .mget(&keys)
        .await
        .to_internal_error()?;

    // what the seat has not itself comes from the shared state, if that one
    // speaks of this room
    let shared = found.split_off(1 + SEAT_FIELDS.len());
    let speaks_of_it = found.remove(0).as_deref() == Some(channel.id.as_str());
    if speaks_of_it {
        for (own, shared) in found.iter_mut().zip(shared) {
            if own.is_none() {
                *own = shared;
            }
        }
    }

    // a seat whose state was lost is still a seat: somebody sits there, and
    // must stay listed and within reach
    if found[0].is_none() {
        found[0] = cmd("EVAL")
            .arg(HEAL_SEAT_SCRIPT)
            .arg(2)
            .arg(format!("vc_members:{}", &channel.id))
            .arg(format!("joined_at:{own}"))
            .arg(user_id)
            .arg(now_ms())
            .query_async(&mut get_connection().await?.into_inner())
            .await
            .to_internal_error()?;
    }
    let Some(joined_at) = found[0].as_deref().and_then(|at| at.parse().ok()) else {
        return Ok(None);
    };

    let is = |field: usize, unset: bool| found[field].as_deref().map_or(unset, |value| value == "1");
    Ok(Some(v0::UserVoiceState {
        joined_at: Timestamp::UNIX_EPOCH
            .checked_add(Duration::milliseconds(joined_at))
            .unwrap_or(Timestamp::UNIX_EPOCH),
        id: user_id.to_string(),
        is_publishing: is(1, false),
        is_receiving: is(2, true),
        screensharing: is(3, false),
        camera: is(4, false),
        // absent: watching nobody (or a seat from before this was kept)
        watching: found[5]
            .as_deref()
            .filter(|ids| !ids.is_empty())
            .map(|ids| ids.split(',').map(str::to_string).collect())
            .unwrap_or_default(),
    }))
}

/// The most shared screens one person is shown to watch at once
pub const WATCHING_MAX: usize = 12;

/// Of the people someone says they watch: those who share their screen in
/// this channel now, each once, without themselves
pub async fn watched_screens(
    channel: &UserVoiceChannel,
    user_id: &str,
    said: &[String],
) -> Result<Vec<String>> {
    let present = get_voice_channel_members(channel).await?.unwrap_or_default();
    let mut watching: Vec<String> = Vec::new();
    for id in said.iter().take(WATCHING_MAX) {
        if id != user_id
            && present.contains(id)
            && !watching.contains(id)
            && get_voice_state(channel, id)
                .await?
                .is_some_and(|state| state.screensharing)
        {
            watching.push(id.clone());
        }
    }
    Ok(watching)
}

pub async fn get_channel_voice_state(
    channel: &UserVoiceChannel,
) -> Result<Option<v0::ChannelVoiceState>> {
    let members = get_voice_channel_members(channel).await?;

    if let Some(members) = members {
        let mut participants = Vec::with_capacity(members.len());

        for user_id in members {
            // none: left in this moment
            if let Some(voice_state) = get_voice_state(channel, &user_id).await? {
                participants.push(voice_state);
            }
        }

        // In case a user voice state failed to be fetched, the vec's capacity will be larger than the length, shrink it
        participants.shrink_to_fit();

        Ok(Some(v0::ChannelVoiceState {
            id: channel.id.clone(),
            status: get_voice_status(&channel.id).await?,
            participants,
        }))
    } else {
        Ok(None)
    }
}

pub async fn move_user(user: &str, from_channel_id: &str, to_channel_id: &str) -> Result<()> {
    get_connection()
        .await?
        .smove(
            format!("vc_members:{from_channel_id}"),
            format!("vc_members:{to_channel_id}"),
            user,
        )
        .await
        .to_internal_error()
}

pub async fn sync_voice_permissions(
    db: &Database,
    voice_client: &VoiceClient,
    channel: &Channel,
    server: Option<&Server>,
    role_id: Option<&str>,
) -> Result<()> {
    let user_voice_channel = UserVoiceChannel::from_channel(channel);

    let Some(node) = get_channel_node(channel.id()).await? else {
        return Ok(());
    };

    // every seat is tried: one that fails (someone who left the server, a
    // seat the voice server no longer knows) must not leave the others with
    // their old permissions; the first failure is returned at the end
    let mut first_error = None;
    for user_id in get_voice_channel_members(&user_voice_channel)
        .await?
        .iter()
        .flatten()
    {
        let result: Result<()> = async {
            let user = Reference::from_unchecked(user_id).as_user(db).await?;
            sync_user_voice_permissions(db, voice_client, &node, &user, channel, server, role_id)
                .await
        }
        .await;
        if let Err(error) = result {
            log::warn!(
                "voice permissions of {user_id} in {} not updated: {error:?}",
                channel.id()
            );
            first_error.get_or_insert(error);
        }
    }

    match first_error {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

pub async fn sync_user_voice_permissions(
    db: &Database,
    voice_client: &VoiceClient,
    node: &str,
    user: &User,
    channel: &Channel,
    server: Option<&Server>,
    role_id: Option<&str>,
) -> Result<()> {
    let channel_id = channel.id();
    let server_id = server.as_ref().map(|s| s.id.as_str());

    let member = match server_id {
        Some(server_id) => Some(
            Reference::from_unchecked(&user.id)
                .as_member(db, server_id)
                .await?,
        ),
        None => None,
    };

    if role_id.is_none_or(|role_id| {
        member
            .as_ref()
            .is_none_or(|member| member.roles.iter().any(|r| r == role_id))
    }) {
        let user_voice_channel = UserVoiceChannel::from_channel(channel);

        let Some(voice_state) = get_voice_state(&user_voice_channel, &user.id).await? else {
            return Ok(());
        };

        let mut query = DatabasePermissionQuery::new(db, user)
            .channel(channel)
            .user(user);

        if let (Some(server), Some(member)) = (server, member.as_ref()) {
            query = query.member(member).server(server)
        }

        let permissions = calculate_channel_permissions(&mut query).await;

        // Lost sight of the room (a role taken away, an override, a timeout
        // that hides it): out of the call, not only muted. The join checks
        // this; a call already running must too.
        if !permissions.has_channel_permission(ChannelPermission::ViewChannel) {
            revoke_voice_reentry(channel_id, &user.id).await?;
            take_out_of_room(voice_client, Some(node), channel_id, &user.id, None).await?;
            return Ok(());
        }

        // may stay in the call but not join one (a timeout): no activity
        if !permissions.has_channel_permission(ChannelPermission::Connect) {
            leave_voice_activity(channel_id, &user.id).await?;
        }

        let limits = user.limits().await;

        let mut update_event = PartialUserVoiceState {
            id: Some(user.id.clone()),
            ..Default::default()
        };

        let before = update_event.clone();

        let server_can_publish = member.as_ref().is_none_or(|member| member.can_publish);
        let server_can_receive = member.as_ref().is_none_or(|member| member.can_receive);
        let is_stage = is_stage_channel(channel);
        let is_speaker = is_stage && is_stage_speaker(channel_id, &user.id).await?;
        let sources = stage_sources(
            get_allowed_sources(&limits, permissions, server_can_publish),
            is_stage,
            is_speaker,
        );
        let can_publish = !sources.is_empty();
        let can_listen = server_can_receive
            && permissions.has_channel_permission(ChannelPermission::Listen);
        let can_video = sources.iter().any(|source| *source == "camera");
        let can_speak = sources.iter().any(|source| *source == "microphone");

        update_event.camera = voice_state.camera.then_some(can_video);
        update_event.screensharing = voice_state.screensharing.then_some(can_video);
        update_event.is_publishing = voice_state.is_publishing.then_some(can_speak);

        update_voice_state(&user_voice_channel, &user.id, &update_event).await?;

        voice_client
            .update_permissions(
                node,
                user,
                channel_id,
                ParticipantPermission {
                    can_subscribe: can_listen,
                    can_publish,
                    can_publish_data: false,
                    ..Default::default()
                },
                track_source_ids(&sources),
            )
            .await
            // callers tell a voice server that can't be reached from a
            // database error by this type
            .map_err(|error| {
                log::warn!("LiveKit did not take new permissions for {}: {error:?}", user.id);
                create_error!(LiveKitUnavailable)
            })?;

        if update_event != before {
            EventV1::UserVoiceStateUpdate {
                id: user.id.clone(),
                channel_id: channel_id.to_string(),
                data: update_event,
            }
            .p(channel_id.to_string())
            .await;
        };
    };

    Ok(())
}

pub async fn set_channel_call_started_system_message(
    channel_id: &str,
    message_id: &str,
) -> Result<()> {
    get_connection()
        .await?
        .set(format!("call_started_message:{channel_id}"), message_id)
        .await
        .to_internal_error()
}

/// Whether a call is going on in this channel: its "call started" message
/// is still open (the call's end takes it)
pub async fn is_call_in_progress(channel_id: &str) -> Result<bool> {
    get_connection()
        .await?
        .exists(format!("call_started_message:{channel_id}"))
        .await
        .to_internal_error()
}

pub async fn take_channel_call_started_system_message(channel_id: &str) -> Result<Option<String>> {
    get_connection()
        .await?
        .get_del(format!("call_started_message:{channel_id}"))
        .await
        .to_internal_error()
}

pub async fn set_call_notification_recipients(
    channel_id: &str,
    user_id: &str,
    recipients: &[String],
) -> Result<()> {
    get_connection()
        .await?
        .set_ex(
            format!("call_notification_recipients:{channel_id}-{user_id}"),
            recipients,
            10,
        )
        .await
        .to_internal_error()
}

pub async fn get_call_notification_recipients(
    channel_id: &str,
    user_id: &str,
) -> Result<Option<Vec<String>>> {
    get_connection()
        .await?
        .get_del(format!(
            "call_notification_recipients:{channel_id}-{user_id}"
        ))
        .await
        .to_internal_error()
}

/// Out of every call, and no token they hold lets them back in
pub async fn remove_user_from_voice_channels(
    voice_client: &VoiceClient,
    user_id: &str,
) -> Result<()> {
    remove_user_from_rooms(voice_client, get_user_voice_channels(user_id).await?, user_id).await
}

/// Out of every call of a server (kicked, banned, left), and no token they
/// hold lets them back in
pub async fn remove_user_from_server_voice(
    voice_client: &VoiceClient,
    server_id: &str,
    user_id: &str,
) -> Result<()> {
    let seats = get_user_voice_channels_in_server(user_id, server_id).await?;
    remove_user_from_rooms(voice_client, seats, user_id).await
}

async fn remove_user_from_rooms(
    voice_client: &VoiceClient,
    seats: Vec<UserVoiceChannel>,
    user_id: &str,
) -> Result<()> {
    // beside each other: a voice server that is away takes seconds to say so.
    // One that fails must not keep the others from being left.
    let results: Vec<Result<()>> = futures::stream::iter(seats)
        .map(|seat| async move {
            revoke_voice_reentry(&seat.id, user_id).await?;
            remove_user_from_voice_channel(voice_client, &seat, user_id).await
        })
        .buffer_unordered(16)
        .collect()
        .await;
    results.into_iter().collect()
}

/// Out of one room. The seat goes at once; when the voice server does not
/// answer, taking the person out is tried again until it is done.
pub async fn remove_user_from_voice_channel(
    voice_client: &VoiceClient,
    channel: &UserVoiceChannel,
    user_id: &str,
) -> Result<()> {
    let node = get_channel_node(&channel.id).await?;
    take_out_of_room(voice_client, node.as_deref(), &channel.id, user_id, None).await?;

    delete_voice_state(channel, user_id).await?;

    Ok(())
}

/// A user holds one voice seat at a time, across servers, DMs and groups
/// (bots are exempt). Drops every seat except `keep_channel_id`: the old
/// LiveKit session is removed and its token marked stale, so another tab's
/// automatic reconnect cannot take the old seat back. `moved_from` is the
/// channel a moderator move came from; its roster update is the move event.
pub async fn leave_other_voice_channels(
    voice_client: &VoiceClient,
    user_id: &str,
    keep_channel_id: &str,
    moved_from: Option<&str>,
) -> Result<Vec<UserVoiceChannel>> {
    let mut removed = Vec::new();

    for channel in get_user_voice_channels(user_id).await? {
        if channel.id == keep_channel_id {
            continue;
        }

        revoke_voice_reentry(&channel.id, user_id).await?;
        remove_user_from_voice_channel(voice_client, &channel, user_id).await?;

        if moved_from != Some(channel.id.as_str()) {
            EventV1::VoiceChannelLeave {
                id: channel.id.clone(),
                user: user_id.to_string(),
            }
            .p(channel.id.clone())
            .await;
        }

        removed.push(channel);
    }

    Ok(removed)
}

/// Close a room for everybody, also for somebody who is in it without a seat.
/// When the voice server does not answer, that is tried again until done.
pub async fn delete_voice_channel(
    voice_client: &VoiceClient,
    channel: &UserVoiceChannel,
) -> Result<()> {
    let users = get_voice_channel_members(channel).await?;
    let node = get_channel_node(&channel.id).await?;
    if users.is_none() && node.is_none() {
        return Ok(());
    }

    close_room(voice_client, node.as_deref(), &channel.id).await?;
    delete_channel_voice_state(channel, &users.unwrap_or_default()).await
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomMetadata {
    pub server: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserVoiceChannel {
    pub id: String,
    pub server_id: Option<String>,
}

impl UserVoiceChannel {
    pub fn from_string(input: String) -> Self {
        let mut parts = input.splitn(2, '-');

        Self {
            id: parts.next().unwrap().to_string(),
            server_id: parts.next().map(ToString::to_string),
        }
    }

    pub fn from_channel(channel: &Channel) -> Self {
        Self {
            id: channel.id().to_string(),
            server_id: channel.server().map(ToString::to_string),
        }
    }
}

impl Display for UserVoiceChannel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.id)?;

        if let Some(server_id) = &self.server_id {
            f.write_char('-')?;
            f.write_str(server_id)?
        };

        Ok(())
    }
}

impl ToRedisArgs for UserVoiceChannel {
    fn write_redis_args<W: ?Sized + RedisWrite>(&self, out: &mut W) {
        out.write_arg_fmt(self);
    }
}

impl FromRedisValue for UserVoiceChannel {
    fn from_redis_value(v: &Value) -> Result<Self, RedisError> {
        String::from_redis_value(v).map(UserVoiceChannel::from_string)
    }
}

fn self_muted_key(channel: &UserVoiceChannel, user_id: &str) -> String {
    format!("self_muted:{}:{user_id}", channel.id)
}

/// The person's own mute in a voice channel (PATCH voice_state), kept for a
/// day at most: a stale one only ever shows a mute that ended with the call
pub async fn set_self_muted(channel: &UserVoiceChannel, user_id: &str, muted: bool) -> Result<()> {
    let mut conn = get_connection().await?;
    if muted {
        conn.set_ex::<_, _, ()>(self_muted_key(channel, user_id), 1, 60 * 60 * 24)
            .await
            .to_internal_error()
    } else {
        conn.del::<_, ()>(self_muted_key(channel, user_id))
            .await
            .to_internal_error()
    }
}

/// Whether the person muted themselves in this voice channel
pub async fn is_self_muted(channel: &UserVoiceChannel, user_id: &str) -> Result<bool> {
    get_connection()
        .await?
        .exists(self_muted_key(channel, user_id))
        .await
        .to_internal_error()
}
