//! Following announcement channels: what is published in one is copied to the
//! channels that follow it, in other servers.
//!
//! Publishing, editing and deleting only write a job; crond works the jobs off
//! in batches (`run_follow_job`), so nobody waits for thousands of copies. A
//! job says how far it got and is taken for a while only: after a crash
//! another run goes on from there. A copy names its original
//! (`Message::followed_from`), unique per channel, so doing a batch twice
//! makes no second copy.
//!
//! Whether a channel may be followed is asked again before every batch, not
//! only when something about it changes: whatever way it stopped being a
//! public announcement channel, nothing more leaves it.

use iso8601_timestamp::Timestamp;
use revolt_config::config;
use revolt_models::v0::{self, MessageFlags, MessageWebhook};
use revolt_permissions::ChannelPermission;
use revolt_result::{create_error, ErrorType, Result};
use ulid::Ulid;

use crate::{
    events::client::EventV1, now_ms,
    util::{automod, link_safety},
    Channel, Database, File, FileUsedFor, FileUsedForType, Message, PartialMessage, Server, User,
};

/// The bit of [`MessageFlags::Published`]
pub const PUBLISHED: u32 = 1 << MessageFlags::Published as u32;

/// Targets of one batch
const BATCH: i64 = 50;
/// How long a batch may take before another worker takes the job over (ms)
const LEASE: i64 = 120_000;
/// Tries at one target before it is passed over
const TRIES: u32 = 6;
/// An edit waits this long (ms), so several in a row are one job
const EDIT_DELAY: i64 = 2_000;

auto_derived!(
    /// A channel following an announcement channel of another server
    pub struct ChannelFollow {
        /// Id; the author of every copy made for it
        #[serde(rename = "_id")]
        pub id: String,
        /// The announcement channel
        pub origin: String,
        /// Its server
        pub origin_server: String,
        /// The channel the copies arrive in
        pub channel: String,
        /// Its server
        pub server: String,
        /// Who set it up
        pub creator_id: String,
    }

    /// What a job does with the copies of a message
    pub enum ChannelFollowWork {
        Copy,
        Edit,
        Delete,
    }

    /// Work on the copies of one published message
    pub struct ChannelFollowJob {
        /// `<work>:<message>`: at most one of each kind per message
        #[serde(rename = "_id")]
        pub id: String,
        pub work: ChannelFollowWork,
        /// The published message
        pub message: String,
        /// Its channel
        pub origin: String,
        /// How far it got: a follow's id (copying), else a channel's
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub after: Option<String>,
        /// When it is next to be worked on (ms)
        pub due_at: i64,
        /// Failed tries at the target after `after`
        #[serde(default)]
        pub tries: u32,
        /// Who works on it now
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub token: Option<String>,
    }
);

impl ChannelFollowWork {
    fn id(&self, message: &str) -> String {
        let work = match self {
            ChannelFollowWork::Copy => "copy",
            ChannelFollowWork::Edit => "edit",
            ChannelFollowWork::Delete => "delete",
        };
        format!("{work}:{message}")
    }
}

/// How a batch ended
enum Batch {
    /// Nothing is left
    Done,
    /// More targets come after this one
    More(String),
    /// Stopped at a target that failed; `after` is the last one that did not
    Failed {
        after: Option<String>,
        at: String,
        error: revolt_result::Error,
    },
}

impl Channel {
    /// Whether other servers may follow this channel: an announcement channel
    /// everyone in its server can see. One that only some can see is not
    /// there to be copied outside.
    pub fn can_be_followed(&self, server: &Server) -> bool {
        const VIEW: i64 = ChannelPermission::ViewChannel as i64;
        let Channel::TextChannel {
            announcement: true,
            voice: None,
            parent: None,
            forum: None,
            ticket: None,
            ..
        } = self
        else {
            return false;
        };
        let allowed = self
            .effective_overrides(Some(server))
            .and_then(|(default, _)| default)
            .map_or(server.default_permissions, |default| {
                (server.default_permissions | default.a) & !default.d
            });
        allowed & VIEW != 0
    }

