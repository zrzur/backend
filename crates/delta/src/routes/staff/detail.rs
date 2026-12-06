//! More of what the admin console's detail pages show, read-only: a
//! server's invites, bots, role member counts and reports, and the servers
//! and bots of an account. Every list is bounded (a page never loads all of
//! a server's members or messages), and nothing secret is returned: no
//! tokens, no invite secrets beyond the public code, no emails.

use std::collections::BTreeMap;

use revolt_database::{Database, Invite, StaffPermission};
use revolt_models::v0::SafetyTargetKind;
use revolt_result::Result;
use rocket::{State, serde::json::Json};
use serde::Serialize;
use ulid::Ulid;

use super::StaffContext;

/// Most rows a detail list returns
const LIST_MAX: usize = 100;
/// Members one census reads (20 pages of 100): the answer says whether it
/// reached the end
const CENSUS_MEMBERS_MAX: usize = 2000;
const CENSUS_PAGE: i64 = 100;

fn created_at(id: &str) -> Option<i64> {
    Ulid::from_string(id).ok().map(|u| u.timestamp_ms() as i64)
}

fn handle(user: &revolt_database::User) -> String {
    revolt_models::v0::user_handle(&user.username, &user.discriminator)
}

// ---- a server's invites ----

#[derive(Serialize)]
pub struct InviteRow {
    pub code: String,
    pub channel_id: String,
    pub creator_id: String,
    pub creator_username: Option<String>,
    pub uses: u64,
    pub max_uses: Option<u64>,
    /// Milliseconds
    pub expires_at: Option<i64>,
    /// A custom invite link
    pub vanity: bool,
    pub created_at: Option<i64>,
}

/// # A server's invites
///
/// At most 100, newest first.
#[get("/servers/<id>/invites")]
pub async fn invites(
    db: &State<Database>,
    staff: StaffContext,
    id: &str,
) -> Result<Json<Vec<InviteRow>>> {
    staff.require(db, StaffPermission::ServersRead).await?;
    let server = db.fetch_server(id).await?;
    let mut found = db.fetch_invites_for_server(&server.id).await?;
    found.sort_by(|a, b| invite_code(b).cmp(invite_code(a)));
    found.truncate(LIST_MAX);
    let creators: Vec<String> = found
        .iter()
        .filter_map(|i| match i {
            Invite::Server { creator, .. } => Some(creator.clone()),
            _ => None,
        })
        .collect();
    let users = db.fetch_users(&creators).await.unwrap_or_default();
    Ok(Json(
        found
            .into_iter()
            .filter_map(|invite| match invite {
                Invite::Server {
                    code,
                    creator,
                    channel,
                    max_uses,
                    uses,
                    expires,
                    vanity,
                    ..
                } => Some(InviteRow {
                    creator_username: users
                        .iter()
                        .find(|u| u.id == creator)
                        .map(handle),
                    created_at: created_at(&code),
                    expires_at: expires.map(|t| {
                        t.duration_since(revolt_database::iso8601_timestamp::Timestamp::UNIX_EPOCH)
                            .whole_milliseconds() as i64
                    }),
                    code,
                    channel_id: channel,
                    creator_id: creator,
                    uses,
                    max_uses,
                    vanity,
                }),
                _ => None,
            })
            .collect(),
    ))
}

fn invite_code(invite: &Invite) -> &str {
    match invite {
        Invite::Server { code, .. } | Invite::Group { code, .. } => code,
    }
}

// ---- a server's bots and role member counts ----

#[derive(Serialize)]
pub struct ServerBotRow {
    pub id: String,
    pub username: String,
    pub discriminator: String,
    pub owner_id: Option<String>,
    /// Milliseconds
    pub joined_at: i64,
}

#[derive(Serialize)]
pub struct ServerCensus {
    /// Members read for this answer (at most 2000)
    pub scanned: usize,
    /// All members were read: the counts are exact
    pub complete: bool,
    /// Members holding each role, by role id
    pub role_members: BTreeMap<String, usize>,
    pub bots: Vec<ServerBotRow>,
}

/// # Bots and role member counts of a server
///
/// Reads the first 2000 members; `complete` says whether that was all of
/// them, otherwise the counts are lower bounds.
#[get("/servers/<id>/census")]
pub async fn census(
    db: &State<Database>,
    staff: StaffContext,
    id: &str,
) -> Result<Json<ServerCensus>> {
    staff.require(db, StaffPermission::ServersRead).await?;
    let server = db.fetch_server(id).await?;
    let mut out = ServerCensus {
        scanned: 0,
        complete: false,
        role_members: BTreeMap::new(),
        bots: vec![],
    };
    let mut after: Option<String> = None;
    loop {
        let page = db
            .fetch_members_page(&server.id, after.as_deref(), CENSUS_PAGE)
            .await?;
        let short = (page.len() as i64) < CENSUS_PAGE;
        let ids: Vec<String> = page.iter().map(|m| m.id.user.clone()).collect();
        let users = db.fetch_users(&ids).await.unwrap_or_default();
        for member in &page {
            for role in &member.roles {
                *out.role_members.entry(role.clone()).or_default() += 1;
            }
            let Some(user) = users.iter().find(|u| u.id == member.id.user) else {
                continue;
            };
            if let Some(bot) = &user.bot {
                out.bots.push(ServerBotRow {
                    id: user.id.clone(),
                    username: user.username.clone(),
                    discriminator: user.discriminator.clone(),
                    owner_id: Some(bot.owner.clone()),
                    joined_at: member
                        .joined_at
                        .duration_since(revolt_database::iso8601_timestamp::Timestamp::UNIX_EPOCH)
                        .whole_milliseconds() as i64,
                });
            }
        }
        out.scanned += page.len();
        after = page.last().map(|m| m.id.user.clone());
        if short || after.is_none() {
            out.complete = true;
            break;
        }
        if out.scanned >= CENSUS_MEMBERS_MAX {
            break;
        }
    }
    Ok(Json(out))
}

