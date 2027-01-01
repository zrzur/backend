//! "Move your server from Discord" (proposal 0047): the calls to Discord.
//!
//! REST only: the bot never opens a gateway connection, so it needs no
//! intent at all. Every address is built here from the configured bases and
//! ids that are checked to be Discord ids, so nobody can make this server
//! call an address of their choosing. Discord's rate limits are kept: a cap
//! for the whole instance per second, the per-route buckets Discord names in
//! its headers, and the wait a 429 asks for (a long wait fails instead).
//!
//! Tokens: a person's Discord token is used inside one request and revoked
//! at Discord right after; nothing here stores one. The bot token stays in
//! the configuration.

pub mod carry;
pub mod map;
#[cfg(any(test, feature = "test-utils"))]
pub mod mock;
pub mod source;
pub mod sweep;

#[cfg(test)]
mod tests;

use std::{
    collections::HashMap,
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

use redis_kiss::{get_connection, AsyncCommands};
use serde::Deserialize;
use serde_json::Value;

/// User-Agent Discord asks bots to send
pub const USER_AGENT: &str = "DiscordBot (https://zrzur.com, 1.0) Zrzur-Move";
/// Longest wait a 429 may ask for before the call fails instead
pub const MAX_WAIT: Duration = Duration::from_secs(30);
/// Largest JSON answer read from Discord
const MAX_JSON_BYTES: usize = 8_000_000;
/// Attempts of one call (429 and 5xx are tried again)
const ATTEMPTS: usize = 4;

/// Bot permissions for the announcement: View Channels, Send Messages,
/// Embed Links
pub const BOT_PERMISSIONS: u64 = (1 << 10) | (1 << 11) | (1 << 14);
/// Manage Server, only when the owner asks for AutoMod and welcome screen
pub const MANAGE_GUILD: u64 = 1 << 5;
/// Administrator
pub const ADMINISTRATOR: u64 = 1 << 3;

/// What went wrong with a call to Discord
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fault {
    /// No answer, a broken answer, or a fault on Discord's side
    Unavailable,
    /// 401: the token is not (or no longer) valid
    Unauthorized,
    /// 403: not allowed (the bot lacks a permission, or was removed)
    Forbidden,
    /// 404
    NotFound,
    /// Discord asked to wait longer than we do (milliseconds)
    RateLimited(u64),
    /// Another refusal (400…)
    Refused(u16),
}

impl Fault {
    /// The error code a move shows for it
    pub fn code(&self) -> &'static str {
        match self {
            Fault::Unavailable | Fault::Refused(_) => "discord_unavailable",
            Fault::Unauthorized | Fault::Forbidden => "discord_forbidden",
            Fault::NotFound => "bot_removed",
            Fault::RateLimited(_) => "rate_limited",
        }
    }
}

/// A Discord id: 1 to 20 digits
pub fn snowflake(id: &str) -> bool {
    (1..=20).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_digit())
}

/// A picture hash Discord gives (`a_` prefix for animated ones)
pub fn image_hash(hash: &str) -> bool {
    (1..=40).contains(&hash.len())
        && hash
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// Public address of a guild's icon
pub fn guild_icon_url(guild_id: &str, hash: &str) -> String {
    let ext = if hash.starts_with("a_") { "gif" } else { "png" };
    format!("https://cdn.discordapp.com/icons/{guild_id}/{hash}.{ext}?size=128")
}

/// The calls to Discord, with the settings of this instance
#[derive(Clone)]
pub struct DiscordApi {
    pub api_base: String,
    pub auth_base: String,
    pub cdn_base: String,
    pub client_id: String,
    client_secret: String,
    bot_token: String,
    pub per_second: u32,
    pub cdn_parallel: usize,
    pub max_image_bytes: usize,
}

impl std::fmt::Debug for DiscordApi {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DiscordApi")
            .field("api_base", &self.api_base)
            .finish()
    }
}

