//! Platform statistics, user and server directories, and system health for
//! the admin console. Read-only, except ending a user's sessions and the
//! Owners' edits of an account's profile or a server (Owner only, a fresh
//! step-up and a reason, written to the audit log first). Counts
//! use the `_id` index (ULID ids carry their creation time) or estimated
//! collection sizes, never a scan of messages.

use std::collections::HashMap;
use std::hash::Hash;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use redis_kiss::{AsyncCommands, get_connection};
use revolt_database::{
    AuditOutcome, Channel, Database, FieldsServer, FieldsUser, File, PartialServer, PartialUser, Server,
    StaffCounted, StaffDbStats, StaffPermission, User, is_ulid, record_platform_audit, staff_now,
};
use revolt_models::v0::{SafetyTargetKind, UserFlags};
use revolt_result::{Result, create_error};
use rocket::{State, serde::json::Json};
use serde::Serialize;
use ulid::Ulid;

use super::form::{may, Form};
use super::audited::audited;
use super::{DataReason, StaffContext, reason};

static STARTED_AT: OnceLock<i64> = OnceLock::new();

/// Remember when the API started (called when routes are mounted)
pub fn mark_started() {
    STARTED_AT.get_or_init(staff_now);
}

/// When the API started, if known
pub(super) fn started_at() -> Option<i64> {
    STARTED_AT.get().copied()
}

/// How long the dashboard's numbers are kept, per process: they are counts
/// over whole collections, so many staff opening the dashboard at once
/// share one reading a minute. Tests read fresh numbers.
#[cfg(not(test))]
const STATS_TTL: Duration = Duration::from_secs(60);
#[cfg(test)]
const STATS_TTL: Duration = Duration::ZERO;

/// A per-process cache of values that may be `ttl` old
type TtlCache<K, V> = OnceLock<Mutex<HashMap<K, (Instant, V)>>>;

/// The value kept under `key`, if it is younger than `ttl`
fn cache_get<K: Eq + Hash, V: Clone>(cache: &TtlCache<K, V>, key: &K, ttl: Duration) -> Option<V> {
    let map = cache.get_or_init(Default::default).lock().ok()?;
    map.get(key)
        .filter(|(at, _)| at.elapsed() < ttl)
        .map(|(_, value)| value.clone())
}

/// Keep `value` under `key` (old entries go, so the cache stays small)
fn cache_put<K: Eq + Hash, V>(cache: &TtlCache<K, V>, key: K, value: V, ttl: Duration) {
    if let Ok(mut map) = cache.get_or_init(Default::default).lock() {
        map.retain(|_, (at, _)| at.elapsed() < ttl);
        map.insert(key, (Instant::now(), value));
    }
}

static STATS_CACHE: TtlCache<(), PlatformStats> = OnceLock::new();
static DAILY_CACHE: TtlCache<(&'static str, i64), Vec<DayCount>> = OnceLock::new();
static MONTHLY_CACHE: TtlCache<i64, Vec<MonthCount>> = OnceLock::new();

#[cfg(test)]
mod cache_test {
    use super::*;

    #[test]
    fn values_are_kept_for_their_time_only() {
        static CACHE: TtlCache<u8, u32> = OnceLock::new();
        cache_put(&CACHE, 1, 7, Duration::from_secs(60));
        assert_eq!(cache_get(&CACHE, &1, Duration::from_secs(60)), Some(7));
        assert_eq!(cache_get(&CACHE, &2, Duration::from_secs(60)), None);
        assert_eq!(cache_get(&CACHE, &1, Duration::ZERO), None, "too old");
    }
}

const HOUR: i64 = 60 * 60 * 1000;
const DAY: i64 = 24 * HOUR;

/// The smallest ULID created at `ms`: `_id >= ulid_at(t)` means "created at or after t"
fn ulid_at(ms: i64) -> String {
    Ulid::from_parts(ms.max(0) as u64, 0).to_string()
}

/// Creation time of a ULID id
fn created_at(id: &str) -> Option<i64> {
    Ulid::from_string(id).ok().map(|u| u.timestamp_ms() as i64)
}

/// `YYYY-MM-DD` of a day number since 1970-01-01 (proleptic Gregorian)
fn utc_date(days: i64) -> String {
    // Howard Hinnant's civil_from_days
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    format!("{y:04}-{m:02}-{d:02}")
}

#[cfg(test)]
mod date_test {
    #[test]
    fn utc_dates() {
        assert_eq!(super::utc_date(0), "1970-01-01");
        assert_eq!(super::utc_date(20_392), "2025-10-31");
        assert_eq!(super::utc_date(11_016), "2000-02-29");
    }
}

async fn count_since(db: &Database, what: StaffCounted, since: i64) -> Result<u64> {
    db.staff_count(what, Some(&ulid_at(since)), None).await
}

/// Distinct users with at least one live connection (Redis `online` set)
pub(super) async fn online_users() -> Option<u64> {
    let conn = get_connection().await.ok()?;
    let mut conn = conn.into_inner();
    conn.scard::<_, u64>("online").await.ok()
}

// ---- dashboard ----

#[derive(Serialize, Clone)]
pub struct CountWindow {
    pub total: u64,
    pub last_24h: u64,
    pub last_7d: u64,
    pub last_30d: u64,
}

#[derive(Serialize, Clone)]
pub struct KindCount {
    pub kind: String,
    pub count: u64,
}

#[derive(Serialize, Clone)]
pub struct PlatformStats {
    pub generated_at: i64,
    /// All windows are rolling, in UTC
    pub users: CountWindow,
    /// `None` when the presence store can't be reached
    pub online_users: Option<u64>,
    pub servers: CountWindow,
    pub channels_total: u64,
    pub channels_by_type: Vec<KindCount>,
    pub messages_last_hour: u64,
    pub messages_last_24h: u64,
    /// Only for staff who may read reports
    pub open_reports: Option<u64>,
    /// All bots (estimated)
    pub bots_total: u64,
    /// Voice rooms open now, summed over every LiveKit node; `None` when no
    /// node answers
    pub voice_rooms: Option<VoiceNow>,
}

/// Voice rooms and the people in them, over every LiveKit node
#[derive(Serialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VoiceNow {
    pub rooms: u64,
    pub participants: u64,
}

/// How long one LiveKit node may take to answer
pub(super) const VOICE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);

/// Each configured LiveKit node's rooms now (`None` for a node that did
/// not answer in time), by node name, asked in parallel. Only the node's
/// name leaves this function: never its address, key or an error text.
pub(super) async fn voice_per_node() -> Vec<(String, Option<VoiceNow>, u64)> {
    let client = revolt_database::voice::VoiceClient::from_revolt_config().await;
    let mut names: Vec<&String> = client.rooms.keys().collect();
    names.sort();
    let asks = names.into_iter().map(|name| {
        let room = &client.rooms[name];
        async move {
            let start = Instant::now();
            let answer = tokio::time::timeout(VOICE_TIMEOUT, room.client.list_rooms(Vec::new())).await;
            let ms = start.elapsed().as_millis() as u64;
            let now = match answer {
                Ok(Ok(rooms)) => Some(VoiceNow {
                    rooms: rooms.len() as u64,
                    participants: rooms.iter().map(|r| r.num_participants as u64).sum(),
                }),
                _ => None,
            };
            (name.clone(), now, ms)
        }
    });
    futures::future::join_all(asks).await
}

/// The sum over every node that answered; `None` when none did
pub(super) async fn voice_now() -> Option<VoiceNow> {
    let nodes = voice_per_node().await;
    let answered: Vec<VoiceNow> = nodes.into_iter().filter_map(|(_, now, _)| now).collect();
    if answered.is_empty() {
        return None;
    }
    Some(VoiceNow {
        rooms: answered.iter().map(|v| v.rooms).sum(),
        participants: answered.iter().map(|v| v.participants).sum(),
    })
}

