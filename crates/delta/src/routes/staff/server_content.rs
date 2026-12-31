//! Inside a server, for the admin console: its members and roles
//! (`platform.servers.read`), editing a channel or a role
//! (`platform.servers.restrict` + a fresh step-up) and deleting a channel
//! (Owner only + a fresh step-up, never in an official server). Every change
//! needs a reason and is written to the platform audit log first; members
//! see it at once.

use revolt_database::{
    Channel, Database, FieldsChannel, FieldsRole, PartialChannel, PartialRole, SERVER_FLAG_OFFICIAL,
    StaffPermission,
    voice::{UserVoiceChannel, VoiceClient, delete_voice_channel},
};
use revolt_result::{Result, create_error};
use rocket::{State, serde::json::Json};
use serde::{Deserialize, Serialize};

use super::form::{may, Form};
use super::audited::audited;
use super::{StaffContext, reason};

fn invalid(error: &str) -> revolt_result::Error {
    create_error!(FailedValidation {
        error: error.to_string()
    })
}

fn ms(timestamp: revolt_database::iso8601_timestamp::Timestamp) -> i64 {
    timestamp
        .duration_since(revolt_database::iso8601_timestamp::Timestamp::UNIX_EPOCH)
        .whole_milliseconds() as i64
}

// ---- members ----

#[derive(Serialize)]
pub struct ServerMemberRow {
    pub user_id: String,
    pub username: Option<String>,
    pub discriminator: Option<String>,
    pub display_name: Option<String>,
    /// File id of the account's profile picture
    pub avatar: Option<String>,
    pub nickname: Option<String>,
    pub roles: Vec<String>,
    /// Milliseconds
    pub joined_at: i64,
    /// Until when the member is timed out (milliseconds), if they are
    pub timeout: Option<i64>,
}

/// # A server's members
///
/// Ordered by user id; `after` is the last user id seen. `q` is a user id
/// (exactly) or the start of a username (any capitals).
#[get("/servers/<id>/members?<q>&<after>&<limit>")]
pub async fn members(
    db: &State<Database>,
    staff: StaffContext,
    id: &str,
    q: Option<&str>,
    after: Option<&str>,
    limit: Option<usize>,
) -> Result<Json<Vec<ServerMemberRow>>> {
    staff.require(db, StaffPermission::ServersRead).await?;
    let server = db.fetch_server(id).await?;
    let limit = limit.unwrap_or(50).clamp(1, 100);
    let after = after.filter(|a| !a.is_empty() && a.len() <= 64);
    let found = match q.map(str::trim).filter(|q| !q.is_empty()) {
        Some(query) if query.chars().count() > 32 => {
            return Err(invalid("search is limited to 32 characters"));
        }
        Some(query) => {
            let mut found = match db.fetch_member(&server.id, query).await {
                Ok(member) => vec![member],
                Err(_) => {
                    let users = db
                        .staff_users_by_username_prefix(query.trim_start_matches('@'), 100)
                        .await?;
                    let ids: Vec<String> = users.into_iter().map(|u| u.id).collect();
                    if ids.is_empty() {
                        vec![]
                    } else {
                        db.fetch_members(&server.id, &ids).await?
                    }
                }
            };
            found.sort_by(|a, b| a.id.user.cmp(&b.id.user));
            found
                .into_iter()
                .filter(|m| after.is_none_or(|a| m.id.user.as_str() > a))
                .take(limit)
                .collect()
        }
        None => db.fetch_members_page(&server.id, after, limit as i64).await?,
    };
    let ids: Vec<String> = found.iter().map(|m| m.id.user.clone()).collect();
    let users = db.fetch_users(&ids).await.unwrap_or_default();
    Ok(Json(
        found
            .into_iter()
            .map(|member| {
                let user = users.iter().find(|u| u.id == member.id.user);
                ServerMemberRow {
                    username: user.map(|u| u.username.clone()),
                    discriminator: user.map(|u| u.discriminator.clone()),
                    display_name: user.and_then(|u| u.display_name.clone()),
                    avatar: user.and_then(|u| u.avatar.as_ref().map(|f| f.id.clone())),
                    nickname: member.nickname.clone(),
                    roles: member.roles.clone(),
                    joined_at: ms(member.joined_at),
                    timeout: member.timeout.map(ms),
                    user_id: member.id.user,
                }
            })
            .collect(),
    ))
}

// ---- roles ----

#[derive(Serialize)]
pub struct ServerRoleRow {
    pub id: String,
    pub name: String,
    pub colour: Option<String>,
    pub rank: i64,
    pub hoist: bool,
    /// The allow bits
    pub permissions_allow: i64,
}

