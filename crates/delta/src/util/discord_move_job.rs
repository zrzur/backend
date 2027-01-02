//! The worker of a move from Discord (proposal 0047): reads the Discord
//! server, then builds the Zrzur server step by step.
//!
//! One worker per move at a time (a lock in Redis). While it runs only the
//! worker writes the move; the owner's Cancel sets a flag it checks after
//! every item. Every item is done once, keyed by its Discord id
//! (`done_keys`), so a resumed build goes on where it stopped. Pictures go
//! through the file service like any upload, with a secret that is good for
//! this move's build only.

use std::time::{Duration, Instant};

use futures::future::join_all;
use iso8601_timestamp::Timestamp;
use redis_kiss::{get_connection, AsyncCommands};
use revolt_database::util::discord_move::{
    emoji_path, guild_image_path,
    map::{
        automod_rule, emoji_name, held_back_roles, movable_emoji, movable_events, movable_stickers,
        preview,
    },
    snowflake,
    source::{read, ReadError, Source},
    sticker_path, DiscordApi, Fault,
};
use revolt_database::{
    util::discord_move::map::MoveLimits, Database, DiscordMove, DiscordRoleLink, DiscordRoleMap,
    Emoji, EmojiParent, File, Member, PartialServer, Server, ServerEvent, ServerEventRoster,
    Sticker, User,
};
use revolt_models::v0::{self, DiscordMoveState as State};
use revolt_result::{create_error, Result};
use serde_json::Value;

/// How long a worker holds a move without renewing
const HOLD_SECONDS: u64 = 120;
/// Progress events at most this often
const PROGRESS_EVERY: Duration = Duration::from_secs(1);

fn run_key(id: &str) -> String {
    format!("discord_move:run:{id}")
}

fn cancel_key(id: &str) -> String {
    format!("discord_move:cancel:{id}")
}

fn now_ms() -> i64 {
    Timestamp::now_utc()
        .duration_since(Timestamp::UNIX_EPOCH)
        .whole_milliseconds() as i64
}

async fn hold(id: &str) -> bool {
    let Ok(conn) = get_connection().await else {
        return false;
    };
    let taken: Option<String> = redis_kiss::redis::cmd("SET")
        .arg(run_key(id))
        .arg(1)
        .arg("NX")
        .arg("EX")
        .arg(HOLD_SECONDS)
        .query_async(&mut conn.into_inner())
        .await
        .ok()
        .flatten();
    taken.is_some()
}

async fn renew(id: &str) {
    if let Ok(mut conn) = get_connection().await {
        let _: std::result::Result<(), _> = conn.expire(run_key(id), HOLD_SECONDS as usize).await;
    }
}

async fn let_go(id: &str) {
    if let Ok(mut conn) = get_connection().await {
        let _: std::result::Result<(), _> = conn.del(run_key(id)).await;
    }
}

/// A worker holds this move now
pub async fn running(id: &str) -> bool {
    match get_connection().await {
        Ok(mut conn) => conn.exists(run_key(id)).await.unwrap_or(false),
        Err(_) => false,
    }
}

/// Ask the worker of a move to stop
pub async fn request_cancel(id: &str) -> Result<()> {
    let mut conn = get_connection()
        .await
        .map_err(|_| create_error!(InternalError))?;
    conn.set_ex::<_, _, ()>(cancel_key(id), 1, 3600)
        .await
        .map_err(|_| create_error!(InternalError))
}

async fn cancel_asked(id: &str) -> bool {
    match get_connection().await {
        Ok(mut conn) => conn.exists(cancel_key(id)).await.unwrap_or(false),
        Err(_) => false,
    }
}

/// Start the worker of a move in the background
pub fn spawn(db: Database, id: String) {
    tokio::spawn(async move {
        if let Err(error) = run(&db, &id).await {
            log::error!("discord move {id}: {error:?}");
        }
    });
}

/// Run a move as far as it can go now
pub async fn run(db: &Database, id: &str) -> Result<()> {
    if !hold(id).await {
        return Ok(());
    }
    let outcome = work(db, id).await;
    let_go(id).await;
    outcome
}

async fn work(db: &Database, id: &str) -> Result<()> {
    let api = DiscordApi::from_config().await;
    loop {
        let mut item = db.fetch_discord_move(id).await?;
        if cancel_asked(id).await {
            cancel_now(db, &api, &mut item).await?;
            return Ok(());
        }
        match item.state {
            State::Queued | State::Reading => read_phase(db, &api, &mut item).await?,
            State::Building => build_phase(db, &api, &mut item).await?,
            _ => return Ok(()),
        }
    }
}