async fn window(db: &Database, what: StaffCounted, now: i64) -> Result<CountWindow> {
    Ok(CountWindow {
        total: db.staff_count(what, None, None).await?,
        last_24h: count_since(db, what, now - DAY).await?,
        last_7d: count_since(db, what, now - 7 * DAY).await?,
        last_30d: count_since(db, what, now - 30 * DAY).await?,
    })
}

/// # Platform statistics
#[get("/stats")]
pub async fn stats(db: &State<Database>, staff: StaffContext) -> Result<Json<PlatformStats>> {
    stats_core(db, &staff).await.map(Json)
}

/// The overview numbers, with the permission check, for any caller that
/// holds a [`StaffContext`]: the console route and the desk's overview
pub(crate) async fn stats_core(db: &Database, staff: &StaffContext) -> Result<PlatformStats> {
    staff.require(db, StaffPermission::DashboardRead).await?;
    let mut stats = match cache_get(&STATS_CACHE, &(), STATS_TTL) {
        Some(stats) => stats,
        None => {
            let stats = read_stats(db).await?;
            cache_put(&STATS_CACHE, (), stats.clone(), STATS_TTL);
            stats
        }
    };
    if !staff.has(StaffPermission::ReportsRead) {
        stats.open_reports = None;
    }
    Ok(stats)
}

/// The dashboard's numbers, read now (every count, the open cases too: the
/// caller drops what the reader may not see)
async fn read_stats(db: &Database) -> Result<PlatformStats> {
    let now = staff_now();
    let channels_by_type: Vec<KindCount> = db
        .staff_channel_types()
        .await?
        .into_iter()
        .map(|(kind, count)| KindCount { kind, count })
        .collect();
    Ok(PlatformStats {
        generated_at: now,
        users: window(db, StaffCounted::Users, now).await?,
        online_users: online_users().await,
        servers: window(db, StaffCounted::Servers, now).await?,
        channels_total: channels_by_type.iter().map(|k| k.count).sum(),
        channels_by_type,
        messages_last_hour: count_since(db, StaffCounted::Messages, now - HOUR).await?,
        messages_last_24h: count_since(db, StaffCounted::Messages, now - DAY).await?,
        open_reports: Some(db.staff_open_safety_cases().await?),
        bots_total: db.staff_count(StaffCounted::Bots, None, None).await?,
        voice_rooms: voice_now().await,
    })
}

#[derive(Serialize, Clone)]
pub struct DayCount {
    /// UTC day, `YYYY-MM-DD`
    pub day: String,
    pub start: i64,
    pub count: u64,
}

/// # New users, servers or messages per UTC day
#[get("/stats/daily?<metric>&<days>")]
pub async fn daily(
    db: &State<Database>,
    staff: StaffContext,
    metric: &str,
    days: Option<u32>,
) -> Result<Json<Vec<DayCount>>> {
    staff.require(db, StaffPermission::AnalyticsRead).await?;
    let what = match metric {
        "users" => StaffCounted::Users,
        "servers" => StaffCounted::Servers,
        "messages" => StaffCounted::Messages,
        _ => {
            return Err(create_error!(FailedValidation {
                error: "metric must be users, servers or messages".to_string()
            }));
        }
    };
    let days = days.unwrap_or(30).clamp(1, 90) as i64;
    let key = (what.collection(), days);
    if let Some(out) = cache_get(&DAILY_CACHE, &key, STATS_TTL) {
        return Ok(Json(out));
    }
    let today = staff_now() / DAY * DAY;
    let mut out = Vec::with_capacity(days as usize);
    for i in (0..days).rev() {
        let start = today - i * DAY;
        let count = db
            .staff_count(what, Some(&ulid_at(start)), Some(&ulid_at(start + DAY)))
            .await?;
        out.push(DayCount {
            day: utc_date(start / DAY),
            start,
            count,
        });
    }
    cache_put(&DAILY_CACHE, key, out.clone(), STATS_TTL);
    Ok(Json(out))
}

/// Day number (since 1970-01-01) of a UTC date (proleptic Gregorian)
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    // Howard Hinnant's days_from_civil
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Year and month of a day number
fn year_month(days: i64) -> (i64, i64) {
    let date = utc_date(days);
    let y = date[..date.len() - 6].parse().unwrap_or(1970);
    let m = date[date.len() - 5..date.len() - 3].parse().unwrap_or(1);
    (y, m)
}

/// The month `back` months before `(y, m)`
fn months_back(y: i64, m: i64, back: i64) -> (i64, i64) {
    let index = y * 12 + (m - 1) - back;
    (index.div_euclid(12), index.rem_euclid(12) + 1)
}

#[cfg(test)]
mod month_test {
    #[test]
    fn months() {
        assert_eq!(super::days_from_civil(1970, 1, 1), 0);
        assert_eq!(super::days_from_civil(2025, 10, 31), 20_392);
        assert_eq!(super::days_from_civil(2000, 2, 29), 11_016);
        assert_eq!(super::year_month(20_392), (2025, 10));
        assert_eq!(super::months_back(2026, 1, 1), (2025, 12));
        assert_eq!(super::months_back(2026, 11, 23), (2024, 12));
    }
}

#[derive(Serialize, Clone)]
pub struct MonthCount {
    /// UTC month, `YYYY-MM`
    pub month: String,
    /// The month's first moment, in seconds
    pub start: i64,
    pub users: u64,
    pub servers: u64,
    pub messages: u64,
    pub bots: u64,
}

/// # What was created each UTC month
///
/// Oldest month first; the current month counts up to now. `months` is 1
/// to 24 (12 when absent).
#[get("/stats/monthly?<months>")]
pub async fn monthly(
    db: &State<Database>,
    staff: StaffContext,
    months: Option<u32>,
) -> Result<Json<Vec<MonthCount>>> {
    staff.require(db, StaffPermission::AnalyticsRead).await?;
    let months = months.unwrap_or(12).clamp(1, 24) as i64;
    if let Some(out) = cache_get(&MONTHLY_CACHE, &months, STATS_TTL) {
        return Ok(Json(out));
    }
    let (year, month) = year_month(staff_now().div_euclid(DAY));
    let mut out = Vec::with_capacity(months as usize);
    for back in (0..months).rev() {
        let (y, m) = months_back(year, month, back);
        let (ny, nm) = months_back(y, m, -1);
        let start = days_from_civil(y, m, 1) * DAY;
        let end = days_from_civil(ny, nm, 1) * DAY;
        let (from, to) = (ulid_at(start), ulid_at(end));
        let mut counts = [0u64; 4];
        for (i, what) in [
            StaffCounted::Users,
            StaffCounted::Servers,
            StaffCounted::Messages,
            StaffCounted::Bots,
        ]
        .into_iter()
        .enumerate()
        {
            counts[i] = db.staff_count(what, Some(&from), Some(&to)).await?;
        }
        out.push(MonthCount {
            month: format!("{y:04}-{m:02}"),
            start: start / 1000,
            users: counts[0],
            servers: counts[1],
            messages: counts[2],
            bots: counts[3],
        });
    }
    cache_put(&MONTHLY_CACHE, months, out.clone(), STATS_TTL);
    Ok(Json(out))
}

// ---- users ----

#[derive(Serialize)]
pub struct UserRow {
    pub id: String,
    pub username: String,
    pub discriminator: String,
    pub display_name: Option<String>,
    pub created_at: Option<i64>,
    pub bot: bool,
    pub suspended: bool,
    pub banned: bool,
    pub deleted: bool,
    /// Old upstream flag; grants nothing in the console
    pub privileged: bool,
    /// Official Zrzur account
    pub official: bool,
    /// Only with `platform.users.pii.read`
    #[serde(skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    /// The profile picture
    pub avatar: Option<File>,
}