/// What Discord answers when a code is swapped for a token
#[derive(Deserialize, Debug, Clone)]
pub struct TokenAnswer {
    pub access_token: String,
    #[serde(default)]
    pub scope: String,
    /// The guild the bot was added to (bot authorisation only)
    #[serde(default)]
    pub guild: Option<GuildRef>,
}

#[derive(Deserialize, Debug, Clone)]
pub struct GuildRef {
    pub id: String,
}

/// The person on Discord
#[derive(Deserialize, Debug, Clone)]
pub struct DiscordUser {
    pub id: String,
    pub username: String,
    #[serde(default)]
    pub global_name: Option<String>,
}

/// One guild of `/users/@me/guilds`
#[derive(Deserialize, Debug, Clone)]
pub struct PartialGuild {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub icon: Option<String>,
    #[serde(default)]
    pub owner: bool,
    /// Permissions of the person there, as a string
    #[serde(default)]
    pub permissions: Option<String>,
}

impl PartialGuild {
    /// The person is the owner or holds Administrator
    pub fn role(&self) -> Option<revolt_models::v0::DiscordGuildRole> {
        if self.owner {
            return Some(revolt_models::v0::DiscordGuildRole::Owner);
        }
        let bits: u64 = self
            .permissions
            .as_deref()
            .and_then(|bits| bits.parse::<u128>().ok())
            .map(|bits| bits as u64)
            .unwrap_or(0);
        (bits & ADMINISTRATOR != 0).then_some(revolt_models::v0::DiscordGuildRole::Admin)
    }
}

enum Auth<'a> {
    Bot,
    Bearer(&'a str),
    Basic,
}

/// Until when a route (or everything) must wait, in this process
fn blocked() -> &'static Mutex<HashMap<String, Instant>> {
    static BLOCKED: OnceLock<Mutex<HashMap<String, Instant>>> = OnceLock::new();
    BLOCKED.get_or_init(|| Mutex::new(HashMap::new()))
}

const GLOBAL: &str = "*";

/// A route as Discord counts it: the path with ids other than the guild or
/// channel right after `guilds/` or `channels/` replaced
pub fn route_key(method: &str, path: &str) -> String {
    let mut out = String::from(method);
    out.push(' ');
    let mut previous = "";
    for part in path.split('?').next().unwrap_or("").split('/') {
        if part.is_empty() {
            continue;
        }
        out.push('/');
        if snowflake(part) && !matches!(previous, "guilds" | "channels" | "webhooks") {
            out.push_str("{id}");
        } else {
            out.push_str(part);
        }
        previous = part;
    }
    out
}

fn wait_left(key: &str) -> Option<Duration> {
    let now = Instant::now();
    let map = blocked().lock().ok()?;
    [key, GLOBAL]
        .iter()
        .filter_map(|key| map.get(*key))
        .filter(|until| **until > now)
        .max()
        .map(|until| *until - now)
}

fn block(key: &str, wait: Duration) {
    if let Ok(mut map) = blocked().lock() {
        let until = Instant::now() + wait;
        let entry = map.entry(key.to_string()).or_insert(until);
        if *entry < until {
            *entry = until;
        }
    }
}

/// Clears what this process knows about Discord's buckets (tests)
pub fn forget_rate_limits() {
    if let Ok(mut map) = blocked().lock() {
        map.clear();
    }
}

/// One slot of the instance's per-second cap, counted in Redis so that
/// every API process shares it. Without Redis the process counts alone.
async fn global_slot(per_second: u32) {
    if per_second == 0 {
        return;
    }
    loop {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default();
        let second = now.as_secs();
        let count: Option<i64> = match get_connection().await {
            Ok(mut redis) => {
                let key = format!("discord_move:calls:{second}");
                let count: Option<i64> = redis.incr(&key, 1).await.ok();
                if count == Some(1) {
                    let _: std::result::Result<(), _> = redis.expire(&key, 3).await;
                }
                count
            }
            Err(_) => None,
        };
        match count {
            Some(count) if count > per_second as i64 => {
                let rest = 1000 - now.subsec_millis() as u64;
                tokio::time::sleep(Duration::from_millis(rest + 5)).await;
            }
            _ => return,
        }
    }
}

