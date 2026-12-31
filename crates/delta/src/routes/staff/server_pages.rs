//! Inside a server, for the admin panel: its bans, emojis, webhooks, the
//! messages of a channel (the reading gate of `paging.rs`) and its
//! moderation log (`platform.servers.read`); removing and banning members,
//! their roles, and deleting invites, emojis and webhooks
//! (`platform.servers.restrict`, most with a fresh step-up). Every change
//! has a reason, is recorded first, and goes through the same code as the
//! server's own moderators, so members see it at once.

use revolt_database::{
    AuditLogQuery, Channel, Database, EmojiParent, FieldsMember, File, Invite, PartialMember,
    PlatformAuditQuery, RemovalIntention, ServerBan, StaffPermission,
    voice::{
        UserVoiceChannel, VoiceClient, get_user_voice_channel_in_server, remove_user_from_voice_channel,
        revoke_voice_reentry,
    },
};
use revolt_result::{Result, create_error};
use rocket::{State, serde::json::Json};
use serde::{Deserialize, Serialize};

use super::form::{may, Form};
use super::audited::audited;
use super::paging::{Page, id_cursor, open_reading, page_limit, page_of, valid_id};
use super::people::{MessageRow, message_rows};
use super::{DataReason, StaffContext, reason};

/// Most webhooks the server page lists
const WEBHOOKS_MAX: usize = 500;

fn invalid(error: &str) -> revolt_result::Error {
    create_error!(FailedValidation {
        error: error.to_string()
    })
}

/// A user as a list row shows them
#[derive(Serialize)]
pub struct UserRef {
    pub id: String,
    pub username: Option<String>,
    pub display_name: Option<String>,
    pub avatar: Option<File>,
}

// ---- reads ----

#[derive(Serialize)]
pub struct BanRow {
    pub user: UserRef,
    pub reason: Option<String>,
}

/// # A server's bans
///
/// By user id; `after` is the last user id seen.
#[get("/servers/<id>/bans?<after>&<limit>")]
pub async fn bans(
    db: &State<Database>,
    staff: StaffContext,
    id: &str,
    after: Option<&str>,
    limit: Option<usize>,
) -> Result<Json<Page<BanRow>>> {
    staff.require(db, StaffPermission::ServersRead).await?;
    let id = valid_id("server", id)?;
    let after = id_cursor("after", after)?;
    let limit = page_limit(limit);
    let server = db.fetch_server(id).await?;
    let found = db.staff_bans_page(&server.id, after, limit + 1).await?;
    let (found, next) = page_of(found, limit, |b| b.id.user.clone());
    let ids: Vec<String> = found.iter().map(|b| b.id.user.clone()).collect();
    let users = db.fetch_users(&ids).await.unwrap_or_default();
    Ok(Json(Page {
        items: found
            .into_iter()
            .map(|ban| {
                let user = users.iter().find(|u| u.id == ban.id.user);
                BanRow {
                    user: UserRef {
                        username: user.map(|u| u.username.clone()),
                        display_name: user.and_then(|u| u.display_name.clone()),
                        avatar: user.and_then(|u| u.avatar.clone()),
                        id: ban.id.user,
                    },
                    reason: ban.reason,
                }
            })
            .collect(),
        next,
    }))
}

#[derive(Serialize)]
pub struct EmojiRow {
    pub id: String,
    pub name: String,
    pub animated: bool,
    pub creator_id: String,
}

/// # A server's emojis
///
/// All of them (a server holds a bounded number); `next` is always null.
#[get("/servers/<id>/emojis")]
pub async fn emojis(db: &State<Database>, staff: StaffContext, id: &str) -> Result<Json<Page<EmojiRow>>> {
    staff.require(db, StaffPermission::ServersRead).await?;
    let id = valid_id("server", id)?;
    let server = db.fetch_server(id).await?;
    let mut found = db.fetch_emoji_by_parent_id(&server.id).await?;
    found.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(Json(Page {
        items: found
            .into_iter()
            .map(|e| EmojiRow {
                id: e.id,
                name: e.name,
                animated: e.animated,
                creator_id: e.creator_id,
            })
            .collect(),
        next: None,
    }))
}