fn user_row(user: &User) -> UserRow {
    let flags = user.flags.unwrap_or_default();
    UserRow {
        id: user.id.clone(),
        username: user.username.clone(),
        discriminator: user.discriminator.clone(),
        display_name: user.display_name.clone(),
        created_at: created_at(&user.id),
        bot: user.bot.is_some(),
        suspended: flags & UserFlags::SuspendedUntil as i32 != 0,
        banned: flags & UserFlags::Banned as i32 != 0,
        deleted: flags & UserFlags::Deleted as i32 != 0,
        privileged: user.privileged,
        official: user.official,
        email: None,
        avatar: user.avatar.clone(),
    }
}

fn limit(limit: Option<usize>) -> usize {
    limit.unwrap_or(50).clamp(1, 100)
}

/// # User directory
///
/// Newest first (`before` is a user id cursor), or a search by id, username
/// or display name. Emails only with `platform.users.pii.read`.
#[get("/users?<q>&<before>&<limit>")]
pub async fn users(
    db: &State<Database>,
    staff: StaffContext,
    q: Option<&str>,
    before: Option<&str>,
    limit: Option<usize>,
) -> Result<Json<Vec<UserRow>>> {
    users_core(db, &staff, q, before, limit).await.map(Json)
}

/// The console's `users`, for any caller holding a [`StaffContext`]
/// (the console route and Zrzur Desk): the same checks and records
pub(super) async fn users_core(
    db: &Database,
    staff: &StaffContext,
    q: Option<&str>,
    before: Option<&str>,
    limit: Option<usize>,
) -> Result<Vec<UserRow>> {
    staff.require(db, StaffPermission::UsersRead).await?;
    let limit = self::limit(limit);
    let pii = staff.has(StaffPermission::UsersPiiRead);
    let found = match q.map(str::trim).filter(|q| !q.is_empty()) {
        Some(query) => {
            if query.chars().count() > 64 {
                return Err(create_error!(FailedValidation {
                    error: "search is limited to 64 characters".to_string()
                }));
            }
            search_users(db, query, limit, pii).await?
        }
        None => {
            db.staff_list_users(before.filter(|b| is_ulid(b)), limit)
                .await?
        }
    };
    let mut rows: Vec<UserRow> = found.iter().map(user_row).collect();
    if pii && !rows.is_empty() {
        // the addresses of the whole page in one query
        let ids: Vec<String> = found
            .iter()
            .filter(|u| u.bot.is_none())
            .map(|u| u.id.clone())
            .collect();
        let emails = db.staff_account_emails(&ids).await?;
        for row in &mut rows {
            row.email = emails
                .iter()
                .find(|(id, _)| id == &row.id)
                .map(|(_, email)| email.clone());
        }
        let mut record = staff.record("staff.user.list_pii", Some(StaffPermission::UsersPiiRead));
        record.summary = Some(format!("{} users with email", rows.len()));
        record_platform_audit(db, record, AuditOutcome::Success).await?;
    }
    Ok(rows)
}

/// A search of the user directory, every part on an index: an exact id, an
/// exact sign-in address (only for staff who may read addresses), and the
/// start of a username or a display name in any capitals. At most `limit`,
/// the exact matches first.
pub(super) async fn search_users(
    db: &Database,
    query: &str,
    limit: usize,
    pii: bool,
) -> Result<Vec<User>> {
    let query = query.trim_start_matches('@');
    let mut found: Vec<User> = Vec::new();
    if is_ulid(query) {
        if let Ok(user) = db.fetch_user(&query.to_uppercase()).await {
            found.push(user);
        }
    }
    if pii && query.contains('@') && query.contains('.') {
        let normalised = revolt_database::util::email::normalise_email(query.to_string());
        if let Some(account) = db.fetch_account_by_normalised_email(&normalised).await? {
            if let Ok(user) = db.fetch_user(&account.id).await {
                found.push(user);
            }
        }
    }
    if !query.is_empty() {
        for user in db.staff_users_by_prefix(query, limit).await? {
            if !found.iter().any(|u| u.id == user.id) {
                found.push(user);
            }
        }
    }
    found.truncate(limit);
    Ok(found)
}

#[derive(Serialize)]
pub struct UserAccountState {
    pub verified: bool,
    pub disabled: bool,
    pub mfa_enabled: bool,
    pub deletion_pending: bool,
}

#[derive(Serialize)]
pub struct UserDetail {
    #[serde(flatten)]
    pub user: UserRow,
    pub online: bool,
    pub servers: usize,
    pub sessions: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account: Option<UserAccountState>,
    pub reports_about: usize,
    pub suspended_until: Option<String>,
    /// Holds an active staff grant: protected like a privileged account, so
    /// no sanction can be taken against them here (the panel hides those)
    pub staff: bool,
    /// The profile banner
    pub banner: Option<File>,
    /// The profile text
    pub profile_text: Option<String>,
    pub pronouns: Option<String>,
    /// Badge bits
    pub badges: i32,
    /// Account flag bits
    pub flags: i32,
    /// The status text, emoji and presence the person set
    pub status: Option<serde_json::Value>,
    /// The person's privacy choices
    pub privacy: Option<serde_json::Value>,
    /// How many relationships of each kind (no names)
    pub relations: RelationCounts,
    /// Zrzur Plus, as the account carries it
    pub plus: Option<serde_json::Value>,
    /// For a bot: who owns it
    pub bot_owner: Option<String>,
}

/// How many relationships an account has, by kind
#[derive(Serialize, Default)]
pub struct RelationCounts {
    pub friends: usize,
    pub blocked: usize,
    pub incoming: usize,
    pub outgoing: usize,
}

fn relation_counts(user: &User) -> RelationCounts {
    use revolt_database::RelationshipStatus as R;
    let mut counts = RelationCounts::default();
    for relation in user.relations.iter().flatten() {
        match relation.status {
            R::Friend => counts.friends += 1,
            R::Blocked => counts.blocked += 1,
            R::Incoming => counts.incoming += 1,
            R::Outgoing => counts.outgoing += 1,
            _ => {}
        }
    }
    counts
}

/// # One user
#[get("/users/<id>")]
pub async fn user(db: &State<Database>, staff: StaffContext, id: &str) -> Result<Json<UserDetail>> {
    user_core(db, &staff, id).await.map(Json)
}

/// The console's `user`, for any caller holding a [`StaffContext`]
/// (the console route and Zrzur Desk): the same checks and records
pub(super) async fn user_core(db: &Database, staff: &StaffContext, id: &str) -> Result<UserDetail> {
    staff.require(db, StaffPermission::UsersRead).await?;
    user_view(db, staff, id).await
}