    /// Whether copies can arrive here: an ordinary text channel
    pub fn can_follow(&self) -> bool {
        matches!(
            self,
            Channel::TextChannel {
                voice: None,
                parent: None,
                forum: None,
                ticket: None,
                ..
            }
        )
    }
}

/// Mature announcements only go where everyone has said they are an adult
pub fn maturity_allows(
    origin: &Channel,
    origin_server: &Server,
    channel: &Channel,
    server: &Server,
) -> bool {
    !(origin.is_nsfw() || origin_server.nsfw) || channel.is_nsfw() || server.nsfw
}

impl Message {
    /// Whether this message was copied to the followers of its channel
    pub fn is_published(&self) -> bool {
        self.flags.unwrap_or_default() & PUBLISHED != 0
    }

    /// Whether there is something in it that can be copied: words, files or
    /// embeds of its own. Polls, stickers, game invites and forwarded or
    /// followed copies stay where they are.
    pub fn can_be_published(&self) -> bool {
        self.system.is_none()
            && self.e2ee.is_none()
            && self.poll.is_none()
            && self.game_invite.is_none()
            && self.sticker.is_none()
            && self.forwarded.is_none()
            && self.followed_from.is_none()
            && (self.content.as_ref().is_some_and(|text| !text.trim().is_empty())
                || self.attachments.as_ref().is_some_and(|files| !files.is_empty())
                || self.embeds.as_ref().is_some_and(|embeds| !embeds.is_empty()))
    }

    /// Everything a reader sees in it, for AutoMod and the link check
    fn published_texts(&self) -> Vec<String> {
        let mut texts: Vec<String> = self.content.iter().cloned().collect();
        for embed in self.embeds.iter().flatten() {
            if let v0::Embed::Text(text) = embed {
                texts.extend(
                    [&text.title, &text.description, &text.url]
                        .into_iter()
                        .flatten()
                        .cloned(),
                );
                for field in text.fields.iter().flatten() {
                    texts.push(field.name.clone());
                    texts.push(field.value.clone());
                }
                texts.extend(text.author.iter().map(|author| author.name.clone()));
                texts.extend(text.footer.iter().map(|footer| footer.text.clone()));
            }
        }
        texts
    }

    /// Publish this message: mark it and queue its copies. The caller checked
    /// who asks and how often.
    pub async fn publish(&mut self, db: &Database) -> Result<()> {
        // no known scam site gets out of its server
        link_safety::check_links(self.published_texts()).await?;
        // the job first: if this stops half way, the copies are made all the
        // same and publishing again finds the same job
        db.queue_follow_job(&ChannelFollowJob::new(
            ChannelFollowWork::Copy,
            &self.id,
            &self.channel,
            now_ms(),
        ))
        .await?;
        self.update(
            db,
            PartialMessage {
                flags: Some(self.flags.unwrap_or_default() | PUBLISHED),
                ..Default::default()
            },
            vec![],
        )
        .await
    }
}

impl ChannelFollowJob {
    fn new(work: ChannelFollowWork, message: &str, origin: &str, due_at: i64) -> Self {
        ChannelFollowJob {
            id: work.id(message),
            work,
            message: message.to_string(),
            origin: origin.to_string(),
            after: None,
            due_at,
            tries: 0,
            token: None,
        }
    }
}

/// A published message changed: its copies follow
pub async fn published_message_edited(db: &Database, message: &Message) -> Result<()> {
    db.queue_follow_job(&ChannelFollowJob::new(
        ChannelFollowWork::Edit,
        &message.id,
        &message.channel,
        now_ms() + EDIT_DELAY,
    ))
    .await
}

