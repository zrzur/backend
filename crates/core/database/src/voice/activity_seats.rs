//! Who is in an activity of a text channel or a private chat (proposal 0072).
//!
//! There is no call below it, so each app says every 25 s that it is still
//! there (`ActivityHere` on the gateway). One sorted set holds the moment at
//! which each seat runs out; it is written in the same step as the state of
//! the activity, so neither is ever without the other. `sweep_activity_seats`
//! (voice-ingress, every few seconds) does what has come due:
//!
//! - `<channel> <session> <user>`: no sign of life, the person is out
//! - `<channel> <session> -`: nobody was in it for a while, it ends
//!
//! Nothing is written into the chat: who plays is seen from the state alone.
use std::collections::HashMap;

use redis_kiss::{redis::cmd, AsyncCommands};
use revolt_models::v0::RoomActivity;
use revolt_result::{create_error, Result, ToRevoltError};

use super::{change_room_activity, get_connection, leave, leave_slot, room_clock, room_of_slot, stop_watching_in, ActivityChange};

pub(super) const SEATS: &str = "room_activity:seats";
/// A seat lasts this long after a sign of life
const SEAT_MS: u64 = 75_000;
/// One that nobody is in waits this long for somebody
const EMPTY_MS: u64 = 30_000;
/// What came due and could not be done is tried again after this long
const AGAIN_MS: u64 = 30_000;
/// Looked at in one round
const AT_ONCE: usize = 500;
/// Longer than a state is kept
const KEEP_SECONDS: usize = 2 * 24 * 60 * 60;

const EMPTY: &str = "-";

fn seat(channel_id: &str, session: &str, who: &str) -> String {
    format!("{channel_id} {session} {who}")
}

/// Before a state is written: with nobody in it, one in a voice room is over
/// and one in a chat waits a little. The host is always somebody in it.
pub(super) fn kept(mut activity: RoomActivity, now: u64) -> Option<RoomActivity> {
    match activity.people.first() {
        None => {
            activity.place?;
            activity.ends_at.get_or_insert(now + EMPTY_MS);
        }
        Some(first) => {
            activity.ends_at = None;
            if !activity.people.contains(&activity.host) {
                activity.host = first.clone();
            }
        }
    }
    Some(activity)
}

/// Seats to write with a change of the state
#[derive(Debug, Default, PartialEq)]
pub(super) struct Seats {
    /// Moment, seat, moment, seat …
    pub(super) taken: Vec<String>,
    pub(super) gone: Vec<String>,
}

pub(super) fn changed(channel_id: &str, before: Option<&RoomActivity>, after: Option<&RoomActivity>, now: u64) -> Seats {
    let in_chat = |a: &&RoomActivity| a.place.is_some();
    let (before, after) = (before.filter(in_chat), after.filter(in_chat));
    let mut seats = Seats::default();
    let who = |a: &RoomActivity| -> Vec<String> {
        let waits = a.people.is_empty().then(|| EMPTY.to_string());
        a.people.iter().cloned().chain(waits).map(|who| seat(channel_id, &a.id, &who)).collect()
    };
    let (old, new) = (before.map(who).unwrap_or_default(), after.map(who).unwrap_or_default());
    if let Some(after) = after {
        let until = after.ends_at.unwrap_or(now + SEAT_MS);
        for seat in new.iter().filter(|seat| !old.contains(seat)) {
            seats.taken.extend([until.to_string(), seat.clone()]);
        }
    }
    seats.gone.extend(old.into_iter().filter(|seat| !new.contains(seat)));
    seats
}

/// A sign of life. It never makes a seat, it only keeps one; the caller asked
/// whether the person may still be in this chat.
pub async fn still_here(channel_id: &str, session: &str, user_id: &str) -> Result<()> {
    if session.len() != 26 || !session.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return Err(create_error!(InvalidProperty));
    }
    let mut conn = get_connection().await?.into_inner();
    // it may be the test version that they are in
    let slot: Option<String> = cmd("GET").arg(of_key(user_id)).query_async(&mut conn).await.to_internal_error()?;
    let slot = slot.filter(|slot| room_of_slot(slot) == channel_id);
    cmd("ZADD")
        .arg(SEATS)
        .arg("XX")
        .arg(room_clock() + SEAT_MS)
        .arg(seat(slot.as_deref().unwrap_or(channel_id), session, user_id))
        .query_async(&mut conn)
        .await
        .to_internal_error()
}

