//! Server applications (proposal 0011): forms people fill in to apply to a
//! server's staff, a team, a partner programme. Reviewers read the answers,
//! vote and leave notes, then accept (the form's roles are given) or refuse
//! with a reason; the applicant is told in their private messages.
//!
//! Who may do what:
//! - **Managers** (Manage Server) switch applications on (`PATCH
//!   /servers/<id>`, field `applications`), make and change the forms and
//!   post their panels. Giving roles on accept is set up only with Assign
//!   Roles and only for roles below one's own (as on-join roles).
//! - **Reviewers** of a form: the holders of its reviewer roles (or, when
//!   it names none, of the server's reviewer roles) and every manager. They
//!   list, read, vote on, note, accept and refuse its applications, never
//!   their own. Accepting gives each role only when the reviewer ranks above
//!   it and above the applicant, as the role code does by hand. A reviewer
//!   who is timed out reads but does not act.
//! - **Members** see the open forms, apply, read and withdraw their own
//!   applications. Votes, notes and who decided stay with the reviewers.
//!
//! The instance switch is `features.applications`; while it or the server's
//! switch is off, every route answers `ApplicationsDisabled`. People outside
//! the server get NotFound. Limits come from the server's Wings level
//! (proposal 0007), read in [`limits`] only.
//!
//! The questions reuse the ticket form model ([`v0::Modal`]): the same
//! fields, checks and answer rendering as a ticket form
//! (`tickets::form_answers`). The panel is a message the server posts, like
//! a ticket panel, whose button `za:apply:<form>` the apps answer by opening
//! the form.

use std::collections::HashSet;
use std::time::SystemTime;

use iso8601_timestamp::{Duration, Timestamp};
use revolt_config::{config, PerkLimits};
use revolt_database::{
    events::client::EventV1,
    util::{permissions::DatabasePermissionQuery, reference::Reference},
    ApplicationQuery, AuditLogEntryAction, Database, File, Member, PartialMember, PartialMessage,
    Server, User, AMQP,
};
use revolt_models::v0::{
    self, ApplicationForm, ApplicationStatus, ButtonStyle, Component, ComponentBlock,
    ServerApplication,
};
use revolt_permissions::{calculate_server_permissions, ChannelPermission, PermissionQuery};
use revolt_result::{create_error, Error, Result};
use rocket::{serde::json::Json, State};
use rocket_empty::EmptyResponse;
use ulid::Ulid;
use validator::Validate;

use super::tickets;

/// Custom id of an application form
pub const FORM_ID: &str = "za:form";
/// The panel's button: `za:apply:<form>`
pub const APPLY: &str = "za:apply";

/// Questions a form holds at most, whatever the level says
const MAX_QUESTIONS: usize = 25;
/// Roles given on accept at most, whatever the level says
const MAX_ROLES_ON_ACCEPT: usize = 10;
/// Forms a server holds at most, whatever the level says
const MAX_FORMS: usize = 50;
/// Reviewer roles of a server or a form, required roles of a form
const MAX_ROLE_LIST: usize = 10;
const MAX_DAYS: u32 = 3650;
const MAX_COOLDOWN_DAYS: u32 = 90;
const DEFAULT_MAX_PENDING: u32 = 50;
const MAX_PENDING: u32 = 1000;
/// Notes one application holds
const MAX_NOTES: usize = 100;
/// Answers sent with one application (fields a form has, with room)
const MAX_ANSWERS: usize = 50;
const PAGE: i64 = 50;
const MAX_PAGE: i64 = 100;
/// People an application update is sent to at most
const MAX_REVIEWERS_TOLD: usize = 500;
/// How long applying holds the lock of a form
const LOCK_SECONDS: u64 = 10;
/// Applications one person sends with one form in a day, whatever became
/// of them: applying and withdrawing again and again can't flood the
/// reviewers and the log channel
const MAX_APPLIES_PER_DAY: usize = 3;

fn invalid(field: &str, reason: &str) -> Error {
    create_error!(ApplicationInvalid {
        field: field.to_string(),
        reason: reason.to_string()
    })
}

fn conflict(reason: &str) -> Error {
    create_error!(ApplicationConflict {
        reason: reason.to_string()
    })
}

fn ineligible(reason: &str) -> Error {
    create_error!(ApplicationIneligible {
        reason: reason.to_string(),
        until: None
    })
}

fn not_reviewer() -> Error {
    create_error!(MissingPermission {
        permission: "ApplicationReviewer".to_string()
    })
}

fn not_manager() -> Error {
    create_error!(MissingPermission {
        permission: ChannelPermission::ManageServer.to_string()
    })
}

fn disabled() -> Error {
    create_error!(ApplicationsDisabled)
}

/// A time as the API writes it
fn iso(time: Timestamp) -> String {
    serde_json::to_value(time)
        .ok()
        .and_then(|value| value.as_str().map(str::to_string))
        .unwrap_or_default()
}

fn whole_days_since(then: Timestamp, now: Timestamp) -> i64 {
    now.duration_since(then).whole_days()
}

// ---- limits (proposal 0007): every read of the server's level is here ----

/// What the server's Wings level allows
struct Limits {
    forms: usize,
    questions: usize,
    roles: usize,
    votes: bool,
}

const KEY_FORMS: &str = "application_forms";
const KEY_QUESTIONS: &str = "application_questions";
const KEY_ROLES: &str = "application_roles";
const KEY_VOTES: &str = "application_votes";

async fn limits(server: &Server) -> Limits {
    let (_, limits) = revolt_database::server_limits(server).await;
    Limits {
        forms: limits.size(KEY_FORMS).min(MAX_FORMS),
        questions: limits.size(KEY_QUESTIONS).min(MAX_QUESTIONS),
        roles: limits.size(KEY_ROLES).min(MAX_ROLES_ON_ACCEPT),
        votes: limits.flag(KEY_VOTES),
    }
}

/// `LevelRequired` for one of the keys above
async fn level_required(key: &'static str, allowed: impl Fn(&PerkLimits) -> bool) -> Error {
    revolt_database::level_required(key, allowed).await
}

// ---- who is asking ----

/// The server and what the person asking may do in it
struct Seen {
    server: Server,
    member: Option<Member>,
    owner: bool,
    /// Manage Server (or the owner)
    manager: bool,
    /// Assign Roles (or the owner)
    assign: bool,
    /// Their rank: a lower number ranks higher. The owner outranks all.
    rank: i64,
}

impl Seen {
    fn timed_out(&self) -> bool {
        !self.owner && self.member.as_ref().is_some_and(Member::in_timeout)
    }

    fn settings(&self) -> v0::ServerApplications {
        self.server.applications.clone().unwrap_or_default()
    }

    /// The roles that review this form
    fn reviewer_roles(&self, form: &ApplicationForm) -> Vec<String> {
        if form.reviewer_roles.is_empty() {
            self.settings().reviewer_roles
        } else {
            form.reviewer_roles.clone()
        }
    }