#[derive(Serialize)]
pub struct WebhookRow {
    pub id: String,
    pub name: String,
    pub avatar: Option<File>,
    pub channel_id: String,
    pub creator_id: String,
    /// When it last sent something (milliseconds, to the minute)
    pub last_used: Option<i64>,
}

/// # A server's webhooks
///
/// Through its channels (one query), 500 at most; never a token.
#[get("/servers/<id>/webhooks")]
pub async fn webhooks(db: &State<Database>, staff: StaffContext, id: &str) -> Result<Json<Page<WebhookRow>>> {
    staff.require(db, StaffPermission::ServersRead).await?;
    let id = valid_id("server", id)?;
    let server = db.fetch_server(id).await?;
    let mut found = if server.channels.is_empty() {
        vec![]
    } else {
        db.fetch_webhooks_for_channels(&server.channels).await?
    };
    found.sort_by(|a, b| a.id.cmp(&b.id));
    found.truncate(WEBHOOKS_MAX);
    Ok(Json(Page {
        items: found
            .into_iter()
            .map(|w| WebhookRow {
                id: w.id,
                name: w.name,
                avatar: w.avatar,
                last_used: w.last_used.map(super::paging::ms),
                channel_id: w.channel_id,
                creator_id: w.creator_id,
            })
            .collect(),
        next: None,
    }))
}

/// A channel of this server
async fn server_channel(db: &Database, server_id: &str, channel_id: &str) -> Result<Channel> {
    let channel = db.fetch_channel(channel_id).await?;
    match &channel {
        Channel::TextChannel { server, .. } if server == server_id => Ok(channel),
        _ => Err(create_error!(NotFound)),
    }
}

/// # The messages of a server's channel
///
/// Newest first; `next` goes into `before`. `platform.messages.read` or
/// the Owner role, and a `reason` (recorded as `staff.messages.read`).
#[allow(clippy::too_many_arguments)]
#[get("/servers/<id>/channels/<channel_id>/messages?<before>&<after>&<limit>&<reason>")]
pub async fn channel_messages(
    db: &State<Database>,
    staff: StaffContext,
    id: &str,
    channel_id: &str,
    before: Option<&str>,
    after: Option<&str>,
    limit: Option<usize>,
    reason: Option<&str>,
) -> Result<Json<Page<MessageRow>>> {
    let id = valid_id("server", id)?;
    let channel_id = valid_id("channel", channel_id)?;
    let before = id_cursor("before", before)?;
    let after = id_cursor("after", after)?;
    let limit = page_limit(limit);
    open_reading(
        db,
        &staff,
        reason,
        "server",
        id,
        format!("messages of channel {channel_id}"),
    )
    .await?;
    let channel = server_channel(db, id, channel_id).await?;
    let found = db
        .staff_messages_in_channel(channel.id(), before, after, limit + 1)
        .await?;
    let (found, next) = page_of(found, limit, |m| m.id.clone());
    Ok(Json(Page {
        items: message_rows(db, found, true).await?,
        next,
    }))
}

#[derive(Serialize)]
pub struct ServerAudit {
    /// The server's own moderation log, newest first
    pub items: Vec<serde_json::Value>,
    /// Goes into `before` for the following page
    pub next: Option<String>,
    /// The staff's records about this server (newest 50), with
    /// `platform.audit.read` only
    pub staff: Option<Vec<revolt_database::PlatformAuditEntry>>,
}