/// A user's page, without the read permission check (the caller checks)
async fn user_view(db: &Database, staff: &StaffContext, id: &str) -> Result<UserDetail> {
    let user = db.fetch_user(id).await?;
    let mut row = user_row(&user);
    let account = if user.bot.is_none() {
        db.fetch_account(&user.id).await.ok()
    } else {
        None
    };
    if staff.has(StaffPermission::UsersPiiRead) {
        row.email = account.as_ref().map(|a| a.email.clone());
        if row.email.is_some() {
            let mut record =
                staff.record("staff.user.view_pii", Some(StaffPermission::UsersPiiRead));
            record.target_kind = Some("user".to_string());
            record.target_id = Some(user.id.clone());
            record_platform_audit(db, record, AuditOutcome::Success).await?;
        }
    }
    let profile = user.profile.clone().unwrap_or_default();
    Ok(UserDetail {
        banner: profile.background.clone(),
        profile_text: profile.content.clone(),
        pronouns: user.pronouns.clone(),
        badges: user.badges.unwrap_or_default(),
        flags: user.flags.unwrap_or_default(),
        status: user.status.as_ref().and_then(|s| serde_json::to_value(s).ok()),
        privacy: user.privacy.as_ref().and_then(|p| serde_json::to_value(p).ok()),
        relations: relation_counts(&user),
        plus: user.plus.as_ref().and_then(|p| serde_json::to_value(p).ok()),
        bot_owner: user.bot.as_ref().map(|b| b.owner.clone()),
        online: revolt_presence::is_online(&user.id).await,
        servers: db.fetch_server_count(&user.id).await.unwrap_or(0),
        sessions: db
            .fetch_sessions(&user.id)
            .await
            .map(|s| s.len())
            .unwrap_or(0),
        account: account.map(|a| UserAccountState {
            verified: matches!(a.verification, revolt_database::EmailVerification::Verified),
            disabled: a.disabled,
            mfa_enabled: a.mfa.is_active(),
            deletion_pending: a.deletion.is_some(),
        }),
        reports_about: db
            .fetch_safety_cases_for_target(SafetyTargetKind::User, &user.id, 100)
            .await
            .map(|c| c.len())
            .unwrap_or(0),
        suspended_until: user.suspended_until.map(|t| t.format().to_string()),
        staff: db
            .fetch_staff_grant(&user.id)
            .await
            .ok()
            .flatten()
            .is_some_and(|grant| grant.is_active(staff.now)),
        user: row,
    })
}

/// # Sign a user out everywhere
///
/// For a compromised account. Ends every session of the user (and their
/// staff sessions). An Owner's sessions can only be ended by an Owner.
#[post("/users/<id>/revoke-sessions", data = "<data>")]
pub async fn revoke_user_sessions(
    db: &State<Database>,
    staff: StaffContext,
    id: &str,
    data: Form<DataReason, may::SignOut>,
) -> Result<Json<usize>> {
    revoke_user_sessions_core(db, &staff, id, data.into_inner())
        .await
        .map(Json)
}

/// The console's `revoke_user_sessions`, for any caller holding a [`StaffContext`]
/// (the console route and Zrzur Desk): the same checks and records
pub(super) async fn revoke_user_sessions_core(
    db: &Database,
    staff: &StaffContext,
    id: &str,
    data: DataReason,
) -> Result<usize> {
    staff
        .require(db, StaffPermission::UsersSessionsRevoke)
        .await?;
    let reason = reason(&data.reason)?;
    let user = db.fetch_user(id).await?;
    if user.bot.is_some() {
        return Err(create_error!(IsBot));
    }
    let mut record = staff.record(
        "staff.user.revoke_sessions",
        Some(StaffPermission::UsersSessionsRevoke),
    );
    record.target_kind = Some("user".to_string());
    record.target_id = Some(user.id.clone());
    record.reason = Some(reason.clone());
    let target_is_owner = db
        .fetch_staff_grant(&user.id)
        .await?
        .is_some_and(|g| g.is_owner(staff.now));
    let actor_is_owner = staff.grant.is_owner(staff.now);
    if target_is_owner && !actor_is_owner {
        record_platform_audit(db, record, AuditOutcome::Denied).await?;
        return Err(create_error!(NotPrivileged));
    }
    let count = db
        .fetch_sessions(&user.id)
        .await
        .map(|s| s.len())
        .unwrap_or(0);
    // fail closed: the record comes first
    record.summary = Some(format!("{count} sessions"));
    audited(db, record, async {
        let account = db.fetch_account(&user.id).await?;
        account.delete_all_sessions(db, None).await?;
        db.revoke_staff_sessions_for_user(&user.id, staff.now)
            .await?;
        Ok(())
    })
    .await?;
    crate::util::official::sessions_ended(db, &user.id, &reason).await;
    Ok(count)
}

/// One server a person owns
#[derive(Serialize)]
pub struct OwnedServer {
    pub id: String,
    pub name: String,
    pub members: usize,
    /// The custom invite link's name (`zrzur.cc/<link>`), if it has one
    pub link: Option<String>,
    pub discoverable: bool,
}

/// One bot a person owns
#[derive(Serialize)]
pub struct OwnedBot {
    pub id: String,
    pub username: Option<String>,
    /// Servers it is in
    pub servers: usize,
    pub verified: bool,
    pub public: bool,
}

/// What a person owns: their servers and their bots. No email.
#[derive(Serialize)]
pub struct UserOwned {
    pub user: UserRow,
    pub servers: Vec<OwnedServer>,
    pub bots: Vec<OwnedBot>,
}

/// The servers and bots a person owns, for any caller holding a
/// [`StaffContext`] (Zrzur Desk): the permission of `user_core`
pub(super) async fn user_owned_core(
    db: &Database,
    staff: &StaffContext,
    id: &str,
) -> Result<UserOwned> {
    staff.require(db, StaffPermission::UsersRead).await?;
    let user = db.fetch_user(id).await?;
    // the first page of each, as the user page shows them; the rest through
    // the paged lists
    let owned = db
        .staff_owned_servers_page(&user.id, None, OWNED_MAX)
        .await?;
    // member counts from the shared cache (one indexed count on a miss)
    let members = futures::future::join_all(owned.iter().map(|s| s.get_approximate_member_count(db))).await;
    let servers = owned
        .into_iter()
        .zip(members)
        .map(|(server, members)| OwnedServer {
            members,
            link: server.vanity_invite.as_ref().map(|v| v.code.clone()),
            discoverable: server.discoverable,
            id: server.id,
            name: server.name,
        })
        .collect();
    let owned_bots = db.staff_bots_page(&user.id, None, OWNED_MAX).await?;
    let bot_ids: Vec<String> = owned_bots.iter().map(|b| b.id.clone()).collect();
    let bot_users = db.fetch_users(&bot_ids).await.unwrap_or_default();
    let counts = db.staff_server_counts(&bot_ids).await?;
    let bots = owned_bots
        .into_iter()
        .map(|bot| OwnedBot {
            username: bot_users
                .iter()
                .find(|u| u.id == bot.id)
                .map(|u| u.username.clone()),
            servers: counts.get(&bot.id).copied().unwrap_or(0) as usize,
            verified: bot.flags.unwrap_or_default() & crate::routes::bots::verification::VERIFIED != 0,
            public: bot.public,
            id: bot.id,
        })
        .collect();
    Ok(UserOwned {
        user: user_row(&user),
        servers,
        bots,
    })
}

/// Most servers and bots of a person the owned list shows at once
const OWNED_MAX: usize = 50;

/// An Owner's rename of an account: only the fields given change
#[derive(serde::Deserialize)]
pub struct DataRenameUser {
    pub username: Option<String>,
    pub discriminator: Option<String>,
    pub display_name: Option<String>,
    pub reason: String,
}

/// The names after a rename
#[derive(Serialize)]
pub struct RenamedUser {
    pub id: String,
    pub username: String,
    pub discriminator: String,
    pub display_name: Option<String>,
}

/// What a rename changes: the new value of each field that changes
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RenamePlan {
    pub username: Option<String>,
    pub discriminator: Option<String>,
    pub display_name: Option<String>,
}

/// The permission of a rename (with the Owner role and a fresh code), the
/// one of the other Owner-only account actions
pub(super) const RENAME_PERMISSION: StaffPermission = StaffPermission::UsersDeleteRequest;

fn refused(error: &str) -> revolt_result::Error {
    create_error!(FailedValidation {
        error: error.to_string()
    })
}