async fn save(db: &Database, item: &mut DiscordMove) -> Result<()> {
    item.lease_until = now_ms() + HOLD_SECONDS as i64 * 1000;
    item.save_and_publish(db).await
}

/// The source as stored with the move
pub fn source_of(item: &DiscordMove) -> Option<Source> {
    item.source
        .as_deref()
        .and_then(|text| serde_json::from_str(text).ok())
}

async fn read_phase(db: &Database, api: &DiscordApi, item: &mut DiscordMove) -> Result<()> {
    item.state = State::Reading;
    item.phase = Some("guild".to_string());
    save(db, item).await?;
    let owner = (item.role == v0::DiscordGuildRole::Owner).then_some(item.discord_user_id.as_str());
    match read(api, &item.guild_id, owner, item.manage_server).await {
        Ok(source) => {
            let limits = crate::routes::servers::discord_move::limits_for(None).await;
            match preview(&source, limits) {
                Ok(preview) => {
                    item.guild_name =
                        revolt_database::util::server_import::clean_name(&source.guild.name, 100);
                    item.source = serde_json::to_string(&source).ok();
                    item.preview = Some(preview);
                    item.state = State::PreviewReady;
                    item.phase = None;
                    item.lease_until = 0;
                    item.save_and_publish(db).await?;
                }
                Err(_) => {
                    item.fail("build_failed", false);
                    item.save_and_publish(db).await?;
                }
            }
        }
        Err(ReadError::NotOwner) => {
            item.fail("discord_forbidden", false);
            item.save_and_publish(db).await?;
        }
        Err(ReadError::Fault(fault)) => {
            let resumable = matches!(fault, Fault::Unavailable | Fault::RateLimited(_));
            item.fail(fault.code(), resumable);
            item.save_and_publish(db).await?;
        }
    }
    Ok(())
}

/// Stop a move now: a half-built server goes (it has no messages and
/// nobody else in it yet), the bot leaves
pub async fn cancel_now(db: &Database, api: &DiscordApi, item: &mut DiscordMove) -> Result<()> {
    if let Some(server_id) = item.server_id.clone() {
        let built = item
            .build
            .as_ref()
            .is_some_and(|build| build.into.is_some());
        if let Ok(server) = db.fetch_server(&server_id).await {
            if built {
                // an owner's existing server: only what the move added goes
                log::info!(
                    "discord move {}: cancelled after building into {server_id}",
                    item.id
                );
            } else {
                let channels = db
                    .fetch_channels(&server.channels)
                    .await
                    .unwrap_or_default();
                server.discard(db, &channels).await;
            }
        }
        let _ = db.delete_discord_role_map(&server_id).await;
        item.server_id = None;
    }
    if !item.bot_left && item.bot_added_at.is_some() {
        match api.leave(&item.guild_id).await {
            Ok(()) => item.bot_left = true,
            Err(fault) => log::warn!(
                "discord move {}: the bot could not leave: {fault:?}",
                item.id
            ),
        }
    }
    if item.bot_added_at.is_none() {
        item.bot_left = true;
    }
    item.state = State::Cancelled;
    item.phase = None;
    item.cancel_requested = true;
    item.lease_until = 0;
    item.forget_source();
    if let Ok(mut conn) = get_connection().await {
        let _: std::result::Result<(), _> = conn.del(cancel_key(&item.id)).await;
    }
    item.save_and_publish(db).await
}

fn multipart_body(boundary: &str, name: &str, content_type: &str, bytes: &[u8]) -> Vec<u8> {
    let mut body = format!(
        "--{boundary}\r\ncontent-disposition: form-data; name=\"file\"; filename=\"{name}\"\r\ncontent-type: {content_type}\r\n\r\n"
    )
    .into_bytes();
    body.extend_from_slice(bytes);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    body
}

/// Hand one picture to the file service, which checks it as any upload of
/// the owner's
async fn upload(
    item: &DiscordMove,
    secret: &str,
    tag: &str,
    name: &str,
    content_type: &str,
    bytes: &[u8],
) -> Result<String> {
    #[derive(serde::Deserialize)]
    struct Uploaded {
        id: String,
    }
    let hosts = revolt_config::config().await.hosts;
    // the file service as the API reaches it (inside Docker: its service
    // name), else its public address
    let base = if hosts.autumn_internal.is_empty() {
        hosts.autumn
    } else {
        hosts.autumn_internal
    };
    let boundary = ulid::Ulid::new().to_string();
    let response = reqwest::Client::new()
        .post(format!(
            "{}/discord-move/{}/{tag}",
            base.trim_end_matches('/'),
            item.id
        ))
        .header("x-move-secret", secret)
        .header(
            "content-type",
            format!("multipart/form-data; boundary={boundary}"),
        )
        .timeout(Duration::from_secs(60))
        .body(multipart_body(&boundary, name, content_type, bytes))
        .send()
        .await
        .map_err(|_| create_error!(ProxyError))?;
    if response.status().is_success() {
        let uploaded: Uploaded = response
            .json()
            .await
            .map_err(|_| create_error!(ProxyError))?;
        return Ok(uploaded.id);
    }
    Err(response
        .json::<revolt_result::Error>()
        .await
        .unwrap_or(create_error!(ProxyError)))
}