fn of_key(user_id: &str) -> String {
    format!("room_activity:of:{user_id}")
}

/// A person is in one activity at a time: they came into this one, so they
/// are out of the one before, wherever it was
pub async fn only_here(channel_id: &str, user_id: &str) -> Result<()> {
    let before: Option<String> = cmd("SET")
        .arg(of_key(user_id))
        .arg(channel_id)
        .arg("EX")
        .arg(KEEP_SECONDS)
        .arg("GET")
        .query_async(&mut get_connection().await?.into_inner())
        .await
        .to_internal_error()?;
    match before.filter(|before| before != channel_id) {
        Some(before) => leave_slot(&before, user_id).await,
        None => Ok(()),
    }
}

/// Out of the activity they are in, if it runs in one of these chats: they
/// were kicked, banned, blocked, or may not write for a while. Nor do they
/// hear of the test versions there, whether they were in one or not
pub async fn leave_activity_in(channels: &[String], user_id: &str) -> Result<()> {
    let here: Option<String> = get_connection().await?.get(of_key(user_id)).await.to_internal_error()?;
    let left = match here.filter(|here| channels.iter().any(|channel| channel == room_of_slot(here))) {
        Some(here) => leave_slot(&here, user_id).await,
        None => Ok(()),
    };
    stop_watching_in(channels, user_id).await.and(left)
}

/// What runs in these chats and rooms, by channel
pub async fn get_room_activities(channels: &[String]) -> Result<HashMap<String, RoomActivity>> {
    if channels.is_empty() {
        return Ok(HashMap::new());
    }
    let found: Vec<Option<String>> = cmd("MGET")
        .arg(channels.iter().map(|id| super::activity::activity_key(id)).collect::<Vec<_>>())
        .query_async(&mut get_connection().await?.into_inner())
        .await
        .to_internal_error()?;
    let read = |text: Option<String>| serde_json::from_str(&text?).ok();
    Ok(channels.iter().cloned().zip(found).filter_map(|(id, text)| Some((id, read(text)?))).collect())
}

/// Take what is due for this round, so that a second service leaves it alone;
/// if this one stops half way, it comes due again
const TAKE_SCRIPT: &str = r"
local at = redis.call('ZSCORE', KEYS[1], ARGV[1])
if not at or tonumber(at) > tonumber(ARGV[2]) then return 0 end
redis.call('ZADD', KEYS[1], ARGV[3], ARGV[1])
return 1
";

/// Done with it, unless somebody took the seat anew meanwhile
const DONE_SCRIPT: &str = r"
local at = redis.call('ZSCORE', KEYS[1], ARGV[1])
if at and tonumber(at) == tonumber(ARGV[2]) then redis.call('ZREM', KEYS[1], ARGV[1]) end
return 1
";

async fn run_script(script: &str, seat: &str, times: &[u64]) -> Result<bool> {
    let done: i64 = cmd("EVAL")
        .arg(script)
        .arg(1)
        .arg(SEATS)
        .arg(seat)
        .arg(times)
        .query_async(&mut get_connection().await?.into_inner())
        .await
        .to_internal_error()?;
    Ok(done == 1)
}

async fn come_due(seat: &str, now: u64) -> Result<()> {
    let mut parts = seat.split(' ');
    let (Some(channel), Some(session), Some(who)) = (parts.next(), parts.next(), parts.next()) else { return Ok(()) };
    change_room_activity(channel, |before| {
        let Some(activity) = before.filter(|a| a.id == session) else { return Ok(ActivityChange::Same) };
        Ok(if who != EMPTY {
            leave(Some(activity), who)
        } else if activity.people.is_empty() && activity.ends_at.is_none_or(|at| at <= now) {
            ActivityChange::To(None)
        } else {
            ActivityChange::Same
        })
    })
    .await?;
    Ok(())
}

