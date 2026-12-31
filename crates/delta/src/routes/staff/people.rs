//! A person in the admin panel, beyond the user page: their servers and
//! bots page by page, what they wrote and uploaded (a reading needs
//! `platform.messages.read` or the Owner role, a reason, and leaves a
//! record; direct messages and groups only for an Owner), their billing, a
//! bulk removal of their messages (Owner only) and a new username after an
//! identity check.

use std::collections::BTreeSet;

use revolt_database::{
    AuditOutcome, Channel, Database, File, Message, PartialUser, Server, StaffPermission, User,
    record_platform_audit,
};
use revolt_models::v0;
use revolt_result::{Result, create_error};
use rocket::{State, serde::json::Json};
use serde::{Deserialize, Serialize};

use super::form::{may, Form};
use super::StaffContext;
use super::account_support::{protect_owner, require_recover};
use super::audited::audited;
use super::paging::{
    Page, id_cursor, ms, open_reading, page_limit, page_of, refuse_private, ulid_ms, valid_id,
};
use super::platform::{channel_summary, rename_plan, rename_summary};
use super::reason;

// ---- servers and bots ----

/// A server a person owns or is in
#[derive(Serialize)]
pub struct PersonServerRow {
    pub id: String,
    pub name: String,
    pub icon: Option<File>,
    /// When they joined (milliseconds), for a membership
    pub joined_at: Option<i64>,
    /// They own it
    pub owner: bool,
    /// 1 official, 2 verified, 4 partner
    pub flags: i32,
}

/// # The servers a person owns or is in
///
/// `kind` is `owned` (by server id) or `joined` (by server id, their own
/// servers included); `after` is the last server id seen.
#[get("/users/<id>/servers?<kind>&<after>&<limit>")]
pub async fn servers(
    db: &State<Database>,
    staff: StaffContext,
    id: &str,
    kind: Option<&str>,
    after: Option<&str>,
    limit: Option<usize>,
) -> Result<Json<Page<PersonServerRow>>> {
    staff.require(db, StaffPermission::UsersRead).await?;
    let id = valid_id("user", id)?;
    let after = id_cursor("after", after)?;
    let limit = page_limit(limit);
    let user = db.fetch_user(id).await?;
    let row = |server: &Server, joined_at: Option<i64>| PersonServerRow {
        id: server.id.clone(),
        name: server.name.clone(),
        icon: server.icon.clone(),
        joined_at,
        owner: server.owner == user.id,
        flags: server.flags.unwrap_or_default(),
    };
    match kind.unwrap_or("joined") {
        "owned" => {
            let found = db.staff_owned_servers_page(&user.id, after, limit + 1).await?;
            let (found, next) = page_of(found, limit, |s| s.id.clone());
            Ok(Json(Page {
                items: found.iter().map(|s| row(s, None)).collect(),
                next,
            }))
        }
        "joined" => {
            let memberships = db.staff_memberships_page(&user.id, after, limit + 1).await?;
            let (memberships, next) = page_of(memberships, limit, |m| m.id.server.clone());
            let ids: Vec<String> = memberships.iter().map(|m| m.id.server.clone()).collect();
            let found = if ids.is_empty() {
                vec![]
            } else {
                db.fetch_servers(&ids).await?
            };
            Ok(Json(Page {
                items: memberships
                    .iter()
                    .filter_map(|m| {
                        let server = found.iter().find(|s| s.id == m.id.server)?;
                        Some(row(server, Some(ms(m.joined_at))))
                    })
                    .collect(),
                next,
            }))
        }
        _ => Err(create_error!(FailedValidation {
            error: "kind is owned or joined".to_string()
        })),
    }
}

/// A bot a person owns
#[derive(Serialize)]
pub struct PersonBotRow {
    pub id: String,
    pub username: Option<String>,
    pub discriminator: Option<String>,
    pub display_name: Option<String>,
    pub avatar: Option<File>,
    pub public: bool,
    pub discoverable: bool,
    /// Servers it is in
    pub servers: u64,
}