fn ext_of(content_type: &str) -> &'static str {
    match content_type {
        "image/gif" => "gif",
        "image/jpeg" => "jpg",
        "image/webp" => "webp",
        _ => "png",
    }
}

fn skipped(kind: &str, id: &str, name: &str, reason: &str) -> v0::DiscordMoveSkipped {
    v0::DiscordMoveSkipped {
        kind: kind.to_string(),
        id: id.to_string(),
        name: name.to_string(),
        reason: reason.to_string(),
    }
}

fn reason_of(fault: &Fault) -> &'static str {
    match fault {
        Fault::Refused(413) => "too_large",
        Fault::Refused(415) => "not_an_image",
        Fault::NotFound => "unavailable",
        _ => "unavailable",
    }
}

struct Builder<'a> {
    db: &'a Database,
    api: &'a DiscordApi,
    item: DiscordMove,
    source: Source,
    owner: User,
    secret: String,
    last_publish: Instant,
}

/// The owner stopped it
struct Stopped;

impl Builder<'_> {
    fn done(&self, key: &str) -> bool {
        self.item.done_keys.iter().any(|done| done == key)
    }

    fn result(&mut self) -> &mut v0::DiscordMoveResult {
        self.item.result.get_or_insert_with(Default::default)
    }

    async fn mark(&mut self, key: String) -> Result<()> {
        self.item.done_keys.push(key);
        self.item.progress.done += 1;
        renew(&self.item.id).await;
        if self.last_publish.elapsed() >= PROGRESS_EVERY {
            self.last_publish = Instant::now();
            save(self.db, &mut self.item).await?;
        } else {
            self.item.lease_until = now_ms() + HOLD_SECONDS as i64 * 1000;
            self.db.save_discord_move(&self.item).await?;
        }
        Ok(())
    }

    async fn phase(
        &mut self,
        phase: &str,
        total: usize,
    ) -> Result<std::result::Result<(), Stopped>> {
        if cancel_asked(&self.item.id).await {
            return Ok(Err(Stopped));
        }
        self.item.phase = Some(phase.to_string());
        self.item.progress = v0::DiscordMoveProgress {
            done: 0,
            total: total as u32,
        };
        self.last_publish = Instant::now();
        save(self.db, &mut self.item).await?;
        Ok(Ok(()))
    }

    async fn server(&self) -> Result<Server> {
        self.db
            .fetch_server(self.item.server_id.as_deref().unwrap_or_default())
            .await
    }

    fn build(&self) -> &v0::DataDiscordMoveBuild {
        self.item.build.as_ref().expect("a build has its choices")
    }

    fn group(&self, pick: fn(&v0::DiscordMoveChoice) -> bool) -> bool {
        self.build().groups.as_ref().is_none_or(pick)
    }

    /// The layout, all at once: complete or nothing (the template import)
    async fn structure(&mut self) -> Result<()> {
        if self.done("structure") {
            return Ok(());
        }
        let build = self.build().clone();
        let (server, keys) = match &build.into {
            Some(target) => {
                let mut server = self.db.fetch_server(target).await?;
                if server.owner != self.owner.id {
                    return Err(create_error!(NotOwner));
                }
                let starting = self.db.fetch_channels(&server.channels).await?;
                if !server.is_unbuilt(&starting) {
                    return Err(create_error!(ImportTargetNotEmpty));
                }
                let (_, keys) = server
                    .fill_from_structure_keyed(self.db, &build.structure, starting)
                    .await?;
                (server, keys)
            }
            None => {
                let claim = self.owner.claim_server_creation(self.db).await?;
                let data = v0::DataImportServer {
                    name: build.name.clone(),
                    icon: None,
                    access: None,
                    structure: build.structure.clone(),
                    into: None,
                };
                let (server, channels, keys) =
                    match Server::create_from_structure_keyed(self.db, data, &self.owner).await {
                        Ok(made) => made,
                        Err(error) => {
                            self.owner.release_server_creation(self.db, &claim).await;
                            return Err(error);
                        }
                    };
                if let Err(error) =
                    Member::create(self.db, &server, &self.owner, Some(channels.clone())).await
                {
                    server.discard(self.db, &channels).await;
                    self.owner.release_server_creation(self.db, &claim).await;
                    return Err(error);
                }
                (server, keys)
            }
        };
        self.item.server_id = Some(server.id.clone());
        self.item.role_ids = keys.roles;
        self.item.channel_ids = keys.channels;
        self.result().server = server.id.clone();
        self.mark("structure".to_string()).await
    }

    async fn look(&mut self) -> Result<()> {
        let mut server = self.server().await?;
        let mut partial = PartialServer::default();
        for (kind, key, hash) in [
            ("icons", "look:icon", self.source.guild.icon.clone()),
            ("banners", "look:banner", self.source.guild.banner.clone()),
        ] {
            if self.done(key) {
                continue;
            }
            if let Some(path) =
                hash.and_then(|hash| guild_image_path(kind, &self.source.guild.id, &hash))
            {
                let what = if kind == "icons" { "icon" } else { "banner" };
                match self.api.cdn_image(&path).await {
                    Ok((bytes, content_type)) => {
                        let name = format!("{what}.{}", ext_of(content_type));
                        match upload(&self.item, &self.secret, kind, &name, content_type, &bytes)
                            .await
                        {
                            Ok(id) => {
                                let file = if kind == "icons" {
                                    File::use_server_icon(self.db, &id, &server.id, &self.owner.id)
                                        .await
                                } else {
                                    File::use_server_banner(
                                        self.db,
                                        &id,
                                        &server.id,
                                        &self.owner.id,
                                    )
                                    .await
                                };
                                match file {
                                    Ok(file) if kind == "icons" => partial.icon = Some(file),
                                    Ok(file) => partial.banner = Some(file),
                                    Err(_) => self
                                        .result()
                                        .skipped
                                        .push(skipped(what, "", what, "refused")),
                                }
                            }
                            Err(_) => self
                                .result()
                                .skipped
                                .push(skipped(what, "", what, "refused")),
                        }
                    }
                    Err(fault) => {
                        self.result()
                            .skipped
                            .push(skipped(what, "", what, reason_of(&fault)))
                    }
                }
            }
            self.mark(key.to_string()).await?;
        }
        if partial.icon.is_some() || partial.banner.is_some() {
            server.update(self.db, partial, vec![]).await?;
        }
        Ok(())
    }

    async fn emoji(&mut self, limits: MoveLimits) -> Result<std::result::Result<(), Stopped>> {
        let server = self.server().await?;
        let skip = self.build().skip.emoji.clone();
        let wanted: Vec<_> = movable_emoji(&self.source)
            .filter(|emoji| !skip.contains(&emoji.id))
            .cloned()
            .collect();
        if let Err(stopped) = self.phase("emoji", wanted.len()).await? {
            return Ok(Err(stopped));
        }
        let mut names: Vec<String> = self
            .db
            .fetch_emoji_by_parent_id(&server.id)
            .await?
            .into_iter()
            .map(|emoji| emoji.name)
            .collect();
        let mut room = limits.emoji.saturating_sub(names.len());
        let todo: Vec<_> = wanted
            .into_iter()
            .filter(|emoji| !self.done(&format!("emoji:{}", emoji.id)))
            .collect();
        for chunk in todo.chunks(self.api.cdn_parallel) {
            if cancel_asked(&self.item.id).await {
                return Ok(Err(Stopped));
            }
            let fetched = join_all(chunk.iter().map(|emoji| async {
                match emoji_path(&emoji.id, emoji.animated) {
                    Some(path) => self.api.cdn_image(&path).await,
                    None => Err(Fault::NotFound),
                }
            }))
            .await;
            for (emoji, picture) in chunk.iter().zip(fetched) {
                let mut name = emoji_name(&emoji.name);
                if room == 0 {
                    self.result()
                        .skipped
                        .push(skipped("emoji", &emoji.id, &name, "over_limit"));
                } else {
                    match picture {
                        Ok((bytes, content_type)) => {
                            let mut n = 2;
                            let base: String = name.chars().take(29).collect();
                            while names.contains(&name) {
                                name = format!("{base}_{n}");
                                n += 1;
                            }
                            let file = format!("{name}.{}", ext_of(content_type));
                            let made = async {
                                let id = upload(
                                    &self.item,
                                    &self.secret,
                                    "emojis",
                                    &file,
                                    content_type,
                                    &bytes,
                                )
                                .await?;
                                let attachment =
                                    File::use_emoji(self.db, &id, &id, &self.owner.id).await?;
                                Emoji {
                                    id,
                                    parent: EmojiParent::Server {
                                        id: server.id.clone(),
                                    },
                                    creator_id: self.owner.id.clone(),
                                    name: name.clone(),
                                    animated: attachment.content_type == "image/gif",
                                    nsfw: false,
                                }
                                .create(self.db)
                                .await
                            }
                            .await;
                            match made {
                                Ok(()) => {
                                    names.push(name.clone());
                                    room -= 1;
                                    self.result().emoji += 1;
                                }
                                Err(_) => self
                                    .result()
                                    .skipped
                                    .push(skipped("emoji", &emoji.id, &name, "refused")),
                            }
                        }
                        Err(fault) => {
                            if let Fault::RateLimited(_) = fault {
                                // the rest later: resume picks up from here
                                return Err(create_error!(RateLimited {
                                    retry_after: 60_000,
                                    global: false
                                }));
                            }
                            self.result().skipped.push(skipped(
                                "emoji",
                                &emoji.id,
                                &name,
                                reason_of(&fault),
                            ))
                        }
                    }
                }
                self.mark(format!("emoji:{}", emoji.id)).await?;
            }
        }
        Ok(Ok(()))
    }

    async fn stickers(&mut self, limits: MoveLimits) -> Result<std::result::Result<(), Stopped>> {
        let server = self.server().await?;
        let skip = self.build().skip.stickers.clone();
        let wanted: Vec<_> = movable_stickers(&self.source)
            .filter(|sticker| !skip.contains(&sticker.id))
            .cloned()
            .collect();
        if let Err(stopped) = self.phase("stickers", wanted.len()).await? {
            return Ok(Err(stopped));
        }
        for sticker in wanted {
            let key = format!("sticker:{}", sticker.id);
            if self.done(&key) {
                continue;
            }
            if cancel_asked(&self.item.id).await {
                return Ok(Err(Stopped));
            }
            let mut name: String =
                revolt_database::util::server_import::clean_name(&sticker.name, 30);
            if name.chars().count() < 2 {
                name = format!("{name}__").chars().take(2).collect();
            }
            if self.db.count_stickers(&server.id).await? >= limits.stickers {
                self.result()
                    .skipped
                    .push(skipped("sticker", &sticker.id, &name, "over_limit"));
            } else {
                let picture = match sticker_path(&sticker.id, sticker.format_type) {
                    Some(path) => self.api.cdn_image(&path).await,
                    None => Err(Fault::NotFound),
                };
                match picture {
                    Ok((bytes, content_type)) => {
                        let file = format!("sticker.{}", ext_of(content_type));
                        let made = async {
                            let id = upload(
                                &self.item,
                                &self.secret,
                                "stickers",
                                &file,
                                content_type,
                                &bytes,
                            )
                            .await?;
                            let attachment =
                                File::use_sticker(self.db, &id, &server.id, &self.owner.id).await?;
                            let animated = attachment.content_type == "image/gif"
                                || matches!(
                                    attachment.metadata,
                                    revolt_database::Metadata::Image {
                                        animated: Some(true),
                                        ..
                                    }
                                );
                            let created = Sticker {
                                id: id.clone(),
                                server: server.id.clone(),
                                creator_id: self.owner.id.clone(),
                                name: name.clone(),
                                description: sticker
                                    .description
                                    .as_deref()
                                    .map(|text| {
                                        revolt_database::util::server_import::clean_name(text, 100)
                                    })
                                    .filter(|text| !text.is_empty()),
                                emoji: None,
                                animated,
                            }
                            .create(self.db, limits.stickers)
                            .await?;
                            if !created {
                                self.db.mark_attachment_as_deleted(&id).await?;
                                return Err(create_error!(TooManyStickers {
                                    max: limits.stickers
                                }));
                            }
                            Ok(())
                        }
                        .await;
                        match made {
                            Ok(()) => self.result().stickers += 1,
                            Err(_) => self.result().skipped.push(skipped(
                                "sticker",
                                &sticker.id,
                                &name,
                                "refused",
                            )),
                        }
                    }
                    Err(Fault::RateLimited(_)) => {
                        return Err(create_error!(RateLimited {
                            retry_after: 60_000,
                            global: false
                        }))
                    }
                    Err(fault) => self.result().skipped.push(skipped(
                        "sticker",
                        &sticker.id,
                        &name,
                        reason_of(&fault),
                    )),
                }
            }
            self.mark(key).await?;
        }
        Ok(Ok(()))
    }

    fn channel(&self, discord_id: &str) -> Option<String> {
        self.item
            .channel_ids
            .get(&format!("c{discord_id}"))
            .cloned()
    }

    fn role(&self, discord_id: &str) -> Option<String> {
        self.item.role_ids.get(&format!("r{discord_id}")).cloned()
    }

    async fn welcome(&mut self) -> Result<()> {
        if self.done("welcome") {
            return Ok(());
        }
        if let Some(rules) = self
            .source
            .guild
            .rules_channel_id
            .as_deref()
            .and_then(|id| self.channel(id))
        {
            let mut server = self.server().await?;
            server
                .update(
                    self.db,
                    PartialServer {
                        rules_channel: Some(rules),
                        ..Default::default()
                    },
                    vec![],
                )
                .await?;
        }
        self.mark("welcome".to_string()).await
    }

    async fn events(&mut self) -> Result<std::result::Result<(), Stopped>> {
        let skip = self.build().skip.events.clone();
        let now = Timestamp::now_utc();
        let wanted: Vec<_> = movable_events(&self.source)
            .filter(|event| !skip.contains(&event.id))
            .cloned()
            .collect();
        if let Err(stopped) = self.phase("events_build", wanted.len()).await? {
            return Ok(Err(stopped));
        }
        let mut server = self.server().await?;
        if !wanted.is_empty() && !server.events_enabled {
            server
                .update(
                    self.db,
                    PartialServer {
                        events_enabled: Some(true),
                        ..Default::default()
                    },
                    vec![],
                )
                .await?;
        }
        for event in wanted {
            let key = format!("event:{}", event.id);
            if self.done(&key) {
                continue;
            }
            let starts = Timestamp::parse(&event.scheduled_start_time).filter(|at| *at > now);
            let ends = event
                .scheduled_end_time
                .as_deref()
                .and_then(Timestamp::parse)
                .filter(|end| starts.is_some_and(|start| *end > start));
            let place = match (
                event.entity_type,
                event.channel_id.as_deref().and_then(|id| self.channel(id)),
            ) {
                (1 | 2, Some(channel)) => Some(v0::ServerEventPlace::Voice { channel }),
                (3, _) => event
                    .entity_metadata
                    .as_ref()
                    .and_then(|meta| meta.location.clone())
                    .map(|location| {
                        revolt_database::util::server_import::clean_name(&location, 100)
                    })
                    .filter(|location| {
                        !location.is_empty()
                            && crate::routes::servers::events::location_is_safe(location)
                    })
                    .map(|location| v0::ServerEventPlace::External { location }),
                _ => None,
            };
            let title = revolt_database::util::server_import::clean_name(&event.name, 100);
            match (starts, place) {
                (Some(starts), Some(place)) if !title.is_empty() => {
                    let created = ServerEvent::new(
                        &server.id,
                        &self.owner.id,
                        title,
                        event
                            .description
                            .as_deref()
                            .map(|text| text.chars().take(1000).collect::<String>())
                            .filter(|text| !text.trim().is_empty()),
                        starts,
                        ends,
                        place,
                        None,
                    );
                    self.db.insert_server_event(&created).await?;
                    self.db
                        .insert_server_event_roster(&ServerEventRoster::new(
                            &created.id,
                            &created.server,
                            created.capacity,
                            created.waitlist,
                        ))
                        .await?;
                    created.publish_create(self.db).await;
                    self.result().events += 1;
                }
                _ => {
                    self.result()
                        .skipped
                        .push(skipped("event", &event.id, &event.name, "refused"))
                }
            }
            self.mark(key).await?;
        }
        Ok(Ok(()))
    }

    async fn automod(&mut self) -> Result<()> {
        if self.done("automod") {
            return Ok(());
        }
        let rules: Vec<v0::AutoModRule> = self
            .source
            .automod
            .clone()
            .unwrap_or_default()
            .iter()
            .enumerate()
            .filter_map(|(index, rule)| {
                automod_rule(rule, index, |id| self.channel(id), |id| self.role(id))
            })
            .take(10)
            .collect();
        if !rules.is_empty() {
            let mut server = self.server().await?;
            let mut kept = server.automod.clone().unwrap_or_default();
            for rule in rules {
                if kept.len() < 10 && !kept.iter().any(|existing| existing.id == rule.id) {
                    kept.push(rule);
                }
            }
            if revolt_database::util::automod::validate_rules(&server, &kept).is_ok() {
                let count = kept.len() as u32;
                server
                    .update(
                        self.db,
                        PartialServer {
                            automod: Some(kept),
                            ..Default::default()
                        },
                        vec![],
                    )
                    .await?;
                self.result().automod_rules = count;
            } else {
                self.result()
                    .skipped
                    .push(skipped("automod", "", "AutoMod", "refused"));
            }
        }
        self.mark("automod".to_string()).await
    }

    /// The role map kept for carry-over, and the server's "moved from"
    async fn finish_map(&mut self) -> Result<()> {
        if self.done("carry_over") {
            return Ok(());
        }
        let build = self.build().clone();
        let held = held_back_roles(&self.source);
        let mut roles = vec![];
        for (key, role_id) in &self.item.role_ids {
            let Some(discord_id) = key.strip_prefix('r').filter(|id| snowflake(id)) else {
                continue;
            };
            let held_back = held.contains(discord_id);
            roles.push(DiscordRoleLink {
                discord_role_id: discord_id.to_string(),
                role_id: role_id.clone(),
                carry: !held_back && !build.no_carry.contains(key),
                held_back,
            });
        }
        roles.sort_by(|a, b| a.role_id.cmp(&b.role_id));
        let mut server = self.server().await?;
        let verified_owner = self.item.role == v0::DiscordGuildRole::Owner;
        self.db
            .save_discord_role_map(&DiscordRoleMap {
                server_id: server.id.clone(),
                guild_id: self.item.guild_id.clone(),
                guild_name: self.item.guild_name.clone(),
                verified_owner,
                carry_over: build.carry_over,
                roles,
                moved_at: Timestamp::now_utc(),
            })
            .await?;
        server
            .update(
                self.db,
                PartialServer {
                    moved_from: Some(v0::ServerMovedFrom {
                        service: "discord".to_string(),
                        verified_owner,
                        at: Timestamp::now_utc(),
                    }),
                    ..Default::default()
                },
                vec![],
            )
            .await?;
        self.mark("carry_over".to_string()).await
    }
}

