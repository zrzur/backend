//! Bots in the admin console: list and look up bots, disable one (through
//! a staff case, so the owner sees it and can appeal), and review
//! verification requests.
//!
//! - `platform.users.read`: list bots and see one
//! - `platform.reports.resolve`: disable a bot
//! - `platform.servers.read`: see the verification queue
//! - `platform.reviews.bots`: verify or deny a request
//! - `platform.servers.restrict`: take the mark away
//! - `platform.servers.restrict`, step-up and the Owner role: delete a bot
//!   (never an official one; see `deletion.rs`)
//! - Owner only, + a fresh step-up: edit a bot's profile, links and
//!   listing
//!
//! Every change is written to the platform audit log first.

use revolt_database::{
    AuditOutcome, BotInformation, BotVerification, BotVerificationStatus, Database, FieldsBot,
    FieldsUser, PartialBot, PartialUser, StaffPermission, record_platform_audit,
};
use revolt_models::v0::{
    BotFlags, DataSafetyAction, GatewayIntents, SafetyAction, SafetyActionKind, SafetyCategory,
    SafetyTargetKind,
};
use revolt_result::{Result, create_error};
use rocket::{State, serde::json::Json};
use serde::{Deserialize, Serialize};

use super::form::{may, Form};
use super::audited::{audited, audited_noting};
use super::{StaffContext, reason};
use crate::routes::{
    bots::verification::{VERIFIED, status_name},
    safety::{actions::take_as, reports::open_staff_case},
};

const SUSPENDED: i32 = BotFlags::Suspended as i32;

#[derive(Serialize, Clone)]
pub struct BotRow {
    pub id: String,
    pub username: Option<String>,
    pub discriminator: Option<String>,
    pub owner_id: String,
    pub owner_username: Option<String>,
    pub public: bool,
    pub discoverable: bool,
    pub verified: bool,
    pub official: bool,
    pub suspended: bool,
}

#[derive(Serialize)]
pub struct VerificationView {
    pub id: String,
    pub bot_id: String,
    pub owner_id: String,
    pub statement: String,
    pub website: Option<String>,
    pub support: Option<String>,
    pub privacy_policy_url: Option<String>,
    pub terms_of_service_url: Option<String>,
    pub intents: i64,
    pub status: String,
    pub created_at: i64,
    /// The owner changed the request (or sent it again after changes)
    pub updated_at: Option<i64>,
    pub decided_at: Option<i64>,
    pub decided_by: Option<String>,
    pub decision_note: Option<String>,
}

fn view(r: BotVerification) -> VerificationView {
    VerificationView {
        status: status_name(r.status).to_string(),
        id: r.id,
        bot_id: r.bot_id,
        owner_id: r.owner_id,
        statement: r.statement,
        website: r.website,
        support: r.support,
        privacy_policy_url: r.privacy_policy_url,
        terms_of_service_url: r.terms_of_service_url,
        intents: r.intents,
        created_at: r.created_at,
        updated_at: r.updated_at,
        decided_at: r.decided_at,
        decided_by: r.decided_by,
        decision_note: r.decision_note,
    }
}

/// One of a bot's global commands
#[derive(Serialize)]
pub struct BotCommandView {
    pub name: String,
    pub description: String,
}

#[derive(Serialize)]
pub struct BotDetail {
    #[serde(flatten)]
    pub row: BotRow,
    pub servers: usize,
    pub interactions_url: Option<String>,
    pub terms_of_service_url: Option<String>,
    pub privacy_policy_url: Option<String>,
    pub verifications: Vec<VerificationView>,
    /// The bot user's display name
    pub display_name: Option<String>,
    /// File id of the profile picture
    pub avatar: Option<String>,
    /// File id of the profile background
    pub banner: Option<String>,
    /// The bot user's profile text
    pub description: Option<String>,
    pub website_url: Option<String>,
    pub support_url: Option<String>,
    /// Checked HTTPS address that receives the bot's interactions
    pub interactions_endpoint: Option<String>,
    pub default_permissions: Option<i64>,
    /// Privileged intents the owner enabled
    pub privileged_intents: i64,
    /// Privileged intents Trust & Safety approved
    pub approved_intents: i64,
    pub analytics: bool,
    pub show_creator: bool,
    /// From the id
    pub created_at: Option<i64>,
    /// The bot's global commands (200 at most)
    pub commands: Vec<BotCommandView>,
    /// Safety cases about the bot or its user
    pub reports_about: usize,
}

/// Most commands a bot's page lists
const COMMANDS_MAX: usize = 200;