fn header_f64(response: &reqwest::Response, name: &str) -> Option<f64> {
    response
        .headers()
        .get(name)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<f64>().ok())
}

async fn read_limited(mut response: reqwest::Response, max: usize) -> Result<Vec<u8>, Fault> {
    if response
        .content_length()
        .is_some_and(|length| length > max as u64)
    {
        return Err(Fault::Unavailable);
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| Fault::Unavailable)? {
        if body.len() + chunk.len() > max {
            return Err(Fault::Unavailable);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

fn client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(15))
            .connect_timeout(Duration::from_secs(5))
            .user_agent(USER_AGENT)
            .build()
            .expect("reqwest Client")
    })
}

/// Picture types taken from the CDN, by their first bytes
pub fn image_type(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("image/jpeg")
    } else if bytes.len() > 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

impl DiscordApi {
    /// The instance's Discord application
    pub async fn from_config() -> DiscordApi {
        let config = revolt_config::config().await;
        DiscordApi::new(&config.discord, &config.features.discord_move)
    }

    pub fn new(
        discord: &revolt_config::Discord,
        features: &revolt_config::FeaturesDiscordMove,
    ) -> DiscordApi {
        DiscordApi {
            api_base: discord.api_base.trim_end_matches('/').to_string(),
            auth_base: discord.auth_base.trim_end_matches('/').to_string(),
            cdn_base: discord.cdn_base.trim_end_matches('/').to_string(),
            client_id: discord.client_id.clone(),
            client_secret: discord.client_secret.clone(),
            bot_token: discord.bot_token.clone(),
            per_second: features.global_per_second,
            cdn_parallel: features.cdn_parallel.clamp(1, 8),
            max_image_bytes: features.max_image_bytes.max(1),
        }
    }

    async fn call(
        &self,
        method: reqwest::Method,
        path: &str,
        auth: Auth<'_>,
        json: Option<&Value>,
        form: Option<&[(&str, &str)]>,
    ) -> Result<Value, Fault> {
        let key = route_key(method.as_str(), path);
        for attempt in 0..ATTEMPTS {
            if let Some(wait) = wait_left(&key) {
                if wait > MAX_WAIT {
                    return Err(Fault::RateLimited(wait.as_millis() as u64));
                }
                tokio::time::sleep(wait).await;
            }
            global_slot(self.per_second).await;

            let mut request = client().request(method.clone(), format!("{}{path}", self.api_base));
            request = match &auth {
                Auth::Bot => request.header("authorization", format!("Bot {}", self.bot_token)),
                Auth::Bearer(token) => request.bearer_auth(token),
                Auth::Basic => request.basic_auth(&self.client_id, Some(&self.client_secret)),
            };
            if let Some(json) = json {
                request = request.json(json);
            }
            if let Some(form) = form {
                request = request.form(form);
            }
            let Ok(response) = request.send().await else {
                if attempt + 1 < ATTEMPTS {
                    tokio::time::sleep(Duration::from_millis(500)).await;
                    continue;
                }
                return Err(Fault::Unavailable);
            };

            let status = response.status().as_u16();
            // the route's bucket: when it is used up, wait for its reset
            if header_f64(&response, "x-ratelimit-remaining") == Some(0.0) {
                if let Some(after) = header_f64(&response, "x-ratelimit-reset-after") {
                    block(&key, Duration::from_secs_f64(after.clamp(0.0, 3600.0)));
                }
            }
            if status == 429 {
                let global = response
                    .headers()
                    .get("x-ratelimit-global")
                    .is_some_and(|value| value == "true");
                let header_wait = header_f64(&response, "retry-after");
                let body: Value = read_limited(response, 64_000)
                    .await
                    .ok()
                    .and_then(|body| serde_json::from_slice(&body).ok())
                    .unwrap_or(Value::Null);
                let wait = body
                    .get("retry_after")
                    .and_then(Value::as_f64)
                    .or(header_wait)
                    .unwrap_or(1.0)
                    .clamp(0.0, 86_400.0);
                let wait = Duration::from_secs_f64(wait);
                let global = global || body.get("global").and_then(Value::as_bool) == Some(true);
                block(if global { GLOBAL } else { &key }, wait);
                if wait > MAX_WAIT || attempt + 1 == ATTEMPTS {
                    log::warn!(
                        "discord move: rate limited on {key} for {} ms",
                        wait.as_millis()
                    );
                    return Err(Fault::RateLimited(wait.as_millis() as u64));
                }
                tokio::time::sleep(wait).await;
                continue;
            }
            match status {
                200..=299 => {}
                401 => return Err(Fault::Unauthorized),
                403 => return Err(Fault::Forbidden),
                404 => return Err(Fault::NotFound),
                500..=599 if attempt + 1 < ATTEMPTS => {
                    tokio::time::sleep(Duration::from_millis(500 * (attempt as u64 + 1))).await;
                    continue;
                }
                500..=599 => return Err(Fault::Unavailable),
                other => return Err(Fault::Refused(other)),
            }
            if status == 204 {
                return Ok(Value::Null);
            }
            let body = read_limited(response, MAX_JSON_BYTES).await?;
            if body.is_empty() {
                return Ok(Value::Null);
            }
            return serde_json::from_slice(&body).map_err(|_| Fault::Unavailable);
        }
        Err(Fault::Unavailable)
    }

