//! Discover approval in the admin console. Servers and bots appear on
//! Discover only after a reviewer approves their request. Same decision
//! logic as `/discover/requests` (which stays limited to `privileged`
//! accounts), reached through a staff session:
//!
//! - `platform.servers.read`: see the queue, and one request with the
//!   server or bot it is about
//! - `platform.servers.restrict`: approve, deny, remove, feature
//!
//! Every decision is written to the platform audit log first.

use revolt_database::{
    AuditOutcome, Database, DiscoverRequestType, StaffPermission, record_platform_audit,
};
use revolt_models::v0::{
    DataDiscoverDecision, DiscoverDecision, DiscoverQueueEntry, DiscoverRequest, SafetyTargetKind,
};
use revolt_result::{Result, create_error};
use rocket::{State, serde::json::Json};
use serde::Serialize;

use super::form::{may, Form};
use super::StaffContext;
use super::bots::{BotDetail, bot_detail};
use super::platform::{ChannelSummary, ordered_channels};
use crate::routes::discover::{decide::{decide_request, own_listing}, queue::queue_entries};

/// # Discover queue
///
/// Requests waiting for a decision (pending or under review).
#[get("/discover/requests")]
pub async fn requests(
    db: &State<Database>,
    staff: StaffContext,
) -> Result<Json<Vec<DiscoverQueueEntry>>> {
    requests_core(db, &staff).await.map(Json)
}

/// The console's `requests`, for any caller holding a [`StaffContext`]
/// (the console route and Zrzur Desk): the same checks and records
pub(super) async fn requests_core(
    db: &Database,
    staff: &StaffContext,
) -> Result<Vec<DiscoverQueueEntry>> {
    staff.require(db, StaffPermission::ServersRead).await?;
    queue_entries(db).await
}

/// A server or bot listed on Discover now
#[derive(Serialize)]
pub struct ListedEntry {
    /// `Server` or `Bot`
    pub kind: &'static str,
    /// Server or bot id
    pub id: String,
    /// Server name or bot username
    pub name: String,
    /// Description shown on Discover
    pub description: Option<String>,
    /// File id of the icon or avatar
    pub icon: Option<String>,
    /// Owner's user id
    pub owner: String,
    /// Approximate members (servers) or server count (bots)
    pub count: i64,
    /// Whether a Discover request is on file (the Remove decision needs one)
    pub has_request: bool,
    /// Whether moderators feature it
    pub featured: bool,
}

/// # Listed on Discover
///
/// Every server and bot shown on Discover now (newest first), optionally
/// filtered by server name, so the team can see and remove them.
#[get("/discover/listed?<q>")]
pub async fn listed(
    db: &State<Database>,
    staff: StaffContext,
    q: Option<&str>,
) -> Result<Json<Vec<ListedEntry>>> {
    staff.require(db, StaffPermission::ServersRead).await?;
    let query = q.map(str::trim).filter(|q| !q.is_empty());
    let mut entries = Vec::new();
    // every lookup is one query for the whole list (member counts come from
    // the shared cache, read side by side)
    let servers = db.fetch_discoverable_servers(query, 500, 0).await?;
    let server_ids: Vec<String> = servers.iter().map(|s| s.id.clone()).collect();
    let requests = db
        .fetch_discover_requests_by_item_ids(DiscoverRequestType::Server, &server_ids)
        .await?;
    let counts =
        futures::future::join_all(servers.iter().map(|s| s.get_approximate_member_count(db))).await;
    for (server, count) in servers.into_iter().zip(counts) {
        let request = requests.iter().find(|r| r.request_id == server.id);
        entries.push(ListedEntry {
            has_request: request.is_some(),
            featured: request.is_some_and(|r| r.featured),
            kind: "Server",
            count: count as i64,
            id: server.id,
            name: server.name,
            description: server.description,
            icon: server.icon.map(|file| file.id),
            owner: server.owner,
        });
    }
    let needle = query.map(str::to_lowercase);
    let bots = db.fetch_discoverable_bots(500).await?;
    let bot_ids: Vec<String> = bots.iter().map(|b| b.id.clone()).collect();
    let users = db.fetch_users(&bot_ids).await?;
    let requests = db
        .fetch_discover_requests_by_item_ids(DiscoverRequestType::Bot, &bot_ids)
        .await?;
    let counts = db.staff_server_counts(&bot_ids).await?;
    for bot in bots {
        let Some(user) = users.iter().find(|u| u.id == bot.id).cloned() else {
            continue;
        };
        if let Some(needle) = &needle {
            if !user.username.to_lowercase().contains(needle.as_str()) {
                continue;
            }
        }
        let request = requests.iter().find(|r| r.request_id == bot.id);
        entries.push(ListedEntry {
            has_request: request.is_some(),
            featured: request.is_some_and(|r| r.featured),
            kind: "Bot",
            count: counts.get(&bot.id).copied().unwrap_or(0) as i64,
            id: bot.id,
            name: user.username,
            description: user
                .profile
                .as_ref()
                .and_then(|profile| profile.public_content())
                .map(str::to_string),
            icon: user.avatar.map(|file| file.id),
            owner: bot.owner,
        });
    }
    Ok(Json(entries))
}