    /// Reads and decides this form's applications
    fn reviews(&self, form: &ApplicationForm) -> bool {
        if self.manager {
            return true;
        }
        let roles = self.reviewer_roles(form);
        self.member
            .as_ref()
            .is_some_and(|member| member.roles.iter().any(|role| roles.contains(role)))
    }

    /// May act on this application as its reviewer: reviews the form, is
    /// not the applicant and not timed out
    fn require_reviewer(&self, user: &User, form: &ApplicationForm, application: &ServerApplication) -> Result<()> {
        if application.user == user.id || !self.reviews(form) || self.timed_out() {
            Err(not_reviewer())
        } else {
            Ok(())
        }
    }

    fn require_manager(&self) -> Result<()> {
        if self.manager && !self.timed_out() {
            Ok(())
        } else {
            Err(not_manager())
        }
    }
}

/// The instance switch
async fn require_instance() -> Result<()> {
    if config().await.features.applications {
        Ok(())
    } else {
        Err(disabled())
    }
}

/// The server's switch
fn require_server(server: &Server) -> Result<()> {
    if server.applications.as_ref().is_some_and(|a| a.enabled) {
        Ok(())
    } else {
        Err(disabled())
    }
}

/// The server and your rights in it; NotFound outside it, then
/// ApplicationsDisabled while it has applications off
async fn seen(db: &Database, user: &User, target: Reference<'_>) -> Result<Seen> {
    require_instance().await?;
    let server = target.as_server(db).await?;
    let owner = server.owner == user.id;
    let mut query = DatabasePermissionQuery::new(db, user).server(&server);
    if !owner && !query.are_we_a_member().await {
        return Err(create_error!(NotFound));
    }
    let permissions = calculate_server_permissions(&mut query).await;
    let rank = if owner {
        i64::MIN
    } else {
        query.get_member_rank().unwrap_or(i64::MAX)
    };
    let member = db.fetch_member(&server.id, &user.id).await.ok();
    require_server(&server)?;
    Ok(Seen {
        owner,
        manager: owner || permissions.has_channel_permission(ChannelPermission::ManageServer),
        assign: owner || permissions.has_channel_permission(ChannelPermission::AssignRoles),
        rank,
        member,
        server,
    })
}

async fn form_of(db: &Database, server: &Server, id: &str) -> Result<ApplicationForm> {
    let form = db.fetch_application_form(id).await?;
    if form.server != server.id {
        return Err(create_error!(NotFound));
    }
    Ok(form)
}

async fn application_of(db: &Database, server: &Server, id: &str) -> Result<ServerApplication> {
    let application = db.fetch_application(id).await?;
    if application.server != server.id {
        return Err(create_error!(NotFound));
    }
    Ok(application)
}

// ---- settings ----

/// Roles of this server, each once, at most `max`
fn check_role_list(server: &Server, field: &str, roles: &mut Vec<String>, max: usize) -> Result<()> {
    let mut seen = HashSet::new();
    roles.retain(|role| seen.insert(role.clone()));
    if roles.len() > max {
        return Err(invalid(field, "too_many"));
    }
    if roles.iter().any(|role| !server.roles.contains_key(role)) {
        return Err(invalid(field, "unknown_role"));
    }
    Ok(())
}

/// Application settings as a manager sends them (`PATCH /servers/<id>`):
/// reviewer roles and the log channel of this server
pub async fn check_settings(
    db: &Database,
    server: &Server,
    settings: &mut v0::ServerApplications,
) -> Result<()> {
    check_role_list(server, "reviewer_roles", &mut settings.reviewer_roles, MAX_ROLE_LIST)?;
    if let Some(channel) = &settings.log_channel {
        if !server.channels.contains(channel) {
            return Err(invalid("log_channel", "unknown_channel"));
        }
        match db.fetch_channel(channel).await? {
            revolt_database::Channel::TextChannel { voice: None, .. } => {}
            _ => return Err(invalid("log_channel", "unknown_channel")),
        }
    }
    Ok(())
}

// ---- forms ----

/// What changed in a form, so that a level lost later never blocks an edit
/// of something else
struct Changed {
    questions: bool,
    /// Roles given on accept that were not given before
    new_roles: Vec<String>,
    /// Whether the reviewer roles changed: reviewers give the roles on
    /// accept, so choosing them is giving roles too
    new_reviewers: bool,
}

/// A form as a manager sends it: texts trimmed, the questions a valid form
/// within the level, roles of this server the manager may give
async fn check_form(seen: &Seen, form: &mut ApplicationForm, changed: Changed) -> Result<()> {
    form.title = form.title.trim().to_string();
    let title_length = form.title.chars().count();
    if title_length == 0 {
        return Err(invalid("title", "empty"));
    }
    if title_length > 64 {
        return Err(invalid("title", "too_long"));
    }
    form.description = form
        .description
        .as_ref()
        .map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty());
    if form.description.as_ref().is_some_and(|text| text.chars().count() > 1000) {
        return Err(invalid("description", "too_long"));
    }

    // the questions: a ticket form, with more fields
    form.form.custom_id = FORM_ID.to_string();
    form.form.title = form
        .title
        .chars()
        .take(v0::component_limits::MODAL_TITLE_LENGTH)
        .collect::<String>()
        .trim()
        .to_string();
    form.form
        .validate_form(MAX_QUESTIONS, MAX_QUESTIONS * 2)
        .map_err(|error| create_error!(FailedValidation { error }))?;

    let limits = limits(&seen.server).await;
    if changed.questions {
        let questions = form.form.fields().count();
        if questions > limits.questions {
            return Err(level_required(KEY_QUESTIONS, move |l| l.size(KEY_QUESTIONS) >= questions).await);
        }
    }

    // roles given on accept: this server's, no bot's own, at most the level
    check_role_list(&seen.server, "roles_on_accept", &mut form.roles_on_accept, MAX_ROLES_ON_ACCEPT)?;
    for id in &form.roles_on_accept {
        if seen.server.roles.get(id).is_some_and(|role| role.is_managed()) {
            return Err(invalid("roles_on_accept", "managed_role"));
        }
    }
    let new_roles: Vec<&String> = changed
        .new_roles
        .iter()
        .filter(|id| form.roles_on_accept.contains(id))
        .collect();
    if !new_roles.is_empty() {
        // these roles are given to people, as Assign Roles does by hand
        if !seen.assign {
            return Err(create_error!(MissingPermission {
                permission: ChannelPermission::AssignRoles.to_string()
            }));
        }
        for id in new_roles {
            let rank = seen.server.roles.get(id).map(|role| role.rank).unwrap_or(i64::MIN);
            if !seen.owner && rank <= seen.rank {
                return Err(create_error!(NotElevated));
            }
        }
        let count = form.roles_on_accept.len();
        if count > limits.roles {
            return Err(level_required(KEY_ROLES, move |l| l.size(KEY_ROLES) >= count).await);
        }
    }

    check_role_list(&seen.server, "reviewer_roles", &mut form.reviewer_roles, MAX_ROLE_LIST)?;
    if changed.new_reviewers && !form.roles_on_accept.is_empty() && !seen.assign {
        // otherwise Manage Server alone could name its own role a reviewer
        // and hand out the roles on accept
        return Err(create_error!(MissingPermission {
            permission: ChannelPermission::AssignRoles.to_string()
        }));
    }
    let requirements = &mut form.requirements;
    if requirements.min_account_age_days > MAX_DAYS {
        return Err(invalid("requirements.min_account_age_days", "out_of_range"));
    }
    if requirements.min_member_days > MAX_DAYS {
        return Err(invalid("requirements.min_member_days", "out_of_range"));
    }
    check_role_list(&seen.server, "requirements.roles_any", &mut requirements.roles_any, MAX_ROLE_LIST)?;
    if form.cooldown_days > MAX_COOLDOWN_DAYS {
        return Err(invalid("cooldown_days", "out_of_range"));
    }
    if form.max_pending == 0 || form.max_pending > MAX_PENDING {
        return Err(invalid("max_pending", "out_of_range"));
    }
    Ok(())
}

