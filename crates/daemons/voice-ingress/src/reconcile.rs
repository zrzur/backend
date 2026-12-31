//! Clears voice seats that LiveKit no longer knows about.
//!
//! Seats are added and removed by webhooks. When LiveKit restarts, or this
//! daemon is down while people leave, no `participant_left` arrives and the
//! user stays listed in the channel forever. This compares Redis with the
//! rooms each node really has and removes the leftovers.
//!
//! What a node lists is not enough: LiveKit keeps its rooms in Redis, and after
//! a hard stop (power cut, killed container) it goes on listing rooms and
//! people nobody serves any more. So each listed room is spoken to as well.
//! Only a node that answers can say that something is gone; one that does not
//! answer never empties a channel.

use std::collections::{HashMap, HashSet};

use futures::StreamExt;
use livekit_api::services::{
    room::{SendDataOptions, UpdateParticipantOptions},
    ServiceError, ServiceResult, TwirpError, TwirpErrorCode,
};
use redis_kiss::{get_connection, redis::cmd};
use revolt_database::{
    events::client::{EventV1, RingEndReason},
    iso8601_timestamp::{Duration, Timestamp},
    voice::{
        announce_ring_end, delete_voice_state, get_channel_node, get_user_voice_channels,
        get_voice_channel_members, get_voice_state, is_current_ring, take_due_rings,
        take_ringing, UserVoiceChannel, VoiceClient,
    },
    Database, AMQP,
};
use revolt_result::{create_error, Error, Result, ToRevoltError};

/// How often to compare Redis with LiveKit.
pub const INTERVAL: std::time::Duration = std::time::Duration::from_secs(60);

/// Seats younger than this are left alone: the user may still be connecting.
const GRACE_SECONDS: i64 = 30;

/// So many looks in a row must find nobody behind a listed room or person
/// before it counts as gone: a busy node may miss one.
const LOOKS: u8 = 3;

/// Rooms looked at beside each other. One that is gone takes its node three
/// seconds to say so.
const ROOMS_AT_ONCE: usize = 16;

/// Listed by their node, but nobody answered for them: by channel, or by
/// channel and person, how many looks in a row.
type Silent = HashMap<(String, Option<String>), u8>;

/// Whether somebody answered for a room or a person. None: the question itself
/// failed, which says nothing about them.
fn answered<T>(answer: ServiceResult<T>) -> Option<bool> {
    match answer {
        Ok(_) => Some(true),
        // the node's own words: no server has it
        Err(ServiceError::Twirp(TwirpError::Twirp(error)))
            if [TwirpErrorCode::UNAVAILABLE, TwirpErrorCode::NOT_FOUND].contains(&error.code.as_str()) =>
        {
            Some(false)
        }
        Err(_) => None,
    }
}

/// The looks that found nobody behind it, this one included
fn looks(before: &Silent, now: &mut Silent, key: (String, Option<String>), answer: Option<bool>) -> u8 {
    if answer != Some(false) {
        return 0;
    }
    let count = before.get(&key).copied().unwrap_or_default().saturating_add(1);
    now.insert(key, count);
    count
}

/// Who of `seats` is in a room that its node lists with `counted` people. None:
/// not known, so nobody loses a seat.
async fn present_in(
    voice_client: &VoiceClient,
    node: &str,
    channel_id: &str,
    counted: u32,
    seats: &[String],
    before: &Silent,
) -> (Option<HashSet<String>>, Silent) {
    let mut silent = Silent::new();
    let Ok(room) = voice_client.get_node(node) else {
        return (None, silent);
    };

    // nothing in it and to nobody: only the process that runs the room can take it
    let options = SendDataOptions {
        destination_identities: vec!["-".to_string()],
        topic: Some("zrzur.still_there".to_string()),
        ..Default::default()
    };
    let answer = answered(room.client.send_data(channel_id, Vec::new(), options).await);
    if answer != Some(true) {
        let gone = looks(before, &mut silent, (channel_id.to_string(), None), answer) >= LOOKS;
        return (gone.then(HashSet::new), silent);
    }

    let Ok(participants) = voice_client.get_room_participants(node, channel_id).await else {
        return (None, silent);
    };
    let mut present: HashSet<String> = participants.into_iter().map(|p| p.identity).collect();

    // somebody came back into a room from before the stop: it runs again, and
    // still lists the others. It counts only who is really there.
    if present.len() > counted as usize {
        for user_id in seats {
            if !present.contains(user_id) {
                continue;
            }
            // changes nothing: every field is left empty
            let ask = room.client.update_participant(channel_id, user_id, UpdateParticipantOptions::default());
            let key = (channel_id.to_string(), Some(user_id.clone()));
            if looks(before, &mut silent, key, answered(ask.await)) >= LOOKS {
                present.remove(user_id);
            }
        }
    }
    (Some(present), silent)
}

/// Every channel that has at least one seat in Redis.
async fn channels_with_seats() -> Result<Vec<String>> {
    let mut conn = get_connection()
        .await
        .map_err(|_| create_error!(InternalError))?
        .into_inner();
    let mut cursor: u64 = 0;
    let mut ids = Vec::new();

    loop {
        let (next, keys): (u64, Vec<String>) = cmd("SCAN")
            .arg(cursor)
            .arg("MATCH")
            .arg("vc_members:*")
            .arg("COUNT")
            .arg(200)
            .query_async(&mut conn)
            .await
            .to_internal_error()?;

        ids.extend(
            keys.into_iter()
                .filter_map(|key| key.strip_prefix("vc_members:").map(str::to_string)),
        );

        if next == 0 {
            break;
        }
        cursor = next;
    }

    Ok(ids)
}