/// # A server's moderation log
///
/// Newest first; `before` is the last entry id seen.
#[get("/servers/<id>/audit?<before>&<limit>")]
pub async fn audit(
    db: &State<Database>,
    staff: StaffContext,
    id: &str,
    before: Option<&str>,
    limit: Option<usize>,
) -> Result<Json<ServerAudit>> {
    staff.require(db, StaffPermission::ServersRead).await?;
    let id = valid_id("server", id)?;
    let before = id_cursor("before", before)?;
    let limit = page_limit(limit);
    let server = db.fetch_server(id).await?;
    let found = db
        .get_server_audit_logs(
            &server.id,
            AuditLogQuery {
                user: None,
                target: None,
                r#type: None,
                before: before.map(str::to_string),
                after: None,
                limit: limit as i64 + 1,
            },
        )
        .await?;
    let (found, next) = page_of(found, limit, |e| e.id.clone());
    let staff_records = if staff.has(StaffPermission::AuditRead) {
        Some(
            db.fetch_platform_audit(PlatformAuditQuery {
                target_id: Some(server.id.clone()),
                limit: 50,
                ..Default::default()
            })
            .await?,
        )
    } else {
        None
    };
    Ok(Json(ServerAudit {
        items: found
            .into_iter()
            .filter_map(|e| serde_json::to_value(e).ok())
            .collect(),
        next,
        staff: staff_records,
    }))
}

// ---- changes ----

fn record_for(staff: &StaffContext, action: &str, server: &str, why: String, summary: String) -> revolt_database::AuditRecord {
    let mut record = staff.record(action, Some(StaffPermission::ServersRestrict));
    record.target_kind = Some("server".to_string());
    record.target_id = Some(server.to_string());
    record.reason = Some(why);
    record.summary = Some(summary.chars().take(300).collect());
    record
}

/// Take a person out of the server's voice call, if they are in one: the
/// token they hold must not let them back in
async fn leave_voice(voice_client: &VoiceClient, server_id: &str, user_id: &str) -> Result<()> {
    if let Some(channel_id) = get_user_voice_channel_in_server(user_id, server_id).await? {
        revoke_voice_reentry(&channel_id, user_id).await?;
        remove_user_from_voice_channel(
            voice_client,
            &UserVoiceChannel {
                id: channel_id,
                server_id: Some(server_id.to_string()),
            },
            user_id,
        )
        .await?;
    }
    Ok(())
}

/// # Remove a member from a server
///
/// As a kick by the server's moderators. Never the server's owner.
#[post("/servers/<id>/members/<user_id>/remove", data = "<data>")]
pub async fn remove_member(
    db: &State<Database>,
    voice_client: &State<VoiceClient>,
    staff: StaffContext,
    id: &str,
    user_id: &str,
    data: Form<DataReason, may::RestrictServers>,
) -> Result<()> {
    staff.require_step_up(db, StaffPermission::ServersRestrict).await?;
    let id = valid_id("server", id)?;
    let user_id = valid_id("user", user_id)?;
    let why = reason(&data.reason)?;
    let server = db.fetch_server(id).await?;
    if server.owner == user_id {
        return Err(create_error!(InvalidOperation));
    }
    let member = db.fetch_member(&server.id, user_id).await?;
    let record = record_for(&staff, "staff.server.member.remove", &server.id, why, format!("member {user_id}"));
    audited(db, record, async {
        member.remove(db, &server, RemovalIntention::Kick, false).await?;
        server.cleanup_managed_bot_role(db, user_id).await?;
        Ok(())
    })
    .await?;
    if let Err(error) = leave_voice(voice_client, &server.id, user_id).await {
        log::warn!("voice call of a removed member: {:?}", error.error_type);
    }
    Ok(())
}

#[derive(Deserialize)]
pub struct DataBan {
    pub user: String,
    pub reason: String,
}

#[derive(Serialize)]
pub struct BanDone {
    pub server: String,
    pub user: String,
    pub reason: Option<String>,
}