/// The panel's message: the title, the description and an Apply button
fn panel_design(form: &ApplicationForm, label: Option<&str>) -> Vec<ComponentBlock> {
    let mut blocks = vec![ComponentBlock::Text {
        content: format!("### 📝 {}", form.title),
    }];
    if let Some(description) = &form.description {
        blocks.push(ComponentBlock::Text {
            content: description.clone(),
        });
    }
    blocks.push(ComponentBlock::ActionRow {
        components: vec![Component::Button {
            style: ButtonStyle::Primary,
            label: Some(label.unwrap_or("Apply").to_string()),
            emoji: None,
            custom_id: Some(format!("{APPLY}:{}", form.id)),
            url: None,
            disabled: !form.open,
            restrict: None,
        }],
    });
    vec![ComponentBlock::Container {
        components: blocks,
        accent: None,
        spoiler: false,
    }]
}

/// The label of the posted panel's button, to keep it when the panel is
/// drawn again
async fn posted_label(db: &Database, form: &ApplicationForm) -> Option<String> {
    let panel = form.panel.as_ref()?;
    let message = db.fetch_message(&panel.message).await.ok()?;
    let mut found = None;
    for block in message.components.unwrap_or_default() {
        if let ComponentBlock::Container { components, .. } = block {
            for inner in components {
                if let ComponentBlock::ActionRow { components } = inner {
                    for component in components {
                        if let Component::Button { label, .. } = component {
                            found = label;
                        }
                    }
                }
            }
        }
    }
    found
}

/// Draw a form's posted panel again (its texts or open state changed).
/// Best effort: the form is saved already.
async fn refresh_panel(db: &Database, form: &ApplicationForm) {
    let Some(panel) = &form.panel else {
        return;
    };
    let label = posted_label(db, form).await;
    let Ok(mut message) = db.fetch_message(&panel.message).await else {
        return;
    };
    if message.channel != panel.channel {
        return;
    }
    let design = panel_design(form, label.as_deref());
    if v0::validate_message_components(&design, &[]).is_err() {
        return;
    }
    if let Err(error) = message
        .update(
            db,
            PartialMessage {
                components: Some(design),
                ..Default::default()
            },
            vec![],
        )
        .await
    {
        log::warn!("panel of application form {}: {error:?}", form.id);
    }
}

/// Take a form's posted panel down (best effort)
async fn remove_panel(db: &Database, form: &ApplicationForm) {
    let Some(panel) = &form.panel else {
        return;
    };
    if let Ok(message) = db.fetch_message(&panel.message).await {
        if message.channel == panel.channel {
            if let Err(error) = message.delete(db).await {
                log::warn!("panel of application form {}: {error:?}", form.id);
            }
        }
    }
}

// ---- telling people ----

/// The people who review a form: holders of its reviewer roles and of roles
/// that manage the server, and the owner (at most [`MAX_REVIEWERS_TOLD`])
async fn reviewer_ids(db: &Database, server: &Server, form: &ApplicationForm) -> Vec<String> {
    let mut roles = if form.reviewer_roles.is_empty() {
        server
            .applications
            .as_ref()
            .map(|a| a.reviewer_roles.clone())
            .unwrap_or_default()
    } else {
        form.reviewer_roles.clone()
    };
    let managing = ChannelPermission::ManageServer as i64 | ChannelPermission::Administrator as i64;
    for (id, role) in &server.roles {
        if role.permissions.a & managing != 0 && !roles.contains(id) {
            roles.push(id.clone());
        }
    }
    let mut ids = vec![server.owner.clone()];
    if !roles.is_empty() {
        match db.fetch_all_members_with_roles(&server.id, &roles).await {
            Ok(members) => ids.extend(members.into_iter().map(|member| member.id.user)),
            Err(error) => log::warn!("reviewers of form {}: {error:?}", form.id),
        }
    }
    // everyone holds the default permissions: when they manage the server,
    // the reviewers are too many to tell one by one (the list still shows)
    let mut seen = HashSet::new();
    ids.retain(|id| seen.insert(id.clone()));
    ids.truncate(MAX_REVIEWERS_TOLD);
    ids
}

/// Send an application to its reviewers, and (`applicant`) without votes
/// and notes to the person who applied
async fn publish(db: &Database, server: &Server, form: &ApplicationForm, application: &ServerApplication, applicant: bool) {
    let mut reviewers = reviewer_ids(db, server, form).await;
    reviewers.retain(|id| id != &application.user);
    if !reviewers.is_empty() {
        EventV1::ApplicationUpdate {
            server: server.id.clone(),
            application: application.clone(),
        }
        .private_broadcast(reviewers)
        .await;
    }
    if applicant {
        EventV1::ApplicationUpdate {
            server: server.id.clone(),
            application: application.clone().for_applicant(),
        }
        .private(application.user.clone())
        .await;
    }
}

/// Tell about a new or changed form. An open form goes to the whole
/// server; a closed one only to its reviewers and the managers, as members
/// don't see it in the list either. A form that was open (`was_open`) and
/// is closed now is first taken from everyone's list, then given back to
/// the reviewers.
async fn tell_form(db: &Database, server: &Server, form: &ApplicationForm, was_open: bool) {
    if form.open {
        EventV1::ApplicationFormUpdate(form.clone())
            .p(server.id.clone())
            .await;
        return;
    }
    if was_open {
        EventV1::ApplicationFormDelete {
            id: form.id.clone(),
            server: server.id.clone(),
        }
        .p(server.id.clone())
        .await;
    }
    let reviewers = reviewer_ids(db, server, form).await;
    EventV1::ApplicationFormUpdate(form.clone())
        .private_broadcast(reviewers)
        .await;
}

