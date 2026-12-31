//! The activity of a bot as a voice room's activity: its place in the room's
//! state (`activity`), a list of sessions by app, and what the bot hears.
//!
//! `room_app:sessions:{app}` is a hash, session id → room. It only helps to
//! find a session; the room's own state decides whether it still runs, and
//! an entry that proves wrong is removed when it is read.
use std::collections::{BTreeMap, HashMap};

use redis_kiss::AsyncCommands;
use revolt_models::v0::{RoomActivity, RoomActivityApp, RoomActivityKind, RoomAppPerson, RoomAppPlace, RoomAppSession};
use revolt_result::{create_error, Result, ToRevoltError};
use ulid::Ulid;

use super::{activity::all_slots, room_of_slot, tested_app, change_room_activity, get_connection, get_room_activity, leave, leave_slot, stands, stop_watching, ActivityChange};
use crate::events::client::EventV1;

/// Longer than any room's state is kept
const KEEP_SECONDS: usize = 7 * 24 * 60 * 60;

fn sessions_key(app_id: &str) -> String {
    format!("room_app:sessions:{app_id}")
}

/// Go into this activity, or start it. `person` is how the activity knows
/// them; `wanted` is the session the person means to join.
pub fn join_app(
    before: Option<RoomActivity>,
    place: Option<RoomAppPlace>,
    app: &RoomActivityApp,
    user_id: &str,
    person: &RoomAppPerson,
    wanted: Option<&str>,
) -> Result<ActivityChange> {
    let same = |a: &RoomActivity| a.app.as_ref().is_some_and(|running| running.app_id == app.app_id);
    let Some(mut activity) = before.filter(|a| wanted.is_some() || stands(a, same(a))) else {
        if wanted.is_some() {
            return Err(create_error!(NotFound));
        }
        return Ok(ActivityChange::To(Some(RoomActivity {
            id: Ulid::new().to_string(),
            kind: RoomActivityKind::App,
            place,
            ends_at: None,
            host: user_id.to_string(),
            people: vec![user_id.to_string()],
            revision: 0,
            watch: None,
            app: Some(RoomActivityApp {
                known_as: BTreeMap::from([(user_id.to_string(), person.clone())]),
                ..app.clone()
            }),
        })));
    };
    if wanted.is_some_and(|id| id != activity.id) {
        return Err(create_error!(NotFound));
    }
    let Some(running) = activity.app.as_mut().filter(|running| running.app_id == app.app_id) else {
        return Err(create_error!(AlreadyConnected));
    };
    if activity.people.iter().any(|id| id == user_id) {
        // in already; what they allow may be new
        return Ok(match running.known_as.get_mut(user_id) {
            Some(known) if known.voice != person.voice => {
                known.voice = person.voice;
                ActivityChange::To(Some(activity))
            }
            _ => ActivityChange::Same,
        });
    }
    if activity.people.len() >= running.max_people.max(1) as usize {
        return Err(create_error!(GroupTooLarge { max: running.max_people.max(1) as usize }));
    }
    running.known_as.insert(user_id.to_string(), person.clone());
    activity.people.push(user_id.to_string());
    Ok(ActivityChange::To(Some(activity)))
}

/// Before a state is written: nobody is known in it who is not in it
pub(super) fn settle(activity: &mut RoomActivity) {
    if let Some(app) = &mut activity.app {
        let people = &activity.people;
        app.known_as.retain(|user, _| people.contains(user));
    }
}

/// The session as its bot sees it: numbers, no user ids
pub fn app_session(channel_id: &str, activity: &RoomActivity) -> Option<RoomAppSession> {
    let app = activity.app.as_ref()?;
    Some(RoomAppSession {
        id: activity.id.clone(),
        app_id: app.app_id.clone(),
        // never the id of a private chat
        channel_id: app.room.clone().unwrap_or_else(|| room_of_slot(channel_id).to_string()),
        server_id: app.server.clone(),
        started_at: Ulid::from_string(&activity.id).map(|id| id.timestamp_ms() as i64).unwrap_or_default(),
        people: activity.people.iter().filter_map(|user| app.known_as.get(user))
            // who may be heard is for the apps of the people in it, not for the bot
            .map(|person| RoomAppPerson { voice: false, ..person.clone() })
            .collect(),
        revision: activity.revision,
        test: app.test,
    })
}