fn role_row(id: &str, role: &revolt_database::Role) -> ServerRoleRow {
    ServerRoleRow {
        id: id.to_string(),
        name: role.name.clone(),
        colour: role.colour.clone(),
        rank: role.rank,
        hoist: role.hoist,
        permissions_allow: role.permissions.a,
    }
}

/// # A server's roles, by rank
#[get("/servers/<id>/roles")]
pub async fn roles(
    db: &State<Database>,
    staff: StaffContext,
    id: &str,
) -> Result<Json<Vec<ServerRoleRow>>> {
    staff.require(db, StaffPermission::ServersRead).await?;
    let server = db.fetch_server(id).await?;
    let mut rows: Vec<ServerRoleRow> = server
        .roles
        .iter()
        .map(|(id, role)| role_row(id, role))
        .collect();
    rows.sort_by(|a, b| a.rank.cmp(&b.rank).then_with(|| a.id.cmp(&b.id)));
    Ok(Json(rows))
}

#[derive(Deserialize)]
pub struct DataEditRole {
    pub reason: String,
    /// 1 to 32 characters
    pub name: Option<String>,
    /// A CSS colour; empty removes it
    pub colour: Option<String>,
}

/// # Edit a role's name or colour
#[post("/servers/<id>/roles/<role_id>/edit", data = "<data>")]
pub async fn edit_role(
    db: &State<Database>,
    staff: StaffContext,
    id: &str,
    role_id: &str,
    data: Form<DataEditRole, may::RestrictServers>,
) -> Result<Json<ServerRoleRow>> {
    staff
        .require_step_up(db, StaffPermission::ServersRestrict)
        .await?;
    let why = reason(&data.reason)?;
    let server = db.fetch_server(id).await?;
    let mut role = server
        .roles
        .get(role_id)
        .cloned()
        .ok_or_else(|| create_error!(NotFound))?;
    let mut partial = PartialRole::default();
    let mut remove = vec![];
    let mut changed = vec![];
    if let Some(name) = data.name.as_deref().map(str::trim) {
        if name.is_empty() || name.chars().count() > 32 || name.chars().any(char::is_control) {
            return Err(revolt_result::failed_validation(vec![
                revolt_result::ValidationProblem::length("name", 1, 32),
            ]));
        }
        if name != role.name {
            changed.push(format!("name {} -> {name}", role.name));
            partial.name = Some(name.to_string());
        }
    }
    match data.colour.as_deref().map(str::trim) {
        Some("") => {
            if role.colour.is_some() {
                changed.push("colour removed".to_string());
                remove.push(FieldsRole::Colour);
            }
        }
        Some(colour) => {
            if colour.len() > 128 || !revolt_models::v0::RE_COLOUR.is_match(colour) {
                return Err(invalid("the colour is no valid CSS colour"));
            }
            if role.colour.as_deref() != Some(colour) {
                changed.push(format!("colour {}", colour));
                partial.colour = Some(colour.to_string());
            }
        }
        None => {}
    }
    if changed.is_empty() {
        return Err(invalid("nothing would change"));
    }
    let mut record = staff.record("staff.server.role.edit", Some(StaffPermission::ServersRestrict));
    record.target_kind = Some("server".to_string());
    record.target_id = Some(server.id.clone());
    record.reason = Some(why);
    record.summary = Some(format!("role {role_id}: {}", changed.join("; ")).chars().take(300).collect());
    audited(db, record, role.update(db, &server.id, partial, remove)).await?;
    Ok(Json(role_row(role_id, &role)))
}

// ---- channels ----

#[derive(Serialize)]
pub struct ServerChannelRow {
    pub id: String,
    pub name: String,
    /// `Text`, `Voice`, `Announcement`, `Forum`, `Thread` or `Ticket`
    pub kind: &'static str,
    pub nsfw: bool,
    pub description: Option<String>,
}

fn channel_row(channel: &Channel) -> Option<ServerChannelRow> {
    let summary = super::platform::channel_summary(channel)?;
    let description = match channel {
        Channel::TextChannel { description, .. } => description.clone(),
        _ => None,
    };
    Some(ServerChannelRow {
        id: summary.id,
        name: summary.name,
        kind: summary.kind,
        nsfw: summary.nsfw,
        description,
    })
}

/// A channel of this server
async fn server_channel(db: &Database, server_id: &str, channel_id: &str) -> Result<Channel> {
    let channel = db.fetch_channel(channel_id).await?;
    match &channel {
        Channel::TextChannel { server, .. } if server == server_id => Ok(channel),
        _ => Err(create_error!(NotFound)),
    }
}