/// A picture a staff member uploaded for an edit: it exists with `tag`,
/// the caller uploaded it, and nothing uses it yet. Checked before the
/// record; claimed with the change.
pub(super) async fn check_staff_upload(
    db: &Database,
    staff: &StaffContext,
    tag: &str,
    field: &str,
    id: &str,
) -> Result<()> {
    let file = db
        .fetch_attachment(tag, id)
        .await
        .map_err(|_| refused(&format!("{field}: no {tag} upload with this id")))?;
    if file.uploader_id.as_deref() != Some(staff.user.id.as_str())
        || file.used_for.is_some()
        || file.deleted == Some(true)
    {
        return Err(refused(&format!(
            "{field}: the file must be your own upload and not used yet"
        )));
    }
    Ok(())
}

/// A picture id of an edit, trimmed; empty counts as absent
pub(super) fn picture_id(value: Option<&str>) -> Option<String> {
    value.map(str::trim).filter(|v| !v.is_empty()).map(str::to_string)
}

/// What renaming `user` to the given names changes, checked with the rules
/// of the account's own rename (`PATCH /users/@me/username`, the model's
/// clean-up and blocked names, reserved names) and of `PATCH /users/@me`
/// for the display name. A tag is four digits. `name#tag` must be free,
/// compared without regard to capitals as the API compares names; a name
/// another person owns (its unique tag) is taken. Refused when nothing is
/// given or nothing would change.
pub(super) async fn rename_plan(
    db: &Database,
    user: &User,
    username: Option<&str>,
    discriminator: Option<&str>,
    display_name: Option<&str>,
) -> Result<RenamePlan> {
    let given = |v: Option<&str>| v.map(str::trim).filter(|v| !v.is_empty()).map(str::to_string);
    let (username, discriminator, display_name) =
        (given(username), given(discriminator), given(display_name));
    if username.is_none() && discriminator.is_none() && display_name.is_none() {
        return Err(refused("give a new username, tag or display name"));
    }
    if user.bot.is_some() {
        return Err(create_error!(IsBot));
    }
    let username = match username {
        Some(name) => {
            let length = name.chars().count();
            if !(2..=32).contains(&length) || !revolt_models::v0::RE_USERNAME.is_match(&name) {
                return Err(create_error!(InvalidUsername));
            }
            let clean = User::checked_username(&name).await?;
            // a reserved name cannot be taken; an account that carries one
            // keeps it (and may change its capitals)
            if clean.to_lowercase() != user.username.to_lowercase()
                && revolt_database::is_reserved_username(&clean, false)
            {
                return Err(create_error!(InvalidUsername));
            }
            Some(clean)
        }
        None => None,
    };
    if let Some(tag) = &discriminator {
        if tag.len() != 4 || !tag.chars().all(|c| c.is_ascii_digit()) {
            return Err(refused("the tag is four digits"));
        }
    }
    if let Some(display) = &display_name {
        let length = display.chars().count();
        if !(2..=32).contains(&length) || !revolt_models::v0::RE_DISPLAY_NAME.is_match(display) {
            return Err(refused("the display name is 2 to 32 characters, on one line"));
        }
        // nobody else may look like Zrzur
        if revolt_database::passes_for_official(display)
            && !user.official
            && user.display_name.as_deref() != Some(display.as_str())
        {
            return Err(create_error!(InvalidUsername));
        }
    }

    let name = username.clone().unwrap_or_else(|| user.username.clone());
    let tag = discriminator
        .clone()
        .unwrap_or_else(|| user.discriminator.clone());
    let same_handle = name.to_lowercase() == user.username.to_lowercase() && tag == user.discriminator;
    if !same_handle {
        // `name#tag` of anyone else, in any capitals
        if db
            .fetch_user_by_username(&name, &tag)
            .await
            .is_ok_and(|other| other.id != user.id)
        {
            return Err(create_error!(UsernameTaken));
        }
        if tag == revolt_models::v0::UNIQUE_DISCRIMINATOR {
            // the account's own rule for taking a name as one's own
            User::claim_username(db, &name, Some(user)).await?;
        } else if db
            .fetch_people_with_username(&name)
            .await?
            .iter()
            .any(|(id, held)| {
                id != &user.id && held.as_str() == revolt_models::v0::UNIQUE_DISCRIMINATOR
            })
        {
            // another person owns the name
            return Err(create_error!(UsernameTaken));
        }
    }

    let plan = RenamePlan {
        username: username.filter(|n| n != &user.username),
        discriminator: discriminator.filter(|t| t != &user.discriminator),
        display_name: display_name.filter(|d| user.display_name.as_deref() != Some(d.as_str())),
    };
    if plan == RenamePlan::default() {
        return Err(refused("nothing would change"));
    }
    Ok(plan)
}

/// `field old -> new` for each changed field, for the audit record
pub(super) fn rename_summary(user: &User, plan: &RenamePlan) -> String {
    let mut parts = Vec::new();
    if let Some(name) = &plan.username {
        parts.push(format!("username {} -> {name}", user.username));
    }
    if let Some(tag) = &plan.discriminator {
        parts.push(format!("discriminator {} -> {tag}", user.discriminator));
    }
    if let Some(display) = &plan.display_name {
        parts.push(format!(
            "display_name {} -> {display}",
            user.display_name.as_deref().unwrap_or("-")
        ));
    }
    parts.join("; ").chars().take(300).collect()
}

/// An Owner renames an account: the Owner role, a fresh code, a reason;
/// the record (before and after) first, then the change, which reaches
/// the person's clients and servers as their own rename does
pub(super) async fn rename_user_core(
    db: &Database,
    staff: &StaffContext,
    id: &str,
    data: DataRenameUser,
) -> Result<RenamedUser> {
    if !staff.grant.is_owner(staff.now) {
        let mut record = staff.record("staff.user.rename", Some(RENAME_PERMISSION));
        record.target_kind = Some("user".to_string());
        record.target_id = Some(id.to_string());
        record.summary = Some("owner role required".to_string());
        record_platform_audit(db, record, AuditOutcome::Denied).await?;
        return Err(create_error!(NotPrivileged));
    }
    staff.require_step_up(db, RENAME_PERMISSION).await?;
    let reason = reason(&data.reason)?;
    let mut user = db.fetch_user(id).await?;
    // the founder's and any other Owner's account is theirs alone, as for
    // editing a user
    if user.id != staff.user.id {
        let founder = revolt_config::config().await.api.users.founder() == Some(user.id.as_str());
        let owner = db
            .fetch_staff_grant(&user.id)
            .await?
            .is_some_and(|grant| grant.is_owner(staff.now));
        if founder || owner {
            let mut record = staff.record("staff.user.rename", Some(RENAME_PERMISSION));
            record.target_kind = Some("user".to_string());
            record.target_id = Some(user.id.clone());
            record.summary = Some("an owner's account".to_string());
            record_platform_audit(db, record, AuditOutcome::Denied).await?;
            return Err(create_error!(NotPrivileged));
        }
    }
    let plan = rename_plan(
        db,
        &user,
        data.username.as_deref(),
        data.discriminator.as_deref(),
        data.display_name.as_deref(),
    )
    .await?;
    let mut record = staff.record("staff.user.rename", Some(RENAME_PERMISSION));
    record.target_kind = Some("user".to_string());
    record.target_id = Some(user.id.clone());
    record.reason = Some(reason);
    record.summary = Some(rename_summary(&user, &plan));
    let partial = revolt_database::PartialUser {
        username: plan.username,
        discriminator: plan.discriminator,
        display_name: plan.display_name,
        ..Default::default()
    };
    audited(db, record, user.update(db, partial, vec![])).await?;
    Ok(RenamedUser {
        id: user.id.clone(),
        username: user.username.clone(),
        discriminator: user.discriminator.clone(),
        display_name: user.display_name.clone(),
    })
}