async fn rows(db: &Database, bots: Vec<revolt_database::Bot>) -> Result<Vec<BotRow>> {
    let mut ids: Vec<String> = bots.iter().map(|b| b.id.clone()).collect();
    ids.extend(bots.iter().map(|b| b.owner.clone()));
    ids.sort();
    ids.dedup();
    let users = db.fetch_users(&ids).await?;
    let find = |id: &str| users.iter().find(|u| u.id == id);
    Ok(bots
        .into_iter()
        .map(|bot| {
            let flags = bot.flags.unwrap_or_default();
            let user = find(&bot.id);
            // the Official flag, set by `zrzur-staff official-bot`
            let official = revolt_database::staff_deletion::is_official_bot(&bot);
            BotRow {
                username: user.map(|u| u.username.clone()),
                discriminator: user.map(|u| u.discriminator.clone()),
                owner_username: find(&bot.owner)
                    .map(|u| revolt_models::v0::user_handle(&u.username, &u.discriminator)),
                owner_id: bot.owner,
                public: bot.public,
                discoverable: bot.discoverable,
                verified: flags & VERIFIED != 0,
                official,
                suspended: flags & SUSPENDED != 0,
                id: bot.id,
            }
        })
        .collect())
}

/// # Bots
///
/// Newest first; `q` is a bot id or an owner's user id.
#[get("/bots?<q>&<before>&<limit>")]
pub async fn list(
    db: &State<Database>,
    staff: StaffContext,
    q: Option<&str>,
    before: Option<&str>,
    limit: Option<usize>,
) -> Result<Json<Vec<BotRow>>> {
    list_core(db, &staff, q, before, limit).await.map(Json)
}

/// The console's `list`, for any caller holding a [`StaffContext`]
/// (the console route and Zrzur Desk): the same checks and records
pub(super) async fn list_core(
    db: &Database,
    staff: &StaffContext,
    q: Option<&str>,
    before: Option<&str>,
    limit: Option<usize>,
) -> Result<Vec<BotRow>> {
    staff.require(db, StaffPermission::UsersRead).await?;
    if q.is_some_and(|q| q.len() > 64) {
        return Err(create_error!(FailedValidation {
            error: "query too long".to_string()
        }));
    }
    let bots = db
        .staff_list_bots(q, before, limit.unwrap_or(50).clamp(1, 100))
        .await?;
    rows(db, bots).await
}

/// # One bot
#[get("/bots/<id>")]
pub async fn detail(
    db: &State<Database>,
    staff: StaffContext,
    id: &str,
) -> Result<Json<BotDetail>> {
    detail_core(db, &staff, id).await.map(Json)
}

/// The console's `detail`, for any caller holding a [`StaffContext`]
/// (the console route and Zrzur Desk): the same checks and records
pub(super) async fn detail_core(
    db: &Database,
    staff: &StaffContext,
    id: &str,
) -> Result<BotDetail> {
    staff.require(db, StaffPermission::UsersRead).await?;
    bot_detail(db, id).await
}

/// Safety cases about a bot: as a bot, as a user account and as an
/// application, each case once
pub(super) async fn bot_reports_about(db: &Database, id: &str) -> usize {
    let mut ids = std::collections::BTreeSet::new();
    for kind in [
        SafetyTargetKind::Bot,
        SafetyTargetKind::User,
        SafetyTargetKind::Application,
    ] {
        if let Ok(cases) = db.fetch_safety_cases_for_target(kind, id, 100).await {
            ids.extend(cases.into_iter().map(|c| c.id));
        }
    }
    ids.len()
}

/// A bot's page, without a permission check (the caller checks)
pub(super) async fn bot_detail(db: &Database, id: &str) -> Result<BotDetail> {
    let bot = db.fetch_bot(id).await?;
    let bot_user = db.fetch_user(&bot.id).await.ok();
    let profile = bot_user.as_ref().and_then(|u| u.profile.clone());
    let commands = db
        .fetch_application_commands(&bot.id, None)
        .await
        .unwrap_or_default()
        .into_iter()
        .take(COMMANDS_MAX)
        .map(|c| BotCommandView {
            name: c.name,
            description: c.description,
        })
        .collect();
    let reports_about = bot_reports_about(db, &bot.id).await;
    let some_text = |s: &str| (!s.is_empty()).then(|| s.to_string());
    let display_name = bot_user.as_ref().and_then(|u| u.display_name.clone());
    let avatar = bot_user
        .as_ref()
        .and_then(|u| u.avatar.as_ref().map(|a| a.id.clone()));
    let banner = profile
        .as_ref()
        .and_then(|p| p.background.as_ref().map(|b| b.id.clone()));
    let description = profile.and_then(|p| p.content);
    let website_url = some_text(&bot.website_url);
    let support_url = some_text(&bot.support_url);
    let interactions_endpoint = bot.interactions_endpoint.clone();
    let default_permissions = bot.default_permissions;
    let privileged_intents = bot.privileged_intents;
    let approved_intents = bot.approved_intents;
    let analytics = bot.analytics;
    let show_creator = bot.show_creator;
    let created_at = ulid::Ulid::from_string(&bot.id)
        .ok()
        .map(|u| u.timestamp_ms() as i64);
    let servers = db.fetch_server_count(&bot.id).await.unwrap_or(0);
    let verifications = db
        .fetch_bot_verifications_for_bot(&bot.id)
        .await?
        .into_iter()
        .map(view)
        .collect();
    let some = |s: &str| (!s.is_empty()).then(|| s.to_string());
    let (interactions_url, terms, privacy) = (
        some(&bot.interactions_url),
        some(&bot.terms_of_service_url),
        some(&bot.privacy_policy_url),
    );
    let row = rows(db, vec![bot])
        .await?
        .pop()
        .ok_or_else(|| create_error!(NotFound))?;
    Ok(BotDetail {
        row,
        servers,
        interactions_url,
        terms_of_service_url: terms,
        privacy_policy_url: privacy,
        verifications,
        display_name,
        avatar,
        banner,
        description,
        website_url,
        support_url,
        interactions_endpoint,
        default_permissions,
        privileged_intents,
        approved_intents,
        analytics,
        show_creator,
        created_at,
        commands,
        reports_about,
    })
}