#[derive(Debug, PartialEq)]
enum News {
    Start(RoomAppSession),
    People(RoomAppSession),
    End(RoomAppSession),
}

fn news(channel_id: &str, before: Option<&RoomActivity>, after: Option<&RoomActivity>) -> Vec<News> {
    let of = |activity: Option<&RoomActivity>| activity.and_then(|a| app_session(channel_id, a));
    match (of(before), of(after)) {
        (Some(old), Some(new)) if old.id == new.id => {
            if old.people == new.people { vec![] } else { vec![News::People(new)] }
        }
        (old, new) => old.map(News::End).into_iter().chain(new.map(News::Start)).collect(),
    }
}

/// After a state was written: keep the list right and tell the bot. A fault
/// here is only logged: the room's state is written already.
pub(super) async fn tell_app(channel_id: &str, before: Option<&RoomActivity>, after: Option<&RoomActivity>) {
    for news in news(channel_id, before, after) {
        let (app, event) = match news {
            News::Start(session) => {
                if let Err(error) = remember(channel_id, &session).await {
                    log::error!("activity session not listed: {error:?}");
                }
                (session.app_id.clone(), EventV1::RoomAppSessionStart { session })
            }
            News::People(session) => (session.app_id.clone(), EventV1::RoomAppSessionUpdate { session }),
            News::End(session) => {
                if let Err(error) = forget(&session.app_id, &session.id).await {
                    log::error!("activity session still listed: {error:?}");
                }
                let RoomAppSession { id, app_id, channel_id, server_id, .. } = session;
                (app_id.clone(), EventV1::RoomAppSessionEnd { id, app_id, channel_id, server_id })
            }
        };
        event.private(app).await;
    }
}

/// How long a reviewer may open what they took up
const REVIEW_SECONDS: usize = 60 * 60;

fn review_key(user_id: &str) -> String {
    format!("room_app:reviewing:{user_id}")
}

/// A reviewer takes up this revision of an activity: for an hour they may
/// open it as if they were a tester. The caller asked for the right to it.
pub async fn take_up_review(user_id: &str, app_id: &str, revision: i64) -> Result<()> {
    let until = super::room_clock() / 1000 + REVIEW_SECONDS as u64;
    let mut conn = get_connection().await?;
    let key = review_key(user_id);
    conn.hset::<_, _, _, ()>(&key, app_id, format!("{revision}:{until}")).await.to_internal_error()?;
    conn.expire::<_, ()>(&key, REVIEW_SECONDS).await.to_internal_error()
}

/// The activities this person reviews now, each with its revision
pub async fn reviewing(user_id: &str) -> Result<HashMap<String, i64>> {
    let found: HashMap<String, String> = get_connection().await?.hgetall(review_key(user_id)).await.to_internal_error()?;
    let now = super::room_clock() / 1000;
    let good = |text: &str| {
        let (revision, until) = text.split_once(':')?;
        (until.parse::<u64>().ok()? > now).then(|| revision.parse().ok())?
    };
    Ok(found.into_iter().filter_map(|(app, text)| Some((app, good(&text)?))).collect())
}

async fn remember(channel_id: &str, session: &RoomAppSession) -> Result<()> {
    let key = sessions_key(&session.app_id);
    let mut conn = get_connection().await?;
    conn.hset::<_, _, _, ()>(&key, &session.id, channel_id).await.to_internal_error()?;
    conn.expire::<_, ()>(&key, KEEP_SECONDS).await.to_internal_error()
}

async fn forget(app_id: &str, session_id: &str) -> Result<()> {
    get_connection().await?.hdel::<_, _, ()>(sessions_key(app_id), session_id).await.to_internal_error()
}