async fn build_phase(db: &Database, api: &DiscordApi, item: &mut DiscordMove) -> Result<()> {
    let Some(source) = source_of(item) else {
        item.fail("expired", false);
        return item.save_and_publish(db).await;
    };
    if item.build.is_none() {
        item.fail("internal", false);
        return item.save_and_publish(db).await;
    }
    let owner = db.fetch_user(&item.owner_id).await?;
    let secret = nanoid::nanoid!(48);
    item.upload_secret = Some(revolt_database::hash_token(&secret));
    save(db, item).await?;

    let mut builder = Builder {
        db,
        api,
        item: item.clone(),
        source,
        owner,
        secret,
        last_publish: Instant::now(),
    };
    let outcome = build_steps(&mut builder).await;
    *item = builder.item;
    match outcome {
        Ok(Ok(())) => {
            item.state = State::Announcing;
            item.phase = None;
            item.upload_secret = None;
            item.lease_until = 0;
            item.progress = Default::default();
            item.save_and_publish(db).await
        }
        Ok(Err(Stopped)) => cancel_now(db, api, item).await,
        Err(error) => {
            log::warn!("discord move {}: build stopped: {error:?}", item.id);
            let (code, resumable, resets_at) = failure_of(&error.error_type);
            // what was built stays: a resume goes on from `done_keys`
            item.fail(code, resumable);
            if let Some(error) = item.error.as_mut() {
                error.resets_at = resets_at;
            }
            item.upload_secret = None;
            item.save_and_publish(db).await
        }
    }
}