/// A category of a server and the ids of its channels
#[derive(Serialize)]
pub struct DiscoverCategory {
    pub id: String,
    pub title: String,
    pub channels: Vec<String>,
}

/// The server a Discover request is about
#[derive(Serialize)]
pub struct DiscoverServer {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    /// File id of the icon
    pub icon: Option<String>,
    /// File id of the banner
    pub banner: Option<String>,
    pub owner_id: String,
    pub owner_name: Option<String>,
    pub members: usize,
    /// From the id
    pub created_at: Option<i64>,
    pub nsfw: bool,
    pub flags: i32,
    pub discoverable: bool,
    pub channels: Vec<ChannelSummary>,
    pub categories: Vec<DiscoverCategory>,
}

/// One Discover request with what it is about
#[derive(Serialize)]
pub struct DiscoverRequestDetail {
    pub request: DiscoverRequest,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub server: Option<DiscoverServer>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bot: Option<BotDetail>,
    /// Safety cases about the server or bot
    pub reports_about: usize,
}

/// # One Discover request
///
/// The request (the open one, or the latest for that server or bot) with
/// the server or bot it is about.
#[get("/discover/requests/<kind>/<id>")]
pub async fn detail(
    db: &State<Database>,
    staff: StaffContext,
    kind: &str,
    id: &str,
) -> Result<Json<DiscoverRequestDetail>> {
    detail_core(db, &staff, kind, id).await.map(Json)
}

/// See [`detail`]
pub(super) async fn detail_core(
    db: &Database,
    staff: &StaffContext,
    kind: &str,
    id: &str,
) -> Result<DiscoverRequestDetail> {
    staff.require(db, StaffPermission::ServersRead).await?;
    let request_type = match kind {
        "server" => DiscoverRequestType::Server,
        "bot" => DiscoverRequestType::Bot,
        _ => return Err(create_error!(InvalidOperation)),
    };
    let request: DiscoverRequest = db
        .fetch_discover_request_by_item_id(request_type, id)
        .await?
        .into();
    if kind == "bot" {
        let bot = bot_detail(db, id).await?;
        return Ok(DiscoverRequestDetail {
            request,
            server: None,
            reports_about: bot.reports_about,
            bot: Some(bot),
        });
    }
    let server = db.fetch_server(id).await?;
    let owner_name = db
        .fetch_user(&server.owner)
        .await
        .ok()
        .map(|u| revolt_models::v0::user_handle(&u.username, &u.discriminator));
    let channels = db
        .fetch_channels(&server.channels)
        .await
        .unwrap_or_default();
    let reports_about = db
        .fetch_safety_cases_for_target(SafetyTargetKind::Server, &server.id, 100)
        .await
        .map(|c| c.len())
        .unwrap_or(0);
    Ok(DiscoverRequestDetail {
        request,
        bot: None,
        reports_about,
        server: Some(DiscoverServer {
            members: db.fetch_member_count(&server.id).await.unwrap_or(0),
            created_at: ulid::Ulid::from_string(&server.id)
                .ok()
                .map(|u| u.timestamp_ms() as i64),
            channels: ordered_channels(&server, &channels),
            categories: server
                .categories
                .clone()
                .unwrap_or_default()
                .into_iter()
                .map(|c| DiscoverCategory {
                    id: c.id,
                    title: c.title,
                    channels: c.channels,
                })
                .collect(),
            icon: server.icon.as_ref().map(|f| f.id.clone()),
            banner: server.banner.as_ref().map(|f| f.id.clone()),
            owner_name,
            owner_id: server.owner.clone(),
            nsfw: server.nsfw,
            flags: server.flags.unwrap_or(0),
            discoverable: server.discoverable,
            description: server.description.clone(),
            name: server.name.clone(),
            id: server.id.clone(),
        }),
    })
}