#[derive(Deserialize)]
pub struct DataEditChannel {
    pub reason: String,
    /// 1 to 32 characters
    pub name: Option<String>,
    /// 1024 characters at most; empty removes it
    pub description: Option<String>,
    pub nsfw: Option<bool>,
}

/// # Edit a channel's name, description or 18+ mark
#[post("/servers/<id>/channels/<channel_id>/edit", data = "<data>")]
pub async fn edit_channel(
    db: &State<Database>,
    staff: StaffContext,
    id: &str,
    channel_id: &str,
    data: Form<DataEditChannel, may::RestrictServers>,
) -> Result<Json<ServerChannelRow>> {
    staff
        .require_step_up(db, StaffPermission::ServersRestrict)
        .await?;
    let why = reason(&data.reason)?;
    let mut channel = server_channel(db, id, channel_id).await?;
    let Channel::TextChannel {
        name: current_name,
        description: current_description,
        nsfw: current_nsfw,
        ..
    } = &channel
    else {
        return Err(create_error!(NotFound));
    };
    let mut partial = PartialChannel::default();
    let mut remove = vec![];
    let mut changed = vec![];
    if let Some(name) = data.name.as_deref().map(str::trim) {
        if name.is_empty() || name.chars().count() > 32 || name.chars().any(char::is_control) {
            return Err(revolt_result::failed_validation(vec![
                revolt_result::ValidationProblem::length("name", 1, 32),
            ]));
        }
        if name != current_name.as_str() {
            changed.push(format!("name {current_name} -> {name}"));
            partial.name = Some(name.to_string());
        }
    }
    match data.description.as_deref().map(str::trim) {
        Some(text) if text.chars().count() > 1024 => {
            return Err(revolt_result::failed_validation(vec![
                revolt_result::ValidationProblem::length("description", 0, 1024),
            ]));
        }
        Some("") => {
            if current_description.is_some() {
                changed.push("description removed".to_string());
                remove.push(FieldsChannel::Description);
            }
        }
        Some(text) => {
            if current_description.as_deref() != Some(text) {
                changed.push("description".to_string());
                partial.description = Some(text.to_string());
            }
        }
        None => {}
    }
    if let Some(nsfw) = data.nsfw.filter(|n| n != current_nsfw) {
        changed.push(format!("nsfw {nsfw}"));
        partial.nsfw = Some(nsfw);
    }
    if changed.is_empty() {
        return Err(invalid("nothing would change"));
    }
    let mut record = staff.record("staff.server.channel.edit", Some(StaffPermission::ServersRestrict));
    record.target_kind = Some("server".to_string());
    record.target_id = Some(id.to_string());
    record.reason = Some(why);
    record.summary = Some(format!("channel {channel_id}: {}", changed.join("; ")).chars().take(300).collect());
    audited(db, record, channel.update(db, partial, remove)).await?;
    channel_row(&channel).map(Json).ok_or_else(|| create_error!(NotFound))
}

/// # Delete a channel (Owner only)
///
/// Never in an official server. Its messages go with it.
#[post("/servers/<id>/channels/<channel_id>/delete", data = "<data>")]
pub async fn delete_channel(
    db: &State<Database>,
    voice_client: &State<VoiceClient>,
    staff: StaffContext,
    id: &str,
    channel_id: &str,
    data: Form<super::DataReason, may::Own>,
) -> Result<()> {
    staff.require_owner_step_up(db).await?;
    let why = reason(&data.reason)?;
    let server = db.fetch_server(id).await?;
    let channel = server_channel(db, id, channel_id).await?;
    let mut record = staff.record("staff.server.channel.delete", None);
    record.target_kind = Some("server".to_string());
    record.target_id = Some(server.id.clone());
    if server.flags.unwrap_or_default() & SERVER_FLAG_OFFICIAL != 0 {
        record.summary = Some(format!("channel {channel_id} of an official server"));
        revolt_database::record_platform_audit(db, record, revolt_database::AuditOutcome::Denied).await?;
        return Err(create_error!(NotPrivileged));
    }
    let name = match &channel {
        Channel::TextChannel { name, .. } => name.clone(),
        _ => String::new(),
    };
    record.reason = Some(why);
    record.summary = Some(format!("channel {channel_id} ({name})").chars().take(300).collect());
    audited(db, record, async {
        channel.delete(db).await?;
        revolt_database::repoint_vanity_after_channel_delete(db, &server.id, channel.id()).await?;
        Ok(())
    })
    .await?;
    // a voice room of the channel closes too (best effort: it is gone)
    if let Err(error) = delete_voice_channel(voice_client, &UserVoiceChannel::from_channel(&channel)).await {
        log::warn!("voice room of a deleted channel: {:?}", error.error_type);
    }
    Ok(())
}