/// An Owner's edit of a bot: only the fields given change; an empty text
/// clears a link, the display name or the description
#[derive(Deserialize)]
pub struct DataEditBot {
    pub reason: String,
    pub display_name: Option<String>,
    pub description: Option<String>,
    pub website_url: Option<String>,
    pub support_url: Option<String>,
    pub terms_of_service_url: Option<String>,
    pub privacy_policy_url: Option<String>,
    pub public: Option<bool>,
    pub discoverable: Option<bool>,
    /// Must be privileged intent bits only
    pub approved_intents: Option<i64>,
    /// A new profile picture: the id of the caller's own unused upload
    /// (tag `avatars`)
    pub avatar: Option<String>,
    /// A new profile banner: the id of the caller's own unused upload (tag
    /// `backgrounds`)
    pub banner: Option<String>,
    /// Permission bits it asks for when invited to a server
    pub default_permissions: Option<i64>,
    /// Whether its owner sees its analytics
    pub analytics: Option<bool>,
    /// Whether its public page names who made it
    pub show_creator: Option<bool>,
    /// Stop sending its interactions to the HTTPS address it set
    #[serde(default)]
    pub clear_interactions_endpoint: bool,
    /// Make a new token: the old one stops working at once (a leaked token)
    #[serde(default)]
    pub reset_token: bool,
}

/// Longest link on a bot
const BOT_LINK_MAX: usize = 256;
/// Longest display name of a bot
const BOT_DISPLAY_NAME_MAX: usize = 32;
/// Longest profile text of a bot
const BOT_DESCRIPTION_MAX: usize = 2000;

/// A text field of the edit: `None` leaves it, `Some(None)` clears it,
/// `Some(Some(text))` sets it (trimmed, `max` characters at most)
fn edit_text(value: Option<&str>, max: usize, field: &str) -> Result<Option<Option<String>>> {
    let Some(value) = value.map(str::trim) else {
        return Ok(None);
    };
    if value.is_empty() {
        return Ok(Some(None));
    }
    if value.chars().count() > max || value.chars().any(|c| c.is_control() && c != '\n') {
        return Err(revolt_result::failed_validation(vec![
            revolt_result::ValidationProblem::length(field, 1, max),
        ]));
    }
    Ok(Some(Some(value.to_string())))
}

/// A link of the edit: like [`edit_text`], and an `https://` address
fn edit_link(value: Option<&str>, field: &str) -> Result<Option<Option<String>>> {
    match edit_text(value, BOT_LINK_MAX, field)? {
        Some(Some(link)) => Ok(Some(Some(crate::routes::bots::verification::required_link(
            &link, field,
        )?))),
        other => Ok(other),
    }
}

/// # Edit a bot (Owner only)
///
/// Its display name and profile text, its links, whether it is public or
/// discoverable, and the privileged intents Trust & Safety approved.
#[post("/bots/<id>/edit", data = "<data>")]
pub async fn edit(
    db: &State<Database>,
    staff: StaffContext,
    id: &str,
    data: Form<DataEditBot, may::Own>,
) -> Result<Json<BotDetail>> {
    edit_core(db, &staff, id, data.into_inner()).await.map(Json)
}