/// Published messages are about to be deleted: so are their copies
pub async fn published_messages_deleted<'a>(
    db: &Database,
    messages: impl IntoIterator<Item = &'a String>,
) -> Result<()> {
    for message in messages {
        db.queue_follow_job(&ChannelFollowJob::new(
            ChannelFollowWork::Delete,
            message,
            "",
            now_ms(),
        ))
        .await?;
    }
    Ok(())
}

/// Work off one batch of the job that waits longest. Returns whether there
/// was one. A job goes to the end of the line after each batch, so a channel
/// with many followers holds nobody up, and a target that keeps failing is
/// tried again later and in the end passed over.
pub async fn run_follow_job(db: &Database, now: i64) -> Result<bool> {
    let token = Ulid::new().to_string();
    let Some(mut job) = db.claim_follow_job(now, now + LEASE, &token).await? else {
        return Ok(false);
    };

    // edits and deletions reach every copy only once all are made
    if job.work != ChannelFollowWork::Copy
        && db
            .follow_job_exists(&ChannelFollowWork::Copy.id(&job.message))
            .await?
    {
        job.due_at = now + 3_000;
        job.token = None;
        db.return_follow_job(&token, &job).await?;
        return Ok(true);
    }

    let batch = match job.work {
        ChannelFollowWork::Copy => copy_batch(db, &job).await,
        ChannelFollowWork::Edit => edit_batch(db, &job).await,
        ChannelFollowWork::Delete => delete_batch(db, &job).await,
    };
    job.token = None;
    match batch {
        Ok(Batch::Done) => return db.finish_follow_job(&job.id, &token).await.map(|_| true),
        Ok(Batch::More(after)) => {
            job.after = Some(after);
            job.tries = 0;
            job.due_at = now_ms();
        }
        Ok(Batch::Failed { after, at, error }) => {
            if after != job.after {
                job.after = after;
                job.tries = 0;
            }
            job.tries += 1;
            log::warn!("{} failed at {at}, try {}: {error:?}", job.id, job.tries);
            if job.tries >= TRIES {
                revolt_config::capture_error(&error);
                job.after = Some(at);
                job.tries = 0;
                job.due_at = now_ms();
            } else {
                job.due_at = now_ms() + 10_000 * i64::from(job.tries);
            }
        }
        // the database does not answer: the whole batch again, later
        Err(error) => {
            log::warn!("{} failed: {error:?}", job.id);
            job.due_at = now_ms() + 30_000;
        }
    }
    db.return_follow_job(&token, &job).await?;
    Ok(true)
}

/// `None` for something that is gone; other errors stay errors
fn found<T>(result: Result<T>) -> Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error) if matches!(error.error_type, ErrorType::NotFound) => Ok(None),
        Err(error) => Err(error),
    }
}

/// The channel a message was published in and its server, while it can still
/// be followed. If not, nobody follows it any more.
async fn origin_of(db: &Database, job: &ChannelFollowJob) -> Result<Option<(Channel, Server)>> {
    if let Some(origin) = found(db.fetch_channel(&job.origin).await)? {
        if let Some(server) = origin.server() {
            if let Some(server) = found(db.fetch_server(server).await)? {
                if origin.can_be_followed(&server) {
                    return Ok(Some((origin, server)));
                }
            }
        }
    }
    db.delete_channel_followers(&job.origin).await?;
    Ok(None)
}