/// A line in the server's applications log channel, when it keeps one
async fn log_line(db: &Database, amqp: &AMQP, server: &Server, text: String, card: Vec<ComponentBlock>) {
    let Some(log) = server.applications.as_ref().and_then(|a| a.log_channel.clone()) else {
        return;
    };
    let Ok(channel) = db.fetch_channel(&log).await else {
        return;
    };
    if let Err(error) = tickets::post_as_server(db, amqp, server, &channel, Some(text), card).await {
        log::warn!("applications log of server {}: {error:?}", server.id);
    }
}

/// The application as this person may see it
async fn view(db: &Database, user: &User, application: ServerApplication, reviewer: bool) -> Result<v0::ApplicationView> {
    let applicant = db.fetch_user(&application.user).await.ok();
    let user_view = match applicant {
        Some(applicant) => Some(applicant.into_known(user, false).await),
        None => None,
    };
    let member = db
        .fetch_member(&application.server, &application.user)
        .await
        .ok()
        .map(Into::into);
    Ok(v0::ApplicationView {
        application: if reviewer {
            application
        } else {
            application.for_applicant()
        },
        user: user_view,
        member,
        reviewer,
    })
}

// ---- routes ----

/// # Fetch Application Forms
///
/// The server's forms you may see: members see the open ones, reviewers
/// also the forms they review, managers every form. Says whether you
/// manage the forms and which forms you review.
#[openapi(tag = "Server Applications")]
#[get("/<target>/member_applications/forms", rank = 1)]
pub async fn forms(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
) -> Result<Json<v0::ApplicationFormList>> {
    let seen = seen(db, &user, target).await?;
    let all = db.fetch_application_forms(&seen.server.id).await?;
    let reviews: Vec<String> = all
        .iter()
        .filter(|form| seen.reviews(form))
        .map(|form| form.id.clone())
        .collect();
    let forms = all
        .into_iter()
        .filter(|form| seen.manager || form.open || reviews.contains(&form.id))
        .collect();
    Ok(Json(v0::ApplicationFormList {
        forms,
        manager: seen.manager,
        reviews,
    }))
}

/// # Create an Application Form
///
/// A new form people apply with. For managers of the server. Forms,
/// questions and roles given on accept are limited by the server's level
/// (`application_forms`, `application_questions`, `application_roles`).
#[openapi(tag = "Server Applications")]
#[post("/<target>/member_applications/forms", data = "<data>")]
pub async fn form_create(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
    data: Json<v0::DataCreateApplicationForm>,
) -> Result<Json<ApplicationForm>> {
    let data = data.into_inner();
    data.validate()
        .map_err(|error| revolt_database::util::validation::validation_failed(&error))?;
    let seen = seen(db, &user, target).await?;
    seen.require_manager()?;

    let count = db.fetch_application_forms(&seen.server.id).await?.len();
    if count >= limits(&seen.server).await.forms {
        return Err(level_required(KEY_FORMS, move |l| l.size(KEY_FORMS) > count).await);
    }

    let now = Timestamp::now_utc();
    let new_roles = data.roles_on_accept.clone();
    let mut form = ApplicationForm {
        id: Ulid::new().to_string(),
        server: seen.server.id.clone(),
        title: data.title,
        description: data.description,
        form: data.form,
        roles_on_accept: data.roles_on_accept,
        reviewer_roles: data.reviewer_roles,
        requirements: data.requirements,
        cooldown_days: data.cooldown_days,
        max_pending: data.max_pending.unwrap_or(DEFAULT_MAX_PENDING),
        open: data.open.unwrap_or(true),
        panel: None,
        created_at: now,
        updated_at: now,
    };
    let new_reviewers = !form.reviewer_roles.is_empty();
    check_form(
        &seen,
        &mut form,
        Changed {
            questions: true,
            new_roles,
            new_reviewers,
        },
    )
    .await?;
    db.insert_application_form(&form).await?;
    tell_form(db, &seen.server, &form, false).await;
    Ok(Json(form))
}

/// # Edit an Application Form
///
/// Change a form; what is given replaces what is stored, and its posted
/// panel is drawn again. For managers of the server. A form above the
/// server's level (a level lost) stays usable; only the part that is
/// changed must fit the level.
#[openapi(tag = "Server Applications")]
#[patch("/<target>/member_applications/forms/<form>", data = "<data>")]
pub async fn form_edit(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
    form: &str,
    data: Json<v0::DataEditApplicationForm>,
) -> Result<Json<ApplicationForm>> {
    let data = data.into_inner();
    data.validate()
        .map_err(|error| revolt_database::util::validation::validation_failed(&error))?;
    let seen = seen(db, &user, target).await?;
    seen.require_manager()?;
    let mut form = form_of(db, &seen.server, form).await?;
    let before = form.clone();

    let questions = data.form.is_some();
    let mut new_roles = vec![];
    if let Some(title) = data.title {
        form.title = title;
    }
    if let Some(description) = data.description {
        form.description = Some(description);
    }
    if let Some(questions) = data.form {
        form.form = questions;
    }
    if let Some(roles) = data.roles_on_accept {
        new_roles = roles
            .iter()
            .filter(|role| !before.roles_on_accept.contains(role))
            .cloned()
            .collect();
        form.roles_on_accept = roles;
    }
    if let Some(roles) = data.reviewer_roles {
        form.reviewer_roles = roles;
    }
    if let Some(requirements) = data.requirements {
        form.requirements = requirements;
    }
    if let Some(days) = data.cooldown_days {
        form.cooldown_days = days;
    }
    if let Some(max) = data.max_pending {
        form.max_pending = max;
    }
    if let Some(open) = data.open {
        form.open = open;
    }
    // a role deleted since it was chosen is dropped, never an error
    form.roles_on_accept.retain(|id| seen.server.roles.contains_key(id));
    form.reviewer_roles.retain(|id| seen.server.roles.contains_key(id));
    form.requirements
        .roles_any
        .retain(|id| seen.server.roles.contains_key(id));

    let new_reviewers = form.reviewer_roles != before.reviewer_roles;
    check_form(&seen, &mut form, Changed { questions, new_roles, new_reviewers }).await?;
    form.updated_at = Timestamp::now_utc();
    db.update_application_form(&form).await?;

    if form.title != before.title || form.description != before.description || form.open != before.open {
        refresh_panel(db, &form).await;
    }
    tell_form(db, &seen.server, &form, before.open).await;
    Ok(Json(form))
}

/// # Delete an Application Form
///
/// Removes a form, its posted panel and every application sent with it.
/// For managers of the server.
#[openapi(tag = "Server Applications")]
#[delete("/<target>/member_applications/forms/<form>")]
pub async fn form_delete(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
    form: &str,
) -> Result<EmptyResponse> {
    let seen = seen(db, &user, target).await?;
    seen.require_manager()?;
    let form = form_of(db, &seen.server, form).await?;
    remove_panel(db, &form).await;
    db.delete_application_form(&form.id).await?;
    EventV1::ApplicationFormDelete {
        id: form.id,
        server: seen.server.id.clone(),
    }
    .p(seen.server.id.clone())
    .await;
    Ok(EmptyResponse)
}