// ---- servers ----

#[derive(Serialize)]
pub struct ServerRow {
    pub id: String,
    pub name: String,
    pub owner_id: String,
    pub owner_username: Option<String>,
    pub created_at: Option<i64>,
    pub channels: usize,
    pub roles: usize,
    pub nsfw: bool,
    pub flags: i32,
    pub icon: Option<File>,
    pub banner: Option<File>,
}

fn server_row(server: &Server, owners: &[User]) -> ServerRow {
    ServerRow {
        id: server.id.clone(),
        name: server.name.clone(),
        owner_id: server.owner.clone(),
        owner_username: owners
            .iter()
            .find(|u| u.id == server.owner)
            .map(|u| revolt_models::v0::user_handle(&u.username, &u.discriminator)),
        created_at: created_at(&server.id),
        channels: server.channels.len(),
        roles: server.roles.len(),
        nsfw: server.nsfw,
        flags: server.flags.unwrap_or_default(),
        icon: server.icon.clone(),
        banner: server.banner.clone(),
    }
}

/// # Server directory
#[get("/servers?<q>&<before>&<limit>")]
pub async fn servers(
    db: &State<Database>,
    staff: StaffContext,
    q: Option<&str>,
    before: Option<&str>,
    limit: Option<usize>,
) -> Result<Json<Vec<ServerRow>>> {
    servers_core(db, &staff, q, before, limit).await.map(Json)
}

/// The console's `servers`, for any caller holding a [`StaffContext`]
/// (the console route and Zrzur Desk): the same checks and records
pub(super) async fn servers_core(
    db: &Database,
    staff: &StaffContext,
    q: Option<&str>,
    before: Option<&str>,
    limit: Option<usize>,
) -> Result<Vec<ServerRow>> {
    staff.require(db, StaffPermission::ServersRead).await?;
    if q.is_some_and(|q| q.chars().count() > 64) {
        return Err(create_error!(FailedValidation {
            error: "search is limited to 64 characters".to_string()
        }));
    }
    let limit = self::limit(limit);
    let list = match q.map(str::trim).filter(|q| !q.is_empty()) {
        // an exact id, then the start of the name in any capitals (indexed)
        Some(query) => {
            let mut found = Vec::new();
            if is_ulid(query) {
                if let Ok(server) = db.fetch_server(&query.to_uppercase()).await {
                    found.push(server);
                }
            }
            for server in db.staff_servers_by_prefix(query, limit).await? {
                if !found.iter().any(|s: &Server| s.id == server.id) {
                    found.push(server);
                }
            }
            found.truncate(limit);
            found
        }
        None => {
            db.staff_list_servers(None, before.filter(|b| is_ulid(b)), limit)
                .await?
        }
    };
    let owner_ids: Vec<String> = list.iter().map(|s| s.owner.clone()).collect();
    let owners = db.fetch_users(&owner_ids).await.unwrap_or_default();
    Ok(list.iter().map(|s| server_row(s, &owners)).collect())
}

#[derive(Serialize)]
pub struct ServerDetail {
    #[serde(flatten)]
    pub server: ServerRow,
    pub description: Option<String>,
    pub members: usize,
    pub channels_by_type: Vec<KindCount>,
    pub reports_about: usize,
    // `flags` (1 official, 2 verified) and `nsfw` come with the row: every
    // key once
    /// Listed on Discover
    pub discoverable: bool,
    /// The custom invite link
    pub vanity_invite: Option<revolt_models::v0::ServerVanityInvite>,
    /// Shares numbers with Zrzur
    pub analytics: bool,
    pub verification_level: Option<revolt_models::v0::ServerVerificationLevel>,
    /// Supercharge (boost) state
    pub supercharge: Option<revolt_models::v0::ServerSupercharge>,
    /// Where system messages go
    pub system_messages: Option<serde_json::Value>,
    /// Permission bits everyone has
    pub default_permissions: i64,
    /// The server's channels, in its order ([CHANNEL_LIST_MAX] at most)
    pub channel_list: Vec<ChannelSummary>,
    /// The server's categories (title and the channels in each), in order
    pub categories: Vec<CategorySummary>,
}

/// A server category as a list shows it
#[derive(Serialize)]
pub struct CategorySummary {
    pub id: String,
    pub title: String,
    pub channels: Vec<String>,
}

/// Most channels a server's page lists
pub(super) const CHANNEL_LIST_MAX: usize = 500;

/// A server channel as a list shows it
#[derive(Serialize)]
pub struct ChannelSummary {
    pub id: String,
    pub name: String,
    /// `Text`, `Voice`, `Announcement`, `Forum`, `Thread` or `Ticket`
    pub kind: &'static str,
    /// Marked 18+
    pub nsfw: bool,
    /// Hidden from everyone by default (members need a role to see it)
    pub private: bool,
}

/// A server channel for a list; `None` for anything that is no server
/// channel
pub(super) fn channel_summary(channel: &Channel) -> Option<ChannelSummary> {
    let Channel::TextChannel {
        id,
        name,
        nsfw,
        default_permissions,
        announcement,
        thread,
        forum,
        ticket,
        ..
    } = channel
    else {
        return None;
    };
    let kind = if thread.is_some() {
        "Thread"
    } else if forum.is_some() {
        "Forum"
    } else if ticket.is_some() {
        "Ticket"
    } else if channel.voice().is_some() {
        "Voice"
    } else if *announcement {
        "Announcement"
    } else {
        "Text"
    };
    Some(ChannelSummary {
        id: id.clone(),
        name: name.clone(),
        kind,
        nsfw: *nsfw,
        private: default_permissions.as_ref().is_some_and(|p| {
            p.d & (revolt_permissions::ChannelPermission::ViewChannel as i64) != 0
        }),
    })
}

/// The channels in the server's order (the order of `server.channels`)
pub(super) fn ordered_channels(server: &Server, channels: &[Channel]) -> Vec<ChannelSummary> {
    server
        .channels
        .iter()
        .filter_map(|id| channels.iter().find(|c| c.id() == id))
        .filter_map(channel_summary)
        .take(CHANNEL_LIST_MAX)
        .collect()
}

fn channel_kind(channel: &Channel) -> &'static str {
    match channel {
        Channel::TextChannel { .. } if channel.voice().is_some() => "VoiceChannel",
        Channel::TextChannel { .. } => "TextChannel",
        _ => "Other",
    }
}

/// # One server
///
/// Metadata only: no messages or member lists.
#[get("/servers/<id>")]
pub async fn server(
    db: &State<Database>,
    staff: StaffContext,
    id: &str,
) -> Result<Json<ServerDetail>> {
    server_core(db, &staff, id).await.map(Json)
}

/// The console's `server`, for any caller holding a [`StaffContext`]
/// (the console route and Zrzur Desk): the same checks and records
pub(super) async fn server_core(
    db: &Database,
    staff: &StaffContext,
    id: &str,
) -> Result<ServerDetail> {
    staff.require(db, StaffPermission::ServersRead).await?;
    server_view(db, id).await
}

