//! Seats against a voice server that goes on listing what a hard stop left
//! behind. The answers are those of LiveKit 1.13 after `docker kill`.
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
};

use revolt_config::LiveKitNode;
use revolt_database::{
    voice::{
        change_room_activity, create_voice_state, get_room_activity, get_voice_channel_members, join, set_channel_node,
        UserVoiceChannel, VoiceClient,
    },
    DatabaseInfo, AMQP,
};
use revolt_models::v0::RoomActivityKind;
use rocket::tokio::{
    self,
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};
use ulid::Ulid;

use super::*;

/// What the voice server has written down, and what it really runs
#[derive(Default)]
struct Server {
    /// Listed: room, how many it counts, who is in it
    listed: HashMap<String, (u8, Vec<String>)>,
    /// Rooms and people somebody answers for
    rooms: HashSet<String>,
    people: HashSet<String>,
    /// A proxy in front of it answers instead
    away: bool,
    /// It lists its rooms, but cannot answer for any of them just now
    confused: bool,
}

fn field(tag: u8, bytes: &[u8]) -> Vec<u8> {
    let mut out = vec![tag << 3 | 2, bytes.len() as u8];
    out.extend(bytes);
    out
}

/// The first two texts of a message: the room, and the person
fn texts(mut body: &[u8]) -> Vec<String> {
    let mut found = vec![];
    while found.len() < 2 && body.len() > 1 && body[0] & 7 == 2 {
        let end = 2 + body[1] as usize;
        found.push(String::from_utf8_lossy(&body[2..end]).into_owned());
        body = &body[end..];
    }
    found
}

impl Server {
    fn answer(&self, method: &str, body: &[u8]) -> (u16, Vec<u8>) {
        let silent = (503, br#"{"code":"unavailable","msg":"no response from servers"}"#.to_vec());
        if self.away {
            return (502, b"<html>Bad Gateway</html>".to_vec());
        }
        let asked = texts(body);
        match method {
            "ListRooms" => {
                let rooms = self.listed.iter().flat_map(|(name, (count, _))| {
                    let mut room = field(2, name.as_bytes());
                    room.extend([9 << 3, *count]);
                    field(1, &room)
                });
                (200, rooms.collect())
            }
            _ if self.confused => (500, br#"{"code":"internal","msg":"redis: connection refused"}"#.to_vec()),
            "ListParticipants" => {
                let people = self.listed.get(&asked[0]).map(|(_, people)| people.clone()).unwrap_or_default();
                (200, people.iter().flat_map(|id| field(1, &field(2, id.as_bytes()))).collect())
            }
            "SendData" if self.rooms.contains(&asked[0]) => (200, vec![]),
            "UpdateParticipant" if self.people.contains(&asked[1]) => (200, vec![]),
            _ => silent,
        }
    }
}

async fn serve(mut socket: TcpStream, server: Arc<Mutex<Server>>) {
    let (mut seen, mut part) = (Vec::new(), [0; 4096]);
    let (head, length) = loop {
        let read = socket.read(&mut part).await.unwrap();
        if read == 0 {
            return;
        }
        seen.extend_from_slice(&part[..read]);
        let Some(end) = seen.windows(4).position(|four| four == b"\r\n\r\n") else { continue };
        let head = String::from_utf8_lossy(&seen[..end]).to_lowercase();
        let length = head.lines().find_map(|line| line.strip_prefix("content-length:")).map_or(0, |n| n.trim().parse().unwrap());
        if seen.len() >= end + 4 + length {
            break (end, length);
        }
    };
    let first = String::from_utf8_lossy(&seen[..head]).into_owned();
    let method = first.split_whitespace().nth(1).unwrap().rsplit('/').next().unwrap().to_string();
    let (status, body) = server.lock().unwrap().answer(&method, &seen[head + 4..head + 4 + length]);
    let top = format!("HTTP/1.1 {status} X\r\ncontent-length: {}\r\nconnection: close\r\n\r\n", body.len());
    socket.write_all(top.as_bytes()).await.unwrap();
    socket.write_all(&body).await.unwrap();
}

struct Setup {
    server: Arc<Mutex<Server>>,
    client: VoiceClient,
    db: Database,
    amqp: AMQP,
    reconciler: Reconciler,
    room: UserVoiceChannel,
    people: [String; 2],
}

/// A call of two people with an activity, a while old
async fn call() -> Setup {
    let server = Arc::new(Mutex::new(Server::default()));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let shared = server.clone();
    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            tokio::spawn(serve(socket, shared.clone()));
        }
    });
    let node = format!("node-{}", Ulid::new());
    seated(server, node, settings(url, "key", "secret"), Ulid::new().to_string()).await
}

fn settings(url: String, key: &str, secret: &str) -> LiveKitNode {
    LiveKitNode { url, lat: 0.0, lon: 0.0, key: key.into(), secret: secret.into(), private: false }
}

async fn seated(server: Arc<Mutex<Server>>, node: String, settings: LiveKitNode, room: String) -> Setup {
    // first: taking a seat tells others, over this connection
    let amqp = AMQP::new_auto().await;
    let room = UserVoiceChannel { id: room, server_id: Some(Ulid::new().to_string()) };
    let people = ["anna", "ben"].map(|name| format!("{name}-{}", room.id));
    set_channel_node(&room.id, &node).await.unwrap();
    let joined = Timestamp::now_utc() - Duration::minutes(10);
    for person in &people {
        create_voice_state(&room, person, joined).await.unwrap();
        change_room_activity(&room.id, |now| join(now, RoomActivityKind::Watch, None, person)).await.unwrap();
    }
    {
        let mut server = server.lock().unwrap();
        server.listed.insert(room.id.clone(), (2, people.to_vec()));
        server.rooms.insert(room.id.clone());
        server.people.extend(people.clone());
    }
    Setup {
        server,
        client: VoiceClient::new(HashMap::from([(node, settings)])),
        db: DatabaseInfo::Test("voice_reconcile".into()).connect().await.unwrap(),
        amqp,
        reconciler: Reconciler::default(),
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

/// Against a real one: `LIVEKIT_URL`, `LIVEKIT_KEY`, `LIVEKIT_SECRET`, and a
/// `LIVEKIT_ROOM` that `anna-<room>` and `ben-<room>` were in when it was
/// killed; it is running again.
#[ignore = "needs a voice server"]
#[rocket::async_test]
async fn a_real_server_that_was_killed() {
    let of = |name: &str| std::env::var(name).unwrap_or_else(|_| panic!("{name}"));
    let settings = settings(of("LIVEKIT_URL"), &of("LIVEKIT_KEY"), &of("LIVEKIT_SECRET"));
    let mut s = seated(Default::default(), format!("node-{}", Ulid::new()), settings, of("LIVEKIT_ROOM")).await;
    let listed = s.client.get_room_participants(s.client.rooms.keys().next().unwrap(), &s.room.id).await.unwrap();
    assert_eq!(listed.len(), 2, "it still lists them");
    s.passes(2).await;
    assert_eq!(s.there().await, 2);
    s.passes(1).await;
    assert_eq!(s.there().await, 0);
}