/// # Ban someone from a server
///
/// As a ban by the server's moderators: a member is removed first, then
/// the ban kept. Never the server's owner.
#[post("/servers/<id>/bans", data = "<data>")]
pub async fn ban(
    db: &State<Database>,
    voice_client: &State<VoiceClient>,
    staff: StaffContext,
    id: &str,
    data: Form<DataBan, may::RestrictServers>,
) -> Result<Json<BanDone>> {
    staff.require_step_up(db, StaffPermission::ServersRestrict).await?;
    let id = valid_id("server", id)?;
    let user_id = valid_id("user", data.user.trim())?.to_string();
    let why = reason(&data.reason)?;
    let server = db.fetch_server(id).await?;
    let user = db.fetch_user(&user_id).await?;
    if server.owner == user.id {
        return Err(create_error!(InvalidOperation));
    }
    if db.fetch_ban(&server.id, &user.id).await.is_ok() {
        return Err(create_error!(NoEffect));
    }
    let member = db.fetch_member(&server.id, &user.id).await.ok();
    let record = record_for(&staff, "staff.server.ban", &server.id, why.clone(), format!("user {}", user.id));
    let ban = audited(db, record, async {
        if let Some(member) = &member {
            member.remove(db, &server, RemovalIntention::Ban, false).await?;
        }
        let ban = ServerBan::create(db, &server, &user.id, Some(why.clone())).await?;
        server.cleanup_managed_bot_role(db, &user.id).await?;
        Ok(ban)
    })
    .await?;
    if member.is_some() {
        if let Err(error) = leave_voice(voice_client, &server.id, &user.id).await {
            log::warn!("voice call of a banned member: {:?}", error.error_type);
        }
    }
    Ok(Json(BanDone {
        server: ban.id.server,
        user: ban.id.user,
        reason: ban.reason,
    }))
}

/// # Lift a ban
#[post("/servers/<id>/bans/<user_id>/remove", data = "<data>")]
pub async fn unban(
    db: &State<Database>,
    staff: StaffContext,
    id: &str,
    user_id: &str,
    data: Form<DataReason, may::RestrictServers>,
) -> Result<()> {
    staff.require_step_up(db, StaffPermission::ServersRestrict).await?;
    let id = valid_id("server", id)?;
    let user_id = valid_id("user", user_id)?;
    let why = reason(&data.reason)?;
    let server = db.fetch_server(id).await?;
    let ban = db.fetch_ban(&server.id, user_id).await?;
    let record = record_for(&staff, "staff.server.unban", &server.id, why, format!("user {user_id}"));
    audited(db, record, db.delete_ban(&ban.id)).await
}

#[derive(Deserialize)]
pub struct DataMemberRoles {
    pub roles: Vec<String>,
    pub reason: String,
}

#[derive(Serialize)]
pub struct MemberRoles {
    pub user_id: String,
    pub roles: Vec<String>,
}

/// Most roles one member can be given here
const ROLES_MAX: usize = 200;