/// A server's page, without the read permission check (the caller checks)
async fn server_view(db: &Database, id: &str) -> Result<ServerDetail> {
    let server = db.fetch_server(id).await?;
    let owners = db
        .fetch_users(std::slice::from_ref(&server.owner))
        .await
        .unwrap_or_default();
    let channels = db
        .fetch_channels(&server.channels)
        .await
        .unwrap_or_default();
    let mut kinds = std::collections::BTreeMap::<&str, u64>::new();
    for channel in &channels {
        *kinds.entry(channel_kind(channel)).or_default() += 1;
    }
    Ok(ServerDetail {
        members: db.fetch_member_count(&server.id).await.unwrap_or(0),
        channels_by_type: kinds
            .into_iter()
            .map(|(kind, count)| KindCount {
                kind: kind.to_string(),
                count,
            })
            .collect(),
        reports_about: db
            .fetch_safety_cases_for_target(SafetyTargetKind::Server, &server.id, 100)
            .await
            .map(|c| c.len())
            .unwrap_or(0),
        description: server.description.clone(),
        discoverable: server.discoverable,
        vanity_invite: server.vanity_invite.clone(),
        analytics: server.analytics,
        verification_level: server.verification_level.clone(),
        supercharge: server.supercharge.clone(),
        system_messages: server
            .system_messages
            .as_ref()
            .and_then(|m| serde_json::to_value(m).ok()),
        default_permissions: server.default_permissions,
        channel_list: ordered_channels(&server, &channels),
        categories: server
            .categories
            .iter()
            .flatten()
            .take(CHANNEL_LIST_MAX)
            .map(|c| CategorySummary {
                id: c.id.clone(),
                title: c.title.clone(),
                channels: c.channels.iter().take(CHANNEL_LIST_MAX).cloned().collect(),
            })
            .collect(),
        server: server_row(&server, &owners),
    })
}

/// An Owner's edit of a server: only the fields given change
#[derive(serde::Deserialize)]
pub struct DataEditServer {
    pub reason: String,
    /// 1 to 32 characters
    pub name: Option<String>,
    /// 1024 characters at most; empty clears it
    pub description: Option<String>,
    #[serde(default)]
    pub clear_icon: bool,
    #[serde(default)]
    pub clear_banner: bool,
    /// A new icon: the id of the caller's own unused upload (tag `icons`)
    pub icon: Option<String>,
    /// A new banner: the id of the caller's own unused upload (tag `banners`)
    pub banner: Option<String>,
}

/// Longest server name and description an Owner's edit sets
const SERVER_NAME_MAX: usize = 32;
const SERVER_DESCRIPTION_MAX: usize = 1024;

/// # Edit a server (Owner only)
///
/// Its name and description, or take its icon or banner away. Members see
/// the change at once. The files stay stored (Trust & Safety may need them).
#[post("/servers/<id>/edit", data = "<data>")]
pub async fn edit_server(
    db: &State<Database>,
    staff: StaffContext,
    id: &str,
    data: Form<DataEditServer, may::Own>,
) -> Result<Json<ServerDetail>> {
    edit_server_core(db, &staff, id, data.into_inner())
        .await
        .map(Json)
}

/// See [`edit_server`]
pub(super) async fn edit_server_core(
    db: &Database,
    staff: &StaffContext,
    id: &str,
    data: DataEditServer,
) -> Result<ServerDetail> {
    staff.require_owner_step_up(db).await?;
    let why = reason(&data.reason)?;
    let name = match data.name.as_deref().map(str::trim) {
        Some(name)
            if name.is_empty()
                || name.chars().count() > SERVER_NAME_MAX
                || name.chars().any(char::is_control) =>
        {
            return Err(revolt_result::failed_validation(vec![
                revolt_result::ValidationProblem::length("name", 1, SERVER_NAME_MAX),
            ]));
        }
        other => other.map(str::to_string),
    };
    let description = match data.description.as_deref().map(str::trim) {
        Some(text) if text.chars().count() > SERVER_DESCRIPTION_MAX => {
            return Err(revolt_result::failed_validation(vec![
                revolt_result::ValidationProblem::length("description", 0, SERVER_DESCRIPTION_MAX),
            ]));
        }
        other => other.map(str::to_string),
    };
    let mut server = db.fetch_server(id).await?;
    let mut changed: Vec<String> = vec![];
    let mut partial = PartialServer::default();
    let mut remove = vec![];
    if let Some(name) = name.filter(|n| n != &server.name) {
        changed.push(format!("name {} -> {name}", server.name));
        partial.name = Some(name);
    }
    match description {
        Some(text) if text.is_empty() => {
            if server.description.is_some() {
                changed.push("description cleared".to_string());
                remove.push(FieldsServer::Description);
            }
        }
        Some(text) if server.description.as_ref() != Some(&text) => {
            changed.push("description".to_string());
            partial.description = Some(text);
        }
        _ => {}
    }
    if data.clear_icon && server.icon.is_some() {
        changed.push("icon cleared".to_string());
        remove.push(FieldsServer::Icon);
    }
    if data.clear_banner && server.banner.is_some() {
        changed.push("banner cleared".to_string());
        remove.push(FieldsServer::Banner);
    }
    let icon = picture_id(data.icon.as_deref());
    let banner = picture_id(data.banner.as_deref());
    if (icon.is_some() && data.clear_icon) || (banner.is_some() && data.clear_banner) {
        return Err(refused("give a new picture or clear it, not both"));
    }
    if let Some(icon) = &icon {
        check_staff_upload(db, staff, "icons", "icon", icon).await?;
        changed.push("icon replaced".to_string());
    }
    if let Some(banner) = &banner {
        check_staff_upload(db, staff, "banners", "banner", banner).await?;
        changed.push("banner replaced".to_string());
    }
    if changed.is_empty() {
        return Err(refused("nothing would change"));
    }
    let mut record = staff.record("staff.server.edit", None);
    record.target_kind = Some("server".to_string());
    record.target_id = Some(server.id.clone());
    record.reason = Some(why);
    record.summary = Some(changed.join("; ").chars().take(300).collect());
    let server_id = server.id.clone();
    let uploader = staff.user.id.clone();
    audited(db, record, async {
        // the files are claimed for the server with the change; the old
        // ones stay stored
        if let Some(icon) = &icon {
            partial.icon = Some(File::use_server_icon(db, icon, &server_id, &uploader).await?);
        }
        if let Some(banner) = &banner {
            partial.banner = Some(File::use_server_banner(db, banner, &server_id, &uploader).await?);
        }
        server.update(db, partial, remove).await
    })
    .await?;
    server_view(db, &server_id).await
}

/// An Owner's edit of an account's profile: only the fields given change
#[derive(serde::Deserialize)]
pub struct DataEditUser {
    pub reason: String,
    /// Empty removes it
    pub display_name: Option<String>,
    #[serde(default)]
    pub clear_avatar: bool,
    #[serde(default)]
    pub clear_banner: bool,
    #[serde(default)]
    pub clear_profile_text: bool,
    /// A new profile picture: the id of the caller's own unused upload
    /// (tag `avatars`)
    pub avatar: Option<String>,
    /// A new profile banner: the id of the caller's own unused upload (tag
    /// `backgrounds`)
    pub banner: Option<String>,
    /// New profile text, 2000 characters at most; empty removes it
    pub profile_text: Option<String>,
}

/// Longest profile text an Owner's edit sets
const PROFILE_TEXT_MAX: usize = 2000;

/// # Edit an account's profile (Owner only)
///
/// Set or remove the display name, take the profile picture, banner or
/// profile text away. An Owner's or the founder's account only by
/// themselves. The files stay stored (Trust & Safety may need them).
#[post("/users/<id>/edit", data = "<data>")]
pub async fn edit_user(
    db: &State<Database>,
    staff: StaffContext,
    id: &str,
    data: Form<DataEditUser, may::Own>,
) -> Result<Json<UserDetail>> {
    edit_user_core(db, &staff, id, data.into_inner())
        .await
        .map(Json)
}

