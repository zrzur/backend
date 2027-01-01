//! Holds the seats against the rooms, in both directions: clears voice seats
//! that LiveKit no longer knows about, and takes out of LiveKit's rooms who
//! has no seat, or has lost the right to be there.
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
//!
//! The other direction: a webhook that got lost, or a removal that did, leaves
//! somebody in a room whom nobody sees. Every room is looked at, seats or not;
//! who has no seat goes after two looks, a minute apart, never somebody who
//! just came in. The rights of those with a seat are read from the database,
//! so a pass looks at a part of them and the next one goes on from there.

use std::collections::{BTreeMap, HashMap, HashSet};

use futures::StreamExt;
use livekit_api::services::{
    room::{SendDataOptions, UpdateParticipantOptions},
    ServiceError, ServiceResult, TwirpError, TwirpErrorCode,
};
use livekit_protocol::ParticipantInfo;
use redis_kiss::{get_connection, redis::cmd};
use revolt_database::{
    events::client::{EventV1, RingEndReason},
    iso8601_timestamp::{Duration, Timestamp},
    voice::{
        announce_ring_end, delete_voice_state, get_channel_node, get_user_voice_channels,
        get_voice_channel_members, get_voice_state, is_current_ring, may_stay_in_room,
        revoke_voice_reentry, take_due_rings, take_out_of_room, take_ringing, UserVoiceChannel,
        VoiceClient,
    },
    Database, AMQP,
};
use revolt_result::{create_error, Error, ErrorType, Result, ToRevoltError};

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

/// So many looks in a row must find someone without a seat before they are
/// taken out: the webhook of their join may be on its way.
const STRAY_LOOKS: u8 = 2;

/// Most rooms without a single seat that one pass looks into. There are next
/// to none; what a hard stop left behind must not hold up the pass.
const UNSEATED_ROOMS: usize = 200;

/// Most people whose rights one pass reads again
const RIGHTS_AT_ONCE: usize = 500;

/// In a room without a seat: by channel and person, how many looks in a row
type Strays = HashMap<(String, String), u8>;

/// A person LiveKit lists in a room, and since when (ms; 0: it did not say)
type Present = HashMap<String, i64>;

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

/// The people of a room, without the voice server's own helpers (a recorder)
fn people(participants: Vec<ParticipantInfo>) -> Present {
    participants
        .into_iter()
        .filter(|participant| participant.kind == 0)
        .map(|participant| {
            let since = if participant.joined_at_ms > 0 {
                participant.joined_at_ms
            } else {
                participant.joined_at * 1000
            };
            (participant.identity, since)
        })
        .collect()
}