/// See [`edit`]
pub(super) async fn edit_core(
    db: &Database,
    staff: &StaffContext,
    id: &str,
    data: DataEditBot,
) -> Result<BotDetail> {
    staff.require_owner_step_up(db).await?;
    let why = reason(&data.reason)?;
    let display_name = edit_text(data.display_name.as_deref(), BOT_DISPLAY_NAME_MAX, "display_name")?;
    if display_name
        .as_ref()
        .is_some_and(|d| d.as_ref().is_some_and(|d| d.contains('\n')))
    {
        return Err(revolt_result::failed_validation(vec![
            revolt_result::ValidationProblem::new("display_name", "one line"),
        ]));
    }
    let description = edit_text(data.description.as_deref(), BOT_DESCRIPTION_MAX, "description")?;
    let website_url = edit_link(data.website_url.as_deref(), "website_url")?;
    let support_url = edit_link(data.support_url.as_deref(), "support_url")?;
    let terms_of_service_url = edit_link(data.terms_of_service_url.as_deref(), "terms_of_service_url")?;
    let privacy_policy_url = edit_link(data.privacy_policy_url.as_deref(), "privacy_policy_url")?;
    if data
        .approved_intents
        .is_some_and(|i| i < 0 || (i as u64) & !GatewayIntents::PRIVILEGED != 0)
    {
        return Err(revolt_result::failed_validation(vec![
            revolt_result::ValidationProblem::new("approved_intents", "privileged"),
        ]));
    }

    // permission bits the server knows, nothing past them
    if data.default_permissions.is_some_and(|bits| {
        bits < 0
            || (bits as u64) & !(revolt_permissions::ChannelPermission::GrantAllSafe as u64) != 0
    }) {
        return Err(revolt_result::failed_validation(vec![
            revolt_result::ValidationProblem::new("default_permissions", "known permission bits"),
        ]));
    }

    let mut bot = db.fetch_bot(id).await?;
    let mut user = db.fetch_user(&bot.id).await?;
    let profile = user.profile.clone().unwrap_or_default();

    // what really changes
    let mut changed: Vec<&str> = vec![];
    let mut partial = PartialBot::default();
    let mut remove_bot = vec![];
    for (name, value, current, field) in [
        ("website_url", &website_url, &bot.website_url, FieldsBot::WebsiteURL),
        ("support_url", &support_url, &bot.support_url, FieldsBot::SupportURL),
        (
            "terms_of_service_url",
            &terms_of_service_url,
            &bot.terms_of_service_url,
            FieldsBot::TermsOfServiceURL,
        ),
        (
            "privacy_policy_url",
            &privacy_policy_url,
            &bot.privacy_policy_url,
            FieldsBot::PrivacyPolicyURL,
        ),
    ] {
        match value {
            Some(Some(link)) if link != current => {
                changed.push(name);
                let link = Some(link.clone());
                match field {
                    FieldsBot::WebsiteURL => partial.website_url = link,
                    FieldsBot::SupportURL => partial.support_url = link,
                    FieldsBot::TermsOfServiceURL => partial.terms_of_service_url = link,
                    _ => partial.privacy_policy_url = link,
                }
            }
            Some(None) if !current.is_empty() => {
                changed.push(name);
                remove_bot.push(field);
            }
            _ => {}
        }
    }
    if let Some(public) = data.public.filter(|p| *p != bot.public) {
        changed.push("public");
        partial.public = Some(public);
    }
    if let Some(discoverable) = data.discoverable.filter(|d| *d != bot.discoverable) {
        changed.push("discoverable");
        partial.discoverable = Some(discoverable);
    }
    if let Some(intents) = data.approved_intents.filter(|i| *i != bot.approved_intents) {
        changed.push("approved_intents");
        partial.approved_intents = Some(intents);
    }
    if let Some(bits) = data
        .default_permissions
        .filter(|b| Some(*b) != bot.default_permissions)
    {
        changed.push("default_permissions");
        partial.default_permissions = Some(bits);
    }
    if let Some(analytics) = data.analytics.filter(|a| *a != bot.analytics) {
        changed.push("analytics");
        partial.analytics = Some(analytics);
    }
    if let Some(show) = data.show_creator.filter(|s| *s != bot.show_creator) {
        changed.push("show_creator");
        partial.show_creator = Some(show);
    }
    if data.clear_interactions_endpoint && bot.interactions_endpoint.is_some() {
        changed.push("interactions_endpoint cleared");
        remove_bot.push(FieldsBot::InteractionsEndpoint);
    }
    if data.reset_token {
        changed.push("token reset");
        remove_bot.push(FieldsBot::Token);
    }

    let mut user_partial = PartialUser::default();
    let mut remove_user = vec![];
    match &display_name {
        Some(Some(name)) if user.display_name.as_ref() != Some(name) => {
            changed.push("display_name");
            user_partial.display_name = Some(name.clone());
        }
        Some(None) if user.display_name.is_some() => {
            changed.push("display_name");
            remove_user.push(FieldsUser::DisplayName);
        }
        _ => {}
    }
    let avatar = super::platform::picture_id(data.avatar.as_deref());
    let banner = super::platform::picture_id(data.banner.as_deref());
    match &description {
        Some(Some(text)) if profile.content.as_ref() != Some(text) => {
            changed.push("description");
            let mut profile = profile.clone();
            profile.content = Some(text.clone());
            user_partial.profile = Some(profile);
        }
        Some(None) if profile.content.is_some() => {
            changed.push("description");
            if banner.is_some() {
                // the whole profile is written with the banner, without it
                let mut profile = profile.clone();
                profile.content = None;
                user_partial.profile = Some(profile);
            } else {
                remove_user.push(FieldsUser::ProfileContent);
            }
        }
        _ => {}
    }
    if let Some(avatar) = &avatar {
        super::platform::check_staff_upload(db, staff, "avatars", "avatar", avatar).await?;
        changed.push("avatar replaced");
    }
    if let Some(banner) = &banner {
        super::platform::check_staff_upload(db, staff, "backgrounds", "banner", banner).await?;
        changed.push("banner replaced");
    }
    if changed.is_empty() {
        return Err(create_error!(FailedValidation {
            error: "nothing would change".to_string()
        }));
    }

    let mut record = staff.record("staff.bot.edit", None);
    record.target_kind = Some("bot".to_string());
    record.target_id = Some(bot.id.clone());
    record.reason = Some(why);
    record.summary = Some(changed.join(", "));
    let public_changed = partial.public.is_some();
    let bot_changes = partial != PartialBot::default() || !remove_bot.is_empty();
    let user_changes = user_partial != PartialUser::default()
        || !remove_user.is_empty()
        || avatar.is_some()
        || banner.is_some();
    let uploader = staff.user.id.clone();
    audited(db, record, async {
        if bot_changes {
            bot.update(db, partial, remove_bot).await?;
        }
        // the files are claimed for the bot's account with the change; the
        // old ones stay stored
        if let Some(avatar) = &avatar {
            user_partial.avatar =
                Some(revolt_database::File::use_user_avatar(db, avatar, &user.id, &uploader).await?);
        }
        if let Some(banner) = &banner {
            let mut profile = user_partial.profile.clone().unwrap_or_else(|| profile.clone());
            profile.background =
                Some(revolt_database::File::use_background(db, banner, &user.id, &uploader).await?);
            user_partial.profile = Some(profile);
        }
        if user_changes {
            user.update(db, user_partial, remove_user).await?;
        }
        Ok(())
    })
    .await?;
    if public_changed {
        // who may read its commands follows the public flag
        crate::util::public_commands::forget(&bot.id);
    }
    bot_detail(db, &bot.id).await
}

