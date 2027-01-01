//! A voice server that can be told to fail, and a server with people and bots
//! for the tests of this crate.
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
};

use revolt_config::LiveKitNode;
use revolt_database::{voice::VoiceClient, Bot, Channel, Database, Member, Server as Community, User};
use revolt_models::v0;
use rocket::tokio::{
    self,
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};
use ulid::Ulid;

/// What the voice server has written down, and what it really runs
#[derive(Default)]
pub struct Server {
    /// Listed: room, how many it counts, who is in it
    pub listed: HashMap<String, (u8, Vec<String>)>,
    /// Rooms and people somebody answers for
    pub rooms: HashSet<String>,
    pub people: HashSet<String>,
    /// A proxy in front of it answers instead
    pub away: bool,
    /// It lists its rooms, but cannot answer for any of them just now
    pub confused: bool,
    /// So many removals fail before one works
    pub failing: usize,
    /// Who was taken out, room and person, in the order asked for; tries too
    pub removed: Vec<(String, String)>,
    pub tries: usize,
    /// Room and person: their session, and when it came (ms)
    pub sessions: HashMap<(String, String), (String, i64)>,
    /// Who came in just now; everybody else ten minutes ago
    pub fresh: HashSet<String>,
    /// Rooms another program made
    pub foreign: HashSet<String>,
}

/// A number as protobuf writes it
fn varint(mut value: u64) -> Vec<u8> {
    let mut out = vec![];
    while value > 127 {
        out.push(value as u8 | 128);
        value >>= 7;
    }
    out.push(value as u8);
    out
}

fn number(tag: u64, value: u64) -> Vec<u8> {
    [varint(tag << 3), varint(value)].concat()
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
    /// Somebody connects
    /// They are in the room since ten minutes
    pub fn enter(&mut self, room: &str, person: &str) {
        self.enter_at(room, person, crate::api::now_millis() - 600_000);
    }

    /// A new session, in the place of the one they had there; its id
    pub fn enter_at(&mut self, room: &str, person: &str, at: i64) -> String {
        let session = format!("PA_{}", Ulid::new());
        self.sessions.insert((room.to_string(), person.to_string()), (session.clone(), at));
        let (count, people) = self.listed.entry(room.to_string()).or_default();
        people.retain(|id| id != person);
        people.push(person.to_string());
        *count = people.len() as u8;
        self.rooms.insert(room.to_string());
        self.people.insert(person.to_string());
        session
    }

    pub fn inside(&self, room: &str, person: &str) -> bool {
        self.listed.get(room).is_some_and(|(_, people)| people.iter().any(|id| id == person))
    }

    /// `ParticipantInfo`: sid, identity, joined_at and joined_at_ms
    fn person(&self, room: &str, id: &str) -> Vec<u8> {
        let now = crate::api::now_millis();
        let (session, at) = self
            .sessions
            .get(&(room.to_string(), id.to_string()))
            .cloned()
            .unwrap_or((String::new(), now - 600_000));
        let at = if self.fresh.contains(id) { now - 1000 } else { at };
        let mut out = field(1, session.as_bytes());
        out.extend(field(2, id.as_bytes()));
        out.extend(number(6, (at / 1000) as u64));
        out.extend(number(17, at as u64));
        out
    }

    fn answer(&mut self, method: &str, body: &[u8]) -> (u16, Vec<u8>) {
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
                    if !self.foreign.contains(name) {
                        room.extend(field(8, br#"{"server":null}"#));
                    }
                    field(1, &room)
                });
                (200, rooms.collect())
            }
            _ if self.confused => (500, br#"{"code":"internal","msg":"redis: connection refused"}"#.to_vec()),
            "ListParticipants" => {
                let people = self.listed.get(&asked[0]).map(|(_, people)| people.clone()).unwrap_or_default();
                (200, people.iter().flat_map(|id| field(1, &self.person(&asked[0], id))).collect())
            }
            "GetParticipant" if self.inside(&asked[0], &asked[1]) => (200, self.person(&asked[0], &asked[1])),
            "GetParticipant" => (404, br#"{"code":"not_found","msg":"participant does not exist"}"#.to_vec()),
            "RemoveParticipant" | "DeleteRoom" => {
                self.tries += 1;
                if self.failing > 0 {
                    self.failing -= 1;
                    return silent;
                }
                let gone = match (self.listed.get_mut(&asked[0]), asked.get(1)) {
                    (Some((count, people)), Some(person)) if people.contains(person) => {
                        people.retain(|id| id != person);
                        *count = people.len() as u8;
                        true
                    }
                    (Some(_), None) => self.listed.remove(&asked[0]).is_some(),
                    _ => false,
                };
                if !gone {
                    return (404, br#"{"code":"not_found","msg":"participant does not exist"}"#.to_vec());
                }
                self.removed.push((asked[0].clone(), asked.get(1).cloned().unwrap_or_default()));
                (200, vec![])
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

/// A voice server of its own, the name of its node and a client for it
pub async fn voice_server() -> (Arc<Mutex<Server>>, String, VoiceClient) {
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
    let client = VoiceClient::new(HashMap::from([(node.clone(), settings(url, "key", "secret"))]));
    (server, node, client)
}

pub fn settings(url: String, key: &str, secret: &str) -> LiveKitNode {
    LiveKitNode { url, lat: 0.0, lon: 0.0, key: key.into(), secret: secret.into(), private: false }
}

pub async fn person(db: &Database, id: Option<String>) -> User {
    // hex digits only: a random ULID can read like a name that is kept for Zrzur
    let name = format!("p{:x}", u128::from(Ulid::new()) >> 16);
    User::create(db, name, id, None).await.unwrap()
}

pub async fn community(db: &Database, owner: &User) -> Community {
    let data = v0::DataCreateServer { name: "Test".to_string(), ..Default::default() };
    let (server, _) = Community::create(db, data, owner, true).await.unwrap();
    join(db, &server, owner).await;
    server
}

pub async fn join(db: &Database, server: &Community, user: &User) -> Member {
    Member::create(db, server, user, None).await.unwrap().0
}

pub async fn bot_of(db: &Database, owner: &User, server: &Community) -> (Bot, User) {
    let name = format!("b{}", Ulid::new().to_string().to_lowercase());
    let (bot, _) = Bot::create(db, name, owner, None).await.unwrap();
    let user = db.fetch_user(&bot.id).await.unwrap();
    join(db, server, &user).await;
    (bot, user)
}

pub async fn voice_room(db: &Database, server: &Community, max_users: Option<usize>) -> Channel {
    let mut server = db.fetch_server(&server.id).await.unwrap();
    Channel::create_server_channel(
        db,
        &mut server,
        v0::DataCreateServerChannel {
            channel_type: v0::LegacyServerChannelType::Voice,
            name: "Voice".to_string(),
            description: None,
            nsfw: Some(false),
            voice: Some(v0::VoiceInformation { max_users, ..Default::default() }),
            announcement: None,
            category: None,
            private: None,
        },
        true,
    )
    .await
    .unwrap()
}
