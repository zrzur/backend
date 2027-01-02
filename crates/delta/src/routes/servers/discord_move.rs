//! "Move your server from Discord" (proposal 0047, contract in
//! `discord-move-api.md`): the owner links Discord, picks a server they own
//! or run, adds the read-only Zrzur bot, checks a preview and the server is
//! built here step by step. Members who link Discord get their old roles.
//!
//! The owner's Discord token is used inside one request and revoked at
//! Discord right away. The build runs in `util::discord_move_job`.

use iso8601_timestamp::Timestamp;
use redis_kiss::{get_connection, AsyncCommands};
use revolt_config::config;
use revolt_database::util::discord_move::{
    map::{held_back_roles, MoveLimits},
    snowflake, DiscordApi, Fault, BOT_PERMISSIONS, MANAGE_GUILD,
};
use revolt_database::util::server_import::{check_structure, ImportLimits};
use revolt_database::{
    Database, DiscordMemberRoles, DiscordMove, LinkedAccount, Server, User, LINKED_CONSENT_VERSION,
};
use revolt_models::v0;
use revolt_result::{create_error, Result};
use rocket::{serde::json::Json, State};
use serde::{Deserialize, Serialize};
use validator::Validate;

use crate::util::discord_move_job;

/// How long a started sign-in or bot-add may take
const STATE_SECONDS: usize = 600;
/// How long the owner's server list is kept after linking
const LINK_SECONDS: usize = 1800;
/// Bot-add state: as long as a move may wait for its bot
const BOT_STATE_SECONDS: usize = 3600;
/// Moved guilds a member's roles are read for at most, per link
const MAX_CARRY_GUILDS: usize = 25;

fn now_ms() -> i64 {
    Timestamp::now_utc()
        .duration_since(Timestamp::UNIX_EPOCH)
        .whole_milliseconds() as i64
}

/// A fault at Discord as the error the person sees
pub fn fault_error(fault: Fault) -> revolt_result::Error {
    match fault {
        Fault::RateLimited(wait) => create_error!(RateLimited {
            retry_after: wait.max(1000),
            global: false,
        }),
        _ => create_error!(DiscordUnavailable),
    }
}

/// The feature is on and the Discord app is set up; never for bots
pub async fn open_to(user: &User) -> Result<()> {
    if user.bot.is_some() {
        return Err(create_error!(IsBot));
    }
    let config = config().await;
    if !config.features.discord_move.enabled || !config.discord.configured() {
        return Err(create_error!(FeatureDisabled {
            feature: "discord_move".to_string()
        }));
    }
    Ok(())
}

async fn redis() -> Result<redis_kiss::Conn> {
    get_connection()
        .await
        .map_err(|_| create_error!(InternalError))
}

fn encode(text: &str) -> String {
    url::form_urlencoded::byte_serialize(text.as_bytes()).collect()
}