#[derive(Deserialize)]
pub struct DataDisableBot {
    pub category: SafetyCategory,
    /// Shown to the owner in their account standing
    pub public_reason: String,
    pub internal_note: Option<String>,
}

/// # Disable a bot
///
/// The bot can't sign in and is unlisted. A staff case is opened, so the
/// owner sees the reason and can appeal; reverse it from the case.
#[post("/bots/<id>/disable", data = "<data>")]
pub async fn disable(
    db: &State<Database>,
    staff: StaffContext,
    id: &str,
    data: Form<DataDisableBot, may::Reports>,
) -> Result<Json<SafetyAction>> {
    disable_core(db, &staff, id, data.into_inner())
        .await
        .map(Json)
}

/// The console's `disable`, for any caller holding a [`StaffContext`]
/// (the console route and Zrzur Desk): the same checks and records
pub(super) async fn disable_core(
    db: &Database,
    staff: &StaffContext,
    id: &str,
    data: DataDisableBot,
) -> Result<SafetyAction> {
    staff.require(db, StaffPermission::ReportsResolve).await?;
    let public_reason = reason(&data.public_reason)?;
    let bot = db.fetch_bot(id).await?;
    let bot_user = db.fetch_user(&bot.id).await?;
    let mut record = staff.record("staff.bot.disable", Some(StaffPermission::ReportsResolve));
    record.target_kind = Some("bot".to_string());
    record.target_id = Some(bot.id.clone());
    record.reason = Some(public_reason.clone());
    record.summary = Some(format!("owner={}", bot.owner));
    let protected = bot.owner == staff.user.id
        || db
            .fetch_staff_grant(&bot.owner)
            .await?
            .is_some_and(|g| g.is_active(staff.now));
    if protected {
        record_platform_audit(db, record, AuditOutcome::Denied).await?;
        return Err(create_error!(NotPrivileged));
    }
    record_platform_audit(db, record.clone(), AuditOutcome::Success).await?;
    let result = async {
        let case = open_staff_case(
            db,
            &staff.user,
            SafetyTargetKind::Bot,
            &bot_user,
            &bot.owner,
            data.category,
            data.internal_note.as_deref().unwrap_or(&public_reason),
        )
        .await?;
        take_as(
            db,
            &staff.user,
            &super::safety::bridged(&staff),
            &case.id,
            DataSafetyAction {
                kind: SafetyActionKind::DisableBot,
                category: Some(data.category),
                public_reason: public_reason.clone(),
                internal_note: data.internal_note.clone(),
                duration_days: None,
                activity_value: None,
                reporter_note: None,
                version: case.version,
            },
        )
        .await
    }
    .await;
    if let Err(error) = &result {
        let mut failed = record;
        failed.summary = Some(
            format!("{:?}", error.error_type)
                .chars()
                .take(200)
                .collect(),
        );
        let _ = record_platform_audit(db, failed, AuditOutcome::Failed).await;
    }
    result
}

