//! A stand-in for Discord in tests: its API, its sign-in token endpoint and
//! its CDN, on one local port. No test ever calls the real Discord.
//!
//! It plays one Discord server (`GUILD`) owned by `OWNER`, with roles,
//! channels (private ones, a stage, a forum), emoji, stickers, onboarding,
//! an event and AutoMod rules, and two people's tokens. Behaviour can be
//! changed per test through [`MockState`]; every request is recorded.

use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex},
};

use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

pub const GUILD: &str = "900000000000000001";
pub const OTHER_GUILD: &str = "900000000000000002";
pub const ADMIN_GUILD: &str = "900000000000000003";
pub const PLAIN_GUILD: &str = "900000000000000004";
pub const OWNER: &str = "800000000000000001";
pub const MEMBER: &str = "800000000000000002";
pub const STRANGER: &str = "800000000000000009";
pub const BOT: &str = "700000000000000001";

pub const ROLE_ADMIN: &str = "910000000000000001";
pub const ROLE_MOD: &str = "910000000000000002";
pub const ROLE_MEMBER: &str = "910000000000000003";
pub const ROLE_BOT: &str = "910000000000000004";

pub const CAT_INFO: &str = "920000000000000001";
pub const CH_RULES: &str = "920000000000000002";
pub const CH_GENERAL: &str = "920000000000000003";
pub const CH_STAFF: &str = "920000000000000004";
pub const CH_VOICE: &str = "920000000000000005";
pub const CH_STAGE: &str = "920000000000000006";
pub const CH_FORUM: &str = "920000000000000007";
pub const CH_NEWS: &str = "920000000000000008";

pub const EMOJI_STILL: &str = "930000000000000001";
pub const EMOJI_ANIMATED: &str = "930000000000000002";
pub const STICKER_PNG: &str = "940000000000000001";
pub const STICKER_LOTTIE: &str = "940000000000000002";
pub const EVENT: &str = "950000000000000001";

/// A one-pixel PNG
pub const PNG: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F, 0x15, 0xC4,
    0x89, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0xF8, 0xCF, 0xC0, 0xF0,
    0x1F, 0x00, 0x05, 0x00, 0x01, 0xFF, 0x89, 0x99, 0x3D, 0x1D, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45,
    0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
];

/// One request the stand-in saw
#[derive(Debug, Clone)]
pub struct Seen {
    pub method: String,
    pub path: String,
    pub authorization: String,
    pub body: String,
}

/// What a test can change
#[derive(Debug, Default)]
pub struct MockState {
    pub seen: Vec<Seen>,
    /// Answers given before the normal one, by path prefix: (status, headers, body)
    pub queued: HashMap<String, VecDeque<(u16, String, String)>>,
    /// The guild the bot-add code says the bot was added to
    pub added_to: Option<String>,
    /// The guild's owner as Discord tells the bot
    pub owner_id: Option<String>,
    /// Who each user token belongs to
    pub tokens: HashMap<String, String>,
}

pub type Shared = Arc<Mutex<MockState>>;

/// The stand-in's address (`http://127.0.0.1:<port>`) and its state
pub async fn start() -> (String, Shared) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let state: Shared = Arc::new(Mutex::new(MockState {
        added_to: Some(GUILD.to_string()),
        owner_id: Some(OWNER.to_string()),
        ..Default::default()
    }));
    let shared = state.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            let state = shared.clone();
            tokio::spawn(async move {
                let mut data = Vec::new();
                let mut buffer = [0u8; 8192];
                let head_end = loop {
                    if let Some(at) = data.windows(4).position(|w| w == b"\r\n\r\n") {
                        break at + 4;
                    }
                    match socket.read(&mut buffer).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => data.extend_from_slice(&buffer[..n]),
                    }
                };
                let head = String::from_utf8_lossy(&data[..head_end]).to_string();
                let length = head
                    .lines()
                    .find_map(|line| {
                        let (name, value) = line.split_once(':')?;
                        name.eq_ignore_ascii_case("content-length")
                            .then(|| value.trim().parse::<usize>().ok())
                            .flatten()
                    })
                    .unwrap_or(0);
                while data.len() < head_end + length {
                    match socket.read(&mut buffer).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => data.extend_from_slice(&buffer[..n]),
                    }
                }
                let mut first = head.lines().next().unwrap_or("").split_whitespace();
                let method = first.next().unwrap_or("").to_string();
                let path = first.next().unwrap_or("").to_string();
                let authorization = head
                    .lines()
                    .find_map(|line| {
                        let (name, value) = line.split_once(':')?;
                        name.eq_ignore_ascii_case("authorization")
                            .then(|| value.trim().to_string())
                    })
                    .unwrap_or_default();
                let body = String::from_utf8_lossy(&data[head_end..]).to_string();
                let seen = Seen {
                    method,
                    path,
                    authorization,
                    body,
                };
                let (status, headers, content_type, answer) = answer(&state, &seen);
                state.lock().unwrap().seen.push(seen);
                let out = format!(
                    "HTTP/1.1 {status} X\r\ncontent-type: {content_type}\r\ncontent-length: {}\r\nconnection: close\r\n{headers}\r\n",
                    answer.len()
                );
                let _ = socket.write_all(out.as_bytes()).await;
                let _ = socket.write_all(&answer).await;
                let _ = socket.shutdown().await;
            });
        }
    });
    (address, state)
}

