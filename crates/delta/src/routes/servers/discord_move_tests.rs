//! "Move your server from Discord" end to end, against a stand-in for
//! Discord (`revolt_database::util::discord_move::mock`) and for the file
//! service. No call goes to the real Discord.

use std::time::Duration;

use revolt_database::util::discord_move::{forget_rate_limits, mock};
use revolt_database::{DiscordMove, File, Member, Metadata, User};
use revolt_models::v0;
use rocket::http::{ContentType, Header, Status};
use rocket::local::asynchronous::LocalResponse;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::util::test::TestHarness;

const ORIGIN: &str = "http://localhost:5173";

/// A stand-in for autumn's move upload: checks the secret is there and
/// stores the file as autumn would, for the move's owner
fn autumn(listener: tokio::net::TcpListener, db: revolt_database::Database) {
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            let db = db.clone();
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
                let header = |name: &str| {
                    head.lines().find_map(|line| {
                        let (key, value) = line.split_once(':')?;
                        key.eq_ignore_ascii_case(name)
                            .then(|| value.trim().to_string())
                    })
                };
                let length: usize = header("content-length")
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(0);
                while data.len() < head_end + length {
                    match socket.read(&mut buffer).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => data.extend_from_slice(&buffer[..n]),
                    }
                }
                let path = head.split_whitespace().nth(1).unwrap_or("").to_string();
                let mut parts = path.trim_start_matches('/').split('/');
                let (status, body) = match (
                    parts.next(),
                    parts.next(),
                    parts.next(),
                    header("x-move-secret"),
                ) {
                    (Some("discord-move"), Some(move_id), Some(tag), Some(_)) => {
                        let owner = db.fetch_discord_move(move_id).await.unwrap().owner_id;
                        let id = ulid::Ulid::new().to_string();
                        db.insert_attachment(&File {
                            id: id.clone(),
                            tag: tag.to_string(),
                            filename: "picture.png".to_string(),
                            hash: None,
                            uploaded_at: None,
                            uploader_id: Some(owner),
                            used_for: None,
                            deleted: None,
                            reported: None,
                            purged: None,
                            metadata: Metadata::Image {
                                width: 1,
                                height: 1,
                                thumbhash: None,
                                animated: Some(false),
                            },
                            content_type: "image/png".to_string(),
                            size: 70,
                            message_id: None,
                            user_id: None,
                            server_id: None,
                            object_id: None,
                            forwarded_from: None,
                        })
                        .await
                        .unwrap();
                        (200, json!({ "id": id }).to_string())
                    }
                    _ => (401, json!({ "type": "NotAuthenticated" }).to_string()),
                };
                let out = format!(
                    "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(out.as_bytes()).await;
                let _ = socket.shutdown().await;
            });
        }
    });
}

struct Setup {
    harness: TestHarness,
    discord: mock::Shared,
}

async fn setup_with(change: impl FnOnce(&mut revolt_config::Settings) + Send + 'static) -> Setup {
    forget_rate_limits();
    let (base, discord) = mock::start().await;
    // the configuration can be set once per test: the file service's
    // address must be known before
    let files = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("http://{}", files.local_addr().unwrap());
    revolt_config::overwrite_config(move |config| {
        config.hosts.autumn = address;
        config.features.discord_move.enabled = true;
        config.features.discord_move.global_per_second = 0;
        config.features.discord_move.moves_per_day = 50;
        config.discord.api_base = base.clone();
        config.discord.auth_base = base.clone();
        config.discord.cdn_base = base;
        change(config);
    })
    .await;
    let harness = TestHarness::new().await;
    autumn(files, harness.db.clone());
    Setup { harness, discord }
}

async fn setup() -> Setup {
    setup_with(|_| {}).await
}

async fn call<'a>(
    harness: &'a TestHarness,
    token: &str,
    method: &str,
    path: &str,
    body: Option<Value>,
) -> LocalResponse<'a> {
    let request = match method {
        "GET" => harness.client.get(path.to_string()),
        "PATCH" => harness.client.patch(path.to_string()),
        "DELETE" => harness.client.delete(path.to_string()),
        _ => harness.client.post(path.to_string()),
    }
    .header(Header::new("x-session-token", token.to_string()));
    match body {
        Some(body) => {
            request
                .header(ContentType::JSON)
                .body(body.to_string())
                .dispatch()
                .await
        }
        None => request.dispatch().await,
    }
}