async fn copy_batch(db: &Database, job: &ChannelFollowJob) -> Result<Batch> {
    let Some(mut message) = found(db.fetch_message(&job.message).await)? else {
        // deleted while it was being published: whatever was copied goes
        published_messages_deleted(db, [&job.message]).await?;
        return Ok(Batch::Done);
    };
    if !message.is_published() {
        // publishing stopped half way, before the mark was set
        let flags = Some(message.flags.unwrap_or_default() | PUBLISHED);
        message
            .update(db, PartialMessage { flags, ..Default::default() }, vec![])
            .await?;
    }
    let Some((origin, server)) = origin_of(db, job).await? else {
        return Ok(Batch::Done);
    };
    let follows = db
        .fetch_channel_followers(&job.origin, job.after.as_deref(), BATCH)
        .await?;
    if follows.is_empty() {
        return Ok(Batch::Done);
    }
    let channels: Vec<String> = follows.iter().map(|follow| follow.channel.clone()).collect();
    let served = db.channels_with_copy(&message.id, &channels).await?;
    let sender = MessageWebhook {
        name: sender_name(db, &server).await,
        avatar: sender_avatar(db, &server).await,
    };

    let mut after = job.after.clone();
    for follow in &follows {
        if !served.contains(&follow.channel) {
            if let Err(error) = copy_to(db, &message, &origin, &server, &sender, follow).await {
                return Ok(Batch::Failed {
                    after,
                    at: follow.id.clone(),
                    error,
                });
            }
        }
        after = Some(follow.id.clone());
    }
    match after {
        Some(after) if follows.len() as i64 == BATCH => Ok(Batch::More(after)),
        _ => {
            // deleted by somebody who had read it before it was published
            if found(db.fetch_message(&message.id).await)?.is_none() {
                published_messages_deleted(db, [&message.id]).await?;
            }
            Ok(Batch::Done)
        }
    }
}

/// The name the copies carry: the server's. One that could pass for the
/// platform, the team or a verified bot is replaced (as for webhooks), unless
/// it is an official server.
async fn sender_name(db: &Database, server: &Server) -> String {
    let official = server.flags.unwrap_or_default() & 1 != 0;
    if official || crate::assert_webhook_name(db, &server.name).await.is_ok() {
        server.name.clone()
    } else {
        "Announcements".to_string()
    }
}

/// The server's icon as a picture a message's sender can have: one more
/// record of the same stored file, made once per icon. Without it the copies
/// go out without a picture.
async fn sender_avatar(db: &Database, server: &Server) -> Option<String> {
    let icon = server.icon.as_ref()?;
    let icon = db.fetch_attachment("icons", &icon.id).await.ok()?;
    let hash = icon.hash.as_deref()?;
    if !icon.can_share() {
        return None;
    }
    let known = db
        .fetch_file_family(hash, icon.root_id())
        .await
        .ok()?
        .into_iter()
        .find(|file| file.tag == "avatars" && file.can_share());
    if let Some(known) = known {
        return Some(known.id);
    }
    File::copy_for(
        db,
        &icon,
        "avatars",
        FileUsedFor {
            object_type: FileUsedForType::WebhookAvatar,
            id: server.id.clone(),
        },
    )
    .await
    .ok()
    .map(|file| file.id)
}

/// Whether the person who set up a follow may still have it: not banned from
/// the followed server, and an account that is neither closed nor suspended.
/// Their follows end when that happens; this holds for one that slipped by.
async fn creator_in_standing(db: &Database, follow: &ChannelFollow) -> Result<bool> {
    if found(db.fetch_ban(&follow.origin_server, &follow.creator_id).await)?.is_some() {
        return Ok(false);
    }
    Ok(found(db.fetch_user(&follow.creator_id).await)?
        .is_some_and(|user| user.flags.unwrap_or_default() & User::HELD == 0))
}

