//! The activity of a voice room (proposal 0067), kept in Redis next to the
//! voice state: one per room, one JSON value. It lives only while people are
//! in it: whoever loses the voice seat leaves the activity too, so a crash,
//! a kick or a ban needs no sign of life of its own.
//!
//! One in a text channel or a private chat (`place`) has no voice seat below
//! it: its people have seats of their own, see `activity_seats`.
//!
//! Every change is read, made in memory and written back only if nobody else
//! wrote meanwhile, so no change is lost and the list never goes out of step.
use redis_kiss::{redis::cmd, AsyncCommands};
use revolt_models::v0::{RoomActivity, RoomAppPlace, RoomActivityKind, WatchItem, WatchState};
use revolt_result::{create_error, Result, ToRevoltError};
use ulid::Ulid;

use super::get_connection;
use crate::events::client::{told, EventV1};

/// Most videos waiting in the list
pub const MAX_WATCH_LIST: usize = 50;
/// Most videos one person may have in the list, the running one included
const MAX_WATCH_EACH: usize = 10;
/// Largest list, written out; it goes to everybody in it with every step
const MAX_WATCH_BYTES: usize = 32 * 1024;
/// A room's state is forgotten after this long without any change
const KEEP_SECONDS: usize = 24 * 60 * 60;
/// Longest moment in a video that is taken (a day)
const MAX_POSITION_MS: u64 = 24 * 60 * 60 * 1000;

pub(crate) fn activity_key(channel_id: &str) -> String {
    format!("room_activity:{channel_id}")
}

/// Where the test version of a published activity runs: beside the room's
/// activity, one for each app, under a name of its own. Everything that
/// takes "the channel" of a state takes this as well
pub fn test_slot(channel_id: &str, app_id: &str) -> String {
    format!("{channel_id}~{app_id}")
}

/// The app whose test version this is
pub fn tested_app(slot: &str) -> Option<&str> {
    slot.split_once('~').map(|(_, app)| app)
}

/// The channel, whether this is one or a test version in it
pub fn room_of_slot(slot: &str) -> &str {
    slot.split_once('~').map_or(slot, |(channel, _)| channel)
}

fn slots_key(channel_id: &str) -> String {
    format!("room_activity:tests:{channel_id}")
}

fn watchers_key(slot: &str) -> String {
    format!("room_activity:tests:{slot}:watchers")
}

/// Before a test version is opened: `watchers` hear of it, nobody else does
pub async fn test_opens(slot: &str, watchers: &[String]) -> Result<()> {
    let slots = slots_key(room_of_slot(slot));
    let mut pipe = redis_kiss::redis::pipe();
    pipe.atomic().sadd(&slots, slot).ignore().expire(&slots, 7 * KEEP_SECONDS).ignore();
    pipe.query_async::<_, ()>(&mut get_connection().await?.into_inner()).await.to_internal_error()?;
    test_heard_by(slot, watchers).await
}

/// These hear of the test version from now on, and nobody else
pub async fn test_heard_by(slot: &str, watchers: &[String]) -> Result<()> {
    let heard = watchers_key(slot);
    let mut pipe = redis_kiss::redis::pipe();
    pipe.atomic().del(&heard).ignore();
    if !watchers.is_empty() {
        pipe.sadd(&heard, watchers).ignore().expire(&heard, 7 * KEEP_SECONDS).ignore();
    }
    pipe.query_async(&mut get_connection().await?.into_inner()).await.to_internal_error()
}

/// They hear of this test version no longer
pub(super) async fn stop_watching(slot: &str, user_id: &str) -> Result<()> {
    get_connection().await?.srem::<_, _, ()>(watchers_key(slot), user_id).await.to_internal_error()
}

/// They hear of no test version in these channels any longer
pub(super) async fn stop_watching_in(channels: &[String], user_id: &str) -> Result<()> {
    if channels.is_empty() {
        return Ok(());
    }
    let mut conn = get_connection().await?.into_inner();
    let mut ask = redis_kiss::redis::pipe();
    for channel in channels {
        ask.smembers(slots_key(channel));
    }
    let slots: Vec<Vec<String>> = ask.query_async(&mut conn).await.to_internal_error()?;
    let mut take = redis_kiss::redis::pipe();
    for slot in slots.iter().flatten() {
        take.srem(watchers_key(slot), user_id).ignore();
    }
    if slots.iter().all(Vec::is_empty) {
        return Ok(());
    }
    take.query_async(&mut conn).await.to_internal_error()
}

/// Test versions that may run in this channel
async fn test_slots(channel_id: &str) -> Result<Vec<String>> {
    get_connection().await?.smembers(slots_key(channel_id)).await.to_internal_error()
}

