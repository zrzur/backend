//! The activity of a voice room (proposal 0067), kept in Redis next to the
//! voice state: one per room, one JSON value. It lives only while people are
//! in it: whoever loses the voice seat leaves the activity too, so a crash,
//! a kick or a ban needs no sign of life of its own.
//!
//! Every change is read, made in memory and written back only if nobody else
//! wrote meanwhile, so no change is lost and the list never goes out of step.
use redis_kiss::{redis::cmd, AsyncCommands};
use revolt_models::v0::{RoomActivity, RoomActivityKind, WatchItem, WatchState};
use revolt_result::{create_error, Result, ToRevoltError};
use ulid::Ulid;

use super::get_connection;
use crate::events::client::EventV1;

/// Most videos waiting in the list
pub const MAX_WATCH_LIST: usize = 50;
/// A room's state is forgotten after this long without any change
const KEEP_SECONDS: usize = 24 * 60 * 60;
/// Longest moment in a video that is taken (a day)
const MAX_POSITION_MS: u64 = 24 * 60 * 60 * 1000;

pub(crate) fn activity_key(channel_id: &str) -> String {
    format!("room_activity:{channel_id}")
}

/// Milliseconds since 1970
pub fn room_clock() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

pub async fn get_room_activity(channel_id: &str) -> Result<Option<RoomActivity>> {
    let text: Option<String> = get_connection()
        .await?
        .get(activity_key(channel_id))
        .await
        .to_internal_error()?;
    Ok(text.and_then(|text| serde_json::from_str(&text).ok()))
}

/// What a change made of the state
pub enum ActivityChange {
    /// Nothing to write or tell
    Same,
    /// The new state; none: it ended
    To(Option<RoomActivity>),
}

/// Write only if the value is still the one that was read
const SWAP_SCRIPT: &str = r"
local now = redis.call('GET', KEYS[1])
if (now or '') ~= ARGV[1] then return 0 end
if ARGV[2] == '' then redis.call('DEL', KEYS[1]) else redis.call('SET', KEYS[1], ARGV[2], 'EX', ARGV[3]) end
return 1
";

/// Change the room's activity and tell everyone who sees the room. `change`
/// may run more than once.
pub async fn change_room_activity(
    channel_id: &str,
    change: impl Fn(Option<RoomActivity>) -> Result<ActivityChange>,
) -> Result<Option<RoomActivity>> {
    let key = activity_key(channel_id);
    for _ in 0..20 {
        let text: Option<String> = get_connection().await?.get(&key).await.to_internal_error()?;
        let before: Option<RoomActivity> = text.as_deref().and_then(|text| serde_json::from_str(text).ok());
        let revision = before.as_ref().map_or(0, |a| a.revision);
        let after = match change(before.clone())? {
            ActivityChange::Same => return Ok(before),
            ActivityChange::To(after) => after.filter(|a| !a.people.is_empty()).map(|mut a| {
                a.revision = revision + 1;
                super::room_app::settle(&mut a);
                a
            }),
        };
        let written = match &after {
            Some(after) => serde_json::to_string(after).map_err(|_| create_error!(InternalError))?,
            None => String::new(),
        };
        let done: i64 = cmd("EVAL")
            .arg(SWAP_SCRIPT)
            .arg(1)
            .arg(&key)
            .arg(text.unwrap_or_default())
            .arg(written)
            .arg(KEEP_SECONDS)
            .query_async(&mut get_connection().await?.into_inner())
            .await
            .to_internal_error()?;
        if done == 1 {
            EventV1::RoomActivityUpdate {
                id: channel_id.to_string(),
                activity: after.clone(),
                now: room_clock(),
            }
            .p(channel_id.to_string())
            .await;
            super::room_app::tell_app(channel_id, before.as_ref(), after.as_ref()).await;
            return Ok(after);
        }
    }
    // twenty others were faster: the room is overrun
    Err(create_error!(InternalError))
}

/// Go in, or start it. Someone else's running activity of another kind is
/// left alone (`AlreadyConnected`).
pub fn join(before: Option<RoomActivity>, kind: RoomActivityKind, user_id: &str) -> Result<ActivityChange> {
    let Some(mut activity) = before else {
        return Ok(ActivityChange::To(Some(RoomActivity {
            id: Ulid::new().to_string(),
            kind,
            host: user_id.to_string(),
            people: vec![user_id.to_string()],
            revision: 0,
            watch: (kind == RoomActivityKind::Watch).then(WatchState::default),
            app: None,
        })));
    };
    if activity.kind != kind {
        return Err(create_error!(AlreadyConnected));
    }
    if activity.people.iter().any(|id| id == user_id) {
        return Ok(ActivityChange::Same);
    }
    activity.people.push(user_id.to_string());
    Ok(ActivityChange::To(Some(activity)))
}