fn form(body: &str) -> HashMap<String, String> {
    body.split('&')
        .filter_map(|pair| pair.split_once('='))
        .map(|(k, v)| (k.to_string(), urlencoding_decode(v)))
        .collect()
}

fn urlencoding_decode(text: &str) -> String {
    let bytes = text.replace('+', " ").into_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(byte) = u8::from_str_radix(&String::from_utf8_lossy(&bytes[i + 1..i + 3]), 16)
            {
                out.push(byte);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

fn json_answer(status: u16, value: Value) -> (u16, String, &'static str, Vec<u8>) {
    (
        status,
        String::new(),
        "application/json",
        value.to_string().into_bytes(),
    )
}

/// The guild as Discord gives it to the bot (with fields that must not be
/// kept: the owner, uploaders of emoji and stickers)
pub fn guild(owner: &str) -> Value {
    json!({
        "id": GUILD,
        "name": "Arabic Gamers \u{202E}",
        "description": "A server for friends",
        "icon": "abc123",
        "banner": "a_def456",
        "owner_id": owner,
        "system_channel_id": CH_GENERAL,
        "rules_channel_id": CH_RULES,
        "verification_level": 1,
        "features": ["COMMUNITY"],
        "roles": [
            { "id": GUILD, "name": "@everyone", "color": 0, "hoist": false, "position": 0,
              "permissions": "1071698660929", "managed": false },
            { "id": ROLE_ADMIN, "name": "Admins", "color": 15158332, "hoist": true, "position": 4,
              "permissions": "8", "managed": false },
            { "id": ROLE_MOD, "name": "Mods", "color": 3447003, "hoist": true, "position": 3,
              "permissions": "1099511627782", "managed": false },
            { "id": ROLE_MEMBER, "name": "Members", "color": 3066993, "hoist": false, "position": 2,
              "permissions": "0", "managed": false },
            { "id": ROLE_BOT, "name": "Zrzur Move", "color": 0, "hoist": false, "position": 1,
              "permissions": "19456", "managed": true, "tags": { "bot_id": BOT } }
        ],
        "emojis": [
            { "id": EMOJI_STILL, "name": "Pepe-Happy", "animated": false, "available": true,
              "user": { "id": MEMBER, "username": "uploader" } },
            { "id": EMOJI_ANIMATED, "name": "party", "animated": true, "available": true }
        ],
        "stickers": [
            { "id": STICKER_PNG, "name": "Wave", "description": "hello", "tags": "wave",
              "format_type": 1, "available": true, "user": { "id": MEMBER } },
            { "id": STICKER_LOTTIE, "name": "Lottie", "format_type": 3, "available": true }
        ]
    })
}

pub fn channels() -> Value {
    json!([
        { "id": CAT_INFO, "type": 4, "name": "Info", "position": 0, "permission_overwrites": [] },
        { "id": CH_RULES, "type": 0, "name": "rules", "position": 0, "parent_id": CAT_INFO,
          "topic": "Read me", "permission_overwrites": [] },
        { "id": CH_NEWS, "type": 5, "name": "news", "position": 1, "parent_id": CAT_INFO,
          "permission_overwrites": [
            { "id": GUILD, "type": 0, "allow": "0", "deny": "2048" } ] },
        { "id": CH_GENERAL, "type": 0, "name": "general", "position": 2, "rate_limit_per_user": 30,
          "permission_overwrites": [
            { "id": MEMBER, "type": 1, "allow": "2048", "deny": "0" } ] },
        { "id": CH_STAFF, "type": 0, "name": "staff", "position": 3, "nsfw": false,
          "permission_overwrites": [
            { "id": GUILD, "type": 0, "allow": "0", "deny": "1024" },
            { "id": ROLE_MOD, "type": 0, "allow": "1024", "deny": "0" } ] },
        { "id": CH_VOICE, "type": 2, "name": "Lounge", "position": 4, "user_limit": 10,
          "permission_overwrites": [] },
        { "id": CH_STAGE, "type": 13, "name": "Stage", "position": 5, "permission_overwrites": [] },
        { "id": CH_FORUM, "type": 15, "name": "help", "position": 6, "permission_overwrites": [],
          "available_tags": [ { "id": "960000000000000001", "name": "question", "emoji_name": "❓" } ] }
    ])
}

fn onboarding() -> Value {
    json!({
        "guild_id": GUILD,
        "enabled": true,
        "prompts": [ { "title": "What do you play?", "single_select": false, "required": false,
            "options": [ { "title": "Shooters", "role_ids": [ROLE_MEMBER], "channel_ids": [] } ] } ]
    })
}

fn events() -> Value {
    json!([
        { "id": EVENT, "name": "Game night", "description": "Bring snacks",
          "scheduled_start_time": "2099-01-10T18:00:00+00:00",
          "scheduled_end_time": "2099-01-10T20:00:00+00:00",
          "entity_type": 2, "channel_id": CH_VOICE, "status": 1,
          "creator_id": OWNER, "creator": { "id": OWNER }, "user_count": 12 },
        { "id": "950000000000000002", "name": "Old", "scheduled_start_time": "2020-01-10T18:00:00+00:00",
          "entity_type": 3, "entity_metadata": { "location": "Online" }, "status": 3 }
    ])
}

fn automod() -> Value {
    json!([
        { "id": "970000000000000001", "guild_id": GUILD, "name": "No slurs", "creator_id": OWNER,
          "event_type": 1, "trigger_type": 1, "enabled": true,
          "trigger_metadata": { "keyword_filter": ["badword", "*worse*"], "allow_list": ["fine"] },
          "actions": [ { "type": 1, "metadata": {} },
                       { "type": 2, "metadata": { "channel_id": CH_STAFF } } ],
          "exempt_roles": [ROLE_MOD], "exempt_channels": [] },
        { "id": "970000000000000002", "guild_id": GUILD, "name": "Spam", "creator_id": OWNER,
          "event_type": 1, "trigger_type": 3, "enabled": true, "trigger_metadata": {},
          "actions": [ { "type": 1, "metadata": {} } ], "exempt_roles": [], "exempt_channels": [] }
    ])
}

fn answer(state: &Shared, seen: &Seen) -> (u16, String, &'static str, Vec<u8>) {
    let path = seen.path.split('?').next().unwrap_or("").to_string();
    let path = path.strip_prefix("/api/v10").unwrap_or(&path).to_string();
    {
        let mut state = state.lock().unwrap();
        let queued = state
            .queued
            .iter_mut()
            .find(|(prefix, answers)| path.starts_with(prefix.as_str()) && !answers.is_empty())
            .and_then(|(_, answers)| answers.pop_front());
        if let Some((status, headers, body)) = queued {
            return (status, headers, "application/json", body.into_bytes());
        }
    }
    let bot = seen.authorization.starts_with("Bot ");
    let bearer = seen
        .authorization
        .strip_prefix("Bearer ")
        .map(str::to_string);
    let user_of = |token: &str| state.lock().unwrap().tokens.get(token).cloned();

    // the CDN
    if path.starts_with("/emojis/")
        || path.starts_with("/stickers/")
        || path.starts_with("/icons/")
        || path.starts_with("/banners/")
    {
        if path.contains("940000000000000099") {
            return (200, String::new(), "text/html", b"<html>".to_vec());
        }
        return (200, String::new(), "image/png", PNG.to_vec());
    }

    match (seen.method.as_str(), path.as_str()) {
        ("POST", "/oauth2/token") => {
            if !seen.authorization.starts_with("Basic ") {
                return json_answer(401, json!({ "error": "invalid_client" }));
            }
            let form = form(&seen.body);
            let code = form.get("code").cloned().unwrap_or_default();
            let Some(person) = code.strip_prefix("code-") else {
                return json_answer(400, json!({ "error": "invalid_grant" }));
            };
            let token = format!("token-{person}-{}", state.lock().unwrap().tokens.len());
            state
                .lock()
                .unwrap()
                .tokens
                .insert(token.clone(), person.to_string());
            let mut answer = json!({ "access_token": token, "token_type": "Bearer", "scope": "identify guilds" });
            if form
                .get("redirect_uri")
                .is_some_and(|uri| uri.ends_with("/discord-move/bot-return"))
            {
                if let Some(guild) = state.lock().unwrap().added_to.clone() {
                    answer["guild"] = json!({ "id": guild, "name": "x" });
                }
            }
            json_answer(200, answer)
        }
        ("POST", "/oauth2/token/revoke") => {
            let form = form(&seen.body);
            if let Some(token) = form.get("token") {
                state.lock().unwrap().tokens.remove(token);
            }
            json_answer(200, json!({}))
        }
        ("GET", "/users/@me") if bot => json_answer(
            200,
            json!({ "id": BOT, "username": "Zrzur Move", "bot": true }),
        ),
        ("GET", "/users/@me") => match bearer.as_deref().and_then(user_of) {
            Some(person) => json_answer(
                200,
                json!({ "id": person, "username": format!("user{}", &person[person.len() - 2..]), "global_name": null, "email": "never@example.com" }),
            ),
            None => json_answer(401, json!({ "message": "401: Unauthorized" })),
        },
        ("GET", "/users/@me/guilds") => match bearer.as_deref().and_then(user_of) {
            Some(person) if person == OWNER => json_answer(
                200,
                json!([
                    { "id": GUILD, "name": "Arabic Gamers", "icon": "abc123", "owner": true, "permissions": "2251799813685247" },
                    { "id": ADMIN_GUILD, "name": "Run by me", "icon": null, "owner": false, "permissions": "8" },
                    { "id": PLAIN_GUILD, "name": "Just a member", "icon": null, "owner": false, "permissions": "104324673" }
                ]),
            ),
            Some(person) => json_answer(
                200,
                json!([
                    { "id": GUILD, "name": "Arabic Gamers", "icon": "abc123", "owner": false, "permissions": "104324673" }
                ]),
            ),
            None => json_answer(401, json!({})),
        },
        ("GET", p) if p.starts_with("/users/@me/guilds/") && p.ends_with("/member") => {
            match bearer.as_deref().and_then(user_of) {
                Some(person) if person == MEMBER => json_answer(
                    200,
                    json!({
                    "roles": [ROLE_MOD, ROLE_MEMBER, ROLE_ADMIN], "nick": "secret", "user": { "id": MEMBER } }),
                ),
                Some(_) => json_answer(404, json!({ "code": 10004 })),
                None => json_answer(401, json!({})),
            }
        }
        ("DELETE", p) if bot && p.starts_with("/users/@me/guilds/") => {
            (204, String::new(), "application/json", vec![])
        }
        ("GET", p) if bot && p == format!("/guilds/{GUILD}") => {
            let owner = state.lock().unwrap().owner_id.clone().unwrap_or_default();
            json_answer(200, guild(&owner))
        }
        ("GET", p) if bot && p == format!("/guilds/{GUILD}/channels") => {
            json_answer(200, channels())
        }
        ("GET", p) if bot && p == format!("/guilds/{GUILD}/onboarding") => {
            json_answer(200, onboarding())
        }
        ("GET", p) if bot && p == format!("/guilds/{GUILD}/scheduled-events") => {
            json_answer(200, events())
        }
        ("GET", p) if bot && p == format!("/guilds/{GUILD}/welcome-screen") => {
            json_answer(403, json!({ "message": "Missing Access", "code": 50001 }))
        }
        ("GET", p) if bot && p == format!("/guilds/{GUILD}/auto-moderation/rules") => {
            json_answer(200, automod())
        }
        ("GET", p) if bot && p == format!("/guilds/{GUILD}/members/{BOT}") => {
            json_answer(200, json!({ "roles": [ROLE_BOT], "user": { "id": BOT } }))
        }
        ("POST", p) if bot && p.starts_with("/channels/") && p.ends_with("/messages") => {
            if p.contains(CH_NEWS) {
                return json_answer(
                    403,
                    json!({ "message": "Missing Permissions", "code": 50013 }),
                );
            }
            json_answer(200, json!({ "id": "990000000000000001" }))
        }
        _ => json_answer(404, json!({ "message": "404: Not Found", "code": 0 })),
    }
}

/// The requests seen whose path holds `part`
pub fn seen_with(state: &Shared, part: &str) -> Vec<Seen> {
    state
        .lock()
        .unwrap()
        .seen
        .iter()
        .filter(|seen| seen.path.contains(part))
        .cloned()
        .collect()
}

/// Answer the next requests under `prefix` with these first
pub fn queue(state: &Shared, prefix: &str, answers: Vec<(u16, &str, &str)>) {
    state.lock().unwrap().queued.insert(
        prefix.to_string(),
        answers
            .into_iter()
            .map(|(status, headers, body)| (status, headers.to_string(), body.to_string()))
            .collect(),
    );
}