async fn build_steps(builder: &mut Builder<'_>) -> Result<std::result::Result<(), Stopped>> {
    if let Err(stopped) = builder.phase("structure", 1).await? {
        return Ok(Err(stopped));
    }
    builder.structure().await?;
    let server = builder.server().await?;
    let limits = crate::routes::servers::discord_move::limits_for(Some(&server)).await;

    if builder.group(|groups| groups.look) {
        if let Err(stopped) = builder.phase("look", 2).await? {
            return Ok(Err(stopped));
        }
        builder.look().await?;
    }
    if builder.group(|groups| groups.emoji) {
        if let Err(stopped) = builder.emoji(limits).await? {
            return Ok(Err(stopped));
        }
    }
    if builder.group(|groups| groups.stickers) {
        if let Err(stopped) = builder.stickers(limits).await? {
            return Ok(Err(stopped));
        }
    }
    if builder.group(|groups| groups.welcome) {
        if let Err(stopped) = builder.phase("rules", 1).await? {
            return Ok(Err(stopped));
        }
        builder.welcome().await?;
    }
    if builder.group(|groups| groups.events) {
        if let Err(stopped) = builder.events().await? {
            return Ok(Err(stopped));
        }
    }
    if builder.group(|groups| groups.safety) {
        if let Err(stopped) = builder.phase("automod_build", 1).await? {
            return Ok(Err(stopped));
        }
        builder.automod().await?;
    }
    if let Err(stopped) = builder.phase("carry_over", 1).await? {
        return Ok(Err(stopped));
    }
    builder.finish_map().await?;
    Ok(Ok(()))
}