// ---- reports about a server ----

#[derive(Serialize)]
pub struct CaseRow {
    pub id: String,
    pub reference: String,
    pub category: serde_json::Value,
    pub status: serde_json::Value,
    pub priority: serde_json::Value,
    pub created_at: i64,
}

/// # Reports about a server
///
/// The newest 50, with the status of each.
#[get("/servers/<id>/reports")]
pub async fn server_reports(
    db: &State<Database>,
    staff: StaffContext,
    id: &str,
) -> Result<Json<Vec<CaseRow>>> {
    staff.require(db, StaffPermission::ReportsRead).await?;
    let server = db.fetch_server(id).await?;
    let mut cases = db
        .fetch_safety_cases_for_target(SafetyTargetKind::Server, &server.id, 50)
        .await?;
    cases.sort_by(|a, b| b.created_at.cmp(&a.created_at));
    Ok(Json(
        cases
            .into_iter()
            .take(50)
            .map(|c| CaseRow {
                id: c.id,
                reference: c.reference,
                category: serde_json::to_value(c.category).unwrap_or_default(),
                status: serde_json::to_value(c.status).unwrap_or_default(),
                priority: serde_json::to_value(c.priority).unwrap_or_default(),
                created_at: c.created_at,
            })
            .collect(),
    ))
}

// ---- an account's servers and bots ----

#[derive(Serialize)]
pub struct UserServerRow {
    pub id: String,
    pub name: String,
    pub icon: Option<String>,
    pub owner: bool,
    pub flags: i32,
}

#[derive(Serialize)]
pub struct UserBotRow {
    pub id: String,
    pub username: String,
    pub discriminator: String,
    pub public: bool,
    pub discoverable: bool,
}

#[derive(Serialize)]
pub struct UserOverview {
    /// Servers the account owns (at most 100)
    pub owned: Vec<UserServerRow>,
    /// Other servers the account is in (at most 100)
    pub member_of: Vec<UserServerRow>,
    /// How many servers the account is in, in all
    pub member_of_total: usize,
    pub bots: Vec<UserBotRow>,
}

fn server_row(server: &revolt_database::Server, owner: bool) -> UserServerRow {
    UserServerRow {
        id: server.id.clone(),
        name: server.name.clone(),
        icon: server.icon.as_ref().map(|f| f.id.clone()),
        owner,
        flags: server.flags.unwrap_or_default(),
    }
}

/// # The servers and bots of an account
///
/// Names and ids only; bot tokens are never part of it.
#[get("/users/<id>/overview")]
pub async fn user_overview(
    db: &State<Database>,
    staff: StaffContext,
    id: &str,
) -> Result<Json<UserOverview>> {
    staff.require(db, StaffPermission::UsersRead).await?;
    let user = db.fetch_user(id).await?;
    let owned: Vec<_> = db
        .fetch_owned_servers(&user.id)
        .await?
        .into_iter()
        .take(LIST_MAX)
        .collect();
    let memberships = db.fetch_all_memberships(&user.id).await?;
    let member_of_total = memberships.len();
    let ids: Vec<String> = memberships
        .iter()
        .map(|m| m.id.server.clone())
        .filter(|s| !owned.iter().any(|o| &o.id == s))
        .take(LIST_MAX)
        .collect();
    let others = if ids.is_empty() {
        vec![]
    } else {
        db.fetch_servers(&ids).await.unwrap_or_default()
    };
    let bots = db.fetch_bots_by_user(&user.id).await.unwrap_or_default();
    let bot_ids: Vec<String> = bots.iter().take(LIST_MAX).map(|b| b.id.clone()).collect();
    let bot_users = db.fetch_users(&bot_ids).await.unwrap_or_default();
    Ok(Json(UserOverview {
        owned: owned.iter().filter(|s| s.owner == user.id).map(|s| server_row(s, true)).collect(),
        member_of: others
            .iter()
            .filter(|s| s.owner != user.id)
            .map(|s| server_row(s, false))
            .collect(),
        member_of_total,
        bots: bots
            .iter()
            .take(LIST_MAX)
            .filter_map(|bot| {
                let u = bot_users.iter().find(|u| u.id == bot.id)?;
                Some(UserBotRow {
                    id: bot.id.clone(),
                    username: u.username.clone(),
                    discriminator: u.discriminator.clone(),
                    public: bot.public,
                    discoverable: bot.discoverable,
                })
            })
            .collect(),
    }))
}