/// Put one copy into one channel. `Ok` also when it does not belong there
/// (any more).
async fn copy_to(
    db: &Database,
    message: &Message,
    origin: &Channel,
    origin_server: &Server,
    sender: &MessageWebhook,
    follow: &ChannelFollow,
) -> Result<()> {
    let Some(channel) = found(db.fetch_channel(&follow.channel).await)? else {
        db.delete_channel_follow(&follow.id).await?;
        return Ok(());
    };
    let Some(server) = found(db.fetch_server(&follow.server).await)? else {
        db.delete_channel_follow(&follow.id).await?;
        return Ok(());
    };
    if !channel.can_follow() || !creator_in_standing(db, follow).await? {
        db.delete_channel_follow(&follow.id).await?;
        return Ok(());
    }
    if !maturity_allows(origin, origin_server, &channel, &server)
        || !passes_automod(db, &server, follow, message).await?
    {
        return Ok(());
    }

    let id = Ulid::new().to_string();
    let mut files = Files::new(&id);
    let result = async {
        let copy = Message {
            id: id.clone(),
            channel: follow.channel.clone(),
            author: follow.id.clone(),
            webhook: Some(sender.clone()),
            content: message.content.clone(),
            attachments: files.attachments(db, message).await?,
            embeds: files.embeds(db, message).await?,
            edited: message.edited,
            // where it came from, for the link back
            forwarded: Some(v0::MessageForward {
                channel: Some(origin.id().to_string()),
                server: Some(origin_server.id.clone()),
                message: message.id.clone(),
                sent_at: sent_at(&message.id),
                note: None,
            }),
            followed_from: Some(message.id.clone()),
            // nobody is mentioned from outside: no mentions, no role and no
            // mass mention, whatever the text says
            mentions: None,
            role_mentions: None,
            flags: None,
            ..Default::default()
        };
        if copy.content.as_deref().is_none_or(|text| text.trim().is_empty())
            && copy.attachments.is_none()
            && copy.embeds.is_none()
        {
            return Ok(false); // its files are gone, nothing is left to show
        }
        // files are records of their own by now; a copy made at the same
        // moment by another worker makes this fail (one per channel)
        db.insert_message(&copy).await?;
        crate::events::client::told(
            EventV1::Message(copy.into_model(None, None)).p(follow.channel.clone()),
        )
        .await;
        db.update_last_messsage_id(&follow.channel, Some(&id)).await?;
        Ok(true)
    }
    .await;

    match result {
        Ok(true) => Ok(()),
        Ok(false) => files.discard(db).await,
        Err(error) => {
            if db.fetch_message(&id).await.is_ok() {
                return Ok(()); // it is there; only what follows failed
            }
            files.discard(db).await?;
            let served = db
                .channels_with_copy(&message.id, std::slice::from_ref(&follow.channel))
                .await?;
            if served.is_empty() {
                Err(error)
            } else {
                Ok(())
            }
        }
    }
}

/// The rules of the server it goes to hold for what comes from outside
async fn passes_automod(
    db: &Database,
    server: &Server,
    follow: &ChannelFollow,
    message: &Message,
) -> Result<bool> {
    match automod::check_webhook_message(
        db,
        server,
        &follow.channel,
        &follow.id,
        &follow.creator_id,
        &message.published_texts().join("\n"),
        // (not counted as repeating itself)
        automod::Check::Edit,
    )
    .await
    {
        Ok(()) => Ok(true),
        Err(error) if matches!(error.error_type, ErrorType::AutoModBlocked { .. }) => Ok(false),
        Err(error) => Err(error),
    }
}

async fn edit_batch(db: &Database, job: &ChannelFollowJob) -> Result<Batch> {
    let Some(message) = found(db.fetch_message(&job.message).await)? else {
        return Ok(Batch::Done);
    };
    // a channel that went private tells the outside nothing new
    let Some((origin, server)) = origin_of(db, job).await? else {
        return Ok(Batch::Done);
    };
    let copies = db
        .fetch_followed_copies(&job.message, job.after.as_deref(), BATCH)
        .await?;
    let mut after = job.after.clone();
    for mut copy in copies.iter().cloned() {
        let channel = copy.channel.clone();
        if let Err(error) = edit_copy(db, &message, &origin, &server, &mut copy).await {
            return Ok(Batch::Failed {
                after,
                at: channel,
                error,
            });
        }
        after = Some(channel);
    }
    Ok(match after {
        Some(after) if copies.len() as i64 == BATCH => Batch::More(after),
        _ => Batch::Done,
    })
}