/// A running session of this app, with its room
pub async fn find_app_session(app_id: &str, session_id: &str) -> Result<Option<(String, RoomActivity)>> {
    let channel: Option<String> =
        get_connection().await?.hget(sessions_key(app_id), session_id).await.to_internal_error()?;
    let Some(channel) = channel else { return Ok(None) };
    let running = get_room_activity(&channel)
        .await?
        .filter(|a| a.id == session_id && a.app.as_ref().is_some_and(|app| app.app_id == app_id));
    if running.is_none() {
        forget(app_id, session_id).await?;
    }
    Ok(running.map(|activity| (channel, activity)))
}

/// The rooms this app is open in, as far as the list knows
async fn rooms_of(app_id: &str) -> Result<Vec<String>> {
    get_connection().await?.hvals(sessions_key(app_id)).await.to_internal_error()
}

/// End what runs in a room if it is an app that `over` names
async fn end_in(channel_id: &str, over: &(impl Fn(&str) -> bool + Sync)) -> Result<()> {
    change_room_activity(channel_id, |before| {
        Ok(match before {
            Some(a) if a.app.as_ref().is_some_and(|app| over(&app.app_id)) => ActivityChange::To(None),
            _ => ActivityChange::Same,
        })
    })
    .await?;
    Ok(())
}

/// End this app everywhere: it was changed, paused or removed
pub async fn end_app_sessions(app_id: &str) -> Result<()> {
    for channel in rooms_of(app_id).await? {
        end_in(&channel, &|id| id == app_id).await?;
    }
    Ok(())
}

/// End the test version of a published activity: it runs from another address
/// now, or from none
pub async fn end_app_tests(app_id: &str) -> Result<()> {
    for slot in rooms_of(app_id).await?.iter().filter(|slot| tested_app(slot).is_some()) {
        end_in(slot, &|id| id == app_id).await?;
    }
    Ok(())
}

/// No tester any more: out of its test version wherever they are, and
/// they hear of it no longer
pub async fn leave_app_tests(app_id: &str, user_id: &str) -> Result<()> {
    for slot in rooms_of(app_id).await?.iter().filter(|slot| tested_app(slot).is_some()) {
        leave_slot(slot, user_id).await?;
        stop_watching(slot, user_id).await?;
    }
    Ok(())
}

/// End apps in some rooms: a server blocked them or switched them off
pub async fn end_apps_in(channels: &[String], over: impl Fn(&str) -> bool + Sync) -> Result<()> {
    for channel in channels {
        for slot in all_slots(channel).await? {
            end_in(&slot, &over).await?;
        }
    }
    Ok(())
}

/// The rooms are gone: everything that runs in them is over
pub async fn end_all_in(channels: &[String]) -> Result<()> {
    for channel in channels {
        for slot in all_slots(channel).await? {
            change_room_activity(&slot, |before| {
                Ok(if before.is_some() { ActivityChange::To(None) } else { ActivityChange::Same })
            })
            .await?;
        }
    }
    Ok(())
}