/// # Post an Application Panel
///
/// Posts the message people apply from in a text channel: the form's title
/// and description and an Apply button (`za:apply:<form>`; the apps open the
/// form). A panel posted before is taken down. For managers of the server
/// who may write in the channel.
#[openapi(tag = "Server Applications")]
#[post("/<target>/member_applications/forms/<form>/panel", data = "<data>")]
pub async fn panel(
    db: &State<Database>,
    amqp: &State<AMQP>,
    user: User,
    target: Reference<'_>,
    form: &str,
    data: Json<v0::DataApplicationPanel>,
) -> Result<Json<ApplicationForm>> {
    let mut data = data.into_inner();
    data.label = data
        .label
        .map(|label| label.trim().to_string())
        .filter(|label| !label.is_empty());
    data.validate()
        .map_err(|error| revolt_database::util::validation::validation_failed(&error))?;
    let seen = seen(db, &user, target).await?;
    seen.require_manager()?;
    let mut form = form_of(db, &seen.server, form).await?;
    let channel = tickets::panel_channel(db, &user, &seen.server, &data.channel).await?;
    let design = panel_design(&form, data.label.as_deref());
    v0::validate_message_components(&design, &[])
        .map_err(|error| create_error!(FailedValidation { error }))?;

    let message = tickets::post_as_server(db, amqp, &seen.server, &channel, None, design).await?;
    remove_panel(db, &form).await;
    form.panel = Some(v0::ApplicationPanel {
        channel: channel.id().to_string(),
        message: message.id,
    });
    form.updated_at = Timestamp::now_utc();
    db.update_application_form(&form).await?;
    tell_form(db, &seen.server, &form, form.open).await;
    Ok(Json(form))
}

/// Refuse unless this person may apply with the form now
async fn check_eligible(db: &Database, user: &User, seen: &Seen, form: &ApplicationForm) -> Result<()> {
    if user.bot.is_some() {
        return Err(ineligible("bot"));
    }
    let Some(member) = &seen.member else {
        return Err(create_error!(NotFound));
    };
    if member.in_timeout() {
        return Err(ineligible("timed_out"));
    }
    let now = Timestamp::now_utc();
    let requirements = &form.requirements;
    if requirements.min_account_age_days > 0 {
        let created = Ulid::from_string(&user.id)
            .map(|id| id.datetime())
            .unwrap_or_else(|_| SystemTime::now());
        let days = SystemTime::now()
            .duration_since(created)
            .map(|age| age.as_secs() / 86_400)
            .unwrap_or(0);
        if days < requirements.min_account_age_days as u64 {
            return Err(ineligible("account_age"));
        }
    }
    if requirements.min_member_days > 0
        && whole_days_since(member.joined_at, now) < requirements.min_member_days as i64
    {
        return Err(ineligible("member_age"));
    }
    if !requirements.roles_any.is_empty()
        && !member.roles.iter().any(|role| requirements.roles_any.contains(role))
    {
        return Err(ineligible("roles"));
    }

    let history = db.fetch_applications_of_user_for_form(&user.id, &form.id).await?;
    if history.iter().any(|application| application.status.is_pending()) {
        return Err(conflict("already_pending"));
    }
    // a few a day, withdrawn ones too; the wait ends when the oldest of
    // them is a day old
    let mut ends: Vec<Timestamp> = history
        .iter()
        .filter_map(|application| application.created_at.checked_add(Duration::days(1)))
        .filter(|end| *end > now)
        .collect();
    if ends.len() >= MAX_APPLIES_PER_DAY {
        ends.sort();
        return Err(create_error!(ApplicationIneligible {
            reason: "cooldown".to_string(),
            until: Some(iso(ends[ends.len() - MAX_APPLIES_PER_DAY]))
        }));
    }
    if form.cooldown_days > 0 {
        let last_refusal = history
            .iter()
            .filter(|application| application.status == ApplicationStatus::Refused)
            .filter_map(|application| application.decided_at)
            .max();
        if let Some(until) = last_refusal
            .and_then(|at| at.checked_add(Duration::days(form.cooldown_days as i64)))
            .filter(|until| *until > now)
        {
            return Err(create_error!(ApplicationIneligible {
                reason: "cooldown".to_string(),
                until: Some(iso(until))
            }));
        }
    }
    Ok(())
}

/// # Apply
///
/// Send an application with a form: the filled-in form (`answers`, by field
/// custom id), checked as a ticket form is. The form must be open, you must
/// meet its requirements, have no pending application with it and not be
/// waiting out a refusal; the form holds at most `max_pending` pending
/// applications. Its reviewers are told, and the log channel shows it.
#[openapi(tag = "Server Applications")]
#[post("/<target>/member_applications/forms/<form>/apply", data = "<data>")]
pub async fn apply(
    db: &State<Database>,
    amqp: &State<AMQP>,
    user: User,
    target: Reference<'_>,
    form: &str,
    data: Json<v0::DataApply>,
) -> Result<Json<ServerApplication>> {
    let data = data.into_inner();
    if data.answers.len() > MAX_ANSWERS {
        return Err(invalid("answers", "too_many"));
    }
    let seen = seen(db, &user, target).await?;
    let form = form_of(db, &seen.server, form).await?;
    if !form.open {
        return Err(conflict("form_closed"));
    }

    // one application at a time per form: the pending count and the
    // insert can't race, between people or for one person
    let held = crate::util::redis_lock::take(format!("applications:{}", form.id), LOCK_SECONDS).await?;
    let made: Result<(ServerApplication, Vec<tickets::Answer>)> = async {
        check_eligible(db, &user, &seen, &form).await?;
        let pending = db
            .count_applications(&seen.server.id, &[form.id.clone()], ApplicationStatus::Pending)
            .await?;
        if pending >= form.max_pending as usize {
            return Err(conflict("form_full"));
        }
        let mut answers = tickets::form_answers(db, &seen.server, &form.form, &data.answers, true).await?;
        let id = Ulid::new().to_string();
        let files = file_answers(db, &user, &form.form, &data.answers, &id).await?;
        let taken: Vec<String> = files
            .iter()
            .flat_map(|(_, _, sent)| sent.iter().map(|file| file.id.clone()))
            .collect();
        let mut kept: Vec<v0::ApplicationAnswer> = answers
            .iter()
            .map(|answer| v0::ApplicationAnswer {
                question: answer.question.clone(),
                label: answer.label.clone(),
                value: answer.shown.clone(),
                files: vec![],
            })
            .collect();
        for (question, label, sent) in files {
            let names: Vec<String> = sent.iter().map(|file| tickets::plain(&file.filename)).collect();
            answers.push(tickets::Answer {
                question: question.clone(),
                label: label.clone(),
                shown: format!("📎 {}", names.join(", ")),
            });
            kept.push(v0::ApplicationAnswer {
                question,
                label,
                value: String::new(),
                files: sent.into_iter().map(Into::into).collect(),
            });
        }
        // in the form's order, files among the other answers
        let order: Vec<&str> = form.form.fields().filter_map(|field| field.custom_id()).collect();
        let place = |question: &str| order.iter().position(|id| *id == question).unwrap_or(usize::MAX);
        kept.sort_by_key(|answer| place(&answer.question));
        answers.sort_by_key(|answer| place(&answer.question));
        let application = ServerApplication {
            id,
            form: form.id.clone(),
            server: seen.server.id.clone(),
            user: user.id.clone(),
            title: form.title.clone(),
            answers: kept,
            status: ApplicationStatus::Pending,
            decided_by: None,
            reason: None,
            votes: vec![],
            notes: vec![],
            created_at: Timestamp::now_utc(),
            decided_at: None,
        };
        if let Err(error) = db.insert_application(&application).await {
            release_files(db, &taken, &application.id).await;
            return Err(error);
        }
        Ok((application, answers))
    }
    .await;
    crate::util::redis_lock::release(held).await;
    let (application, answers) = made?;
    let card = tickets::answers_card(None, &form.title, &answers, &[]);
    log_line(
        db,
        amqp,
        &seen.server,
        format!("📥 <@{}> applied: **{}**", user.id, tickets::plain(&form.title)),
        card,
    )
    .await;
    publish(db, &seen.server, &form, &application, true).await;
    Ok(Json(application))
}