    /// GET as the bot
    pub async fn bot_get(&self, path: &str) -> Result<Value, Fault> {
        self.call(reqwest::Method::GET, path, Auth::Bot, None, None)
            .await
    }

    /// POST JSON as the bot
    pub async fn bot_post(&self, path: &str, body: &Value) -> Result<Value, Fault> {
        self.call(reqwest::Method::POST, path, Auth::Bot, Some(body), None)
            .await
    }

    /// GET with a person's token
    pub async fn user_get(&self, token: &str, path: &str) -> Result<Value, Fault> {
        self.call(reqwest::Method::GET, path, Auth::Bearer(token), None, None)
            .await
    }

    /// Swap an OAuth code for a token
    pub async fn exchange_code(
        &self,
        code: &str,
        redirect_uri: &str,
        verifier: Option<&str>,
    ) -> Result<TokenAnswer, Fault> {
        let mut form = vec![
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", redirect_uri),
        ];
        if let Some(verifier) = verifier {
            form.push(("code_verifier", verifier));
        }
        let answer = self
            .call(
                reqwest::Method::POST,
                "/oauth2/token",
                Auth::Basic,
                None,
                Some(&form),
            )
            .await
            .map_err(|fault| match fault {
                // a used, wrong or old code
                Fault::Refused(_) | Fault::Unauthorized => Fault::Unauthorized,
                other => other,
            })?;
        serde_json::from_value(answer).map_err(|_| Fault::Unavailable)
    }

    /// Revoke a person's token at Discord (best effort)
    pub async fn revoke(&self, token: &str) {
        let form = [("token", token), ("token_type_hint", "access_token")];
        if let Err(fault) = self
            .call(
                reqwest::Method::POST,
                "/oauth2/token/revoke",
                Auth::Basic,
                None,
                Some(&form),
            )
            .await
        {
            log::warn!("discord move: a token could not be revoked: {fault:?}");
        }
    }

    /// Who the token belongs to
    pub async fn me(&self, token: &str) -> Result<DiscordUser, Fault> {
        serde_json::from_value(self.user_get(token, "/users/@me").await?)
            .map_err(|_| Fault::Unavailable)
    }

    /// The person's guilds (at most 200, the first page)
    pub async fn my_guilds(&self, token: &str) -> Result<Vec<PartialGuild>, Fault> {
        serde_json::from_value(self.user_get(token, "/users/@me/guilds?limit=200").await?)
            .map_err(|_| Fault::Unavailable)
    }