async fn ok(response: LocalResponse<'_>) -> Value {
    let status = response.status();
    let body: Value = response.into_json().await.unwrap_or(Value::Null);
    assert_eq!(status, Status::Ok, "{body}");
    body
}

async fn refused(response: LocalResponse<'_>, status: Status, kind: &str) -> Value {
    assert_eq!(response.status(), status);
    let body: Value = response.into_json().await.unwrap();
    assert_eq!(body["type"], kind, "{body}");
    body
}

fn query(url: &str, key: &str) -> String {
    url.split(['?', '&'])
        .find_map(|pair| pair.strip_prefix(&format!("{key}=")))
        .unwrap_or_default()
        .to_string()
}

/// The owner links Discord as `discord_user`
async fn link(harness: &TestHarness, token: &str, discord_user: &str) -> Value {
    let started = ok(call(
        harness,
        token,
        "POST",
        "/servers/import/discord/link/start",
        Some(json!({ "origin": ORIGIN })),
    )
    .await)
    .await;
    let state = query(started["url"].as_str().unwrap(), "state");
    ok(call(
        harness,
        token,
        "POST",
        "/servers/import/discord/link/finish",
        Some(json!({ "state": state, "code": format!("code-{discord_user}") })),
    )
    .await)
    .await
}

/// Waits for the worker to bring a move to `state`
async fn until(harness: &TestHarness, id: &str, state: v0::DiscordMoveState) -> DiscordMove {
    for _ in 0..300 {
        let item = harness.db.fetch_discord_move(id).await.unwrap();
        if item.state == state {
            // the worker lets go of its hold just after its last save
            tokio::time::sleep(Duration::from_millis(50)).await;
            return item;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let item = harness.db.fetch_discord_move(id).await.unwrap();
    panic!("move stayed {:?} ({:?})", item.state, item.error);
}

/// Linked, move started, bot added: the preview is ready
async fn previewed(setup: &Setup, token: &str) -> (String, Value) {
    let harness = &setup.harness;
    link(harness, token, mock::OWNER).await;
    let created = ok(call(
        harness,
        token,
        "POST",
        "/servers/import/discord/moves",
        Some(json!({ "guild_id": mock::GUILD, "origin": ORIGIN })),
    )
    .await)
    .await;
    let id = created["move"]["_id"].as_str().unwrap().to_string();
    assert_eq!(created["move"]["state"], "awaiting_bot");
    let bot_url = created["bot_url"].as_str().unwrap();
    assert_eq!(
        query(bot_url, "permissions"),
        "19456",
        "view, send, embed only"
    );
    assert_eq!(query(bot_url, "guild_id"), mock::GUILD);
    assert_eq!(query(bot_url, "disable_guild_select"), "true");
    let added = ok(call(
        harness,
        token,
        "POST",
        &format!("/servers/import/discord/moves/{id}/bot"),
        Some(json!({ "code": format!("code-{}", mock::OWNER), "state": query(bot_url, "state"), "guild_id": mock::GUILD })),
    )
    .await)
    .await;
    assert_eq!(added["state"], "queued");
    until(harness, &id, v0::DiscordMoveState::PreviewReady).await;
    let fetched = ok(call(
        harness,
        token,
        "GET",
        &format!("/servers/import/discord/moves/{id}"),
        None,
    )
    .await)
    .await;
    (id, fetched)
}

async fn built(setup: &Setup, token: &str, extra: Value) -> (String, DiscordMove) {
    let (id, fetched) = previewed(setup, token).await;
    let mut body = json!({ "name": "Arabic Gamers", "structure": fetched["preview"]["structure"] });
    if let (Some(body), Some(extra)) = (body.as_object_mut(), extra.as_object()) {
        body.extend(extra.clone());
    }
    let building = ok(call(
        &setup.harness,
        token,
        "POST",
        &format!("/servers/import/discord/moves/{id}/build"),
        Some(body),
    )
    .await)
    .await;
    assert_eq!(building["state"], "building");
    let item = until(&setup.harness, &id, v0::DiscordMoveState::Announcing).await;
    (id, item)
}

#[rocket::async_test]
async fn closed_while_the_feature_is_off() {
    revolt_config::overwrite_config(|config| config.features.discord_move.enabled = false).await;
    let harness = TestHarness::new().await;
    let (_, session, _) = harness.new_user().await;
    let response = call(
        &harness,
        &session.token,
        "POST",
        "/servers/import/discord/link/start",
        Some(json!({ "origin": ORIGIN })),
    )
    .await;
    let error = refused(response, Status::BadRequest, "FeatureDisabled").await;
    assert_eq!(error["feature"], "discord_move");
    let response = call(
        &harness,
        &session.token,
        "GET",
        "/servers/import/discord/moves",
        None,
    )
    .await;
    refused(response, Status::BadRequest, "FeatureDisabled").await;
}

/// Sign-in: PKCE, a state that works once and for its owner only, the
/// token revoked at once, and only servers owned or run are listed
#[rocket::async_test]
async fn linking_lists_only_servers_owned_or_run() {
    let setup = setup().await;
    let harness = &setup.harness;
    let (_, session, _) = harness.new_user().await;
    let (_, other, _) = harness.new_user().await;

    let response = call(
        harness,
        &session.token,
        "POST",
        "/servers/import/discord/link/start",
        Some(json!({ "origin": "https://evil.example" })),
    )
    .await;
    refused(response, Status::BadRequest, "InvalidOperation").await;

    let started = ok(call(
        harness,
        &session.token,
        "POST",
        "/servers/import/discord/link/start",
        Some(json!({ "origin": ORIGIN })),
    )
    .await)
    .await;
    let url = started["url"].as_str().unwrap();
    assert_eq!(query(url, "scope"), "identify+guilds");
    assert_eq!(query(url, "code_challenge_method"), "S256");
    let state = query(url, "state");
    // someone else cannot use it
    let finish = |token: String, state: String| async move {
        call(
            harness,
            &token,
            "POST",
            "/servers/import/discord/link/finish",
            Some(json!({ "state": state, "code": format!("code-{}", mock::OWNER) })),
        )
        .await
    };
    refused(
        finish(other.token.clone(), state.clone()).await,
        Status::BadRequest,
        "LinkedSignInFailed",
    )
    .await;
    // and it was used up by that try
    refused(
        finish(session.token.clone(), state).await,
        Status::BadRequest,
        "LinkedSignInFailed",
    )
    .await;

    let linked = link(harness, &session.token, mock::OWNER).await;
    assert_eq!(linked["discord_user"]["id"], mock::OWNER);
    let guilds: Vec<(&str, &str)> = linked["guilds"]
        .as_array()
        .unwrap()
        .iter()
        .map(|guild| {
            (
                guild["id"].as_str().unwrap(),
                guild["role"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        guilds,
        [(mock::GUILD, "owner"), (mock::ADMIN_GUILD, "admin")]
    );
    assert_eq!(linked["hidden"], 1);
    // the token was revoked; the swap carried the verifier
    assert!(setup.discord.lock().unwrap().tokens.is_empty());
    assert!(mock::seen_with(&setup.discord, "/oauth2/token")
        .iter()
        .any(|seen| seen.body.contains("code_verifier=")));
    let raw = format!("{linked}");
    assert!(!raw.contains("never@example.com"));
}

/// Someone who neither owns nor runs a server cannot move it
#[rocket::async_test]
async fn only_owners_and_admins_can_move() {
    let setup = setup().await;
    let harness = &setup.harness;
    let (_, session, _) = harness.new_user().await;

    // not linked yet
    let response = call(
        harness,
        &session.token,
        "POST",
        "/servers/import/discord/moves",
        Some(json!({ "guild_id": mock::GUILD, "origin": ORIGIN })),
    )
    .await;
    refused(response, Status::BadRequest, "LinkedSignInFailed").await;

    // a plain member of the server
    let linked = link(harness, &session.token, mock::STRANGER).await;
    assert!(linked["guilds"].as_array().unwrap().is_empty());
    let response = call(
        harness,
        &session.token,
        "POST",
        "/servers/import/discord/moves",
        Some(json!({ "guild_id": mock::GUILD, "origin": ORIGIN })),
    )
    .await;
    refused(response, Status::Forbidden, "DiscordGuildNotAllowed").await;

    // an owner, for a server they are only a member of
    link(harness, &session.token, mock::OWNER).await;
    let response = call(
        harness,
        &session.token,
        "POST",
        "/servers/import/discord/moves",
        Some(json!({ "guild_id": mock::PLAIN_GUILD, "origin": ORIGIN })),
    )
    .await;
    refused(response, Status::Forbidden, "DiscordGuildNotAllowed").await;
    assert!(harness
        .db
        .fetch_discord_moves_of(&session.user_id, 10)
        .await
        .unwrap()
        .is_empty());
}

/// The bot added to another server leaves it again; the move waits
#[rocket::async_test]
async fn the_bot_added_elsewhere_leaves() {
    let setup = setup().await;
    let harness = &setup.harness;
    let (_, session, _) = harness.new_user().await;
    link(harness, &session.token, mock::OWNER).await;
    let created = ok(call(
        harness,
        &session.token,
        "POST",
        "/servers/import/discord/moves",
        Some(json!({ "guild_id": mock::GUILD, "origin": ORIGIN })),
    )
    .await)
    .await;
    let id = created["move"]["_id"].as_str().unwrap();
    // one open move at a time
    let response = call(
        harness,
        &session.token,
        "POST",
        "/servers/import/discord/moves",
        Some(json!({ "guild_id": mock::GUILD, "origin": ORIGIN })),
    )
    .await;
    let error = refused(response, Status::Conflict, "DiscordMoveActive").await;
    assert_eq!(error["id"], id);

    setup.discord.lock().unwrap().added_to = Some(mock::OTHER_GUILD.to_string());
    let state = query(created["bot_url"].as_str().unwrap(), "state");
    let response = call(
        harness,
        &session.token,
        "POST",
        &format!("/servers/import/discord/moves/{id}/bot"),
        Some(json!({ "code": format!("code-{}", mock::OWNER), "state": state, "guild_id": mock::GUILD })),
    )
    .await;
    refused(response, Status::BadRequest, "DiscordWrongGuild").await;
    let left = mock::seen_with(&setup.discord, "/users/@me/guilds/");
    assert_eq!(left.len(), 1);
    assert!(left[0].path.ends_with(mock::OTHER_GUILD));
    assert_eq!(
        harness.db.fetch_discord_move(id).await.unwrap().state,
        v0::DiscordMoveState::AwaitingBot
    );
}

/// Ownership is checked again when reading: a server whose owner changed
/// is not read
#[rocket::async_test]
async fn a_changed_owner_stops_the_read() {
    let setup = setup().await;
    let harness = &setup.harness;
    let (_, session, _) = harness.new_user().await;
    link(harness, &session.token, mock::OWNER).await;
    let created = ok(call(
        harness,
        &session.token,
        "POST",
        "/servers/import/discord/moves",
        Some(json!({ "guild_id": mock::GUILD, "origin": ORIGIN })),
    )
    .await)
    .await;
    let id = created["move"]["_id"].as_str().unwrap().to_string();
    setup.discord.lock().unwrap().owner_id = Some(mock::STRANGER.to_string());
    let state = query(created["bot_url"].as_str().unwrap(), "state");
    ok(call(
        harness,
        &session.token,
        "POST",
        &format!("/servers/import/discord/moves/{id}/bot"),
        Some(json!({ "code": format!("code-{}", mock::OWNER), "state": state, "guild_id": mock::GUILD })),
    )
    .await)
    .await;
    let item = until(harness, &id, v0::DiscordMoveState::Failed).await;
    assert_eq!(item.error.unwrap().code, "discord_forbidden");
    assert!(item.source.is_none());
}

/// The whole move: preview, build, announcement, the bot leaves, nothing
/// read is kept
#[rocket::async_test]
async fn a_whole_move() {
    let setup = setup().await;
    let harness = &setup.harness;
    let (_, session, user) = harness.new_user().await;
    let (_, stranger, _) = harness.new_user().await;

    let (id, fetched) = previewed(&setup, &session.token).await;
    let preview = &fetched["preview"];
    assert_eq!(preview["name"], "Arabic Gamers");
    assert_eq!(preview["groups"]["emoji"]["count"], 2);
    // nobody else sees or touches it
    let response = call(
        harness,
        &stranger.token,
        "GET",
        &format!("/servers/import/discord/moves/{id}"),
        None,
    )
    .await;
    refused(response, Status::NotFound, "NotFound").await;
    let response = call(
        harness,
        &stranger.token,
        "POST",
        &format!("/servers/import/discord/moves/{id}/cancel"),
        None,
    )
    .await;
    refused(response, Status::NotFound, "NotFound").await;

    let body = json!({
        "name": "Arabic Gamers",
        "structure": preview["structure"],
        "skip": { "events": [] },
    });
    ok(call(
        harness,
        &session.token,
        "POST",
        &format!("/servers/import/discord/moves/{id}/build"),
        Some(body),
    )
    .await)
    .await;
    let item = until(harness, &id, v0::DiscordMoveState::Announcing).await;
    let result = item.result.clone().unwrap();
    let server = harness.db.fetch_server(&result.server).await.unwrap();
    assert_eq!(server.owner, user.id);
    assert_eq!(server.name, "Arabic Gamers");
    assert!(server.icon.is_some() && server.banner.is_some());
    let moved = server.moved_from.clone().unwrap();
    assert!(moved.verified_owner);
    assert_eq!(moved.service, "discord");
    let mut roles: Vec<&str> = server
        .roles
        .values()
        .map(|role| role.name.as_str())
        .collect();
    roles.sort();
    assert_eq!(roles, ["Admins", "Members", "Mods"]);
    assert!(server
        .roles
        .values()
        .all(|role| role.permissions.a & 0b1 == 0 || role.name != "Admins"));
    assert_eq!(server.channels.len(), 7);
    assert!(server.rules_channel.is_some());
    assert!(server.events_enabled);
    assert_eq!(result.emoji, 2);
    assert_eq!(result.stickers, 1);
    assert_eq!(result.events, 1);
    assert_eq!(
        harness
            .db
            .fetch_emoji_by_parent_id(&server.id)
            .await
            .unwrap()
            .len(),
        2
    );
    let map = harness
        .db
        .fetch_discord_role_map(&server.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(map.guild_id, mock::GUILD);
    let admins = map
        .roles
        .iter()
        .find(|link| link.discord_role_id == mock::ROLE_ADMIN)
        .unwrap();
    assert!(admins.held_back && !admins.carry);

    // the channels the bot can post in: not where @everyone may not send
    // or not see
    let channels = ok(call(
        harness,
        &session.token,
        "GET",
        &format!("/servers/import/discord/moves/{id}/channels"),
        None,
    )
    .await)
    .await;
    let ids: Vec<&str> = channels
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["id"].as_str().unwrap())
        .collect();
    assert!(ids.contains(&mock::CH_GENERAL) && ids.contains(&mock::CH_RULES));
    assert!(
        !ids.contains(&mock::CH_NEWS)
            && !ids.contains(&mock::CH_STAFF)
            && !ids.contains(&mock::CH_VOICE)
    );
    let response = call(
        harness,
        &session.token,
        "POST",
        &format!("/servers/import/discord/moves/{id}/announce"),
        Some(json!({ "channel_id": mock::CH_NEWS, "text": "We moved!" })),
    )
    .await;
    refused(response, Status::BadRequest, "DiscordCannotPost").await;
    let done = ok(call(
        harness,
        &session.token,
        "POST",
        &format!("/servers/import/discord/moves/{id}/announce"),
        Some(json!({ "channel_id": mock::CH_GENERAL, "text": "We moved! @everyone" })),
    )
    .await)
    .await;
    assert_eq!(done["state"], "done");
    let posted = mock::seen_with(&setup.discord, "/messages");
    assert_eq!(posted.len(), 1);
    let message: Value = serde_json::from_str(&posted[0].body).unwrap();
    assert_eq!(message["allowed_mentions"]["parse"], json!([]));
    assert!(mock::seen_with(&setup.discord, "/users/@me/guilds/")
        .iter()
        .any(|seen| seen.method == "DELETE"));
    let item = harness.db.fetch_discord_move(&id).await.unwrap();
    assert!(item.bot_left && item.source.is_none() && item.upload_secret.is_none());
    // a second announcement is refused
    let response = call(
        harness,
        &session.token,
        "POST",
        &format!("/servers/import/discord/moves/{id}/announce"),
        Some(json!({ "channel_id": mock::CH_GENERAL, "text": "again" })),
    )
    .await;
    refused(response, Status::Conflict, "DiscordMoveState").await;
    // nothing about people from Discord was stored
    let stored = serde_json::to_string(&item).unwrap();
    assert!(!stored.contains(mock::MEMBER));
}

/// A build stopped by Discord's limits goes on where it stopped, without
/// building twice; a cancel removes the half-built server
#[rocket::async_test]
async fn resume_and_cancel() {
    let setup = setup().await;
    let harness = &setup.harness;
    let (_, session, user) = harness.new_user().await;
    let (id, fetched) = previewed(&setup, &session.token).await;
    mock::queue(
        &setup.discord,
        "/emojis/",
        vec![(429, "", r#"{"retry_after": 120, "global": false}"#)],
    );
    let body = json!({ "name": "Arabic Gamers", "structure": fetched["preview"]["structure"] });
    ok(call(
        harness,
        &session.token,
        "POST",
        &format!("/servers/import/discord/moves/{id}/build"),
        Some(body),
    )
    .await)
    .await;
    let failed = until(harness, &id, v0::DiscordMoveState::Failed).await;
    let error = failed.error.clone().unwrap();
    assert_eq!(
        (error.code.as_str(), error.resumable),
        ("rate_limited", true)
    );
    let server_id = failed.server_id.clone().unwrap();
    assert!(failed.done_keys.contains(&"structure".to_string()));

    forget_rate_limits();
    ok(call(
        harness,
        &session.token,
        "POST",
        &format!("/servers/import/discord/moves/{id}/resume"),
        None,
    )
    .await)
    .await;
    let item = until(harness, &id, v0::DiscordMoveState::Announcing).await;
    assert_eq!(item.server_id.as_deref(), Some(server_id.as_str()));
    assert_eq!(
        harness.db.fetch_server_count(&user.id).await.unwrap(),
        1,
        "built once"
    );
    assert_eq!(item.result.unwrap().emoji, 2);

    // a second move of the same kind, cancelled after it failed half-way
    harness.db.fetch_discord_move(&id).await.unwrap();
    ok(call(
        harness,
        &session.token,
        "POST",
        &format!("/servers/import/discord/moves/{id}/finish"),
        None,
    )
    .await)
    .await;
    let (second, fetched) = previewed(&setup, &session.token).await;
    mock::queue(
        &setup.discord,
        "/emojis/",
        vec![(429, "", r#"{"retry_after": 120, "global": false}"#)],
    );
    let body = json!({ "name": "Second", "structure": fetched["preview"]["structure"] });
    ok(call(
        harness,
        &session.token,
        "POST",
        &format!("/servers/import/discord/moves/{second}/build"),
        Some(body),
    )
    .await)
    .await;
    let failed = until(harness, &second, v0::DiscordMoveState::Failed).await;
    let half = failed.server_id.clone().unwrap();
    let cancelled = ok(call(
        harness,
        &session.token,
        "POST",
        &format!("/servers/import/discord/moves/{second}/cancel"),
        None,
    )
    .await)
    .await;
    assert_eq!(cancelled["state"], "cancelled");
    assert!(
        harness.db.fetch_server(&half).await.is_err(),
        "the half-built server is gone"
    );
    assert!(harness
        .db
        .fetch_discord_role_map(&half)
        .await
        .unwrap()
        .is_none());
    let item = harness.db.fetch_discord_move(&second).await.unwrap();
    assert!(item.bot_left && item.source.is_none());
}

/// Cancel before the build: the bot leaves, nothing was built
#[rocket::async_test]
async fn cancel_before_the_build() {
    let setup = setup().await;
    let harness = &setup.harness;
    let (mut account, session, user) = harness.new_user().await;
    let (id, _) = previewed(&setup, &session.token).await;
    let cancelled = ok(call(
        harness,
        &session.token,
        "POST",
        &format!("/servers/import/discord/moves/{id}/cancel"),
        None,
    )
    .await)
    .await;
    assert_eq!(cancelled["state"], "cancelled");
    assert_eq!(
        mock::seen_with(&setup.discord, "/users/@me/guilds/").len(),
        1
    );
    assert_eq!(harness.db.fetch_server_count(&user.id).await.unwrap(), 0);
    let response = call(
        harness,
        &session.token,
        "POST",
        &format!("/servers/import/discord/moves/{id}/resume"),
        None,
    )
    .await;
    refused(response, Status::Conflict, "DiscordMoveState").await;

    // the record goes with the account
    let moves = |limit| harness.db.fetch_discord_moves_of(&user.id, limit);
    assert_eq!(moves(50).await.unwrap().len(), 1);
    account.mark_deleted(&harness.db).await.unwrap();
    assert!(moves(50).await.unwrap().is_empty());
}

/// Members who link Discord get their old roles, never one that held
/// control; the owner can switch it off
#[rocket::async_test]
async fn members_get_their_roles() {
    let setup = setup().await;
    let harness = &setup.harness;
    let (_, owner_session, _) = harness.new_user().await;
    let (_, member_session, member) = harness.new_user().await;
    let (_, late_session, late) = harness.new_user().await;
    let (id, item) = built(&setup, &owner_session.token, json!({})).await;
    ok(call(
        harness,
        &owner_session.token,
        "POST",
        &format!("/servers/import/discord/moves/{id}/finish"),
        None,
    )
    .await)
    .await;
    let server = harness
        .db
        .fetch_server(&item.server_id.unwrap())
        .await
        .unwrap();
    let role = |name: &str| {
        server
            .roles
            .iter()
            .find(|(_, role)| role.name == name)
            .unwrap()
            .0
            .clone()
    };

    // already a member, then links Discord: roles at once
    Member::create(&harness.db, &server, &member, None)
        .await
        .unwrap();
    let linked = connect(harness, &member_session.token, mock::MEMBER).await;
    assert_eq!(linked["service"], "discord");
    let roles = harness
        .db
        .fetch_member(&server.id, &member.id)
        .await
        .unwrap()
        .roles;
    let mut expected = vec![role("Mods"), role("Members")];
    expected.sort();
    let mut roles = roles;
    roles.sort();
    assert_eq!(roles, expected, "Admins never carries over");
    assert!(
        setup.discord.lock().unwrap().tokens.is_empty(),
        "the member's token was revoked"
    );

    // the member sees what came with them
    let carried = ok(call(
        harness,
        &member_session.token,
        "GET",
        "/users/@me/discord_roles",
        None,
    )
    .await)
    .await;
    let carried = carried.as_array().unwrap();
    assert_eq!(carried.len(), 1);
    assert_eq!(carried[0]["server"], server.id.as_str());
    assert_eq!(carried[0]["member"], true);
    assert_eq!(carried[0]["carry_over"], true);
    let mut names: Vec<(&str, bool)> = carried[0]["roles"]
        .as_array()
        .unwrap()
        .iter()
        .map(|role| {
            (
                role["name"].as_str().unwrap(),
                role["given"].as_bool().unwrap(),
            )
        })
        .collect();
    names.sort();
    assert_eq!(names, [("Members", true), ("Mods", true)]);
    // someone who never linked Discord: nothing
    let none = ok(call(
        harness,
        &late_session.token,
        "GET",
        "/users/@me/discord_roles",
        None,
    )
    .await)
    .await;
    assert_eq!(none, json!([]));

    // only the owner sees or changes the setting
    let path = format!("/servers/{}/discord_roles", server.id);
    let response = call(harness, &member_session.token, "GET", &path, None).await;
    refused(response, Status::Forbidden, "NotOwner").await;
    let settings = ok(call(harness, &owner_session.token, "GET", &path, None).await).await;
    assert_eq!(settings["carry_over"], true);
    let response = call(
        harness,
        &owner_session.token,
        "PATCH",
        &path,
        Some(json!({ "roles": { role("Admins"): true } })),
    )
    .await;
    refused(response, Status::BadRequest, "InvalidOperation").await;
    let settings = ok(call(
        harness,
        &owner_session.token,
        "PATCH",
        &path,
        Some(json!({ "carry_over": false })),
    )
    .await)
    .await;
    assert_eq!(settings["carry_over"], false);

    // switched off: nobody gets roles on joining any more
    let given =
        revolt_database::util::discord_move::carry::roles_for(&harness.db, &server, &member.id)
            .await
            .unwrap();
    assert!(given.is_empty());
    // the same Discord account cannot be linked by a second person
    let taken = connect(harness, &late_session.token, mock::MEMBER).await;
    assert_eq!(taken["type"], "LinkedAccountTaken");
    assert!(harness
        .db
        .fetch_linked_account(&late.id, "discord")
        .await
        .unwrap()
        .is_none());

    // unlinking drops what was read
    ok_empty(
        call(
            harness,
            &member_session.token,
            "DELETE",
            "/users/@me/connections/discord",
            None,
        )
        .await,
    )
    .await;
    assert!(harness
        .db
        .fetch_discord_member_roles(&member.id, mock::GUILD)
        .await
        .unwrap()
        .is_none());
}

async fn ok_empty(response: LocalResponse<'_>) {
    assert!(
        response.status() == Status::NoContent || response.status() == Status::Ok,
        "{}",
        response.status()
    );
}

/// A member links Discord through Connections
async fn connect(harness: &TestHarness, token: &str, discord_user: &str) -> Value {
    let started = ok(call(
        harness,
        token,
        "POST",
        "/users/@me/connections/discord/start",
        Some(json!({ "origin": ORIGIN })),
    )
    .await)
    .await;
    let url = started["url"].as_str().unwrap();
    assert_eq!(query(url, "scope"), "identify+guilds+guilds.members.read");
    let state = query(url, "state");
    let response = call(
        harness,
        token,
        "POST",
        "/users/@me/connections/discord/finish",
        Some(json!({ "state": state, "code": format!("code-{discord_user}") })),
    )
    .await;
    let status = response.status();
    let body: Value = response.into_json().await.unwrap_or(Value::Null);
    if status != Status::Ok {
        assert_eq!(body["type"], "LinkedAccountTaken", "{body}");
    }
    body
}

/// A joiner after the link gets the roles as they join
#[rocket::async_test]
async fn joiners_get_their_roles() {
    let setup = setup().await;
    let harness = &setup.harness;
    let (_, owner_session, _) = harness.new_user().await;
    let (_, member_session, member) = harness.new_user().await;
    let (_, item) = built(
        &setup,
        &owner_session.token,
        json!({ "no_carry": [format!("r{}", mock::ROLE_MEMBER)] }),
    )
    .await;
    let server = harness
        .db
        .fetch_server(&item.server_id.unwrap())
        .await
        .unwrap();
    connect(harness, &member_session.token, mock::MEMBER).await;
    // not in the server yet: the roles wait for the join
    let waiting = ok(call(
        harness,
        &member_session.token,
        "GET",
        "/users/@me/discord_roles",
        None,
    )
    .await)
    .await;
    assert_eq!(waiting[0]["member"], false);
    assert_eq!(waiting[0]["roles"][0]["name"], "Mods");
    assert_eq!(waiting[0]["roles"][0]["given"], false);
    Member::create(&harness.db, &server, &member, None)
        .await
        .unwrap();
    let roles = harness
        .db
        .fetch_member(&server.id, &member.id)
        .await
        .unwrap()
        .roles;
    let names: Vec<&str> = roles
        .iter()
        .map(|id| server.roles[id].name.as_str())
        .collect();
    assert_eq!(names, ["Mods"], "the owner left Members out");
    let _: &User = &member;
}

/// The pace of new servers is its own error, and a resume works once it
/// resets; a hard limit is not resumable
#[test]
fn build_errors_are_told_apart() {
    use crate::util::discord_move_job::failure_of;
    use revolt_result::ErrorType;
    assert_eq!(
        failure_of(&ErrorType::TooManyServerCreations {
            max: 1,
            days: 1,
            resets_at: Some(1_797_461_727_998),
        }),
        ("server_creation_limit", true, Some(1_797_461_727_998))
    );
    assert_eq!(
        failure_of(&ErrorType::TooManyOwnedServers { max: 100 }),
        ("server_limit", false, None)
    );
    assert_eq!(
        failure_of(&ErrorType::RateLimited {
            retry_after: 1,
            global: false
        }),
        ("rate_limited", true, None)
    );
    assert_eq!(
        failure_of(&ErrorType::InternalError),
        ("build_failed", true, None)
    );
}

/// The pace of new servers stops a build before it starts, with its own
/// error
#[rocket::async_test]
async fn the_server_pace_is_told_before_the_build() {
    let setup = setup_with(|config| {
        config.features.limits.global.server_creations_per_day = 1;
        config
            .features
            .limits
            .global
            .new_user_server_creations_per_day = 1;
    })
    .await;
    let harness = &setup.harness;
    let (_, session, user) = harness.new_user().await;
    // today's one new server is already made
    user.claim_server_creation(&harness.db).await.unwrap();
    let (id, fetched) = previewed(&setup, &session.token).await;
    let body = json!({ "name": "Arabic Gamers", "structure": fetched["preview"]["structure"] });
    let response = call(
        harness,
        &session.token,
        "POST",
        &format!("/servers/import/discord/moves/{id}/build"),
        Some(body),
    )
    .await;
    refused(response, Status::TooManyRequests, "TooManyServerCreations").await;
    assert_eq!(
        harness.db.fetch_discord_move(&id).await.unwrap().state,
        v0::DiscordMoveState::PreviewReady
    );
}