/// What one pass has to know of the one before
#[derive(Default)]
pub struct Reconciler {
    silent: Silent,
}

impl Reconciler {
    /// One pass: remove every seat whose user is not in the LiveKit room, and
    /// end the call of a room that is left empty (call_end.rs)
    pub async fn pass(&mut self, voice_client: &VoiceClient, db: &Database, amqp: &AMQP) -> Result<()> {
        // whatever is not found silent in this pass starts from nothing: a node
        // that did not answer meanwhile leaves no count behind
        let before = std::mem::take(&mut self.silent);
        reconcile(voice_client, db, amqp, &before, &mut self.silent).await
    }
}

async fn reconcile(
    voice_client: &VoiceClient,
    db: &Database,
    amqp: &AMQP,
    before: &Silent,
    silent: &mut Silent,
) -> Result<()> {
    // Rooms that exist on each reachable node. A node that does not answer
    // is skipped, so a short outage never empties its channels.
    let mut live_rooms: HashMap<&str, HashMap<String, u32>> = HashMap::new();
    for (name, room) in &voice_client.rooms {
        match room.client.list_rooms(Vec::new()).await {
            Ok(rooms) => {
                live_rooms.insert(name, rooms.into_iter().map(|r| (r.name, r.num_participants)).collect());
            }
            Err(error) => log::warn!("voice reconcile: node {name} unreachable: {error:?}"),
        }
    }

    let only_node = (voice_client.rooms.len() == 1)
        .then(|| voice_client.rooms.keys().next().cloned())
        .flatten();

    let mut looked_at = Vec::new();
    for channel_id in channels_with_seats().await? {
        let Some(node) = get_channel_node(&channel_id).await?.or_else(|| only_node.clone())
        else {
            continue;
        };
        let Some(rooms) = live_rooms.get(node.as_str()) else {
            continue;
        };
        let counted = rooms.get(&channel_id).copied();
        looked_at.push((channel_id, node, counted));
    }

    let mut found = futures::stream::iter(looked_at)
        .map(|(channel_id, node, counted)| async move {
            let seats = get_voice_channel_members(&UserVoiceChannel {
                id: channel_id.clone(),
                server_id: None,
            })
            .await?
            .unwrap_or_default();
            let (present, silent) = match counted {
                Some(counted) => present_in(voice_client, &node, &channel_id, counted, &seats, before).await,
                None => (Some(HashSet::new()), Silent::new()),
            };
            Ok::<_, Error>((channel_id, seats, present, silent))
        })
        .buffer_unordered(ROOMS_AT_ONCE);

    while let Some(look) = found.next().await {
        let (channel_id, seats, present, still_silent) = look?;
        silent.extend(still_silent);
        let Some(present) = present else {
            continue;
        };

        let mut last_removed: Option<String> = None;
        for user_id in seats {
            if present.contains(&user_id) {
                continue;
            }

            // The user's own record carries the server id the state keys use.
            let channel = get_user_voice_channels(&user_id)
                .await?
                .into_iter()
                .find(|channel| channel.id == channel_id)
                .unwrap_or_else(|| UserVoiceChannel {
                    id: channel_id.clone(),
                    server_id: None,
                });

            if let Some(state) = get_voice_state(&channel, &user_id).await? {
                if Timestamp::now_utc().duration_since(state.joined_at)
                    < Duration::seconds(GRACE_SECONDS)
                {
                    continue;
                }
            }

            log::info!("voice reconcile: removing stale seat of {user_id} in {channel_id}");
            delete_voice_state(&channel, &user_id).await?;

            EventV1::VoiceChannelLeave {
                id: channel_id.clone(),
                user: user_id.clone(),
            }
            .p(channel_id.clone())
            .await;
            last_removed = Some(user_id);
        }

        // the last seat went: the call is over, as when the last one leaves
        if let Some(user_id) = last_removed {
            let left = get_voice_channel_members(&UserVoiceChannel {
                id: channel_id.clone(),
                server_id: None,
            })
            .await?
            .unwrap_or_default();
            if left.is_empty() {
                if let Err(error) =
                    crate::call_end::end_call(db, Some(amqp), &channel_id, &user_id).await
                {
                    log::warn!("voice reconcile: could not end the call in {channel_id}: {error:?}");
                }
            }
        }
    }

    Ok(())
}

/// End the rings past their deadline that are still ringing: the timer in
/// memory (api.rs) is lost when voice-ingress restarts during a ring
pub async fn sweep_rings(amqp: &AMQP) -> Result<()> {
    for (channel_id, ring_id, initiator) in take_due_rings(crate::api::now_millis()).await? {
        // a newer call in the channel has its own ring
        if !is_current_ring(&channel_id, &ring_id).await? {
            continue;
        }
        // nothing to say when the timer (or an answer) already ended it
        let users = take_ringing(&channel_id).await?;
        announce_ring_end(
            Some(amqp),
            &channel_id,
            Some(&initiator),
            users,
            RingEndReason::Missed,
        )
        .await;
    }
    Ok(())
}

#[cfg(test)]
#[path = "reconcile_tests.rs"]
mod tests;