/// # The bots a person owns
///
/// By id; `after` is the last bot id seen. Never a token.
#[get("/users/<id>/bots?<after>&<limit>")]
pub async fn bots(
    db: &State<Database>,
    staff: StaffContext,
    id: &str,
    after: Option<&str>,
    limit: Option<usize>,
) -> Result<Json<Page<PersonBotRow>>> {
    staff.require(db, StaffPermission::UsersRead).await?;
    let id = valid_id("user", id)?;
    let after = id_cursor("after", after)?;
    let limit = page_limit(limit);
    let user = db.fetch_user(id).await?;
    let found = db.staff_bots_page(&user.id, after, limit + 1).await?;
    let (found, next) = page_of(found, limit, |b| b.id.clone());
    let ids: Vec<String> = found.iter().map(|b| b.id.clone()).collect();
    let users = db.fetch_users(&ids).await?;
    let counts = db.staff_server_counts(&ids).await?;
    Ok(Json(Page {
        items: found
            .into_iter()
            .map(|bot| {
                let u = users.iter().find(|u| u.id == bot.id);
                PersonBotRow {
                    username: u.map(|u| u.username.clone()),
                    discriminator: u.map(|u| u.discriminator.clone()),
                    display_name: u.and_then(|u| u.display_name.clone()),
                    avatar: u.and_then(|u| u.avatar.clone()),
                    public: bot.public,
                    discoverable: bot.discoverable,
                    servers: counts.get(&bot.id).copied().unwrap_or(0),
                    id: bot.id,
                }
            })
            .collect(),
        next,
    }))
}

// ---- what they wrote ----

/// The server a message's channel belongs to
#[derive(Serialize, Clone)]
pub struct ServerRef {
    pub id: String,
    pub name: String,
}

/// The channel of a message
#[derive(Serialize, Clone)]
pub struct ChannelRef {
    pub id: String,
    pub name: Option<String>,
    /// `Text`, `Voice`, ... for a server channel; `DirectMessage`, `Group`
    /// or `SavedMessages` otherwise
    pub kind: String,
    pub server: Option<ServerRef>,
}

/// Who wrote a message
#[derive(Serialize, Clone)]
pub struct AuthorRef {
    pub id: String,
    pub username: Option<String>,
    pub display_name: Option<String>,
    pub avatar: Option<File>,
}

/// One message as the panel shows it
#[derive(Serialize)]
pub struct MessageRow {
    pub id: String,
    pub channel: ChannelRef,
    pub author: AuthorRef,
    pub content: Option<String>,
    pub attachments: Vec<File>,
    /// When it was last edited (milliseconds)
    pub edited: Option<i64>,
    pub created_at: Option<i64>,
}

/// Is this a channel of a server (not a direct message, group or notes)
fn in_server(channel: &Channel) -> bool {
    matches!(channel, Channel::TextChannel { .. })
}

fn channel_ref(channel: &Channel, servers: &[Server]) -> ChannelRef {
    match channel {
        Channel::TextChannel { id, name, server, .. } => ChannelRef {
            id: id.clone(),
            name: Some(name.clone()),
            kind: channel_summary(channel)
                .map(|c| c.kind.to_string())
                .unwrap_or_else(|| "Text".to_string()),
            server: servers.iter().find(|s| &s.id == server).map(|s| ServerRef {
                id: s.id.clone(),
                name: s.name.clone(),
            }),
        },
        Channel::Group { id, name, .. } => ChannelRef {
            id: id.clone(),
            name: Some(name.clone()),
            kind: "Group".to_string(),
            server: None,
        },
        Channel::DirectMessage { id, .. } => ChannelRef {
            id: id.clone(),
            name: None,
            kind: "DirectMessage".to_string(),
            server: None,
        },
        Channel::SavedMessages { id, .. } => ChannelRef {
            id: id.clone(),
            name: None,
            kind: "SavedMessages".to_string(),
            server: None,
        },
    }
}