/// See [`edit_user`]
pub(super) async fn edit_user_core(
    db: &Database,
    staff: &StaffContext,
    id: &str,
    data: DataEditUser,
) -> Result<UserDetail> {
    staff.require_owner_step_up(db).await?;
    let why = reason(&data.reason)?;
    let mut user = db.fetch_user(id).await?;
    if user.id != staff.user.id {
        let founder = revolt_config::config().await.api.users.founder() == Some(user.id.as_str());
        let owner = db
            .fetch_staff_grant(&user.id)
            .await?
            .is_some_and(|grant| grant.is_owner(staff.now));
        if founder || owner {
            let mut record = staff.record("staff.user.edit", None);
            record.target_kind = Some("user".to_string());
            record.target_id = Some(user.id.clone());
            record.summary = Some("an owner's account".to_string());
            record_platform_audit(db, record, AuditOutcome::Denied).await?;
            return Err(create_error!(NotPrivileged));
        }
    }
    let display_name = match data.display_name.as_deref().map(str::trim) {
        Some("") => Some(None),
        Some(display) => {
            let length = display.chars().count();
            if !(2..=32).contains(&length) || !revolt_models::v0::RE_DISPLAY_NAME.is_match(display) {
                return Err(refused("the display name is 2 to 32 characters, on one line"));
            }
            // nobody else may look like Zrzur
            if revolt_database::passes_for_official(display)
                && !user.official
                && user.display_name.as_deref() != Some(display)
            {
                return Err(create_error!(InvalidUsername));
            }
            Some(Some(display.to_string()))
        }
        None => None,
    };
    let mut changed: Vec<String> = vec![];
    let mut partial = PartialUser::default();
    let mut remove = vec![];
    match display_name {
        Some(Some(display)) if user.display_name.as_ref() != Some(&display) => {
            changed.push(format!(
                "display_name {} -> {display}",
                user.display_name.as_deref().unwrap_or("-")
            ));
            partial.display_name = Some(display);
        }
        Some(None) if user.display_name.is_some() => {
            changed.push("display_name removed".to_string());
            remove.push(FieldsUser::DisplayName);
        }
        _ => {}
    }
    let profile = user.profile.clone().unwrap_or_default();
    let avatar = picture_id(data.avatar.as_deref());
    let banner = picture_id(data.banner.as_deref());
    if (avatar.is_some() && data.clear_avatar) || (banner.is_some() && data.clear_banner) {
        return Err(refused("give a new picture or clear it, not both"));
    }
    if data.clear_avatar && user.avatar.is_some() {
        changed.push("avatar cleared".to_string());
        remove.push(FieldsUser::Avatar);
    }
    if data.clear_banner && profile.background.is_some() {
        changed.push("banner cleared".to_string());
        remove.push(FieldsUser::ProfileBackground);
    }
    // new profile text: `Some("")` removes it like `clear_profile_text`
    let profile_text = data.profile_text.as_deref().map(str::trim);
    if let Some(text) = profile_text {
        if text.chars().count() > PROFILE_TEXT_MAX {
            return Err(revolt_result::failed_validation(vec![
                revolt_result::ValidationProblem::length("profile_text", 0, PROFILE_TEXT_MAX),
            ]));
        }
        if !text.is_empty() && data.clear_profile_text {
            return Err(refused("give new profile text or clear it, not both"));
        }
    }
    let set_text = profile_text
        .filter(|t| !t.is_empty() && profile.content.as_deref() != Some(*t))
        .map(str::to_string);
    let clear_text = (data.clear_profile_text || profile_text == Some(""))
        && profile.content.is_some();
    if let Some(text) = &set_text {
        changed.push(format!("profile text set ({} characters)", text.chars().count()));
    }
    if clear_text {
        changed.push("profile text cleared".to_string());
        // with a new banner the whole profile is written, without the text
        if banner.is_none() {
            remove.push(FieldsUser::ProfileContent);
        }
    }
    if let Some(text) = &set_text {
        let mut profile = profile.clone();
        profile.content = Some(text.clone());
        partial.profile = Some(profile);
    }
    if let Some(avatar) = &avatar {
        check_staff_upload(db, staff, "avatars", "avatar", avatar).await?;
        changed.push("avatar replaced".to_string());
    }
    if let Some(banner) = &banner {
        check_staff_upload(db, staff, "backgrounds", "banner", banner).await?;
        changed.push("banner replaced".to_string());
    }
    if changed.is_empty() {
        return Err(refused("nothing would change"));
    }
    let mut record = staff.record("staff.user.edit", None);
    record.target_kind = Some("user".to_string());
    record.target_id = Some(user.id.clone());
    record.reason = Some(why);
    record.summary = Some(changed.join("; ").chars().take(300).collect());
    let user_id = user.id.clone();
    let uploader = staff.user.id.clone();
    audited(db, record, async {
        // the files are claimed for the account with the change; the old
        // ones stay stored
        if let Some(avatar) = &avatar {
            partial.avatar = Some(File::use_user_avatar(db, avatar, &user_id, &uploader).await?);
        }
        if let Some(banner) = &banner {
            let mut profile = partial.profile.clone().unwrap_or_else(|| profile.clone());
            if clear_text {
                profile.content = None;
            }
            profile.background = Some(File::use_background(db, banner, &user_id, &uploader).await?);
            partial.profile = Some(profile);
        }
        user.update(db, partial, remove).await
    })
    .await?;
    user_view(db, staff, &user_id).await
}

/// A server's AutoMod rules, as its moderators set them
#[derive(Serialize)]
pub struct ServerAutoMod {
    pub id: String,
    pub name: String,
    pub rules: Vec<revolt_models::v0::AutoModRule>,
}

/// A server's AutoMod rules, for any caller holding a [`StaffContext`]
/// (Zrzur Desk): the permission of `server_core`
pub(super) async fn server_automod_core(
    db: &Database,
    staff: &StaffContext,
    id: &str,
) -> Result<ServerAutoMod> {
    staff.require(db, StaffPermission::ServersRead).await?;
    let server = db.fetch_server(id).await?;
    Ok(ServerAutoMod {
        rules: server.automod.clone().unwrap_or_default(),
        id: server.id,
        name: server.name,
    })
}

// ---- health ----

#[derive(Serialize)]
pub struct ServiceHealth {
    pub ok: bool,
    pub latency_ms: Option<u64>,
}

#[derive(Serialize)]
pub struct SystemHealth {
    pub generated_at: i64,
    pub api_version: &'static str,
    pub started_at: Option<i64>,
    pub database: ServiceHealth,
    pub database_stats: Option<StaffDbStats>,
    pub presence: ServiceHealth,
    pub online_users: Option<u64>,
}

/// # System health
///
/// API, database (with sizes) and the presence store. No hosts, keys or
/// configuration values.
#[get("/health")]
pub async fn health(db: &State<Database>, staff: StaffContext) -> Result<Json<SystemHealth>> {
    health_core(db, &staff).await.map(Json)
}

/// The console's `health`, for any caller holding a [`StaffContext`]
/// (the console route and Zrzur Desk): the same checks and records
pub(super) async fn health_core(db: &Database, staff: &StaffContext) -> Result<SystemHealth> {
    staff.require(db, StaffPermission::OperationsRead).await?;
    let start = Instant::now();
    let stats = db.staff_db_stats().await.ok();
    let db_ms = start.elapsed().as_millis() as u64;
    let start = Instant::now();
    let online = online_users().await;
    let redis_ms = start.elapsed().as_millis() as u64;
    Ok(SystemHealth {
        generated_at: staff_now(),
        api_version: env!("CARGO_PKG_VERSION"),
        started_at: STARTED_AT.get().copied(),
        database: ServiceHealth {
            ok: stats.is_some(),
            latency_ms: stats.is_some().then_some(db_ms),
        },
        database_stats: stats,
        presence: ServiceHealth {
            ok: online.is_some(),
            latency_ms: online.is_some().then_some(redis_ms),
        },
        online_users: online,
    })
}