async fn edit_copy(
    db: &Database,
    message: &Message,
    origin: &Channel,
    origin_server: &Server,
    copy: &mut Message,
) -> Result<()> {
    let Some(channel) = found(db.fetch_channel(&copy.channel).await)? else {
        return Ok(());
    };
    let Some(server) = channel.server() else {
        return Ok(());
    };
    let Some(server) = found(db.fetch_server(server).await)? else {
        return Ok(());
    };
    // unfollowed since: the copies there stay as they are, like any message
    let Some(follow) = db
        .fetch_channel_follows(&copy.channel)
        .await?
        .into_iter()
        .find(|follow| follow.origin == message.channel)
    else {
        return Ok(());
    };
    if !creator_in_standing(db, &follow).await? {
        db.delete_channel_follow(&follow.id).await?;
        return Ok(());
    }
    // an edit the channel would not have let in (either side became mature or
    // stopped being so, or AutoMod) takes the copy away, rather than leaving
    // words standing that the original no longer says
    if !maturity_allows(origin, origin_server, &channel, &server)
        || !passes_automod(db, &server, &follow, message).await?
    {
        return copy.delete(db).await;
    }
    let mut files = Files::new(&copy.id);
    let embeds = files.embeds(db, message).await?;
    let result = copy
        .update(
            db,
            PartialMessage {
                content: Some(message.content.clone().unwrap_or_default()),
                embeds: Some(embeds.unwrap_or_default()),
                edited: message.edited,
                ..Default::default()
            },
            vec![],
        )
        .await;
    if result.is_err() {
        files.discard(db).await?;
    }
    result
}

async fn delete_batch(db: &Database, job: &ChannelFollowJob) -> Result<Batch> {
    let copies = db
        .fetch_followed_copies(&job.message, job.after.as_deref(), BATCH)
        .await?;
    let mut after = job.after.clone();
    for copy in &copies {
        if let Err(error) = copy.delete(db).await {
            return Ok(Batch::Failed {
                after,
                at: copy.channel.clone(),
                error,
            });
        }
        after = Some(copy.channel.clone());
    }
    Ok(match after {
        Some(after) if copies.len() as i64 == BATCH => Batch::More(after),
        _ => Batch::Done,
    })
}

/// The files of one copy: records of its own for the same stored files, so
/// deleting the copy leaves the original alone, and deleting (or reporting)
/// the original reaches the copy
struct Files {
    message: String,
    made: Vec<String>,
}

impl Files {
    fn new(message: &str) -> Self {
        Files {
            message: message.to_string(),
            made: vec![],
        }
    }

    /// `None` for a file that is gone, reported or can't be shared
    async fn copy(&mut self, db: &Database, id: &str) -> Result<Option<File>> {
        let Some(file) = found(db.fetch_attachment("attachments", id).await)? else {
            return Ok(None);
        };
        if !file.can_share() {
            return Ok(None);
        }
        let copy = File::copy_for(
            db,
            &file,
            "attachments",
            FileUsedFor {
                object_type: FileUsedForType::Message,
                id: self.message.clone(),
            },
        )
        .await?;
        self.made.push(copy.id.clone());
        Ok(Some(copy))
    }

    async fn attachments(&mut self, db: &Database, message: &Message) -> Result<Option<Vec<File>>> {
        let mut files = vec![];
        for file in message.attachments.iter().flatten() {
            files.extend(self.copy(db, &file.id).await?);
        }
        Ok(Some(files).filter(|files| !files.is_empty()))
    }

    async fn embeds(
        &mut self,
        db: &Database,
        message: &Message,
    ) -> Result<Option<Vec<v0::Embed>>> {
        let mut embeds = vec![];
        for embed in message.embeds.iter().flatten() {
            let mut embed = embed.clone();
            if let v0::Embed::Text(text) = &mut embed {
                for file in [&mut text.media, &mut text.thumbnail] {
                    if let Some(shown) = file.take() {
                        *file = self.copy(db, &shown.id).await?.map(Into::into);
                    }
                }
            }
            embeds.push(embed);
        }
        Ok(Some(embeds).filter(|embeds| !embeds.is_empty()))
    }