/// # Set a member's roles
///
/// The whole list. Roles must be the server's own; a bot's managed role is
/// neither given nor taken by hand.
#[post("/servers/<id>/members/<user_id>/roles", data = "<data>")]
pub async fn member_roles(
    db: &State<Database>,
    staff: StaffContext,
    id: &str,
    user_id: &str,
    data: Form<DataMemberRoles, may::RestrictServers>,
) -> Result<Json<MemberRoles>> {
    staff.require_step_up(db, StaffPermission::ServersRestrict).await?;
    let id = valid_id("server", id)?;
    let user_id = valid_id("user", user_id)?;
    let data = data.into_inner();
    let why = reason(&data.reason)?;
    if data.roles.len() > ROLES_MAX {
        return Err(invalid("too many roles"));
    }
    let server = db.fetch_server(id).await?;
    let mut member = db.fetch_member(&server.id, user_id).await?;
    let mut roles: Vec<String> = data.roles.into_iter().map(|r| r.trim().to_string()).collect();
    roles.sort();
    roles.dedup();
    for role in &roles {
        match server.roles.get(role) {
            None => return Err(create_error!(InvalidRole)),
            Some(r) if r.is_managed() && !member.roles.contains(role) => {
                return Err(create_error!(InvalidOperation));
            }
            _ => {}
        }
    }
    if member
        .roles
        .iter()
        .any(|r| !roles.contains(r) && server.roles.get(r).is_some_and(|role| role.is_managed()))
    {
        return Err(create_error!(InvalidOperation));
    }
    let mut current = member.roles.clone();
    current.sort();
    if current == roles {
        return Err(create_error!(NoEffect));
    }
    let summary = format!("member {user_id}: roles {} -> {}", current.join(","), roles.join(","));
    let record = record_for(&staff, "staff.server.member.roles", &server.id, why, summary);
    let (partial, remove) = if roles.is_empty() {
        (PartialMember::default(), vec![FieldsMember::Roles])
    } else {
        (
            PartialMember {
                roles: Some(roles.clone()),
                ..Default::default()
            },
            vec![],
        )
    };
    audited(db, record, member.update(db, partial, remove)).await?;
    Ok(Json(MemberRoles {
        user_id: member.id.user.clone(),
        roles: member.roles.clone(),
    }))
}

/// # Delete an invite of a server
///
/// Not a custom link (that goes with the server's link settings).
#[post("/servers/<id>/invites/<code>/delete", data = "<data>")]
pub async fn delete_invite(
    db: &State<Database>,
    staff: StaffContext,
    id: &str,
    code: &str,
    data: Form<DataReason, may::RestrictServers>,
) -> Result<()> {
    staff.require(db, StaffPermission::ServersRestrict).await?;
    let id = valid_id("server", id)?;
    if code.is_empty() || code.len() > 64 {
        return Err(invalid("not an invite code"));
    }
    let why = reason(&data.reason)?;
    let invite = db.fetch_invite(code).await?;
    match &invite {
        Invite::Server { server, vanity, .. } if server == id => {
            if *vanity {
                return Err(create_error!(InvalidOperation));
            }
        }
        _ => return Err(create_error!(NotFound)),
    }
    let record = record_for(&staff, "staff.server.invite.delete", id, why, format!("invite {code}"));
    audited(db, record, db.delete_invite(invite.code())).await
}

/// # Delete an emoji of a server
#[post("/servers/<id>/emojis/<emoji_id>/delete", data = "<data>")]
pub async fn delete_emoji(
    db: &State<Database>,
    staff: StaffContext,
    id: &str,
    emoji_id: &str,
    data: Form<DataReason, may::RestrictServers>,
) -> Result<()> {
    staff.require_step_up(db, StaffPermission::ServersRestrict).await?;
    let id = valid_id("server", id)?;
    let emoji_id = valid_id("emoji", emoji_id)?;
    let why = reason(&data.reason)?;
    let emoji = db.fetch_emoji(emoji_id).await?;
    match &emoji.parent {
        EmojiParent::Server { id: server } if server == id => {}
        _ => return Err(create_error!(NotFound)),
    }
    let record = record_for(
        &staff,
        "staff.server.emoji.delete",
        id,
        why,
        format!("emoji {} ({})", emoji.id, emoji.name),
    );
    audited(db, record, emoji.delete(db)).await
}

/// # Delete a webhook of a server
#[post("/servers/<id>/webhooks/<webhook_id>/delete", data = "<data>")]
pub async fn delete_webhook(
    db: &State<Database>,
    staff: StaffContext,
    id: &str,
    webhook_id: &str,
    data: Form<DataReason, may::RestrictServers>,
) -> Result<()> {
    staff.require_step_up(db, StaffPermission::ServersRestrict).await?;
    let id = valid_id("server", id)?;
    let webhook_id = valid_id("webhook", webhook_id)?;
    let why = reason(&data.reason)?;
    let webhook = db.fetch_webhook(webhook_id).await?;
    server_channel(db, id, &webhook.channel_id).await?;
    let record = record_for(
        &staff,
        "staff.server.webhook.delete",
        id,
        why,
        format!("webhook {} ({}) in channel {}", webhook.id, webhook.name, webhook.channel_id),
    );
    audited(db, record, webhook.delete(db)).await
}