/// The files sent for the form's file questions, checked against each
/// question (how many, which kinds) and kept for this application: the
/// question's id, its label and the files, in the form's order
async fn file_answers(
    db: &Database,
    user: &User,
    form: &v0::Modal,
    given: &[v0::ModalFieldValue],
    application: &str,
) -> Result<Vec<(String, String, Vec<File>)>> {
    let mut pending = Vec::new();
    for block in &form.components {
        let ComponentBlock::Field {
            label,
            component:
                Component::FileUpload {
                    custom_id,
                    min_values,
                    max_values,
                    required,
                    file_types,
                },
            ..
        } = block
        else {
            continue;
        };
        let ids: Vec<String> = given
            .iter()
            .find(|field| &field.custom_id == custom_id)
            .and_then(|field| field.values.clone())
            .unwrap_or_default();
        let min = min_values.unwrap_or(if *required { 1 } else { 0 }) as usize;
        let max = max_values.unwrap_or(1) as usize;
        if ids.len() < min || ids.len() > max || ids.iter().collect::<HashSet<_>>().len() != ids.len() {
            return Err(invalid("answers", "file_count"));
        }
        if ids.is_empty() {
            continue;
        }
        // every file is looked at before any is taken: a refused
        // application leaves nothing tied to it
        for id in &ids {
            if id.is_empty() || id.len() > 128 {
                return Err(invalid("answers", "file"));
            }
            let file = db
                .fetch_attachment("attachments", id)
                .await
                .map_err(|_| invalid("answers", "file"))?;
            if file.uploader_id.as_deref() != Some(user.id.as_str()) || file.used_for.is_some() {
                return Err(invalid("answers", "file"));
            }
            if !crate::routes::interactions::file_type_allowed(file_types, &file.filename, &file.content_type) {
                return Err(invalid("answers", "file_type"));
            }
        }
        pending.push((custom_id.clone(), label.clone(), ids));
    }

    let mut out = Vec::new();
    for (question, label, ids) in &pending {
        let mut files = Vec::new();
        for id in ids {
            match File::use_application_file(db, id, application, &user.id).await {
                Ok(file) => files.push(file),
                Err(_) => {
                    // taken by something else meanwhile: give back the
                    // files this application took so far
                    let all: Vec<String> = pending.iter().flat_map(|(_, _, ids)| ids.clone()).collect();
                    release_files(db, &all, application).await;
                    return Err(invalid("answers", "file"));
                }
            }
        }
        out.push((question.clone(), label.clone(), files));
    }
    Ok(out)
}

/// Give back the files an application that was never saved took (only
/// those it took; best effort)
async fn release_files(db: &Database, ids: &[String], application: &str) {
    if let Err(error) = db.release_attachments(ids, application).await {
        log::warn!("files of unsaved application {application}: {error:?}");
    }
}

/// # Fetch Applications
///
/// A page of the applications of the forms you review, oldest first (the
/// order they are reviewed in), with the people who applied and, for those
/// still in the server, when they joined and their roles. `form` keeps one
/// form, `status` one status (`Pending`, `Accepted`, `Refused`,
/// `Withdrawn`), `after` continues after an application id; `limit` 1-100
/// (50). `pending` counts the pending applications of every form you
/// review. For reviewers.
#[openapi(tag = "Server Applications")]
#[get("/<target>/member_applications?<form>&<status>&<after>&<limit>")]
pub async fn list(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
    form: Option<String>,
    status: Option<String>,
    after: Option<String>,
    limit: Option<i64>,
) -> Result<Json<v0::ApplicationList>> {
    let seen = seen(db, &user, target).await?;
    let reviewed: Vec<String> = db
        .fetch_application_forms(&seen.server.id)
        .await?
        .into_iter()
        .filter(|f| seen.reviews(f))
        .map(|f| f.id)
        .collect();
    if reviewed.is_empty() {
        return Err(not_reviewer());
    }
    let forms = match form {
        Some(form) if reviewed.contains(&form) => vec![form],
        Some(_) => return Err(create_error!(NotFound)),
        None => reviewed.clone(),
    };
    let status = match status.as_deref() {
        None | Some("") => None,
        Some("Pending") => Some(ApplicationStatus::Pending),
        Some("Accepted") => Some(ApplicationStatus::Accepted),
        Some("Refused") => Some(ApplicationStatus::Refused),
        Some("Withdrawn") => Some(ApplicationStatus::Withdrawn),
        Some(_) => return Err(invalid("status", "unknown")),
    };
    let applications = db
        .fetch_applications(&ApplicationQuery {
            server: seen.server.id.clone(),
            forms,
            status,
            after,
            limit: limit.unwrap_or(PAGE).clamp(1, MAX_PAGE),
        })
        .await?;
    let pending = db
        .count_applications(&seen.server.id, &reviewed, ApplicationStatus::Pending)
        .await?;

    let mut ids: Vec<String> = applications.iter().map(|a| a.user.clone()).collect();
    ids.sort();
    ids.dedup();
    let users = User::fetch_many_ids_as_mutuals(db, &user, &ids).await?;
    let members = db
        .fetch_members(&seen.server.id, &ids)
        .await?
        .into_iter()
        .map(Into::into)
        .collect();
    // your own application in a form you review shows as the applicant sees it
    let applications = applications
        .into_iter()
        .map(|a| if a.user == user.id { a.for_applicant() } else { a })
        .collect();
    Ok(Json(v0::ApplicationList {
        applications,
        users,
        members,
        pending,
    }))
}