    /// The copy was not made after all
    async fn discard(self, db: &Database) -> Result<()> {
        if self.made.is_empty() {
            return Ok(());
        }
        db.mark_attachments_as_deleted(&self.made).await
    }
}

/// When a message was sent, read from its id
fn sent_at(id: &str) -> Timestamp {
    Ulid::from_string(id)
        .ok()
        .and_then(|ulid| {
            Timestamp::UNIX_EPOCH.checked_add(iso8601_timestamp::Duration::milliseconds(
                ulid.timestamp_ms() as i64,
            ))
        })
        .unwrap_or_else(Timestamp::now_utc)
}

impl ChannelFollow {
    /// Set up a follow. The caller checked that the person sees `origin` and
    /// may manage webhooks in `channel`. Says whether it is new.
    pub async fn create(
        db: &Database,
        origin: &Channel,
        channel: &Channel,
        creator: &str,
    ) -> Result<(ChannelFollow, bool)> {
        let (Some(origin_server), Some(server)) = (origin.server(), channel.server()) else {
            return Err(create_error!(InvalidOperation));
        };
        if origin_server == server || !channel.can_follow() {
            return Err(create_error!(InvalidOperation));
        }
        let origin_server = db.fetch_server(origin_server).await?;
        let server = db.fetch_server(server).await?;
        if !origin.can_be_followed(&origin_server)
            || !maturity_allows(origin, &origin_server, channel, &server)
        {
            return Err(create_error!(InvalidOperation));
        }

        let limits = config().await.features.channel_follows;
        let full = |field: &str, max: usize| {
            revolt_result::failed_validation(vec![revolt_result::ValidationProblem::count(
                field, max,
            )])
        };
        let follows = db.fetch_channel_follows(channel.id()).await?;
        if let Some(known) = follows.iter().find(|known| known.origin == origin.id()) {
            return Ok((known.clone(), false));
        }
        if follows.len() >= limits.max_follows {
            return Err(full("follows", limits.max_follows));
        }
        if db.count_channel_followers(origin.id()).await? >= limits.max_followers as u64 {
            return Err(full("followers", limits.max_followers));
        }

        let follow = ChannelFollow {
            id: Ulid::new().to_string(),
            origin: origin.id().to_string(),
            origin_server: origin_server.id,
            channel: channel.id().to_string(),
            server: server.id,
            creator_id: creator.to_string(),
        };
        if !db.insert_channel_follow(&follow).await? {
            // asked twice at once: the one there is
            return db
                .fetch_channel_follows(channel.id())
                .await?
                .into_iter()
                .find(|known| known.origin == follow.origin)
                .map(|known| (known, false))
                .ok_or_else(|| create_error!(NotFound));
        }
        Ok((follow, true))
    }

    /// As shown to whoever manages the channel it arrives in. `None` when the
    /// followed channel is gone or can't be followed any more: its name is
    /// nobody's business then.
    pub async fn into_view(self, db: &Database) -> Result<Option<v0::ChannelFollow>> {
        let Some(origin) = found(db.fetch_channel(&self.origin).await)? else {
            return Ok(None);
        };
        let Some(server) = found(db.fetch_server(&self.origin_server).await)? else {
            return Ok(None);
        };
        if !origin.can_be_followed(&server) {
            return Ok(None);
        }
        let Channel::TextChannel { name, .. } = origin else {
            return Ok(None);
        };
        Ok(Some(v0::ChannelFollow {
            id: self.id,
            origin: self.origin,
            origin_server: self.origin_server,
            origin_name: name,
            origin_server_name: server.name,
            origin_server_icon: server.icon.map(Into::into),
            channel: self.channel,
            creator_id: self.creator_id,
        }))
    }
}
