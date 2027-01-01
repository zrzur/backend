//! Seats against a voice server that goes on listing what a hard stop left
//! behind. The answers are those of LiveKit 1.13 after `docker kill`.
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
};

use revolt_config::LiveKitNode;
use revolt_database::{
    voice::{
        change_room_activity, create_voice_state, get_room_activity, get_voice_channel_members, is_voice_reentry_revoked, join,
        set_channel_node,
        UserVoiceChannel, VoiceClient,
    },
    DatabaseInfo, AMQP,
};
use revolt_models::v0::RoomActivityKind;
use ulid::Ulid;

use super::*;
use crate::test_support::{community, join as join_server, person, settings, voice_room, voice_server, Server};

struct Setup {
    server: Arc<Mutex<Server>>,
    client: VoiceClient,
    db: Database,
    amqp: AMQP,
    reconciler: Reconciler,
    community: revolt_database::Server,
    room: UserVoiceChannel,
    people: [String; 2],
}

/// A call of two people with an activity, a while old
async fn call() -> Setup {
    let (server, node, client) = voice_server().await;
    let settings = client.rooms[&node].node.clone();
    seated(server, node, settings, None).await
}

/// `room`: the id it has to have
async fn seated(server: Arc<Mutex<Server>>, node: String, settings: LiveKitNode, room: Option<String>) -> Setup {
    // before anything that says something to the clients
    let amqp = AMQP::new_auto().await;
    let db = DatabaseInfo::Test("voice_reconcile".into()).connect().await.unwrap();
    let owner = person(&db, None).await;
    let community = community(&db, &owner).await;
    let mut channel = voice_room(&db, &community, None).await;
    if let (Some(room), revolt_database::Channel::TextChannel { id, .. }) = (room, &mut channel) {
        *id = room;
        db.insert_channel(&channel).await.unwrap();
    }
    let room = UserVoiceChannel::from_channel(&channel);
    let people = ["anna", "ben"].map(|name| format!("{name}-{}", room.id));
    for id in &people {
        let user = person(&db, Some(id.clone())).await;
        join_server(&db, &community, &user).await;
    }
    set_channel_node(&room.id, &node).await.unwrap();
    let joined = Timestamp::now_utc() - Duration::minutes(10);
    for person in &people {
        create_voice_state(&room, person, joined).await.unwrap();
        change_room_activity(&room.id, |now| join(now, RoomActivityKind::Watch, None, person)).await.unwrap();
    }
    {
        let mut server = server.lock().unwrap();
        for person in &people {
            server.enter(&room.id, person);
        }
    }
    Setup {
        server,
        client: VoiceClient::new(HashMap::from([(node, settings)])),
        db,
        amqp,
        reconciler: Reconciler::default(),
        community,
        room,
        people,
    }
}

impl Setup {
    fn server(&self, change: impl FnOnce(&mut Server)) {
        change(&mut self.server.lock().unwrap());
    }

    async fn passes(&mut self, count: usize) {
        for _ in 0..count {
            self.reconciler.pass(&self.client, &self.db, &self.amqp).await.unwrap();
        }
    }

    /// In the call and in the activity: always the same people
    async fn there(&self) -> usize {
        let seats = get_voice_channel_members(&self.room).await.unwrap().unwrap_or_default();
        let playing = get_room_activity(&self.room.id).await.unwrap().map(|a| a.people).unwrap_or_default();
        assert_eq!(seats.iter().collect::<HashSet<_>>(), playing.iter().collect::<HashSet<_>>());
        seats.len()
    }
}

#[rocket::async_test]
async fn a_room_nobody_serves_any_more_is_cleared() {
    let mut s = call().await;
    s.passes(5).await;
    assert_eq!(s.there().await, 2, "a call that runs");

    // stopped hard, started again: still listed, with everybody in it
    s.server(|server| {
        server.rooms.clear();
        server.people.clear();
    });
    s.passes(2).await;
    assert_eq!(s.there().await, 2, "not after a look or two");
    s.passes(1).await;
    assert_eq!(s.there().await, 0);
    assert!(get_room_activity(&s.room.id).await.unwrap().is_none(), "the activity is over");
}

#[rocket::async_test]
async fn who_did_not_come_back_is_cleared() {
    let mut s = call().await;
    let back = s.people[0].clone();
    // one of them came back: the room runs, and lists both
    s.server(|server| {
        server.people = HashSet::from([back.clone()]);
        server.listed.get_mut(&s.room.id).unwrap().0 = 1;
    });
    s.passes(2).await;
    assert_eq!(s.there().await, 2);
    s.passes(1).await;
    assert_eq!(s.there().await, 1);
    assert_eq!(get_voice_channel_members(&s.room).await.unwrap().unwrap(), [back]);
    s.passes(4).await;
    assert_eq!(s.there().await, 1);
}

#[rocket::async_test]
async fn a_server_out_of_reach_empties_nothing() {
    let mut s = call().await;
    s.server(|server| server.away = true);
    s.passes(6).await;
    assert_eq!(s.there().await, 2, "it does not answer");
    s.server(|server| (server.away, server.confused) = (false, true));
    s.passes(6).await;
    assert_eq!(s.there().await, 2, "it cannot say");

    // looks before it went away do not count afterwards
    let rooms = std::mem::take(&mut s.server.lock().unwrap().rooms);
    s.server(|server| server.confused = false);
    s.passes(2).await;
    s.server(|server| server.away = true);
    s.passes(1).await;
    s.server(|server| server.away = false);
    s.passes(2).await;
    assert_eq!(s.there().await, 2, "three in a row");
    s.server(|server| server.rooms = rooms);
    s.passes(5).await;
    assert_eq!(s.there().await, 2, "it was only slow");

    // its own word that the room is gone is enough
    s.server(|server| server.listed.clear());
    s.passes(1).await;
    assert_eq!(s.there().await, 0);
}