/// # Fetch an Application
///
/// One application, for its reviewers (with votes, notes and who decided)
/// and for the person who sent it (without them).
#[openapi(tag = "Server Applications")]
#[get("/<target>/member_applications/<application>", rank = 2)]
pub async fn fetch(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
    application: &str,
) -> Result<Json<v0::ApplicationView>> {
    let seen = seen(db, &user, target).await?;
    let application = application_of(db, &seen.server, application).await?;
    let form = form_of(db, &seen.server, &application.form).await?;
    let reviewer = application.user != user.id && seen.reviews(&form);
    if !reviewer && application.user != user.id {
        return Err(create_error!(NotFound));
    }
    Ok(Json(view(db, &user, application, reviewer).await?))
}

/// # Vote on an Application
///
/// Your vote (`Yes` or `No`) on a pending application, replacing your
/// earlier one. For reviewers; needs Level 3 (`application_votes`).
#[openapi(tag = "Server Applications")]
#[post("/<target>/member_applications/<application>/vote", data = "<data>")]
pub async fn vote(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
    application: &str,
    data: Json<v0::DataApplicationVote>,
) -> Result<Json<v0::ApplicationView>> {
    let seen = seen(db, &user, target).await?;
    let application = application_of(db, &seen.server, application).await?;
    let form = form_of(db, &seen.server, &application.form).await?;
    seen.require_reviewer(&user, &form, &application)?;
    if !limits(&seen.server).await.votes {
        return Err(level_required(KEY_VOTES, |l| l.flag(KEY_VOTES)).await);
    }
    if !application.status.is_pending() {
        return Err(conflict("not_pending"));
    }
    let vote = v0::ApplicationVote {
        user: user.id.clone(),
        vote: data.into_inner().vote,
        at: Timestamp::now_utc(),
    };
    if !db.vote_application(&application.id, &vote).await? {
        return Err(conflict("not_pending"));
    }
    let application = db.fetch_application(&application.id).await?;
    publish(db, &seen.server, &form, &application, false).await;
    Ok(Json(view(db, &user, application, true).await?))
}

/// # Note on an Application
///
/// A private note (1-500 characters) the reviewers see and the applicant
/// never does. For reviewers; needs Level 3 (`application_votes`). At most
/// 100 notes per application.
#[openapi(tag = "Server Applications")]
#[post("/<target>/member_applications/<application>/notes", data = "<data>")]
pub async fn note(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
    application: &str,
    data: Json<v0::DataApplicationNote>,
) -> Result<Json<v0::ApplicationView>> {
    let mut data = data.into_inner();
    data.text = data.text.trim().to_string();
    data.validate()
        .map_err(|error| revolt_database::util::validation::validation_failed(&error))?;
    let seen = seen(db, &user, target).await?;
    let application = application_of(db, &seen.server, application).await?;
    let form = form_of(db, &seen.server, &application.form).await?;
    seen.require_reviewer(&user, &form, &application)?;
    if !limits(&seen.server).await.votes {
        return Err(level_required(KEY_VOTES, |l| l.flag(KEY_VOTES)).await);
    }
    if application.notes.len() >= MAX_NOTES {
        return Err(invalid("text", "too_many"));
    }
    let added = db
        .add_application_note(
            &application.id,
            &v0::ApplicationNote {
                user: user.id.clone(),
                text: data.text,
                at: Timestamp::now_utc(),
            },
            MAX_NOTES,
        )
        .await?;
    if !added {
        return Err(invalid("text", "too_many"));
    }
    let application = db.fetch_application(&application.id).await?;
    publish(db, &seen.server, &form, &application, false).await;
    Ok(Json(view(db, &user, application, true).await?))
}

/// A reason as a reviewer sends it: trimmed, empty is none
fn clean_reason(reason: Option<String>) -> Option<String> {
    reason
        .map(|reason| reason.trim().to_string())
        .filter(|reason| !reason.is_empty())
}

/// # Accept an Application
///
/// Accepts a pending application: the form's roles are given to the
/// applicant (each only if you rank above it and above the applicant; at
/// most as many as the server's level gives, `application_roles`), the
/// applicant is told in their private messages with your reason, and the
/// decision goes to the audit log and the log channel. For reviewers. The
/// applicant must still be in the server (`not_a_member`).
#[openapi(tag = "Server Applications")]
#[post("/<target>/member_applications/<application>/accept", data = "<data>")]
pub async fn accept(
    db: &State<Database>,
    amqp: &State<AMQP>,
    user: User,
    target: Reference<'_>,
    application: &str,
    data: Json<v0::DataApplicationDecision>,
) -> Result<Json<v0::ApplicationView>> {
    let data = data.into_inner();
    data.validate()
        .map_err(|error| revolt_database::util::validation::validation_failed(&error))?;
    let reason = clean_reason(data.reason);
    let seen = seen(db, &user, target).await?;
    let application = application_of(db, &seen.server, application).await?;
    let form = form_of(db, &seen.server, &application.form).await?;
    seen.require_reviewer(&user, &form, &application)?;
    if !application.status.is_pending() {
        return Err(conflict("not_pending"));
    }
    let member = db
        .fetch_member(&seen.server.id, &application.user)
        .await
        .map_err(|_| conflict("not_a_member"))?;

    // the roles, checked as giving them by hand is
    let limit = limits(&seen.server).await.roles;
    let roles: Vec<String> = form
        .roles_on_accept
        .iter()
        .filter(|id| seen.server.roles.contains_key(*id))
        .take(limit)
        .cloned()
        .collect();
    let to_give: Vec<String> = roles
        .iter()
        .filter(|id| !member.roles.contains(id))
        .cloned()
        .collect();
    if !to_give.is_empty() && !seen.owner {
        // Manage Server alone does not give roles: a reviewer does it either
        // with Assign Roles or as one of the form's reviewer roles (chosen by
        // someone who had Assign Roles)
        let reviewer_roles = seen.reviewer_roles(&form);
        let listed = seen
            .member
            .as_ref()
            .is_some_and(|member| member.roles.iter().any(|role| reviewer_roles.contains(role)));
        if !seen.assign && !listed {
            return Err(create_error!(MissingPermission {
                permission: ChannelPermission::AssignRoles.to_string()
            }));
        }
        if application.user == seen.server.owner || member.get_ranking(&seen.server) <= seen.rank {
            return Err(create_error!(NotElevated));
        }
        for id in &to_give {
            let role = &seen.server.roles[id];
            if role.is_managed() {
                return Err(create_error!(InvalidOperation));
            }
            if role.rank <= seen.rank {
                return Err(create_error!(NotElevated));
            }
        }
    }

    if !db
        .decide_application(&application.id, ApplicationStatus::Accepted, &user.id, reason.as_deref())
        .await?
    {
        return Err(conflict("not_pending"));
    }

    let mut given = vec![];
    if !to_give.is_empty() {
        let partial = PartialMember {
            roles: Some(member.roles.iter().chain(to_give.iter()).cloned().collect()),
            ..Default::default()
        };
        let before = member.generate_diff(&partial, &[]);
        let mut updated = member.clone();
        for id in &to_give {
            match db.add_member_role(&member.id, id).await {
                Ok(now) => {
                    updated = now;
                    given.push(id.clone());
                }
                Err(error) => log::error!("role {id} of application {}: {error:?}", application.id),
            }
        }
        if !given.is_empty() {
            let partial = PartialMember {
                roles: Some(updated.roles.clone()),
                ..Default::default()
            };
            EventV1::ServerMemberUpdate {
                id: updated.id.clone().into(),
                data: partial.clone().into(),
                clear: vec![],
            }
            .p(seen.server.id.clone())
            .await;
            AuditLogEntryAction::MemberEdit {
                user: application.user.clone(),
                before,
                after: partial,
            }
            .insert(
                db,
                seen.server.id.clone(),
                Some(format!("Application accepted: {}", form.title)),
                user.id.clone(),
                Some(application.user.clone()),
            )
            .await;
        }
    }

    AuditLogEntryAction::ApplicationAccept {
        application: application.id.clone(),
        form: form.id.clone(),
        title: form.title.clone(),
        user: application.user.clone(),
        roles: given.clone(),
    }
    .insert(
        db,
        seen.server.id.clone(),
        reason.clone(),
        user.id.clone(),
        Some(application.user.clone()),
    )
    .await;

    log_line(
        db,
        amqp,
        &seen.server,
        format!(
            "✅ <@{}> accepted the application of <@{}>: **{}**",
            user.id,
            application.user,
            tickets::plain(&form.title)
        ),
        vec![],
    )
    .await;
    crate::util::official::application_decision(
        db,
        &application.user,
        true,
        &tickets::plain(&seen.server.name),
        &tickets::plain(&form.title),
        reason.as_deref().map(tickets::plain).as_deref(),
        !given.is_empty(),
        None,
    )
    .await;

    let application = db.fetch_application(&application.id).await?;
    publish(db, &seen.server, &form, &application, true).await;
    Ok(Json(view(db, &user, application, true).await?))
}