/// Take one person out of every session of this app: they took back what
/// they had allowed
pub async fn leave_app(app_id: &str, user_id: &str) -> Result<()> {
    for channel in rooms_of(app_id).await? {
        change_room_activity(&channel, |before| {
            Ok(match before {
                Some(a) if a.app.as_ref().is_some_and(|app| app.app_id == app_id) => leave(Some(a), user_id),
                _ => ActivityChange::Same,
            })
        })
        .await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use revolt_result::ErrorType;

    fn p(id: &str) -> RoomAppPerson {
        RoomAppPerson { id: id.into(), name: format!("bird {id}"), voice: false }
    }
    fn app(id: &str) -> RoomActivityApp {
        RoomActivityApp {
            app_id: id.into(),
            name: "Draw".into(),
            developer: "Birds".into(),
            cover: None,
            icon: None,
            colour: None,
            server: Some("s".into()),
            room: None,
            max_people: 2,
            test: false,
            known_as: BTreeMap::new(),
        }
    }
    fn state(change: Result<ActivityChange>) -> RoomActivity {
        match change.unwrap() {
            ActivityChange::To(Some(mut a)) => {
                settle(&mut a);
                a
            }
            _ => panic!("no new state"),
        }
    }

    #[test]
    fn come_and_go() {
        let one = state(join_app(None, None, &app("x"), "a", &p("1"), None));
        assert_eq!((one.kind, one.host.as_str()), (RoomActivityKind::App, "a"));
        assert!(matches!(join_app(Some(one.clone()), None, &app("x"), "a", &p("1"), None), Ok(ActivityChange::Same)), "already in");
        // an answer changed later reaches the others, but is no news for the bot
        let heard = state(join_app(Some(one.clone()), None, &app("x"), "a", &RoomAppPerson { voice: true, ..p("1") }, None));
        assert!(heard.app.as_ref().unwrap().known_as["a"].voice);
        assert!(news("c", Some(&one), Some(&heard)).is_empty());
        let two = state(join_app(Some(one.clone()), None, &app("x"), "b", &p("2"), Some(&one.id)));
        assert_eq!(app_session("c", &two).unwrap().people, [p("1"), p("2")]);
        let full = join_app(Some(two.clone()), None, &app("x"), "c", &p("3"), None).err().unwrap();
        assert!(matches!(full.error_type, ErrorType::GroupTooLarge { max: 2 }));
        let other = join_app(Some(one.clone()), None, &app("y"), "b", &p("2"), None).err().unwrap();
        assert!(matches!(other.error_type, ErrorType::AlreadyConnected));
        // nobody is in it: another activity takes the place, the same one goes on
        let empty = RoomActivity { people: vec![], ..one.clone() };
        let next = state(join_app(Some(empty.clone()), None, &app("y"), "b", &p("2"), None));
        assert!(next.id != one.id && next.people == ["b"]);
        assert_eq!(news("c", Some(&empty), Some(&next)).len(), 2, "one is over, one begins");
        assert_eq!(state(join_app(Some(empty.clone()), None, &app("x"), "b", &p("2"), None)).id, one.id);
        let meant = join_app(Some(empty), None, &app("y"), "b", &p("2"), Some(&one.id)).err().unwrap();
        assert!(matches!(meant.error_type, ErrorType::AlreadyConnected), "they mean the session of another one");
        // a session that is over is not started again by joining it
        for before in [None, Some(one.clone())] {
            let gone = join_app(before, None, &app("x"), "b", &p("2"), Some("old")).err().unwrap();
            assert!(matches!(gone.error_type, ErrorType::NotFound));
        }
        let left = state(Ok(leave(Some(two), "a")));
        assert_eq!(left.app.as_ref().unwrap().known_as, BTreeMap::from([("b".to_string(), p("2"))]));
    }

    #[test]
    fn a_full_room_stays_small() {
        let mut a = state(join_app(None, None, &RoomActivityApp { max_people: 99, ..app("x") }, "a", &p("1"), None));
        for i in 1..99 {
            let person = RoomAppPerson { id: "0123456789abcdef0123456789abcdef".into(), name: "\u{0637}".repeat(32), voice: false };
            let user = format!("01HZZZZZZZZZZZZZZZZZZZZZ{i:02}");
            a = state(join_app(Some(a), None, &app("x"), &user, &person, None));
        }
        assert_eq!(a.people.len(), 99);
        let size = serde_json::to_string(&a).unwrap().len();
        assert!(size < 24 * 1024, "{size} bytes go to everybody who sees the room");
    }

    #[test]
    fn what_the_bot_hears() {
        let one = state(join_app(None, None, &app("x"), "a", &p("1"), None));
        let two = state(join_app(Some(one.clone()), None, &app("x"), "b", &p("2"), None));
        let other = state(join_app(None, None, &app("y"), "a", &p("9"), None));
        let s = |a: &RoomActivity| app_session("c", a).unwrap();
        assert_eq!(news("c", None, Some(&one)), [News::Start(s(&one))]);
        assert_eq!(news("c", Some(&one), Some(&two)), [News::People(s(&two))]);
        assert_eq!(news("c", Some(&two), Some(&two)), []);
        assert_eq!(news("c", Some(&two), None), [News::End(s(&two))]);
        assert_eq!(news("c", Some(&two), Some(&other)), [News::End(s(&two)), News::Start(s(&other))]);
        assert!(!format!("{:?}", s(&two)).contains("\"a\""), "no user ids");
    }
}