#[derive(Serialize)]
pub struct VerificationEntry {
    #[serde(flatten)]
    pub request: VerificationView,
    pub bot: Option<BotRow>,
    pub servers: usize,
}

/// # Verification requests
///
/// `status` is Pending (default), Approved, Denied, Revoked or all; oldest
/// first.
#[get("/bot-verifications?<status>&<after>")]
pub async fn verifications(
    db: &State<Database>,
    staff: StaffContext,
    status: Option<&str>,
    after: Option<&str>,
) -> Result<Json<Vec<VerificationEntry>>> {
    verifications_core(db, &staff, status, after)
        .await
        .map(Json)
}

/// The console's `verifications`, for any caller holding a [`StaffContext`]
/// (the console route and Zrzur Desk): the same checks and records
pub(super) async fn verifications_core(
    db: &Database,
    staff: &StaffContext,
    status: Option<&str>,
    after: Option<&str>,
) -> Result<Vec<VerificationEntry>> {
    staff.require(db, StaffPermission::ServersRead).await?;
    let status = match status {
        None | Some("Pending") => Some(BotVerificationStatus::Pending),
        Some("Approved") => Some(BotVerificationStatus::Approved),
        Some("Denied") => Some(BotVerificationStatus::Denied),
        Some("Revoked") => Some(BotVerificationStatus::Revoked),
        Some("ChangesRequested") => Some(BotVerificationStatus::ChangesRequested),
        Some("Withdrawn") => Some(BotVerificationStatus::Withdrawn),
        Some("all") => None,
        _ => return Err(create_error!(InvalidOperation)),
    };
    let requests = db
        .fetch_bot_verifications(status, after.map(str::to_string), 50)
        .await?;
    // the bots, their users and their server counts: one query each
    let ids: Vec<String> = requests.iter().map(|r| r.bot_id.clone()).collect();
    let bots = rows(db, db.staff_fetch_bots(&ids).await?).await?;
    let counts = db.staff_server_counts(&ids).await?;
    let mut entries = Vec::with_capacity(requests.len());
    for request in requests {
        let bot = bots.iter().find(|b| b.id == request.bot_id).cloned();
        let servers = counts.get(&request.bot_id).copied().unwrap_or(0) as usize;
        entries.push(VerificationEntry {
            request: view(request),
            bot,
            servers,
        });
    }
    Ok(entries)
}

/// A request as the review room shows it: the request, the bot, and the
/// bot's own profile (picture, description, links)
#[derive(Serialize)]
pub struct RoomEntry {
    #[serde(flatten)]
    pub entry: VerificationEntry,
    /// The bot's display name, or its username
    pub name: String,
    /// The id of the bot's profile picture on the file server
    pub avatar: Option<String>,
    pub description: Option<String>,
    pub links: Vec<String>,
}

/// # Zrzur Desk: bot verification requests for the review room
///
/// The desk bot only (404 for anyone else, and when the desk is off):
/// the waiting requests, oldest first, with what a reviewer needs to see.
/// Reading only; a decision is a press handed back to `/staff/desk/act`,
/// where the presser's own staff grant and desk session decide.
#[get("/desk/room/verifications")]
pub async fn room_verifications(
    db: &State<Database>,
    user: revolt_database::User,
) -> Result<Json<Vec<RoomEntry>>> {
    super::desk::settings(&user).await?;
    let requests = db
        .fetch_bot_verifications(Some(BotVerificationStatus::Pending), None, 50)
        .await?;
    let ids: Vec<String> = requests.iter().map(|r| r.bot_id.clone()).collect();
    let bots = rows(db, db.staff_fetch_bots(&ids).await?).await?;
    let bot_users = db.fetch_users(&ids).await?;
    let counts = db.staff_server_counts(&ids).await?;
    let mut entries = Vec::with_capacity(requests.len());
    for request in requests {
        let bot_user = bot_users.iter().find(|u| u.id == request.bot_id).cloned();
        let bot = bots.iter().find(|b| b.id == request.bot_id).cloned();
        let servers = counts.get(&request.bot_id).copied().unwrap_or(0) as usize;
        let profile = bot_user.as_ref().and_then(|u| u.profile.clone());
        entries.push(RoomEntry {
            name: bot_user
                .as_ref()
                .map(|u| u.display_name.clone().unwrap_or_else(|| u.username.clone()))
                .unwrap_or_default(),
            avatar: bot_user.as_ref().and_then(|u| u.avatar.as_ref().map(|a| a.id.clone())),
            description: profile.as_ref().and_then(|p| p.content.clone()),
            links: profile.map(|p| p.links).unwrap_or_default(),
            entry: VerificationEntry {
                request: view(request),
                bot,
                servers,
            },
        });
    }
    Ok(Json(entries))
}