/// # Refuse an Application
///
/// Refuses a pending application: the applicant is told in their private
/// messages with your reason and when they may apply again (the form's
/// cooldown starts now), and the decision goes to the audit log and the log
/// channel. For reviewers.
#[openapi(tag = "Server Applications")]
#[post("/<target>/member_applications/<application>/refuse", data = "<data>")]
pub async fn refuse(
    db: &State<Database>,
    amqp: &State<AMQP>,
    user: User,
    target: Reference<'_>,
    application: &str,
    data: Json<v0::DataApplicationDecision>,
) -> Result<Json<v0::ApplicationView>> {
    let data = data.into_inner();
    data.validate()
        .map_err(|error| revolt_database::util::validation::validation_failed(&error))?;
    let reason = clean_reason(data.reason);
    let seen = seen(db, &user, target).await?;
    let application = application_of(db, &seen.server, application).await?;
    let form = form_of(db, &seen.server, &application.form).await?;
    seen.require_reviewer(&user, &form, &application)?;
    if !application.status.is_pending() {
        return Err(conflict("not_pending"));
    }
    if !db
        .decide_application(&application.id, ApplicationStatus::Refused, &user.id, reason.as_deref())
        .await?
    {
        return Err(conflict("not_pending"));
    }

    AuditLogEntryAction::ApplicationRefuse {
        application: application.id.clone(),
        form: form.id.clone(),
        title: form.title.clone(),
        user: application.user.clone(),
    }
    .insert(
        db,
        seen.server.id.clone(),
        reason.clone(),
        user.id.clone(),
        Some(application.user.clone()),
    )
    .await;
    log_line(
        db,
        amqp,
        &seen.server,
        format!(
            "⛔ <@{}> refused the application of <@{}>: **{}**",
            user.id,
            application.user,
            tickets::plain(&form.title)
        ),
        vec![],
    )
    .await;

    let application = db.fetch_application(&application.id).await?;
    let until = match (form.cooldown_days, application.decided_at) {
        (days, Some(at)) if days > 0 => at
            .checked_add(Duration::days(days as i64))
            .map(|until| {
                crate::util::official::date_text(
                    until.duration_since(Timestamp::UNIX_EPOCH).whole_milliseconds() as i64,
                )
            }),
        _ => None,
    };
    crate::util::official::application_decision(
        db,
        &application.user,
        false,
        &tickets::plain(&seen.server.name),
        &tickets::plain(&form.title),
        reason.as_deref().map(tickets::plain).as_deref(),
        false,
        until.as_deref(),
    )
    .await;

    publish(db, &seen.server, &form, &application, true).await;
    Ok(Json(view(db, &user, application, true).await?))
}

/// # Withdraw an Application
///
/// Takes back your pending application. Its reviewers are told.
#[openapi(tag = "Server Applications")]
#[delete("/<target>/member_applications/<application>", rank = 2)]
pub async fn withdraw(
    db: &State<Database>,
    amqp: &State<AMQP>,
    user: User,
    target: Reference<'_>,
    application: &str,
) -> Result<EmptyResponse> {
    let seen = seen(db, &user, target).await?;
    let application = application_of(db, &seen.server, application).await?;
    if application.user != user.id {
        return Err(create_error!(NotFound));
    }
    if !db
        .decide_application(&application.id, ApplicationStatus::Withdrawn, &user.id, None)
        .await?
    {
        return Err(conflict("not_pending"));
    }
    let application = db.fetch_application(&application.id).await?;
    if let Ok(form) = form_of(db, &seen.server, &application.form).await {
        log_line(
            db,
            amqp,
            &seen.server,
            format!(
                "↩️ <@{}> withdrew their application: **{}**",
                user.id,
                tickets::plain(&form.title)
            ),
            vec![],
        )
        .await;
        publish(db, &seen.server, &form, &application, true).await;
    }
    Ok(EmptyResponse)
}

/// # Fetch My Applications
///
/// Your applications in every server, newest first, as you see them (no
/// votes, notes or who decided). `before` continues before an application
/// id; `limit` 1-100 (50).
#[openapi(tag = "Server Applications")]
#[get("/@me/applications?<before>&<limit>")]
pub async fn mine(
    db: &State<Database>,
    user: User,
    before: Option<String>,
    limit: Option<i64>,
) -> Result<Json<Vec<ServerApplication>>> {
    require_instance().await?;
    let applications = db
        .fetch_applications_of_user(&user.id, before.as_deref(), limit.unwrap_or(PAGE).clamp(1, MAX_PAGE))
        .await?;
    Ok(Json(
        applications
            .into_iter()
            .map(ServerApplication::for_applicant)
            .collect(),
    ))
}