/// Everything that has come due by `now`
pub async fn sweep_activity_seats(now: u64) -> Result<()> {
    let due: Vec<String> = cmd("ZRANGEBYSCORE")
        .arg(SEATS)
        .arg("-inf")
        .arg(now)
        .arg("LIMIT")
        .arg(0)
        .arg(AT_ONCE)
        .query_async(&mut get_connection().await?.into_inner())
        .await
        .to_internal_error()?;
    for seat in due {
        let again = now + AGAIN_MS;
        if !run_script(TAKE_SCRIPT, &seat, &[now, again]).await? {
            continue;
        }
        match come_due(&seat, now).await {
            Ok(()) => {
                run_script(DONE_SCRIPT, &seat, &[again]).await?;
            }
            // one that fails does not hold the others back
            Err(error) => log::error!("activity seat could not be cleared: {error:?}"),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::voice::{get_room_activity, join};
    use revolt_models::v0::{RoomActivityKind, RoomAppPlace};
    use RoomActivityKind::{Draw, Watch};

    const CHAT: Option<RoomAppPlace> = Some(RoomAppPlace::Chat);

    fn id() -> String {
        ulid::Ulid::new().to_string()
    }

    async fn until(seat: &str) -> Option<f64> {
        get_connection().await.unwrap().zscore(SEATS, seat).await.unwrap()
    }

    /// As if this much time had passed for one seat
    async fn older(seat: &str) {
        let () = get_connection().await.unwrap().zadd(SEATS, seat, 1).await.unwrap();
    }

    /// One moment for all: other tests may have seats in the same Redis
    async fn come(seat: &str) {
        assert!(run_script(TAKE_SCRIPT, seat, &[room_clock(), room_clock() + AGAIN_MS]).await.unwrap());
        come_due(seat, room_clock()).await.unwrap();
    }

    #[tokio::test]
    async fn a_seat_lasts_as_long_as_the_signs_of_life() {
        let chat = id();
        let one = change_room_activity(&chat, |now| join(now, Watch, CHAT, "a")).await.unwrap().unwrap();
        change_room_activity(&chat, |now| join(now, Watch, CHAT, "b")).await.unwrap();
        let (a, b) = (seat(&chat, &one.id, "a"), seat(&chat, &one.id, "b"));
        assert!(until(&a).await.unwrap() > (room_clock() + SEAT_MS - 5_000) as f64);
        // kept by a sign, and only one's own
        older(&a).await;
        still_here(&chat, &one.id, "a").await.unwrap();
        assert!(until(&a).await.unwrap() > room_clock() as f64);
        still_here(&chat, &one.id, "z").await.unwrap();
        assert!(until(&seat(&chat, &one.id, "z")).await.is_none(), "a sign makes no seat");
        assert!(still_here(&chat, "x y", "a").await.is_err());

        older(&a).await;
        come(&a).await;
        let now = get_room_activity(&chat).await.unwrap().unwrap();
        assert_eq!((now.people, now.host.as_str(), now.ends_at), (vec!["b".to_string()], "b", None));
        assert!(until(&a).await.is_none() && until(&b).await.is_some());
    }

    #[tokio::test]
    async fn an_empty_one_waits_a_little() {
        let chat = id();
        let one = change_room_activity(&chat, |now| join(now, Watch, CHAT, "a")).await.unwrap().unwrap();
        leave_slot(&chat, "a").await.unwrap();
        let waits = seat(&chat, &one.id, EMPTY);
        let empty = get_room_activity(&chat).await.unwrap().unwrap();
        assert!(empty.people.is_empty() && empty.ends_at.unwrap() <= room_clock() + EMPTY_MS);
        assert_eq!(until(&waits).await, empty.ends_at.map(|at| at as f64));
        // somebody else finds the same session, and leads it
        let again = change_room_activity(&chat, |now| join(now, Watch, CHAT, "b")).await.unwrap().unwrap();
        assert_eq!((again.id.as_str(), again.host.as_str(), again.ends_at), (one.id.as_str(), "b", None));
        assert!(until(&waits).await.is_none());
        // not ended by a round that is late
        come_due(&waits, room_clock() + 10 * EMPTY_MS).await.unwrap();
        assert!(get_room_activity(&chat).await.unwrap().is_some());

        leave_slot(&chat, "b").await.unwrap();
        come_due(&waits, room_clock()).await.unwrap();
        assert!(get_room_activity(&chat).await.unwrap().is_some(), "not before its time");
        come_due(&waits, room_clock() + EMPTY_MS + 1).await.unwrap();
        assert!(get_room_activity(&chat).await.unwrap().is_none());
        assert!(until(&waits).await.is_none());
    }

    /// Everybody left: another one may start at once, with nothing left over
    #[tokio::test]
    async fn an_empty_one_is_in_nobodys_way() {
        let chat = id();
        let one = change_room_activity(&chat, |now| join(now, Watch, CHAT, "a")).await.unwrap().unwrap();
        assert!(change_room_activity(&chat, |now| join(now, Draw, CHAT, "b")).await.is_err(), "somebody is in it");
        leave_slot(&chat, "a").await.unwrap();
        let other = change_room_activity(&chat, |now| join(now, Draw, CHAT, "b")).await.unwrap().unwrap();
        assert_ne!(other.id, one.id);
        assert_eq!((other.kind, other.people, other.ends_at), (Draw, vec!["b".to_string()], None));
        assert!(until(&seat(&chat, &one.id, EMPTY)).await.is_none() && until(&seat(&chat, &other.id, "b")).await.is_some());
        // the round for the old one, already on its way, leaves the new one alone
        come_due(&seat(&chat, &one.id, EMPTY), room_clock() + 10 * EMPTY_MS).await.unwrap();
        assert_eq!(get_room_activity(&chat).await.unwrap().map(|a| a.id), Some(other.id));
    }

    #[tokio::test]
    async fn a_round_takes_what_is_due_once() {
        let chat = id();
        let one = change_room_activity(&chat, |now| join(now, Watch, CHAT, "a")).await.unwrap().unwrap();
        let a = seat(&chat, &one.id, "a");
        older(&a).await;
        let now = room_clock();
        assert!(run_script(TAKE_SCRIPT, &a, &[now, now + AGAIN_MS]).await.unwrap());
        assert!(!run_script(TAKE_SCRIPT, &a, &[now, now + AGAIN_MS]).await.unwrap(), "a second service leaves it");
        // taken anew meanwhile: stays
        still_here(&chat, &one.id, "a").await.unwrap();
        run_script(DONE_SCRIPT, &a, &[now + AGAIN_MS]).await.unwrap();
        assert!(until(&a).await.is_some());
        older(&a).await;
        sweep_activity_seats(room_clock()).await.unwrap();
        assert!(get_room_activity(&chat).await.unwrap().unwrap().people.is_empty());
    }

    #[tokio::test]
    async fn one_activity_at_a_time() {
        let (first, second, me) = (id(), id(), id());
        for chat in [&first, &second] {
            change_room_activity(chat, |now| join(now, Watch, CHAT, &me)).await.unwrap();
            only_here(chat, &me).await.unwrap();
        }
        assert!(get_room_activity(&first).await.unwrap().unwrap().people.is_empty());
        only_here(&second, &me).await.unwrap();
        assert_eq!(get_room_activity(&second).await.unwrap().unwrap().people, [me.clone()]);
        leave_activity_in(&[first.clone()], &me).await.unwrap();
        assert_eq!(get_room_activity(&second).await.unwrap().unwrap().people.len(), 1);
        let running = get_room_activities(&[id(), second.clone()]).await.unwrap();
        assert_eq!(running.keys().collect::<Vec<_>>(), [&second]);
        leave_activity_in(&[first, second.clone()], &me).await.unwrap();
        assert!(get_room_activity(&second).await.unwrap().unwrap().people.is_empty());
    }

    #[test]
    fn voice_rooms_have_no_seats_here() {
        let ActivityChange::To(Some(a)) = join(None, Watch, None, "a").unwrap() else { panic!() };
        assert_eq!(changed("c", None, Some(&a), 1), Seats::default());
        assert_eq!(changed("c", Some(&a), None, 1), Seats::default());
        assert!(kept(RoomActivity { people: vec![], ..a }, 1).is_none(), "the last one out ends it");
    }
}