/// Go out. The last one ends it; a host hands over to whoever is in it longest.
pub fn leave(before: Option<RoomActivity>, user_id: &str) -> ActivityChange {
    let Some(mut activity) = before.filter(|a| a.people.iter().any(|id| id == user_id)) else {
        return ActivityChange::Same;
    };
    activity.people.retain(|id| id != user_id);
    if activity.host == user_id {
        if let Some(next) = activity.people.first() {
            activity.host = next.clone();
        }
    }
    ActivityChange::To(Some(activity))
}

pub async fn leave_room_activity(channel_id: &str, user_id: &str) -> Result<()> {
    change_room_activity(channel_id, |before| Ok(leave(before, user_id))).await?;
    Ok(())
}

/// One thing done to what is watched
#[derive(Clone, Debug)]
pub enum WatchStep {
    Add(WatchItem),
    Remove(String),
    Pick(String),
    Play(u64),
    Pause(u64),
    Seek(u64),
    Next(String),
    HostOnly(bool),
}

/// The moment everybody is at
pub fn moment(state: &WatchState, now: u64) -> u64 {
    if state.playing {
        state.position_ms + now.saturating_sub(state.at)
    } else {
        state.position_ms
    }
}

fn start(state: &mut WatchState, item: Option<WatchItem>, now: u64) {
    state.playing = item.is_some();
    state.current = item;
    state.position_ms = 0;
    state.at = now;
}