/// The channel's own state and those of the test versions in it
pub(super) async fn all_slots(channel_id: &str) -> Result<Vec<String>> {
    let mut slots = test_slots(channel_id).await?;
    slots.insert(0, channel_id.to_string());
    Ok(slots)
}

/// The test versions running in this channel, each with where it runs. Ask
/// first who may see them
pub async fn get_test_activities(channel_id: &str) -> Result<Vec<(String, RoomActivity)>> {
    let mut found = vec![];
    for slot in test_slots(channel_id).await? {
        if let Some(activity) = get_room_activity(&slot).await? {
            found.push((slot, activity));
        }
    }
    Ok(found)
}

/// This session in this channel, the public one or a test version, and where
/// it runs
pub async fn find_session(channel_id: &str, session: &str) -> Result<Option<(String, RoomActivity)>> {
    if let Some(activity) = get_room_activity(channel_id).await?.filter(|a| a.id == session) {
        return Ok(Some((channel_id.to_string(), activity)));
    }
    Ok(get_test_activities(channel_id).await?.into_iter().find(|(_, a)| a.id == session))
}

/// A test version changed: only those who may try it hear so, and whoever was
/// in it until now
async fn tell_testers(slot: &str, app: &str, before: Option<&RoomActivity>, after: Option<&RoomActivity>) {
    let watchers: Result<Vec<String>> = async { get_connection().await?.smembers(watchers_key(slot)).await.to_internal_error() }.await;
    let mut others = watchers.unwrap_or_else(|error| {
        log::error!("nobody hears of a test version: {error:?}");
        vec![]
    });
    let inside = after.map(|a| a.people.clone()).unwrap_or_default();
    others.extend(before.iter().flat_map(|a| a.people.clone()));
    others.retain(|id| !inside.contains(id));
    others.sort();
    others.dedup();
    let event = |activity| EventV1::RoomTestActivityUpdate {
        id: room_of_slot(slot).to_string(),
        app_id: app.to_string(),
        activity,
        now: room_clock(),
    };
    told(event(after.map(|a| for_outsiders(a.clone()))).private_broadcast(others)).await;
    if let Some(after) = after {
        told(event(Some(after.clone())).private_broadcast(inside)).await;
    }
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

/// The state as somebody sees it who is not in the activity
pub fn for_outsiders(mut activity: RoomActivity) -> RoomActivity {
    activity.watch = None;
    // which number a person has in a bot's activity
    if let Some(app) = &mut activity.app {
        app.known_as.clear();
        app.room = None;
    }
    activity
}

/// What a change made of the state
pub enum ActivityChange {
    /// Nothing to write or tell
    Same,
    /// The new state; none: it ended
    To(Option<RoomActivity>),
}

/// Write only if the value is still the one that was read, and with it what
/// changed about the seats in a chat: ARGV[4] pairs of time and seat, then the
/// seats that are gone
const SWAP_SCRIPT: &str = r"
local now = redis.call('GET', KEYS[1])
if (now or '') ~= ARGV[1] then return 0 end
if ARGV[2] == '' then redis.call('DEL', KEYS[1]) else redis.call('SET', KEYS[1], ARGV[2], 'EX', ARGV[3]) end
local pairs_end = 4 + tonumber(ARGV[4])
for i = 5, pairs_end, 2 do redis.call('ZADD', KEYS[2], ARGV[i], ARGV[i + 1]) end
for i = pairs_end + 1, #ARGV do redis.call('ZREM', KEYS[2], ARGV[i]) end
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
            ActivityChange::To(after) => after.and_then(|a| super::activity_seats::kept(a, room_clock())).map(|mut a| {
                a.revision = revision + 1;
                super::room_app::settle(&mut a);
                a
            }),
        };
        let written = match &after {
            Some(after) => serde_json::to_string(after).map_err(|_| create_error!(InternalError))?,
            None => String::new(),
        };
        let seats = super::activity_seats::changed(channel_id, before.as_ref(), after.as_ref(), room_clock());
        let done: i64 = cmd("EVAL")
            .arg(SWAP_SCRIPT)
            .arg(2)
            .arg(&key)
            .arg(super::activity_seats::SEATS)
            .arg(text.unwrap_or_default())
            .arg(written)
            .arg(KEEP_SECONDS)
            .arg(seats.taken.len())
            .arg(seats.taken)
            .arg(seats.gone)
            .query_async(&mut get_connection().await?.into_inner())
            .await
            .to_internal_error()?;
        if done == 1 {
            if let Some(app) = tested_app(channel_id) {
                told(tell_testers(channel_id, app, before.as_ref(), after.as_ref())).await;
                told(super::room_app::tell_app(channel_id, before.as_ref(), after.as_ref())).await;
                return Ok(after);
            }
            let event = |activity| EventV1::RoomActivityUpdate {
                id: channel_id.to_string(),
                activity,
                now: room_clock(),
            };
            // what is watched, and the numbers of an app's people, are for the
            // people in it; others see who is there
            told(event(after.as_ref().map(|a| for_outsiders(a.clone()))).p(channel_id.to_string())).await;
            if let Some(inside) = after.as_ref().filter(|a| a.watch.is_some() || a.app.is_some()) {
                told(event(after.clone()).private_broadcast(inside.people.clone())).await;
            }
            told(super::room_app::tell_app(channel_id, before.as_ref(), after.as_ref())).await;
            return Ok(after);
        }
    }
    // twenty others were faster: the room is overrun
    Err(create_error!(InternalError))
}