/// Rows for messages: their channels, servers and authors in one query
/// each; messages outside servers are left out unless `private` (Owner)
pub(super) async fn message_rows(db: &Database, messages: Vec<Message>, private: bool) -> Result<Vec<MessageRow>> {
    let channel_ids: Vec<String> = messages
        .iter()
        .map(|m| m.channel.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let channels = if channel_ids.is_empty() {
        vec![]
    } else {
        db.fetch_channels(&channel_ids).await?
    };
    let server_ids: Vec<String> = channels
        .iter()
        .filter_map(|c| c.server().map(str::to_string))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let servers = if server_ids.is_empty() {
        vec![]
    } else {
        db.fetch_servers(&server_ids).await?
    };
    let author_ids: Vec<String> = messages
        .iter()
        .map(|m| m.author.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let authors: Vec<User> = db.fetch_users(&author_ids).await.unwrap_or_default();
    Ok(messages
        .into_iter()
        .filter_map(|message| {
            let channel = channels.iter().find(|c| c.id() == message.channel)?;
            if !private && !in_server(channel) {
                return None;
            }
            let author = authors.iter().find(|u| u.id == message.author);
            Some(MessageRow {
                channel: channel_ref(channel, &servers),
                author: AuthorRef {
                    id: message.author.clone(),
                    username: author.map(|u| u.username.clone()),
                    display_name: author.and_then(|u| u.display_name.clone()),
                    avatar: author.and_then(|u| u.avatar.clone()),
                },
                created_at: ulid_ms(&message.id),
                content: message.content,
                attachments: message.attachments.unwrap_or_default(),
                edited: message.edited.map(ms),
                id: message.id,
            })
        })
        .collect())
}

/// # What a person wrote
///
/// Newest first; `next` goes into `before` for the following page.
/// `platform.messages.read` or the Owner role, and a `reason` (recorded as
/// `staff.messages.read`). Direct messages and groups only for an Owner.
#[allow(clippy::too_many_arguments)]
#[get("/users/<id>/messages?<before>&<after>&<limit>&<channel>&<reason>")]
pub async fn messages(
    db: &State<Database>,
    staff: StaffContext,
    id: &str,
    before: Option<&str>,
    after: Option<&str>,
    limit: Option<usize>,
    channel: Option<&str>,
    reason: Option<&str>,
) -> Result<Json<Page<MessageRow>>> {
    let id = valid_id("user", id)?;
    let before = id_cursor("before", before)?;
    let after = id_cursor("after", after)?;
    let channel = id_cursor("channel", channel)?;
    let limit = page_limit(limit);
    let summary = match channel {
        Some(channel) => format!("messages of the person in channel {channel}"),
        None => "messages of the person".to_string(),
    };
    let owner = open_reading(db, &staff, reason, "user", id, summary).await?;
    let user = db.fetch_user(id).await?;
    if let Some(channel) = channel {
        let found = db.fetch_channel(channel).await?;
        if !owner && !in_server(&found) {
            return Err(refuse_private(db, &staff, channel).await);
        }
    }
    let found = db
        .staff_messages_by_author(&user.id, channel, before, after, limit + 1)
        .await?;
    let (found, next) = page_of(found, limit, |m| m.id.clone());
    Ok(Json(Page {
        items: message_rows(db, found, owner).await?,
        next,
    }))
}

/// One upload as the panel shows it
#[derive(Serialize)]
pub struct FileRow {
    pub id: String,
    pub tag: String,
    pub filename: String,
    pub content_type: String,
    pub size: isize,
    /// What uses it (a message, a server icon, ...)
    pub used_for: Option<serde_json::Value>,
    pub deleted: bool,
    pub reported: bool,
    pub created_at: Option<i64>,
}

/// # What a person uploaded
///
/// Newest first; `after` is the `next` of the page before (older uploads
/// follow). The gate and record of [`messages`].
#[get("/users/<id>/files?<after>&<limit>&<reason>")]
pub async fn files(
    db: &State<Database>,
    staff: StaffContext,
    id: &str,
    after: Option<&str>,
    limit: Option<usize>,
    reason: Option<&str>,
) -> Result<Json<Page<FileRow>>> {
    let id = valid_id("user", id)?;
    let after = id_cursor("after", after)?;
    let limit = page_limit(limit);
    let owner =
        open_reading(db, &staff, reason, "user", id, "uploads of the person".to_string()).await?;
    let user = db.fetch_user(id).await?;
    let found = db.staff_files_by_uploader(&user.id, after, limit + 1).await?;
    let (found, next) = page_of(found, limit, |f| f.id.clone());
    // as for messages: files of direct messages and groups only for an Owner
    let found = if owner { found } else { server_files_only(db, found).await? };
    Ok(Json(Page {
        items: found
            .into_iter()
            .map(|file| FileRow {
                created_at: ulid_ms(&file.id),
                used_for: file.used_for.as_ref().and_then(|u| serde_json::to_value(u).ok()),
                deleted: file.deleted == Some(true),
                reported: file.reported == Some(true),
                id: file.id,
                tag: file.tag,
                filename: file.filename,
                content_type: file.content_type,
                size: file.size,
            })
            .collect(),
        next,
    }))
}

/// Uploads a staff member who is not an Owner may see: files of messages in
/// server channels, and files not used by a message. Files of direct
/// messages and groups, and attachments not (yet) in any message, whose
/// place cannot be told, are left out.
async fn server_files_only(db: &Database, files: Vec<File>) -> Result<Vec<File>> {
    use revolt_database::FileUsedForType;
    let message_ids: Vec<String> = files
        .iter()
        .filter_map(|f| f.used_for.as_ref())
        .filter(|u| matches!(u.object_type, FileUsedForType::Message))
        .map(|u| u.id.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let messages = if message_ids.is_empty() {
        vec![]
    } else {
        db.fetch_messages_by_id(&message_ids).await?
    };
    let channel_ids: Vec<String> = messages
        .iter()
        .map(|m| m.channel.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let channels = if channel_ids.is_empty() {
        vec![]
    } else {
        db.fetch_channels(&channel_ids).await?
    };
    let public_message = |id: &str| {
        messages
            .iter()
            .find(|m| m.id == id)
            .and_then(|m| channels.iter().find(|c| c.id() == m.channel))
            .is_some_and(in_server)
    };
    Ok(files
        .into_iter()
        .filter(|file| match &file.used_for {
            Some(used) if matches!(used.object_type, FileUsedForType::Message) => {
                public_message(&used.id)
            }
            Some(_) => true,
            None => file.tag != "attachments",
        })
        .collect())
}

// ---- billing ----

/// A person's purchases
#[derive(Serialize)]
pub struct PersonBilling {
    /// Their Zrzur Plus subscription, if any
    pub plus: Option<serde_json::Value>,
    /// Their Supercharges
    pub supercharges: Vec<serde_json::Value>,
    /// Their latest orders (20 at most), newest first
    pub orders: Vec<v0::AdminOrder>,
}

/// Most orders the billing summary lists
const BILLING_ORDERS: i64 = 20;

/// # A person's subscriptions and orders
#[get("/users/<id>/billing")]
pub async fn billing(db: &State<Database>, staff: StaffContext, id: &str) -> Result<Json<PersonBilling>> {
    staff.require(db, StaffPermission::BillingRead).await?;
    let id = valid_id("user", id)?;
    let user = db.fetch_user(id).await?;
    Ok(Json(PersonBilling {
        plus: db
            .fetch_plus_subscription(&user.id)
            .await?
            .and_then(|p| serde_json::to_value(p).ok()),
        supercharges: db
            .fetch_supercharges_by_user(&user.id)
            .await?
            .into_iter()
            .take(100)
            .filter_map(|s| serde_json::to_value(s).ok())
            .collect(),
        orders: db
            .fetch_orders_by_user(&user.id, BILLING_ORDERS)
            .await?
            .into_iter()
            .map(Into::into)
            .collect(),
    }))
}

// ---- changes ----

/// Most messages one bulk removal takes; the panel repeats while `more`
pub const BULK_DELETE_MAX: usize = 1000;

#[derive(Deserialize)]
pub struct DataDeleteMessages {
    /// Only in this channel
    #[serde(default)]
    pub channel: Option<String>,
    /// Only messages from this moment on (ISO 8601)
    #[serde(default)]
    pub since: Option<String>,
    pub reason: String,
}

#[derive(Serialize)]
pub struct DeletedMessages {
    pub deleted: usize,
    /// More are left: send the same request again
    pub more: bool,
}

/// # Remove a person's messages (Owner only)
///
/// At most 1000 per request, newest first, through the normal removal (the
/// channels see them go, their files go too). A fresh step-up and a reason.
#[post("/users/<id>/messages/delete", data = "<data>")]
pub async fn delete_messages(
    db: &State<Database>,
    staff: StaffContext,
    id: &str,
    data: Form<DataDeleteMessages, may::Own>,
) -> Result<Json<DeletedMessages>> {
    staff.require_owner_step_up(db).await?;
    let id = valid_id("user", id)?;
    let data = data.into_inner();
    let why = reason(&data.reason)?;
    let channel = id_cursor("channel", data.channel.as_deref())?;
    let since = match data.since.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(text) => {
            let at = revolt_database::iso8601_timestamp::Timestamp::parse(text).ok_or_else(|| {
                create_error!(FailedValidation {
                    error: "since is not an ISO 8601 time".to_string()
                })
            })?;
            Some(ulid::Ulid::from_parts(ms(at).max(0) as u64, 0).to_string())
        }
        None => None,
    };
    let user = db.fetch_user(id).await?;
    let found = db
        .staff_messages_by_author(&user.id, channel, None, since.as_deref(), BULK_DELETE_MAX + 1)
        .await?;
    let more = found.len() > BULK_DELETE_MAX;
    let mut by_channel: std::collections::BTreeMap<String, Vec<String>> = Default::default();
    for message in found.into_iter().take(BULK_DELETE_MAX) {
        by_channel.entry(message.channel).or_default().push(message.id);
    }
    let count: usize = by_channel.values().map(Vec::len).sum();
    if count == 0 {
        return Ok(Json(DeletedMessages { deleted: 0, more: false }));
    }
    let mut record = staff.record("staff.user.messages.delete", None);
    record.target_kind = Some("user".to_string());
    record.target_id = Some(user.id.clone());
    record.reason = Some(why);
    record.summary = Some(format!(
        "{count} messages in {} channels{}{}",
        by_channel.len(),
        channel.map(|c| format!(", channel {c}")).unwrap_or_default(),
        since.as_ref().map(|_| ", since a time").unwrap_or_default()
    ));
    let deleted = audited(db, record, async {
        let mut deleted = 0;
        for (channel, ids) in by_channel {
            deleted += Message::bulk_delete(db, &channel, ids).await?;
        }
        Ok(deleted)
    })
    .await?;
    Ok(Json(DeletedMessages { deleted, more }))
}

#[derive(Deserialize)]
pub struct DataSetUsername {
    pub username: String,
    pub reason: String,
}

/// The names after the change
#[derive(Serialize)]
pub struct NewUsername {
    pub id: String,
    pub username: String,
    pub discriminator: String,
}

/// # Give a person a new username
///
/// After an identity check (a name that harms the person, a lost
/// account): an Owner, or `platform.users.recover`, with a fresh step-up
/// and a reason. The rules of the person's own rename; an Owner's or the
/// founder's account only by that person; staff accounts only by an Owner.
#[post("/users/<id>/username", data = "<data>")]
pub async fn set_username(
    db: &State<Database>,
    staff: StaffContext,
    id: &str,
    data: Form<DataSetUsername, may::Recover>,
) -> Result<Json<NewUsername>> {
    require_recover(db, &staff, true).await?;
    let id = valid_id("user", id)?;
    let why = reason(&data.reason)?;
    let mut user = db.fetch_user(id).await?;
    protect_owner(db, &staff, &user.id, "staff.user.username").await?;
    if !staff.is_owner().await
        && user.id != staff.user.id
        && db
            .fetch_staff_grant(&user.id)
            .await?
            .is_some_and(|grant| grant.is_active(staff.now))
    {
        let mut record = staff.record("staff.user.username", Some(StaffPermission::UsersRecover));
        record.target_kind = Some("user".to_string());
        record.target_id = Some(user.id.clone());
        record.summary = Some("a staff account".to_string());
        record_platform_audit(db, record, AuditOutcome::Denied).await?;
        return Err(create_error!(NotPrivileged));
    }
    let plan = rename_plan(db, &user, Some(&data.username), None, None).await?;
    let mut record = staff.record("staff.user.username", Some(StaffPermission::UsersRecover));
    record.target_kind = Some("user".to_string());
    record.target_id = Some(user.id.clone());
    record.reason = Some(why);
    record.summary = Some(rename_summary(&user, &plan));
    let partial = PartialUser {
        username: plan.username,
        discriminator: plan.discriminator,
        ..Default::default()
    };
    audited(db, record, user.update(db, partial, vec![])).await?;
    Ok(Json(NewUsername {
        id: user.id.clone(),
        username: user.username.clone(),
        discriminator: user.discriminator.clone(),
    }))
}