/// Discord bits the bot needs to post
const VIEW: u64 = 1 << 10;
const SEND: u64 = 1 << 11;

/// The bot's permissions in each channel, worked out as Discord does:
/// @everyone, then its roles, then the channel's overwrites
pub async fn postable_channels(
    api: &DiscordApi,
    item: &DiscordMove,
) -> std::result::Result<Vec<v0::DiscordAnnounceChannel>, Fault> {
    let me = api.bot_get("/users/@me").await?;
    let bot_id = me
        .get("id")
        .and_then(Value::as_str)
        .filter(|id| snowflake(id))
        .ok_or(Fault::Unavailable)?
        .to_string();
    let guild = api.bot_get(&format!("/guilds/{}", item.guild_id)).await?;
    let member = api
        .bot_get(&format!("/guilds/{}/members/{bot_id}", item.guild_id))
        .await?;
    let channels = api
        .bot_get(&format!("/guilds/{}/channels", item.guild_id))
        .await?;
    Ok(postable(
        &item.guild_id,
        &bot_id,
        &guild,
        &member,
        &channels,
    ))
}

fn bits(value: Option<&Value>) -> u64 {
    match value {
        Some(Value::String(text)) => text.parse::<u128>().map(|n| n as u64).unwrap_or(0),
        Some(Value::Number(number)) => number.as_u64().unwrap_or(0),
        _ => 0,
    }
}