/// The owner's link as kept for the next step
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct KeptLink {
    pub discord_user_id: String,
    pub guilds: Vec<KeptGuild>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct KeptGuild {
    pub id: String,
    pub name: String,
    pub icon: Option<String>,
    pub role: v0::DiscordGuildRole,
}

fn link_key(user: &str) -> String {
    format!("discord_move:link:{user}")
}

/// # Link Discord to Move a Server
///
/// Returns Discord's sign-in page (scopes `identify guilds`). Discord sends
/// the person back to `<origin>/discord-move/return`; the app then calls
/// Finish.
#[openapi(tag = "Server Information")]
#[post("/import/discord/link/start", data = "<data>")]
pub async fn link_start(
    user: User,
    data: Json<v0::DataServiceStart>,
) -> Result<Json<v0::ServiceStartResponse>> {
    open_to(&user).await?;
    let data = data.into_inner();
    data.validate()
        .map_err(|error| revolt_database::util::validation::validation_failed(&error))?;
    let config = config().await;
    let origin = data.origin.trim_end_matches('/').to_string();
    if !config.discord.allows_origin(&origin) {
        return Err(create_error!(InvalidOperation));
    }
    let state = nanoid::nanoid!(32);
    let verifier = if config.discord.pkce {
        nanoid::nanoid!(64)
    } else {
        String::new()
    };
    let _: () = redis()
        .await?
        .set_ex(
            format!("discord_move:state:{state}"),
            format!("{}|{origin}|{verifier}", user.id),
            STATE_SECONDS,
        )
        .await
        .map_err(|_| create_error!(InternalError))?;

    let mut url = format!(
        "{}/oauth2/authorize?client_id={}&response_type=code&scope={}&state={state}&prompt=consent&redirect_uri={}",
        config.discord.auth_base.trim_end_matches('/'),
        encode(&config.discord.client_id),
        encode("identify guilds"),
        encode(&format!("{origin}/discord-move/return")),
    );
    if !verifier.is_empty() {
        let challenge = revolt_database::util::linked_crypto::pkce_challenge(&verifier);
        url.push_str(&format!(
            "&code_challenge={challenge}&code_challenge_method=S256"
        ));
    }
    Ok(Json(v0::ServiceStartResponse { url }))
}

/// Takes a one-time state back: `(origin, verifier)` when it belongs to the
/// caller
async fn take_state(prefix: &str, state: &str, user: &str) -> Result<(String, String)> {
    let started: Option<String> = redis()
        .await?
        .get_del(format!("discord_move:{prefix}:{state}"))
        .await
        .map_err(|_| create_error!(InternalError))?;
    let Some(started) = started else {
        return Err(create_error!(LinkedSignInFailed));
    };
    let mut parts = started.splitn(3, '|');
    match (parts.next(), parts.next(), parts.next()) {
        (Some(owner), Some(second), Some(third)) if owner == user => {
            Ok((second.to_string(), third.to_string()))
        }
        _ => Err(create_error!(LinkedSignInFailed)),
    }
}

/// Servers a person may move: owner first, then administrator, by name
pub fn eligible(
    guilds: Vec<revolt_database::util::discord_move::PartialGuild>,
) -> (Vec<KeptGuild>, u32) {
    let total = guilds.len();
    let mut kept: Vec<KeptGuild> = guilds
        .into_iter()
        .filter(|guild| snowflake(&guild.id))
        .filter_map(|guild| {
            guild.role().map(|role| KeptGuild {
                id: guild.id,
                name: revolt_database::util::server_import::clean_name(&guild.name, 100),
                icon: guild
                    .icon
                    .filter(|hash| revolt_database::util::discord_move::image_hash(hash)),
                role,
            })
        })
        .collect();
    kept.sort_by(|a, b| {
        (a.role != v0::DiscordGuildRole::Owner, a.name.to_lowercase())
            .cmp(&(b.role != v0::DiscordGuildRole::Owner, b.name.to_lowercase()))
    });
    let hidden = (total - kept.len()) as u32;
    (kept, hidden)
}

/// # Finish Linking Discord to Move a Server
///
/// Swaps the code for a token, reads who the person is and the servers
/// they own or run, revokes the token, and lists those servers.
#[openapi(tag = "Server Information")]
#[post("/import/discord/link/finish", data = "<data>")]
pub async fn link_finish(
    user: User,
    data: Json<v0::DataServiceFinish>,
) -> Result<Json<v0::DiscordMoveLink>> {
    open_to(&user).await?;
    let data = data.into_inner();
    data.validate()
        .map_err(|error| revolt_database::util::validation::validation_failed(&error))?;
    let (origin, verifier) = take_state("state", &data.state, &user.id).await?;

    let api = DiscordApi::from_config().await;
    let redirect = format!("{origin}/discord-move/return");
    let token = api
        .exchange_code(
            &data.code,
            &redirect,
            (!verifier.is_empty()).then_some(verifier.as_str()),
        )
        .await
        .map_err(|fault| match fault {
            Fault::Unauthorized => create_error!(LinkedSignInFailed),
            other => fault_error(other),
        })?;
    let read = async {
        let me = api.me(&token.access_token).await?;
        let guilds = api.my_guilds(&token.access_token).await?;
        Ok::<_, Fault>((me, guilds))
    }
    .await;
    api.revoke(&token.access_token).await;
    drop(token);
    let (me, guilds) = read.map_err(fault_error)?;
    if !snowflake(&me.id) {
        return Err(create_error!(DiscordUnavailable));
    }
    let (kept, hidden) = eligible(guilds);
    let link = KeptLink {
        discord_user_id: me.id.clone(),
        guilds: kept.clone(),
    };
    let _: () = redis()
        .await?
        .set_ex(
            link_key(&user.id),
            serde_json::to_string(&link).map_err(|_| create_error!(InternalError))?,
            LINK_SECONDS,
        )
        .await
        .map_err(|_| create_error!(InternalError))?;

    Ok(Json(v0::DiscordMoveLink {
        discord_user: v0::DiscordUserSummary {
            id: me.id,
            name: revolt_database::util::server_import::clean_name(
                me.global_name.as_deref().unwrap_or(&me.username),
                32,
            ),
        },
        guilds: kept
            .into_iter()
            .map(|guild| v0::DiscordGuildChoice {
                icon_url: guild.icon.as_ref().map(|hash| {
                    revolt_database::util::discord_move::guild_icon_url(&guild.id, hash)
                }),
                id: guild.id,
                name: guild.name,
                role: guild.role,
            })
            .collect(),
        hidden,
    }))
}

async fn kept_link(user: &str) -> Result<KeptLink> {
    let kept: Option<String> = redis()
        .await?
        .get(link_key(user))
        .await
        .map_err(|_| create_error!(InternalError))?;
    kept.and_then(|text| serde_json::from_str(&text).ok())
        .ok_or_else(|| create_error!(LinkedSignInFailed))
}

/// A move of the caller's, or `NotFound`
async fn own_move(db: &Database, user: &User, id: &str) -> Result<DiscordMove> {
    let found = db.fetch_discord_move(id).await?;
    if found.owner_id != user.id {
        return Err(create_error!(NotFound));
    }
    Ok(found)
}

fn wrong_state(item: &DiscordMove) -> revolt_result::Error {
    create_error!(DiscordMoveState {
        state: serde_json::to_value(item.state)
            .ok()
            .and_then(|value| value.as_str().map(str::to_string))
            .unwrap_or_default()
    })
}

/// The address that adds the bot to one guild
pub fn bot_url(item: &DiscordMove, client_id: &str, auth_base: &str, state: &str) -> String {
    let permissions = if item.manage_server {
        BOT_PERMISSIONS | MANAGE_GUILD
    } else {
        BOT_PERMISSIONS
    };
    format!(
        "{}/oauth2/authorize?client_id={}&scope=bot&permissions={permissions}&guild_id={}&disable_guild_select=true&response_type=code&redirect_uri={}&state={state}",
        auth_base.trim_end_matches('/'),
        encode(client_id),
        item.guild_id,
        encode(&format!("{}/discord-move/bot-return", item.origin)),
    )
}

/// # List Moves from Discord
///
/// The caller's moves, newest first.
#[openapi(tag = "Server Information")]
#[get("/import/discord/moves")]
pub async fn list(db: &State<Database>, user: User) -> Result<Json<Vec<v0::DiscordMove>>> {
    open_to(&user).await?;
    Ok(Json(
        db.fetch_discord_moves_of(&user.id, 20)
            .await?
            .iter()
            .map(|item| item.view(false))
            .collect(),
    ))
}

/// # Start a Move from Discord
///
/// For a server the linked account owns or runs (listed by Link Finish in
/// the last 30 minutes). Returns the address that adds the bot.
#[openapi(tag = "Server Information")]
#[post("/import/discord/moves", data = "<data>")]
pub async fn create(
    db: &State<Database>,
    user: User,
    data: Json<v0::DataDiscordMoveCreate>,
) -> Result<Json<v0::DiscordMoveCreated>> {
    open_to(&user).await?;
    let data = data.into_inner();
    data.validate()
        .map_err(|error| revolt_database::util::validation::validation_failed(&error))?;
    let config = config().await;
    let origin = data.origin.trim_end_matches('/').to_string();
    if !config.discord.allows_origin(&origin) {
        return Err(create_error!(InvalidOperation));
    }
    let link = kept_link(&user.id).await?;
    let guild = link
        .guilds
        .iter()
        .find(|guild| guild.id == data.guild_id)
        .ok_or_else(|| create_error!(DiscordGuildNotAllowed))?;

    let lock =
        crate::util::redis_lock::take(format!("discord_move:create:{}", user.id), 10).await?;
    let mine = db.fetch_discord_moves_of(&user.id, 50).await?;
    if let Some(open) = mine.iter().find(|item| item.is_open()) {
        crate::util::redis_lock::release(lock).await;
        return Err(create_error!(DiscordMoveActive {
            id: open.id.clone()
        }));
    }
    let day_ago = Timestamp::now_utc()
        .checked_sub(iso8601_timestamp::Duration::hours(24))
        .unwrap_or(Timestamp::UNIX_EPOCH);
    if mine
        .iter()
        .filter(|item| item.created_at >= day_ago)
        .count() as i64
        >= config.features.discord_move.moves_per_day
    {
        crate::util::redis_lock::release(lock).await;
        return Err(create_error!(RateLimited {
            retry_after: 3_600_000,
            global: false,
        }));
    }

    let now = Timestamp::now_utc();
    let item = DiscordMove {
        id: ulid::Ulid::new().to_string(),
        owner_id: user.id.clone(),
        discord_user_id: link.discord_user_id.clone(),
        guild_id: guild.id.clone(),
        guild_name: guild.name.clone(),
        guild_icon: guild.icon.clone(),
        role: guild.role,
        manage_server: data.manage_server,
        origin,
        state: v0::DiscordMoveState::AwaitingBot,
        phase: None,
        progress: Default::default(),
        error: None,
        failed_in: None,
        server_id: None,
        created_at: now,
        updated_at: now,
        bot_added_at: None,
        bot_left: false,
        source: None,
        preview: None,
        build: None,
        done_keys: vec![],
        role_ids: Default::default(),
        channel_ids: Default::default(),
        result: None,
        cancel_requested: false,
        upload_secret: None,
        lease_until: 0,
    };
    let saved = db.save_discord_move(&item).await;
    crate::util::redis_lock::release(lock).await;
    saved?;

    let state = nanoid::nanoid!(32);
    let _: () = redis()
        .await?
        .set_ex(
            format!("discord_move:bot:{state}"),
            format!("{}|{}|", user.id, item.id),
            BOT_STATE_SECONDS,
        )
        .await
        .map_err(|_| create_error!(InternalError))?;
    Ok(Json(v0::DiscordMoveCreated {
        bot_url: bot_url(
            &item,
            &config.discord.client_id,
            &config.discord.auth_base,
            &state,
        ),
        discord_move: item.view(false),
    }))
}

/// # Fetch a Move from Discord
#[openapi(tag = "Server Information")]
#[get("/import/discord/moves/<id>")]
pub async fn fetch(db: &State<Database>, user: User, id: &str) -> Result<Json<v0::DiscordMove>> {
    open_to(&user).await?;
    Ok(Json(own_move(db, &user, id).await?.view(true)))
}

/// # The Bot Was Added
///
/// What Discord sent back after the bot was added. Checks it is the chosen
/// server (and, for an owner, that the linked account still owns it), then
/// starts reading.
#[openapi(tag = "Server Information")]
#[post("/import/discord/moves/<id>/bot", data = "<data>")]
pub async fn bot_added(
    db: &State<Database>,
    user: User,
    id: &str,
    data: Json<v0::DataDiscordMoveBot>,
) -> Result<Json<v0::DiscordMove>> {
    open_to(&user).await?;
    let data = data.into_inner();
    data.validate()
        .map_err(|error| revolt_database::util::validation::validation_failed(&error))?;
    let mut item = own_move(db, &user, id).await?;
    let (move_id, _) = take_state("bot", &data.state, &user.id).await?;
    if move_id != item.id {
        return Err(create_error!(LinkedSignInFailed));
    }
    if item.state != v0::DiscordMoveState::AwaitingBot {
        return Err(wrong_state(&item));
    }

    let api = DiscordApi::from_config().await;
    let redirect = format!("{}/discord-move/bot-return", item.origin);
    let token = api
        .exchange_code(&data.code, &redirect, None)
        .await
        .map_err(|fault| match fault {
            Fault::Unauthorized => create_error!(LinkedSignInFailed),
            other => fault_error(other),
        })?;
    api.revoke(&token.access_token).await;
    let added = token.guild.map(|guild| guild.id);
    drop(token.access_token);
    match added {
        Some(guild) if guild == item.guild_id && data.guild_id == item.guild_id => {}
        Some(other) => {
            // added somewhere else: the bot does not stay there
            if let Err(fault) = api.leave(&other).await {
                log::warn!(
                    "discord move {}: the bot could not leave a wrong guild: {fault:?}",
                    item.id
                );
            }
            return Err(create_error!(DiscordWrongGuild));
        }
        None => return Err(create_error!(DiscordWrongGuild)),
    }

    item.bot_added_at = Some(Timestamp::now_utc());
    item.state = v0::DiscordMoveState::Queued;
    item.save_and_publish(db).await?;
    discord_move_job::spawn(db.inner().clone(), item.id.clone());
    Ok(Json(item.view(false)))
}

/// Limits of the server a move builds into
pub async fn limits_for(server: Option<&Server>) -> MoveLimits {
    let config = config().await;
    let level = match server {
        Some(server) => revolt_database::server_supercharge_level(server).await,
        None => 0,
    };
    let global = &config.features.limits.global;
    MoveLimits {
        channels: global.server_channels,
        roles: global.server_roles,
        emoji: config
            .features
            .billing
            .server_emoji(level, global.server_emoji),
        stickers: revolt_database::sticker_limit(level),
    }
}

/// # Build the Server from a Move
///
/// The owner's choices: the (edited) layout, the groups and items to leave
/// out, role carry-over. The build runs in the background; progress comes
/// as `DiscordMoveUpdate` events.
#[openapi(tag = "Server Information")]
#[post("/import/discord/moves/<id>/build", data = "<data>")]
pub async fn build(
    db: &State<Database>,
    user: User,
    id: &str,
    data: Json<v0::DataDiscordMoveBuild>,
) -> Result<Json<v0::DiscordMove>> {
    open_to(&user).await?;
    revolt_database::Account::assert_confirmed(db, &user.id).await?;
    let data = data.into_inner();
    data.validate()
        .map_err(|error| revolt_database::util::validation::validation_failed(&error))?;
    let mut item = own_move(db, &user, id).await?;
    if item.state != v0::DiscordMoveState::PreviewReady {
        return Err(wrong_state(&item));
    }

    let target = match &data.into {
        Some(target) => {
            let server = db.fetch_server(target).await?;
            if server.owner != user.id {
                return Err(create_error!(NotOwner));
            }
            let starting = db.fetch_channels(&server.channels).await?;
            if !server.is_unbuilt(&starting) {
                return Err(create_error!(ImportTargetNotEmpty));
            }
            Some(server)
        }
        None => {
            let config = config().await;
            let allowed = &config.features.limits.global.restrict_server_creation;
            if !allowed.is_empty() && !allowed.contains(&user.id) {
                return Err(create_error!(CantCreateServers));
            }
            user.can_acquire_server(db).await?;
            // the pace of new servers: say so now, not after the build started
            let claim = user.claim_server_creation(db).await?;
            user.release_server_creation(db, &claim).await;
            None
        }
    };
    let limits = limits_for(target.as_ref()).await;
    check_structure(
        &data.structure,
        ImportLimits {
            channels: limits.channels,
            roles: limits.roles,
        },
    )
    .map_err(|error| {
        create_error!(FailedValidation {
            error: error.to_string()
        })
    })?;

    item.build = Some(data);
    item.state = v0::DiscordMoveState::Building;
    item.phase = Some("structure".to_string());
    item.progress = Default::default();
    item.error = None;
    item.save_and_publish(db).await?;
    discord_move_job::spawn(db.inner().clone(), item.id.clone());
    Ok(Json(item.view(false)))
}

/// # Channels for the Announcement
///
/// The Discord text and announcement channels the bot can post in.
#[openapi(tag = "Server Information")]
#[get("/import/discord/moves/<id>/channels")]
pub async fn announce_channels(
    db: &State<Database>,
    user: User,
    id: &str,
) -> Result<Json<Vec<v0::DiscordAnnounceChannel>>> {
    open_to(&user).await?;
    let item = own_move(db, &user, id).await?;
    if item.state != v0::DiscordMoveState::Announcing || item.bot_left {
        return Err(wrong_state(&item));
    }
    let api = DiscordApi::from_config().await;
    let channels = discord_move_job::postable_channels(&api, &item)
        .await
        .map_err(fault_error)?;
    Ok(Json(channels))
}

/// The move ends: the bot leaves, what was read is dropped
async fn conclude(db: &Database, api: &DiscordApi, item: &mut DiscordMove) -> Result<()> {
    item.state = v0::DiscordMoveState::Done;
    item.phase = None;
    if !item.bot_left {
        match api.leave(&item.guild_id).await {
            Ok(()) => item.bot_left = true,
            // the sweeper tries again
            Err(fault) => log::warn!(
                "discord move {}: the bot could not leave: {fault:?}",
                item.id
            ),
        }
    }
    item.forget_source();
    item.save_and_publish(db).await
}

/// # Post the Announcement
///
/// The bot posts the owner's text once in the chosen Discord channel (with
/// every mention switched off), then leaves.
#[openapi(tag = "Server Information")]
#[post("/import/discord/moves/<id>/announce", data = "<data>")]
pub async fn announce(
    db: &State<Database>,
    user: User,
    id: &str,
    data: Json<v0::DataDiscordAnnounce>,
) -> Result<Json<v0::DiscordMove>> {
    open_to(&user).await?;
    let data = data.into_inner();
    data.validate()
        .map_err(|error| revolt_database::util::validation::validation_failed(&error))?;
    let text = data.text.trim();
    if text.is_empty() {
        return Err(create_error!(InvalidOperation));
    }
    let lock = crate::util::redis_lock::take(format!("discord_move:announce:{id}"), 20).await?;
    let mut item = own_move(db, &user, id).await?;
    if item.state != v0::DiscordMoveState::Announcing || item.bot_left {
        crate::util::redis_lock::release(lock).await;
        return Err(wrong_state(&item));
    }
    let api = DiscordApi::from_config().await;
    let allowed = discord_move_job::postable_channels(&api, &item)
        .await
        .map_err(fault_error);
    let allowed = match allowed {
        Ok(allowed) => allowed,
        Err(error) => {
            crate::util::redis_lock::release(lock).await;
            return Err(error);
        }
    };
    if !allowed.iter().any(|channel| channel.id == data.channel_id) {
        crate::util::redis_lock::release(lock).await;
        return Err(create_error!(DiscordCannotPost));
    }
    let posted = api.post_message(&data.channel_id, text).await;
    let result = match posted {
        Ok(()) => conclude(db, &api, &mut item)
            .await
            .map(|_| Json(item.view(false))),
        Err(Fault::Forbidden | Fault::NotFound) => Err(create_error!(DiscordCannotPost)),
        Err(fault) => Err(fault_error(fault)),
    };
    crate::util::redis_lock::release(lock).await;
    result
}

/// # Finish a Move without Announcing
///
/// "I'll post it myself": the bot leaves.
#[openapi(tag = "Server Information")]
#[post("/import/discord/moves/<id>/finish")]
pub async fn finish(db: &State<Database>, user: User, id: &str) -> Result<Json<v0::DiscordMove>> {
    open_to(&user).await?;
    let mut item = own_move(db, &user, id).await?;
    if item.state != v0::DiscordMoveState::Announcing {
        return Err(wrong_state(&item));
    }
    let api = DiscordApi::from_config().await;
    conclude(db, &api, &mut item).await?;
    Ok(Json(item.view(false)))
}

/// # Cancel a Move from Discord
///
/// Before the build: the bot leaves. During the build: the worker stops
/// after the current item and removes the half-built server.
#[openapi(tag = "Server Information")]
#[post("/import/discord/moves/<id>/cancel")]
pub async fn cancel(db: &State<Database>, user: User, id: &str) -> Result<Json<v0::DiscordMove>> {
    open_to(&user).await?;
    let mut item = own_move(db, &user, id).await?;
    match item.state {
        v0::DiscordMoveState::Building
        | v0::DiscordMoveState::Reading
        | v0::DiscordMoveState::Queued
            if discord_move_job::running(&item.id).await =>
        {
            // the worker writes the move while it runs: ask it to stop
            discord_move_job::request_cancel(&item.id).await?;
            Ok(Json(item.view(false)))
        }
        v0::DiscordMoveState::AwaitingBot
        | v0::DiscordMoveState::Queued
        | v0::DiscordMoveState::Reading
        | v0::DiscordMoveState::PreviewReady
        | v0::DiscordMoveState::Building
        | v0::DiscordMoveState::Failed => {
            let api = DiscordApi::from_config().await;
            discord_move_job::cancel_now(db, &api, &mut item).await?;
            Ok(Json(item.view(false)))
        }
        _ => Err(wrong_state(&item)),
    }
}

/// # Resume a Move from Discord
///
/// A move that failed on the way goes on from where it stopped.
#[openapi(tag = "Server Information")]
#[post("/import/discord/moves/<id>/resume")]
pub async fn resume(db: &State<Database>, user: User, id: &str) -> Result<Json<v0::DiscordMove>> {
    open_to(&user).await?;
    let mut item = own_move(db, &user, id).await?;
    let rereads = matches!(
        item.failed_in,
        Some(v0::DiscordMoveState::Queued | v0::DiscordMoveState::Reading)
    );
    let resumable = item.state == v0::DiscordMoveState::Failed
        && item.error.as_ref().is_some_and(|error| error.resumable)
        && (item.source.is_some() || rereads);
    if !resumable || item.bot_left {
        return Err(wrong_state(&item));
    }
    item.state = match item.failed_in {
        Some(v0::DiscordMoveState::Building) => v0::DiscordMoveState::Building,
        _ => v0::DiscordMoveState::Queued,
    };
    item.error = None;
    item.failed_in = None;
    item.save_and_publish(db).await?;
    discord_move_job::spawn(db.inner().clone(), item.id.clone());
    Ok(Json(item.view(false)))
}

async fn settings_view(db: &Database, server: &Server) -> Result<v0::DiscordRolesSettings> {
    let map = db
        .fetch_discord_role_map(&server.id)
        .await?
        .ok_or_else(|| create_error!(NotFound))?;
    Ok(v0::DiscordRolesSettings {
        moved: true,
        verified_owner: map.verified_owner,
        guild_name: map.guild_name.clone(),
        carry_over: map.carry_over,
        roles: map
            .roles
            .iter()
            .filter_map(|link| {
                server
                    .roles
                    .get(&link.role_id)
                    .map(|role| v0::DiscordCarryRole {
                        role: link.role_id.clone(),
                        name: role.name.clone(),
                        carry: link.carry && !link.held_back,
                        held_back: link.held_back,
                    })
            })
            .collect(),
    })
}

/// # Fetch Discord Role Carry-over
///
/// For a server moved from Discord: which roles members get when they link
/// Discord. Owner only.
#[openapi(tag = "Server Information")]
#[get("/<server>/discord_roles")]
pub async fn roles_fetch(
    db: &State<Database>,
    user: User,
    server: &str,
) -> Result<Json<v0::DiscordRolesSettings>> {
    let server = db.fetch_server(server).await?;
    if server.owner != user.id {
        return Err(create_error!(NotOwner));
    }
    Ok(Json(settings_view(db, &server).await?))
}

/// # Edit Discord Role Carry-over
///
/// Switch carry-over off or on, or single roles. A role that held control
/// of the Discord server never carries over. Owner only.
#[openapi(tag = "Server Information")]
#[patch("/<server>/discord_roles", data = "<data>")]
pub async fn roles_edit(
    db: &State<Database>,
    user: User,
    server: &str,
    data: Json<v0::DataDiscordRolesEdit>,
) -> Result<Json<v0::DiscordRolesSettings>> {
    let server = db.fetch_server(server).await?;
    if server.owner != user.id {
        return Err(create_error!(NotOwner));
    }
    let data = data.into_inner();
    let mut map = db
        .fetch_discord_role_map(&server.id)
        .await?
        .ok_or_else(|| create_error!(NotFound))?;
    for (role, carry) in &data.roles {
        let link = map
            .roles
            .iter_mut()
            .find(|link| &link.role_id == role)
            .ok_or_else(|| create_error!(InvalidOperation))?;
        if *carry && link.held_back {
            return Err(create_error!(InvalidOperation));
        }
        link.carry = *carry;
    }
    if let Some(carry_over) = data.carry_over {
        map.carry_over = carry_over;
    }
    db.save_discord_role_map(&map).await?;
    Ok(Json(settings_view(db, &server).await?))
}

/// # Fetch My Roles from Discord
///
/// For the signed-in member who linked Discord: each server moved from a
/// Discord server they are in, with the roles they bring (control roles
/// never come). Empty when Discord is not linked.
#[openapi(tag = "User Information")]
#[get("/@me/discord_roles")]
pub async fn my_carried_roles(
    db: &State<Database>,
    user: User,
) -> Result<Json<Vec<v0::DiscordCarriedServer>>> {
    if user.bot.is_some() {
        return Err(create_error!(IsBot));
    }
    let held = db.fetch_discord_member_roles_of(&user.id).await?;
    if held.is_empty() {
        return Ok(Json(vec![]));
    }
    let guilds: Vec<String> = held.iter().map(|roles| roles.guild_id.clone()).collect();
    let maps = db.fetch_discord_role_maps_by_guilds(&guilds).await?;
    let switched_on = config().await.features.discord_move.carry_over;
    let mut out = vec![];
    for map in maps.iter().take(50) {
        let Some(mine) = held.iter().find(|roles| roles.guild_id == map.guild_id) else {
            continue;
        };
        let Ok(server) = db.fetch_server(&map.server_id).await else {
            continue;
        };
        let member = db.fetch_member(&server.id, &user.id).await.ok();
        let roles = map
            .roles
            .iter()
            .filter(|link| link.carry && !link.held_back)
            .filter(|link| mine.role_ids.contains(&link.discord_role_id))
            .filter_map(|link| {
                server
                    .roles
                    .get(&link.role_id)
                    .map(|role| v0::DiscordCarriedRole {
                        id: link.role_id.clone(),
                        name: role.name.clone(),
                        given: member
                            .as_ref()
                            .is_some_and(|member| member.roles.contains(&link.role_id)),
                    })
            })
            .collect();
        out.push(v0::DiscordCarriedServer {
            server: server.id.clone(),
            server_name: server.name.clone(),
            guild_name: map.guild_name.clone(),
            carry_over: map.carry_over && switched_on,
            member: member.is_some(),
            roles,
        });
    }
    out.sort_by(|a, b| {
        a.server_name
            .to_lowercase()
            .cmp(&b.server_name.to_lowercase())
    });
    Ok(Json(out))
}

/// Member link of Discord (the `discord` connection): read who they are and
/// their roles in servers moved to Zrzur, keep only those role ids, revoke
/// the token. Gives the roles at once where they are already a member.
pub async fn member_finish(
    db: &Database,
    user: &User,
    code: &str,
    redirect: &str,
    verifier: Option<&str>,
) -> Result<LinkedAccount> {
    let api = DiscordApi::from_config().await;
    let token = api
        .exchange_code(code, redirect, verifier)
        .await
        .map_err(|fault| match fault {
            Fault::Unauthorized => create_error!(LinkedSignInFailed),
            _ => create_error!(LinkedServiceFailed),
        })?;
    let read = async {
        let me = api.me(&token.access_token).await?;
        let guilds = api.my_guilds(&token.access_token).await?;
        let ids: Vec<String> = guilds
            .iter()
            .map(|guild| guild.id.clone())
            .filter(|id| snowflake(id))
            .collect();
        let maps = db
            .fetch_discord_role_maps_by_guilds(&ids)
            .await
            .map_err(|_| Fault::Unavailable)?;
        let mut moved: Vec<String> = maps
            .iter()
            .filter(|map| map.carry_over)
            .map(|map| map.guild_id.clone())
            .collect();
        moved.sort();
        moved.dedup();
        moved.truncate(MAX_CARRY_GUILDS);
        let mut held = vec![];
        for guild in moved {
            match api.my_roles_in(&token.access_token, &guild).await {
                Ok(roles) => held.push((guild, roles)),
                // not a member any more, or Discord said no: nothing to carry
                Err(Fault::NotFound | Fault::Forbidden) => {}
                Err(fault) => return Err(fault),
            }
        }
        Ok::<_, Fault>((me, held, maps))
    }
    .await;
    api.revoke(&token.access_token).await;
    drop(token);
    let (me, held, maps) = read.map_err(|_| create_error!(LinkedServiceFailed))?;
    if !snowflake(&me.id) {
        return Err(create_error!(LinkedServiceFailed));
    }

    if let Some(other) = db.fetch_linked_account_owner("discord", &me.id).await? {
        if other != user.id {
            return Err(create_error!(LinkedAccountTaken));
        }
    }
    let now = now_ms();
    let previous = db.fetch_linked_account(&user.id, "discord").await?;
    let same = previous
        .as_ref()
        .filter(|previous| previous.external_id == me.id);
    if previous.is_some() && same.is_none() {
        // another Discord account before: its roles no longer count
        db.delete_discord_member_roles_of(&user.id).await?;
    }
    let account = LinkedAccount {
        id: LinkedAccount::key(&user.id, "discord"),
        user_id: user.id.clone(),
        service: "discord".to_string(),
        external_id: me.id.clone(),
        display_name: crate::util::oauth_link::clean_text(
            me.global_name.as_deref().unwrap_or(&me.username),
            32,
        ),
        profile_url: String::new(),
        shown: same.is_some_and(|previous| previous.shown),
        linked_at: same.map_or(now, |previous| previous.linked_at),
        refreshed_at: now,
        consent: LINKED_CONSENT_VERSION,
        ..Default::default()
    };
    db.save_linked_account(&account).await?;

    for (guild, roles) in held {
        db.save_discord_member_roles(&DiscordMemberRoles {
            id: DiscordMemberRoles::key(&user.id, &guild),
            user_id: user.id.clone(),
            guild_id: guild.clone(),
            role_ids: roles,
            read_at: Timestamp::now_utc(),
        })
        .await?;
        for map in maps.iter().filter(|map| map.guild_id == guild) {
            if let Ok(server) = db.fetch_server(&map.server_id).await {
                if let Err(error) =
                    revolt_database::util::discord_move::carry::give_now(db, &server, &user.id)
                        .await
                {
                    log::warn!("discord carry-over in {}: {error:?}", server.id);
                }
            }
        }
    }
    Ok(account)
}

/// Roles of a moved layout that never carry over, by layout key
pub fn held_keys(source: &revolt_database::util::discord_move::source::Source) -> Vec<String> {
    held_back_roles(source)
        .into_iter()
        .map(|id| format!("r{id}"))
        .collect()
}