    /// The person's roles in one guild (`guilds.members.read`)
    pub async fn my_roles_in(&self, token: &str, guild_id: &str) -> Result<Vec<String>, Fault> {
        if !snowflake(guild_id) {
            return Err(Fault::NotFound);
        }
        let member = self
            .user_get(token, &format!("/users/@me/guilds/{guild_id}/member"))
            .await?;
        Ok(member
            .get("roles")
            .and_then(Value::as_array)
            .map(|roles| {
                roles
                    .iter()
                    .filter_map(Value::as_str)
                    .filter(|id| snowflake(id))
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default())
    }

    /// The bot leaves a guild. A guild it is no longer in counts as left.
    pub async fn leave(&self, guild_id: &str) -> Result<(), Fault> {
        if !snowflake(guild_id) {
            return Ok(());
        }
        match self
            .call(
                reqwest::Method::DELETE,
                &format!("/users/@me/guilds/{guild_id}"),
                Auth::Bot,
                None,
                None,
            )
            .await
        {
            Ok(_) | Err(Fault::NotFound) | Err(Fault::Unauthorized) => Ok(()),
            // Discord answers 400 "unknown guild" in some cases
            Err(Fault::Refused(400)) => Ok(()),
            Err(fault) => Err(fault),
        }
    }

    /// One message from the bot, with every mention switched off
    pub async fn post_message(&self, channel_id: &str, text: &str) -> Result<(), Fault> {
        if !snowflake(channel_id) {
            return Err(Fault::NotFound);
        }
        self.bot_post(
            &format!("/channels/{channel_id}/messages"),
            &serde_json::json!({
                "content": text,
                "allowed_mentions": { "parse": [] },
            }),
        )
        .await
        .map(|_| ())
    }

    /// A picture from Discord's CDN at a path this module built: checked
    /// for size and type. `(bytes, content type)`.
    pub async fn cdn_image(&self, path: &str) -> Result<(Vec<u8>, &'static str), Fault> {
        global_slot(self.per_second).await;
        let response = client()
            .get(format!("{}{path}", self.cdn_base))
            .send()
            .await
            .map_err(|_| Fault::Unavailable)?;
        match response.status().as_u16() {
            200 => {}
            404 => return Err(Fault::NotFound),
            429 => return Err(Fault::RateLimited(1000)),
            _ => return Err(Fault::Unavailable),
        }
        let declared = response
            .headers()
            .get("content-type")
            .and_then(|value| value.to_str().ok())
            .unwrap_or("")
            .to_ascii_lowercase();
        if !declared.starts_with("image/") {
            return Err(Fault::Refused(415));
        }
        let bytes = read_limited(response, self.max_image_bytes)
            .await
            .map_err(|_| Fault::Refused(413))?;
        let kind = image_type(&bytes).ok_or(Fault::Refused(415))?;
        Ok((bytes, kind))
    }
}

/// CDN path of an emoji
pub fn emoji_path(id: &str, animated: bool) -> Option<String> {
    snowflake(id).then(|| {
        if animated {
            format!("/emojis/{id}.gif")
        } else {
            format!("/emojis/{id}.png")
        }
    })
}

/// CDN path of a sticker (PNG, APNG, GIF; Lottie stickers have none)
pub fn sticker_path(id: &str, format_type: u8) -> Option<String> {
    let ext = match format_type {
        1 | 2 => "png",
        4 => "gif",
        _ => return None,
    };
    snowflake(id).then(|| format!("/stickers/{id}.{ext}"))
}

/// CDN path of a guild icon or banner (`icons` or `banners`)
pub fn guild_image_path(kind: &str, guild_id: &str, hash: &str) -> Option<String> {
    if !matches!(kind, "icons" | "banners") || !snowflake(guild_id) || !image_hash(hash) {
        return None;
    }
    let ext = if hash.starts_with("a_") { "gif" } else { "png" };
    Some(format!("/{kind}/{guild_id}/{hash}.{ext}?size=1024"))
}