pub fn steer(before: Option<RoomActivity>, user_id: &str, step: &WatchStep, now: u64) -> Result<ActivityChange> {
    let mut activity = before.ok_or_else(|| create_error!(NotFound))?;
    if !activity.people.iter().any(|id| id == user_id) {
        return Err(create_error!(NotConnected));
    }
    let is_host = activity.host == user_id;
    let state = activity.watch.as_mut().ok_or_else(|| create_error!(InvalidOperation))?;
    let own = match step {
        // what you put in yourself you may take out again
        WatchStep::Remove(id) => state.next.iter().any(|i| i.id == *id && i.added_by == user_id),
        _ => false,
    };
    let host_step = matches!(step, WatchStep::HostOnly(_));
    if !is_host && !own && (state.host_only || host_step) {
        return Err(create_error!(NotPrivileged));
    }
    let known = |state: &WatchState, id: &str| state.next.iter().position(|i| i.id == *id).ok_or_else(|| create_error!(NotFound));
    match step {
        WatchStep::Add(item) => {
            if state.current.is_none() {
                start(state, Some(item.clone()), now);
            } else if state.next.len() >= MAX_WATCH_LIST {
                return Err(create_error!(PayloadTooLarge));
            } else {
                state.next.push(item.clone());
            }
        }
        WatchStep::Remove(id) => {
            let at = known(state, id)?;
            state.next.remove(at);
        }
        WatchStep::Pick(id) => {
            let at = known(state, id)?;
            let item = state.next.remove(at);
            start(state, Some(item), now);
        }
        WatchStep::Next(id) => {
            // someone else was faster, or it means an older video
            if state.current.as_ref().is_none_or(|c| c.id != *id) {
                return Ok(ActivityChange::Same);
            }
            let item = (!state.next.is_empty()).then(|| state.next.remove(0));
            start(state, item, now);
        }
        WatchStep::Play(at) | WatchStep::Pause(at) | WatchStep::Seek(at) => {
            if state.current.is_none() {
                return Err(create_error!(NotFound));
            }
            if *at > MAX_POSITION_MS {
                return Err(create_error!(InvalidProperty));
            }
            match step {
                WatchStep::Play(_) if state.playing => return Ok(ActivityChange::Same),
                WatchStep::Pause(_) if !state.playing => return Ok(ActivityChange::Same),
                WatchStep::Play(_) => state.playing = true,
                WatchStep::Pause(_) => state.playing = false,
                _ => {}
            }
            state.position_ms = *at;
            state.at = now;
        }
        WatchStep::HostOnly(on) => {
            if state.host_only == *on {
                return Ok(ActivityChange::Same);
            }
            state.host_only = *on;
        }
    }
    Ok(ActivityChange::To(Some(activity)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use revolt_models::v0::WatchSource;

    fn done(change: Result<ActivityChange>) -> Option<RoomActivity> {
        match change.unwrap() {
            ActivityChange::To(a) => a,
            ActivityChange::Same => panic!("nothing changed"),
        }
    }
    fn same(change: Result<ActivityChange>) -> bool {
        matches!(change.unwrap(), ActivityChange::Same)
    }
    fn item(id: &str, by: &str) -> WatchItem {
        WatchItem { id: id.into(), source: WatchSource::Youtube, media: "x".into(), title: None, added_by: by.into() }
    }
    fn two() -> Option<RoomActivity> {
        let a = done(join(None, RoomActivityKind::Watch, "a"));
        done(join(a, RoomActivityKind::Watch, "b"))
    }

    #[test]
    fn people_come_and_go() {
        let a = two();
        assert_eq!(a.as_ref().unwrap().host, "a");
        assert!(same(join(a.clone(), RoomActivityKind::Watch, "b")));
        assert!(join(a.clone(), RoomActivityKind::Draw, "c").is_err(), "another kind runs");
        let ActivityChange::To(a) = leave(a, "a") else { panic!() };
        assert_eq!(a.as_ref().unwrap().host, "b", "handed over");
        assert!(matches!(leave(a.clone(), "z"), ActivityChange::Same));
        let ActivityChange::To(Some(a)) = leave(a, "b") else { panic!() };
        assert!(a.people.is_empty());
    }

    #[test]
    fn everybody_is_at_the_same_moment() {
        let a = done(steer(two(), "b", &WatchStep::Add(item("1", "b")), 1_000));
        let w = |a: &Option<RoomActivity>| a.as_ref().unwrap().watch.clone().unwrap();
        assert!(w(&a).playing);
        assert_eq!(moment(&w(&a), 6_000), 5_000);
        let a = done(steer(a, "a", &WatchStep::Pause(5_000), 6_000));
        assert_eq!(moment(&w(&a), 60_000), 5_000);
        assert!(same(steer(a.clone(), "a", &WatchStep::Pause(9_000), 61_000)));
        let a = done(steer(a, "b", &WatchStep::Play(5_000), 70_000));
        assert_eq!(moment(&w(&a), 71_000), 6_000);
        let a = done(steer(a, "b", &WatchStep::Seek(90_000), 71_000));
        assert_eq!(moment(&w(&a), 72_000), 91_000);
        assert!(steer(a.clone(), "b", &WatchStep::Seek(u64::MAX), 71_000).is_err());
        assert!(steer(a, "stranger", &WatchStep::Seek(1), 71_000).is_err());
    }

    #[test]
    fn two_people_at_the_end_skip_one_video() {
        let mut a = two();
        for id in ["1", "2", "3"] {
            a = done(steer(a, "a", &WatchStep::Add(item(id, "a")), 0));
        }
        a = done(steer(a, "a", &WatchStep::Next("1".into()), 5));
        assert!(same(steer(a.clone(), "b", &WatchStep::Next("1".into()), 6)));
        assert_eq!(a.as_ref().unwrap().watch.as_ref().unwrap().current.as_ref().unwrap().id, "2");
        a = done(steer(a, "a", &WatchStep::Next("2".into()), 5));
        a = done(steer(a, "a", &WatchStep::Next("3".into()), 5));
        let w = a.unwrap().watch.unwrap();
        assert!(w.current.is_none() && !w.playing);
    }

    #[test]
    fn only_the_host_steers_when_the_host_wants_it() {
        let a = done(steer(two(), "a", &WatchStep::Add(item("1", "a")), 0));
        let a = done(steer(a, "b", &WatchStep::Add(item("2", "b")), 0));
        let a = done(steer(a, "a", &WatchStep::Add(item("3", "a")), 0));
        assert!(steer(a.clone(), "b", &WatchStep::HostOnly(true), 0).is_err());
        let a = done(steer(a, "a", &WatchStep::HostOnly(true), 0));
        for step in [WatchStep::Pause(1), WatchStep::Seek(1), WatchStep::Next("1".into()), WatchStep::Remove("3".into()), WatchStep::Add(item("9", "b"))] {
            assert!(steer(a.clone(), "b", &step, 0).is_err(), "{step:?}");
        }
        done(steer(a, "b", &WatchStep::Remove("2".into()), 0));
    }

    #[test]
    fn the_list_has_an_end() {
        let mut a = two();
        for i in 0..=MAX_WATCH_LIST {
            a = done(steer(a, "a", &WatchStep::Add(item(&i.to_string(), "a")), 0));
        }
        assert!(steer(a, "a", &WatchStep::Add(item("more", "a")), 0).is_err());
    }
}