/// Channels (text, announcement) where these permissions let the bot view
/// and send
pub fn postable(
    guild_id: &str,
    bot_id: &str,
    guild: &Value,
    member: &Value,
    channels: &Value,
) -> Vec<v0::DiscordAnnounceChannel> {
    let empty = vec![];
    let roles = guild
        .get("roles")
        .and_then(Value::as_array)
        .unwrap_or(&empty);
    let mine: Vec<&str> = member
        .get("roles")
        .and_then(Value::as_array)
        .map(|roles| roles.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let mut base = 0u64;
    for role in roles {
        let id = role.get("id").and_then(Value::as_str).unwrap_or("");
        if id == guild_id || mine.contains(&id) {
            base |= bits(role.get("permissions"));
        }
    }
    let admin = base & (1 << 3) != 0;
    let list = channels.as_array().unwrap_or(&empty);
    let category = |id: Option<&str>| {
        list.iter()
            .find(|channel| channel.get("id").and_then(Value::as_str) == id && id.is_some())
            .and_then(|channel| channel.get("name").and_then(Value::as_str))
            .map(str::to_string)
    };
    let mut out = vec![];
    for channel in list {
        let kind = channel.get("type").and_then(Value::as_u64).unwrap_or(99);
        if !matches!(kind, 0 | 5) {
            continue;
        }
        let Some(id) = channel
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| snowflake(id))
        else {
            continue;
        };
        let mut allowed = base;
        if !admin {
            let overwrites = channel
                .get("permission_overwrites")
                .and_then(Value::as_array)
                .unwrap_or(&empty);
            let of = |target: &str| {
                overwrites
                    .iter()
                    .find(|o| o.get("id").and_then(Value::as_str) == Some(target))
            };
            if let Some(everyone) = of(guild_id) {
                allowed &= !bits(everyone.get("deny"));
                allowed |= bits(everyone.get("allow"));
            }
            let (mut deny, mut allow) = (0, 0);
            for role in &mine {
                if let Some(overwrite) = of(role) {
                    deny |= bits(overwrite.get("deny"));
                    allow |= bits(overwrite.get("allow"));
                }
            }
            allowed = (allowed & !deny) | allow;
            if let Some(own) = of(bot_id) {
                allowed &= !bits(own.get("deny"));
                allowed |= bits(own.get("allow"));
            }
        }
        if admin || (allowed & VIEW != 0 && allowed & SEND != 0) {
            out.push(v0::DiscordAnnounceChannel {
                id: id.to_string(),
                name: revolt_database::util::server_import::clean_name(
                    channel.get("name").and_then(Value::as_str).unwrap_or(""),
                    100,
                ),
                kind: if kind == 5 { "announcement" } else { "text" }.to_string(),
                category: category(channel.get("parent_id").and_then(Value::as_str)),
            });
        }
    }
    out
}

/// How a build error is told to the owner: its code, whether resume may
/// carry on, and when a server may be made again
pub fn failure_of(error: &revolt_result::ErrorType) -> (&'static str, bool, Option<i64>) {
    use revolt_result::ErrorType;
    match error {
        ErrorType::RateLimited { .. } => ("rate_limited", true, None),
        // the daily or weekly pace of new servers: resume works once it resets
        ErrorType::TooManyServerCreations { resets_at, .. } => {
            ("server_creation_limit", true, *resets_at)
        }
        ErrorType::TooManyServers { .. }
        | ErrorType::TooManyOwnedServers { .. }
        | ErrorType::CantCreateServers => ("server_limit", false, None),
        ErrorType::ImportTargetNotEmpty | ErrorType::NotOwner => ("build_failed", false, None),
        _ => ("build_failed", true, None),
    }
}