/// # Decide a Discover request
///
/// Approve (lists it), deny (the owner may apply again), remove (unlists;
/// the owner must contact support) or mark as under review. Denying and
/// removing need a reason, which the owner sees.
#[post("/discover/requests/<kind>/<id>", data = "<data>")]
pub async fn decide(
    db: &State<Database>,
    staff: StaffContext,
    kind: &str,
    id: &str,
    data: Form<DataDiscoverDecision, may::ReviewDiscover>,
) -> Result<()> {
    decide_core(db, &staff, kind, id, data.into_inner()).await
}

/// The console's `decide`, for any caller holding a [`StaffContext`]
/// (the console route and Zrzur Desk): the same checks and records
pub(super) async fn decide_core(
    db: &Database,
    staff: &StaffContext,
    kind: &str,
    id: &str,
    data: DataDiscoverDecision,
) -> Result<()> {
    staff.require(db, StaffPermission::ReviewsDiscover).await?;
    let request_type = match kind {
        "server" => DiscoverRequestType::Server,
        "bot" => DiscoverRequestType::Bot,
        _ => return Err(create_error!(InvalidOperation)),
    };
    let reason = data
        .reason
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if matches!(
        data.decision,
        Some(DiscoverDecision::Deny | DiscoverDecision::Remove)
    ) && reason.is_none_or(|r| r.chars().count() < 3)
    {
        return Err(revolt_result::failed_validation(vec![
            revolt_result::ValidationProblem::length("reason", 3, 300),
        ]));
    }
    // the owner reads it, the audit log keeps it: 300 at most
    if reason.is_some_and(|r| r.chars().count() > 300) {
        return Err(revolt_result::failed_validation(vec![
            revolt_result::ValidationProblem::length("reason", 3, 300),
        ]));
    }
    // the request must exist before we log deciding it
    db.fetch_discover_request_by_item_id(request_type, id)
        .await?;

    let mut record = staff.record(
        "staff.discover.decide",
        Some(StaffPermission::ServersRestrict),
    );
    record.target_kind = Some(kind.to_string());
    record.target_id = Some(id.to_string());
    record.reason = reason.map(|r| r.chars().take(500).collect());
    record.summary = Some(format!(
        "{}{}",
        data.decision
            .as_ref()
            .map(|d| format!("{d:?}"))
            .unwrap_or_else(|| "-".to_string()),
        data.featured
            .map(|f| format!(" featured={f}"))
            .unwrap_or_default()
    ));
    if own_listing(db, &staff.user.id, kind, id).await {
        record_platform_audit(db, record, AuditOutcome::Denied).await?;
        return Err(create_error!(NotPrivileged));
    }
    record_platform_audit(db, record.clone(), AuditOutcome::Success).await?;
    if let Err(error) = decide_request(db, kind, id, data).await {
        let mut failed = record;
        failed.summary = Some(
            format!("{:?}", error.error_type)
                .chars()
                .take(200)
                .collect(),
        );
        let _ = record_platform_audit(db, failed, AuditOutcome::Failed).await;
        return Err(error);
    }
    Ok(())
}