/// Sets or clears the verified flag and the mark on the bot's profile;
/// `intents` are added to the approved privileged intents
pub(crate) async fn set_verified(db: &Database, bot_id: &str, verified: bool, intents: i64) -> Result<()> {
    let mut bot = db.fetch_bot(bot_id).await?;
    let flags = bot.flags.unwrap_or_default();
    let flags = if verified {
        flags | VERIFIED
    } else {
        flags & !VERIFIED
    };
    let approved_intents = (intents != 0).then_some(bot.approved_intents | intents);
    bot.update(
        db,
        PartialBot {
            flags: Some(flags),
            approved_intents,
            ..Default::default()
        },
        vec![],
    )
    .await?;
    if let Err(error) = revolt_database::sync_verified_bot_developer(db, &bot.owner).await {
        log::error!("verified developer badge for {}: {error:?}", bot.owner);
    }
    let mut user = db.fetch_user(&bot.id).await?;
    user.update(
        db,
        PartialUser {
            bot: Some(BotInformation {
                owner: bot.owner.clone(),
                verified,
            }),
            ..Default::default()
        },
        vec![],
    )
    .await
}

#[derive(Deserialize)]
pub struct DataVerificationDecision {
    pub approve: bool,
    /// With `approve: false`: send the request back to the owner with the
    /// changes asked for (no waiting time), instead of denying it
    #[serde(default)]
    pub changes: bool,
    /// Shown to the owner; required to deny or to ask for changes
    pub note: Option<String>,
}

/// # Decide a verification request
#[post("/bot-verifications/<id>", data = "<data>")]
pub async fn decide_verification(
    db: &State<Database>,
    staff: StaffContext,
    id: &str,
    data: Form<DataVerificationDecision, may::ReviewBots>,
) -> Result<Json<VerificationView>> {
    decide_verification_core(db, &staff, id, data.into_inner())
        .await
        .map(Json)
}

/// The console's `decide_verification`, for any caller holding a [`StaffContext`]
/// (the console route and Zrzur Desk): the same checks and records
pub(super) async fn decide_verification_core(
    db: &Database,
    staff: &StaffContext,
    id: &str,
    data: DataVerificationDecision,
) -> Result<VerificationView> {
    staff.require(db, StaffPermission::ReviewsBots).await?;
    if data.approve && data.changes {
        return Err(create_error!(InvalidOperation));
    }
    let note = match data
        .note
        .as_deref()
        .map(str::trim)
        .filter(|n| !n.is_empty())
    {
        Some(note) => Some(reason(note)?),
        None if data.approve => None,
        None => {
            return Err(revolt_result::failed_validation(vec![
                revolt_result::ValidationProblem::new("note", "required"),
            ]));
        }
    };
    let mut request = db.fetch_bot_verification(id).await?;
    if request.status != BotVerificationStatus::Pending {
        return Err(create_error!(InvalidOperation));
    }
    let bot = db.fetch_bot(&request.bot_id).await?;
    // nobody verifies their own bot
    if bot.owner == staff.user.id {
        return Err(create_error!(NotPrivileged));
    }
    // the owner's lines still hold (an adult with a confirmed e-mail, a bot
    // that is not suspended); servers and age are the reviewer's judgement
    if data.approve {
        let owner = db.fetch_user(&bot.owner).await?;
        let programs = revolt_config::config().await.api.badge_programs;
        let checklist = revolt_database::program_eligibility(
            db,
            &programs,
            revolt_database::BadgeProgram::VerifiedBot,
            &owner,
            &bot.id,
            false,
            false,
            staff.now,
        )
        .await?;
        let missing = checklist.missing();
        if !missing.is_empty() {
            return Err(create_error!(FailedValidation {
                error: format!("not_eligible:{}", missing.join(","))
            }));
        }
    }
    let mut record = staff.record(
        "staff.bot.verification",
        Some(StaffPermission::ServersRestrict),
    );
    record.target_kind = Some("bot".to_string());
    record.target_id = Some(bot.id.clone());
    record.reason = note.clone();
    record.summary = Some(
        if data.approve {
            "approve"
        } else if data.changes {
            "changes"
        } else {
            "deny"
        }
        .to_string(),
    );
    request.status = if data.approve {
        BotVerificationStatus::Approved
    } else if data.changes {
        BotVerificationStatus::ChangesRequested
    } else {
        BotVerificationStatus::Denied
    };
    request.decided_at = Some(staff.now);
    request.decided_by = Some(staff.user.id.clone());
    request.decision_note = note;
    let approve = data.approve;
    let intents = request.intents;
    let mut reverted = request.clone();
    reverted.status = BotVerificationStatus::Pending;
    reverted.decided_at = None;
    reverted.decided_by = None;
    reverted.decision_note = None;
    audited_noting(db, record, async {
        // two reviewers at once: only the first decision counts
        if !db
            .decide_bot_verification(&request, BotVerificationStatus::Pending)
            .await
            .map_err(|error| (error, None))?
        {
            return Err((create_error!(InvalidOperation), None));
        }
        if approve {
            if let Err(error) = set_verified(db, &bot.id, true, intents).await {
                // put the request back so it can be decided again
                let back = db.decide_bot_verification(&reverted, request.status).await;
                if matches!(back, Ok(true)) {
                    return Err((error, None));
                }
                log::error!("bot verification {} could not be put back", request.id);
                return Err((error, Some("revert failed")));
            }
        }
        Ok(())
    })
    .await?;
    let bot_name = db
        .fetch_user(&bot.id)
        .await
        .map(|u| u.username)
        .unwrap_or_default();
    let key = if data.approve {
        "bot.verified"
    } else if data.changes {
        "bot.changes_requested"
    } else {
        "bot.denied"
    };
    crate::util::official::bot(
        db,
        &bot.owner,
        key,
        &bot_name,
        request.decision_note.as_deref(),
    )
    .await;
    Ok(view(request))
}