#[rocket::async_test]
async fn who_has_no_seat_is_taken_out_but_not_who_just_came() {
    let mut s = call().await;
    let room = s.room.id.clone();
    s.server(|server| {
        server.enter(&room, "listener");
        server.enter(&room, "joining");
        server.fresh.insert("joining".into());
    });
    s.passes(1).await;
    assert!(s.server.lock().unwrap().inside(&room, "listener"), "the webhook may be on its way");
    s.passes(3).await;
    let server = s.server.lock().unwrap();
    assert_eq!(server.removed, [(room.clone(), "listener".to_string())]);
    assert!(server.inside(&room, "joining"));
}

#[rocket::async_test]
async fn a_room_without_any_seat_is_looked_into_too() {
    let mut s = call().await;
    let (empty, foreign) = (Ulid::new().to_string(), Ulid::new().to_string());
    s.server(|server| {
        server.enter(&empty, "listener");
        server.enter(&foreign, "stranger");
        server.foreign.insert(foreign.clone());
    });
    s.passes(3).await;
    let server = s.server.lock().unwrap();
    assert_eq!(server.removed, [(empty, "listener".to_string())]);
    assert!(server.inside(&foreign, "stranger"), "a room of another program");
}

#[rocket::async_test]
async fn who_lost_the_right_is_taken_out() {
    let mut s = call().await;
    let anna = s.people[0].clone();
    s.passes(2).await;
    assert!(s.server.lock().unwrap().removed.is_empty(), "both may be there");

    // the membership went and nobody told the voice server
    let member = s.db.fetch_member(&s.community.id, &anna).await.unwrap();
    s.db.soft_delete_member(&member.id).await.unwrap();
    s.passes(2).await;
    assert_eq!(s.server.lock().unwrap().removed, [(s.room.id.clone(), anna.clone())]);
    assert!(is_voice_reentry_revoked(&s.room.id, &anna).await.unwrap());
    assert_eq!(s.there().await, 1, "and the seat with them");
}

/// Seats to clear in many rooms at once: the clearing must not stop the looks
/// that still run, or it waits for what they hold (30 seconds, then an error)
#[rocket::async_test]
async fn many_rooms_are_cleared_without_waiting_for_each_other() {
    let (server, node, client) = voice_server().await;
    let amqp = AMQP::new_auto().await;
    let db = DatabaseInfo::Test("voice_reconcile_many".into()).connect().await.unwrap();
    let joined = Timestamp::now_utc() - Duration::minutes(10);
    for round in 0..10 {
        let mut rooms = vec![];
        for _ in 0..60 {
            let room = UserVoiceChannel { id: Ulid::new().to_string(), server_id: None };
            set_channel_node(&room.id, &node).await.unwrap();
            create_voice_state(&room, &format!("gone-{}", room.id), joined).await.unwrap();
            let mut server = server.lock().unwrap();
            server.rooms.insert(room.id.clone());
            server.listed.insert(room.id.clone(), (0, vec![]));
            rooms.push(room);
        }
        let mut reconciler = Reconciler::default();
        rocket::tokio::time::timeout(std::time::Duration::from_secs(15), reconciler.pass(&client, &db, &amqp))
            .await
            .unwrap_or_else(|_| panic!("round {round}: the pass waits for itself"))
            .unwrap();
        for room in &rooms {
            assert!(get_voice_channel_members(room).await.unwrap().unwrap_or_default().is_empty());
        }
        server.lock().unwrap().listed.clear();
    }
}

#[test]
fn a_part_after_the_last_one_and_round_again() {
    let all = [1, 2, 3, 4, 5];
    assert_eq!(next_part(&all, &0, 2), [1, 2]);
    assert_eq!(next_part(&all, &2, 2), [3, 4]);
    assert_eq!(next_part(&all, &4, 2), [5, 1]);
    assert_eq!(next_part(&all, &9, 20), all);
    assert!(next_part(&[], &0, 2).is_empty());
}

/// Against a real one: `LIVEKIT_URL`, `LIVEKIT_KEY`, `LIVEKIT_SECRET`, and a
/// `LIVEKIT_ROOM` that `anna-<room>` and `ben-<room>` were in when it was
/// killed; it is running again.
#[ignore = "needs a voice server"]
#[rocket::async_test]
async fn a_real_server_that_was_killed() {
    let of = |name: &str| std::env::var(name).unwrap_or_else(|_| panic!("{name}"));
    let settings = settings(of("LIVEKIT_URL"), &of("LIVEKIT_KEY"), &of("LIVEKIT_SECRET"));
    let mut s = seated(Default::default(), format!("node-{}", Ulid::new()), settings, Some(of("LIVEKIT_ROOM"))).await;
    let listed = s.client.get_room_participants(s.client.rooms.keys().next().unwrap(), &s.room.id).await.unwrap();
    assert_eq!(listed.len(), 2, "it still lists them");
    s.passes(2).await;
    assert_eq!(s.there().await, 2);
    s.passes(1).await;
    assert_eq!(s.there().await, 0);
}