/// Whether a room was made by this Zrzur (`create_room` writes that into it).
/// Another program may share the voice server: its rooms are not touched.
fn is_marked_ours(metadata: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(metadata).is_ok_and(|metadata| metadata.get("server").is_some())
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
) -> (Option<Present>, Silent) {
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
        return (gone.then(Present::new), silent);
    }

    let Ok(participants) = voice_client.get_room_participants(node, channel_id).await else {
        return (None, silent);
    };
    let mut present = people(participants);

    // somebody came back into a room from before the stop: it runs again, and
    // still lists the others. It counts only who is really there.
    if present.len() > counted as usize {
        for user_id in seats {
            if !present.contains_key(user_id) {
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
    strays: Strays,
    /// Where the next pass goes on: the last room without seats looked into,
    /// and the last person whose rights were read
    last_unseated: String,
    last_checked: (String, String),
}

/// A room as its node lists it
struct Listed {
    count: u32,
    ours: bool,
}

/// What a pass found out for the other direction
#[derive(Default)]
struct Found {
    /// In a room without a seat: channel, node, person, whether the room is ours
    strays: Vec<(String, String, String, bool)>,
    /// With a seat and there: by channel and person, the node
    seated: BTreeMap<(String, String), String>,
}

/// The next `count` of a sorted list after `last`, from the top again at its end
fn next_part<K: Ord + Clone>(sorted: &[K], last: &K, count: usize) -> Vec<K> {
    let from = sorted.partition_point(|key| key <= last);
    sorted[from..].iter().chain(&sorted[..from]).take(count).cloned().collect()
}

impl Reconciler {
    /// One pass: remove every seat whose user is not in the LiveKit room, and
    /// end the call of a room that is left empty (call_end.rs)
    pub async fn pass(&mut self, voice_client: &VoiceClient, db: &Database, amqp: &AMQP) -> Result<()> {
        // whatever is not found silent in this pass starts from nothing: a node
        // that did not answer meanwhile leaves no count behind
        let before = std::mem::take(&mut self.silent);
        let found = reconcile(voice_client, db, amqp, &before, &mut self.silent, &self.strays, &mut self.last_unseated).await?;
        self.take_out_strays(voice_client, db, found.strays).await?;
        self.take_out_unentitled(voice_client, db, found.seated).await
    }

    /// Who is in a room without a seat: nobody sees them there. They may join
    /// again, properly.
    async fn take_out_strays(
        &mut self,
        voice_client: &VoiceClient,
        db: &Database,
        found: Vec<(String, String, String, bool)>,
    ) -> Result<()> {
        let before = std::mem::take(&mut self.strays);
        let mut due = Vec::new();
        for (channel_id, node, user_id, ours) in found {
            let key = (channel_id, user_id);
            let count = before.get(&key).copied().unwrap_or_default().saturating_add(1);
            if count >= STRAY_LOOKS {
                due.push((key.clone(), node, ours));
            }
            self.strays.insert(key, count);
        }
        futures::stream::iter(due)
            .for_each_concurrent(ROOMS_AT_ONCE, |((channel_id, user_id), node, ours)| async move {
                let seat = UserVoiceChannel { id: channel_id.clone(), server_id: None };
                // sat down since this pass read the seats
                match get_voice_channel_members(&seat).await {
                    Ok(members) if !members.iter().flatten().any(|id| *id == user_id) => {}
                    _ => return,
                }
                if !ours && db.fetch_channel(&channel_id).await.is_err() {
                    return;
                }
                log::info!("voice reconcile: {user_id} is in {channel_id} without a seat: out");
                // not queued when it fails: the next pass finds them again
                if let Err(error) = voice_client.remove_user(&node, &user_id, &channel_id).await {
                    log::warn!("voice reconcile: could not take {user_id} out of {channel_id}: {error:?}");
                }
            })
            .await;
        Ok(())
    }

    /// Who has a seat but may not be there any more (a removal that got lost,
    /// a right taken away while the voice server was gone)
    async fn take_out_unentitled(
        &mut self,
        voice_client: &VoiceClient,
        db: &Database,
        seated: BTreeMap<(String, String), String>,
    ) -> Result<()> {
        let everyone: Vec<(String, String)> = seated.keys().cloned().collect();
        let part = next_part(&everyone, &self.last_checked, RIGHTS_AT_ONCE);
        if let Some(last) = part.last() {
            self.last_checked = last.clone();
        }
        let seated = &seated;
        futures::stream::iter(part)
            .for_each_concurrent(ROOMS_AT_ONCE, |key| async move {
                let (channel_id, user_id) = &key;
                match still_entitled(db, channel_id, user_id).await {
                    Ok(true) => return,
                    Ok(false) => {}
                    // the database did not say: nobody goes
                    Err(error) => {
                        log::warn!("voice reconcile: rights of {user_id} in {channel_id}: {error:?}");
                        return;
                    }
                }
                log::info!("voice reconcile: {user_id} may not be in {channel_id} any more: out");
                let node = seated.get(&key).map(String::as_str);
                let out = async {
                    revoke_voice_reentry(channel_id, user_id).await?;
                    take_out_of_room(voice_client, node, channel_id, user_id, None).await
                };
                if let Err(error) = out.await {
                    log::warn!("voice reconcile: could not take {user_id} out of {channel_id}: {error:?}");
                }
            })
            .await;
        Ok(())
    }
}

/// Whether someone with a seat may still sit there; a room or a person that
/// is gone: no
async fn still_entitled(db: &Database, channel_id: &str, user_id: &str) -> Result<bool> {
    let look = async {
        let channel = db.fetch_channel(channel_id).await?;
        let user = db.fetch_user(user_id).await?;
        may_stay_in_room(db, &user, &channel).await
    };
    match look.await {
        Err(error) if matches!(error.error_type, ErrorType::NotFound) => Ok(false),
        answer => answer,
    }
}

async fn reconcile(
    voice_client: &VoiceClient,
    db: &Database,
    amqp: &AMQP,
    before: &Silent,
    silent: &mut Silent,
    strays: &Strays,
    last_unseated: &mut String,
) -> Result<Found> {
    let mut result = Found::default();
    // Rooms that exist on each reachable node. A node that does not answer
    // is skipped, so a short outage never empties its channels.
    let mut live_rooms: HashMap<&str, HashMap<String, Listed>> = HashMap::new();
    for (name, room) in &voice_client.rooms {
        match room.client.list_rooms(Vec::new()).await {
            Ok(rooms) => {
                let rooms = rooms.into_iter().map(|room| {
                    let ours = is_marked_ours(&room.metadata);
                    (room.name, Listed { count: room.num_participants, ours })
                });
                live_rooms.insert(name, rooms.collect());
            }
            Err(error) => log::warn!("voice reconcile: node {name} unreachable: {error:?}"),
        }
    }

    let only_node = (voice_client.rooms.len() == 1)
        .then(|| voice_client.rooms.keys().next().cloned())
        .flatten();

    let with_seats: HashSet<String> = channels_with_seats().await?.into_iter().collect();
    // rooms with people in them and not one seat
    let mut unseated: Vec<(String, &str)> = live_rooms
        .iter()
        .flat_map(|(node, rooms)| rooms.iter().map(move |(name, room)| (name, room, *node)))
        .filter(|(name, room, _)| room.count > 0 && !with_seats.contains(*name))
        .map(|(name, _, node)| (name.clone(), node))
        .collect();
    unseated.sort();
    // first the ones where somebody was found the last time
    let again: HashSet<&String> = strays.keys().map(|(channel_id, _)| channel_id).collect();
    let (mut unseated, others): (Vec<_>, Vec<_>) =
        unseated.into_iter().partition(|(channel_id, _)| again.contains(channel_id));
    let others = next_part(&others, &(last_unseated.clone(), ""), UNSEATED_ROOMS);
    if let Some((last, _)) = others.last() {
        *last_unseated = last.clone();
    }
    unseated.extend(others);

    let mut looked_at = Vec::new();
    for channel_id in with_seats {
        let Some(node) = get_channel_node(&channel_id).await?.or_else(|| only_node.clone())
        else {
            continue;
        };
        let Some(rooms) = live_rooms.get(node.as_str()) else {
            continue;
        };
        let counted = rooms.get(&channel_id).map(|room| room.count);
        looked_at.push((channel_id, node, counted));
    }

    // All of them first, then what follows from it. Going through them while the
    // others still run would stop those wherever they are, also with the lock of
    // the connections to Redis just handed to them: what comes below would wait
    // for that lock, and with it every call of this service, until it gives up.
    let found: Vec<_> = futures::stream::iter(looked_at)
        .map(|(channel_id, node, counted)| async move {
            let seats = get_voice_channel_members(&UserVoiceChannel {
                id: channel_id.clone(),
                server_id: None,
            })
            .await?
            .unwrap_or_default();
            let (present, silent) = match counted {
                Some(counted) => present_in(voice_client, &node, &channel_id, counted, &seats, before).await,
                None => (Some(Present::new()), Silent::new()),
            };
            Ok::<_, Error>((channel_id, node, seats, present, silent))
        })
        .buffer_unordered(ROOMS_AT_ONCE)
        .collect()
        .await;

    for look in found {
        let (channel_id, node, seats, present, still_silent) = look?;
        silent.extend(still_silent);
        let Some(present) = present else {
            continue;
        };

        for user_id in stray_people(&present, &seats) {
            // a room with seats is one of ours
            result.strays.push((channel_id.clone(), node.clone(), user_id, true));
        }

        let mut last_removed: Option<String> = None;
        for user_id in seats {
            if present.contains_key(&user_id) {
                result.seated.insert((channel_id.clone(), user_id), node.clone());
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

    let mut inside = futures::stream::iter(unseated)
        .map(|(channel_id, node)| async move {
            (voice_client.get_room_participants(node, &channel_id).await, channel_id, node)
        })
        .buffer_unordered(ROOMS_AT_ONCE);
    while let Some((participants, channel_id, node)) = inside.next().await {
        let ours = live_rooms[node].get(&channel_id).is_some_and(|room| room.ours);
        for user_id in stray_people(&people(participants.unwrap_or_default()), &[]) {
            result.strays.push((channel_id.clone(), node.to_string(), user_id, ours));
        }
    }

    Ok(result)
}

/// Who is in a room without a seat, and did not come in just now
fn stray_people(present: &Present, seats: &[String]) -> Vec<String> {
    let now = crate::api::now_millis();
    present
        .iter()
        .filter(|(user_id, since)| !seats.contains(user_id) && now - **since >= GRACE_SECONDS * 1000)
        .map(|(user_id, _)| user_id.clone())
        .collect()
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