// ---- one message, one file ----

/// # Delete a message
///
/// Through the normal path: members see it go, its files go with it.
#[post("/messages/<id>/delete", data = "<data>")]
pub async fn delete_message(
    db: &State<Database>,
    staff: StaffContext,
    id: &str,
    data: Form<DataReason, may::Reports>,
) -> Result<()> {
    staff.require_step_up(db, StaffPermission::ReportsResolve).await?;
    let id = valid_id("message", id)?;
    let why = reason(&data.reason)?;
    let message = db.fetch_message(id).await?;
    let mut record = staff.record("staff.message.delete", Some(StaffPermission::ReportsResolve));
    record.target_kind = Some("message".to_string());
    record.target_id = Some(message.id.clone());
    record.reason = Some(why);
    record.summary = Some(format!(
        "message of {} in channel {}",
        message.author, message.channel
    ));
    audited(db, record, message.delete(db)).await
}

/// # Delete a file
///
/// Marked deleted with every forwarded copy, as Trust & Safety does; it
/// leaves the CDN caches.
#[post("/files/<id>/delete", data = "<data>")]
pub async fn delete_file(
    db: &State<Database>,
    staff: StaffContext,
    id: &str,
    data: Form<DataReason, may::Reports>,
) -> Result<()> {
    staff.require_step_up(db, StaffPermission::ReportsResolve).await?;
    let id = valid_id("file", id)?;
    let why = reason(&data.reason)?;
    let file = db.staff_fetch_file(id).await?;
    if file.deleted == Some(true) {
        return Err(create_error!(NoEffect));
    }
    let mut record = staff.record("staff.file.delete", Some(StaffPermission::ReportsResolve));
    record.target_kind = Some("file".to_string());
    record.target_id = Some(file.id.clone());
    record.reason = Some(why);
    record.summary = Some(format!("{} file of {}", file.tag, file.uploader_id.clone().unwrap_or_default()));
    audited(db, record, File::remove_with_copies(db, std::slice::from_ref(&file))).await
}

// ---- what waits ----

/// What waits for the team; a count the caller may not see is null
#[derive(Serialize)]
pub struct Waiting {
    pub tickets: Option<u64>,
    pub cases: Option<u64>,
    pub appeals: Option<u64>,
    pub verifications: Option<u64>,
    pub discover: Option<u64>,
    pub designs: Option<u64>,
    pub applications: Option<u64>,
    pub team_applications: Option<u64>,
}

/// # What waits for the team
///
/// For the panel's menu: each count stops at 10 000.
#[get("/waiting")]
pub async fn waiting(db: &State<Database>, staff: StaffContext) -> Result<Json<Waiting>> {
    let counts = db.staff_waiting(revolt_database::STAFF_WAITING_CAP).await?;
    let only = |permission: StaffPermission, n: u64| staff.has(permission).then_some(n);
    Ok(Json(Waiting {
        tickets: only(StaffPermission::SupportRead, counts.tickets),
        cases: only(StaffPermission::ReportsRead, counts.cases),
        appeals: only(StaffPermission::ReportsRead, counts.appeals),
        verifications: only(StaffPermission::ReviewsBots, counts.verifications),
        discover: only(StaffPermission::ReviewsDiscover, counts.discover),
        designs: only(StaffPermission::ReviewsDesigns, counts.designs),
        applications: only(StaffPermission::BadgesManage, counts.applications),
        team_applications: only(StaffPermission::TeamManage, counts.team_applications),
    }))
}