/// Our own activities (not a bot's) end in these rooms: the server switched
/// them off
pub async fn end_room_activities(channels: &[String]) -> Result<()> {
    let ours = |kind| matches!(kind, RoomActivityKind::Draw | RoomActivityKind::Watch);
    for channel in channels {
        if get_room_activity(channel).await?.is_some_and(|a| ours(a.kind)) {
            change_room_activity(channel, |now| {
                Ok(match now {
                    Some(a) if ours(a.kind) => ActivityChange::To(None),
                    _ => ActivityChange::Same,
                })
            })
            .await?;
        }
    }
    Ok(())
}

/// Whether what is there counts for somebody who wants this one (`same`) or
/// another one: an empty one waits in a chat for people who come back to it,
/// and is in nobody else's way
pub fn stands(activity: &RoomActivity, same: bool) -> bool {
    same || !activity.people.is_empty()
}

/// Go in, or start it. Someone else's running activity of another kind is
/// left alone (`AlreadyConnected`).
pub fn join(before: Option<RoomActivity>, kind: RoomActivityKind, place: Option<RoomAppPlace>, user_id: &str) -> Result<ActivityChange> {
    let Some(mut activity) = before.filter(|a| stands(a, a.kind == kind)) else {
        return Ok(ActivityChange::To(Some(RoomActivity {
            id: Ulid::new().to_string(),
            kind,
            place,
            ends_at: None,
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

/// Out of whatever runs in this channel
pub async fn leave_room_activity(channel_id: &str, user_id: &str) -> Result<()> {
    for slot in all_slots(channel_id).await? {
        leave_slot(&slot, user_id).await?;
    }
    Ok(())
}

/// Out of this one alone: the channel's own, or one test version
pub async fn leave_slot(slot: &str, user_id: &str) -> Result<()> {
    change_room_activity(slot, |before| Ok(leave(before, user_id))).await?;
    Ok(())
}

/// Out of the voice room, and so of what runs in it. One in a private chat
/// goes on: it has nothing to do with the call there.
pub async fn leave_voice_activity(channel_id: &str, user_id: &str) -> Result<()> {
    for slot in all_slots(channel_id).await? {
        change_room_activity(&slot, |before| Ok(leave(before.filter(|a| a.place.is_none()), user_id))).await?;
    }
    Ok(())
}

/// Several people lose their place in this session at once: one change, and
/// one event for the others
pub async fn leave_all(channel_id: &str, session: &str, people: &[String]) -> Result<()> {
    change_room_activity(channel_id, |before| {
        let mut now = before.filter(|a| a.id == session);
        let mut change = ActivityChange::Same;
        for id in people {
            if let ActivityChange::To(after) = leave(now.clone(), id) {
                now = after.clone();
                change = ActivityChange::To(after);
            }
        }
        Ok(change)
    })
    .await?;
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
            let each = state.current.iter().chain(&state.next).filter(|i| i.added_by == item.added_by).count();
            let bytes = serde_json::to_vec(&(&*state, item)).map_or(usize::MAX, |b| b.len());
            if each >= MAX_WATCH_EACH || bytes > MAX_WATCH_BYTES {
                return Err(create_error!(PayloadTooLarge));
            }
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
    use crate::{fixture, Channel};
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
        let a = done(join(None, RoomActivityKind::Watch, None, "a"));
        done(join(a, RoomActivityKind::Watch, None, "b"))
    }

    /// This process has no queue at all, so every event fails
    #[tokio::test]
    async fn events_that_fail_leave_nobody_half_in() {
        assert!(crate::amqp::try_get_amqp().is_none());
        let room = ulid::Ulid::new().to_string();
        for (count, person) in ["a", "b"].into_iter().enumerate() {
            let now = change_room_activity(&room, |now| join(now, RoomActivityKind::Watch, None, person)).await.unwrap().unwrap();
            assert_eq!(now.people.len(), count + 1);
            assert_eq!(get_room_activity(&room).await.unwrap(), Some(now));
        }
        change_room_activity(&room, |now| Ok(leave(now, "a"))).await.unwrap();
        assert!(change_room_activity(&room, |now| Ok(leave(now, "b"))).await.unwrap().is_none());
        assert!(get_room_activity(&room).await.unwrap().is_none());
    }

    /// A room is gone, and what ran in it, although nobody can be told
    #[tokio::test]
    async fn a_room_goes_without_its_events() {
        // not `database_test!`: that one starts a queue
        let name = format!("activity_events_{}", ulid::Ulid::new());
        let db = crate::DatabaseInfo::Test(name).connect().await.unwrap();
        fixture!(db, "server_with_roles",
            owner user 0
            channel channel 3);
        assert!(crate::amqp::try_get_amqp().is_none());
        let Channel::TextChannel { server, .. } = &channel else { panic!("a server's room") };
        db.update_channel(
            channel.id(),
            &crate::PartialChannel { voice: Some(Default::default()), ..Default::default() },
            vec![],
        )
        .await
        .unwrap();
        let channel = db.fetch_channel(channel.id()).await.unwrap();
        assert!(channel.voice().is_some());
        change_room_activity(channel.id(), |now| join(now, RoomActivityKind::Watch, None, &owner.id)).await.unwrap();
        channel.delete(&db).await.unwrap();
        assert!(db.fetch_channel(channel.id()).await.is_err());
        assert!(get_room_activity(channel.id()).await.unwrap().is_none());
        assert!(!db.fetch_server(server).await.unwrap().channels.contains(&channel.id().to_string()));
        // a whole server too
        db.fetch_server(server).await.unwrap().delete(&db).await.unwrap();
        assert!(db.fetch_server(server).await.is_err());
        db.drop_database().await;
    }

    #[tokio::test]
    async fn several_leave_in_one_step() {
        let room = ulid::Ulid::new().to_string();
        let mut now = None;
        for person in ["a", "b", "c"] {
            now = change_room_activity(&room, |now| join(now, RoomActivityKind::Watch, None, person)).await.unwrap();
        }
        let now = now.unwrap();
        let of = |ids: &[&str]| ids.iter().map(|id| id.to_string()).collect::<Vec<_>>();
        leave_all(&room, "another session", &of(&["a"])).await.unwrap();
        leave_all(&room, &now.id, &of(&["z"])).await.unwrap();
        assert_eq!(get_room_activity(&room).await.unwrap(), Some(now.clone()));
        leave_all(&room, &now.id, &of(&["a", "z", "b"])).await.unwrap();
        let left = get_room_activity(&room).await.unwrap().unwrap();
        assert_eq!((left.people, left.host.as_str(), left.revision), (of(&["c"]), "c", now.revision + 1));
        leave_all(&room, &now.id, &of(&["c"])).await.unwrap();
        assert!(get_room_activity(&room).await.unwrap().is_none());
    }

    #[test]
    fn people_come_and_go() {
        let a = two();
        assert_eq!(a.as_ref().unwrap().host, "a");
        assert!(same(join(a.clone(), RoomActivityKind::Watch, None, "b")));
        assert!(join(a.clone(), RoomActivityKind::Draw, None, "c").is_err(), "another kind runs");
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
    fn the_list_stays_small() {
        // ten of one person, and not more bytes than the limit from all
        let mut a = None;
        for n in 0..40 {
            a = done(join(a, RoomActivityKind::Watch, None, &format!("p{n}")));
        }
        let title = Some("\u{0632}".repeat(120));
        let mut kept = 0;
        for n in 0..40 {
            let by = format!("p{n}");
            for i in 0..11 {
                let mut film = item(&format!("{n}-{i}"), &by);
                film.media = "x".repeat(200);
                film.title = title.clone();
                match steer(a.clone(), &by, &WatchStep::Add(film), 0) {
                    Ok(ActivityChange::To(next)) => { a = next; kept += 1 }
                    r => assert!(r.is_err()),
                }
                assert!(n > 0 || kept <= MAX_WATCH_EACH);
            }
        }
        let watch = a.clone().unwrap().watch.unwrap();
        assert!(kept > MAX_WATCH_EACH && watch.next.len() <= MAX_WATCH_LIST);
        assert!(serde_json::to_vec(&watch).unwrap().len() <= MAX_WATCH_BYTES);
        assert!(for_outsiders(a.unwrap()).watch.is_none());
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
        // nobody may have so many alone, so each is somebody else's
        for i in 0..=MAX_WATCH_LIST {
            a = done(steer(a, "a", &WatchStep::Add(item(&i.to_string(), &format!("p{i}"))), 0));
        }
        assert!(steer(a, "a", &WatchStep::Add(item("more", "a")), 0).is_err());
    }
}