#[derive(Deserialize)]
pub struct DataUnverify {
    pub reason: String,
}

/// # Take the verified mark away
#[post("/bots/<id>/unverify", data = "<data>")]
pub async fn unverify(
    db: &State<Database>,
    staff: StaffContext,
    id: &str,
    data: Form<DataUnverify, may::RestrictServers>,
) -> Result<()> {
    unverify_core(db, &staff, id, data.into_inner()).await
}

/// The console's `unverify`, for any caller holding a [`StaffContext`]
/// (the console route and Zrzur Desk): the same checks and records
pub(super) async fn unverify_core(
    db: &Database,
    staff: &StaffContext,
    id: &str,
    data: DataUnverify,
) -> Result<()> {
    staff.require(db, StaffPermission::ServersRestrict).await?;
    let why = reason(&data.reason)?;
    let bot = db.fetch_bot(id).await?;
    if bot.flags.unwrap_or_default() & VERIFIED == 0 {
        return Err(create_error!(NoEffect));
    }
    let mut record = staff.record("staff.bot.unverify", Some(StaffPermission::ServersRestrict));
    record.target_kind = Some("bot".to_string());
    record.target_id = Some(bot.id.clone());
    record.reason = Some(why.clone());
    audited(db, record, async {
        set_verified(db, &bot.id, false, 0).await?;
        if let Some(mut approved) = db
            .fetch_bot_verifications_for_bot(&bot.id)
            .await?
            .into_iter()
            .find(|r| r.status == BotVerificationStatus::Approved)
        {
            approved.status = BotVerificationStatus::Revoked;
            approved.decided_at = Some(staff.now);
            approved.decided_by = Some(staff.user.id.clone());
            approved.decision_note = Some(why.clone());
            db.decide_bot_verification(&approved, BotVerificationStatus::Approved)
                .await?;
        }
        Ok(())
    })
    .await?;
    // an approved Verified Bot application ends with the mark
    revolt_database::bot_programs_ended(db, &bot.id, &bot.owner, "mark_removed").await;
    let name = db.fetch_user(&bot.id).await.map(|u| u.username).unwrap_or_default();
    crate::util::official::bot(db, &bot.owner, "bot.unverified", &name, Some(&why)).await;
    Ok(())
}

#[derive(Deserialize)]
pub struct DataDeleteBot {
    pub reason: String,
}

#[derive(Serialize)]
pub struct DeletedBot {
    pub id: String,
    pub username: Option<String>,
    pub owner_id: String,
    pub deleted: bool,
}

/// # Delete a bot
///
/// The same deletion its owner can do: it leaves its servers and groups,
/// its commands and installs go and its token stops working. A bot that is
/// already gone answers `NotFound` every time.
#[post("/bots/<id>/delete", data = "<data>")]
pub async fn delete(
    db: &State<Database>,
    voice_client: &State<revolt_database::voice::VoiceClient>,
    staff: StaffContext,
    id: &str,
    data: Form<DataDeleteBot, may::Own>,
) -> Result<Json<DeletedBot>> {
    delete_core(db, voice_client, &staff, id, data.into_inner())
        .await
        .map(Json)
}

/// The console's `delete`, for any caller holding a [`StaffContext`] (the
/// console route and Zrzur Desk): the same checks and records
pub(super) async fn delete_core(
    db: &Database,
    voice_client: &revolt_database::voice::VoiceClient,
    staff: &StaffContext,
    id: &str,
    data: DataDeleteBot,
) -> Result<DeletedBot> {
    super::deletion::require_delete_gate(db, staff, "staff.bot.delete", "bot", id).await?;
    let why = reason(&data.reason)?;
    let bot = db.fetch_bot(id).await?;
    let username = db.fetch_user(&bot.id).await.ok().map(|u| u.username);
    super::deletion::delete_bot(db, voice_client, staff, &bot, &why).await?;
    crate::util::official::bot(
        db,
        &bot.owner,
        "bot.deleted",
        username.as_deref().unwrap_or_default(),
        Some(&why),
    )
    .await;
    Ok(DeletedBot {
        id: bot.id,
        username,
        owner_id: bot.owner,
        deleted: true,
    })
}
