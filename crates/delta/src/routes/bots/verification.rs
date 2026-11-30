//! Bot verification: an owner asks for the verified mark, Zrzur staff
//! review it in the admin console. Asking never changes the bot; only an
//! approval sets `BotFlags::Verified`.

use revolt_database::{
    util::reference::Reference, Bot, BotVerification, BotVerificationStatus, Database, PartialBot, User,
    BOT_VERIFICATION_RETRY_MS, BOT_VERIFICATION_STATEMENT_MAX,
};
use revolt_models::v0::{self, BotFlags, GatewayIntents};
use revolt_result::{create_error, failed_validation, Result, ValidationProblem};
use rocket::{serde::json::Json, State};
use ulid::Ulid;
use validator::Validate;

pub(crate) const VERIFIED: i32 = BotFlags::Verified as i32;
const SUSPENDED: i32 = BotFlags::Suspended as i32;

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or_default()
}

pub(crate) fn status_name(status: BotVerificationStatus) -> &'static str {
    match status {
        BotVerificationStatus::Pending => "Pending",
        BotVerificationStatus::Approved => "Approved",
        BotVerificationStatus::Denied => "Denied",
        BotVerificationStatus::Revoked => "Revoked",
        BotVerificationStatus::ChangesRequested => "ChangesRequested",
        BotVerificationStatus::Withdrawn => "Withdrawn",
    }
}

/// A request the owner can still change: waiting for a reviewer, or sent
/// back with changes asked for
pub(crate) fn is_open(status: BotVerificationStatus) -> bool {
    matches!(status, BotVerificationStatus::Pending | BotVerificationStatus::ChangesRequested)
}

/// The owner's view: no reviewer identity
pub(crate) fn owner_view(request: BotVerification) -> v0::BotVerificationRequest {
    v0::BotVerificationRequest {
        id: request.id,
        bot_id: request.bot_id,
        statement: request.statement,
        website: request.website,
        support: request.support,
        privacy_policy_url: request.privacy_policy_url,
        terms_of_service_url: request.terms_of_service_url,
        intents: request.intents,
        status: status_name(request.status).to_string(),
        created_at: request.created_at,
        updated_at: request.updated_at,
        decided_at: request.decided_at,
        decision_note: request.decision_note,
    }
}

/// Plain text, trimmed, no control characters
fn clean(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control() || *c == '\n')
        .collect::<String>()
        .trim()
        .to_string()
}

fn optional_link(value: Option<&str>, field: &str) -> Result<Option<String>> {
    let Some(value) = value.map(str::trim).filter(|v| !v.is_empty()) else {
        return Ok(None);
    };
    required_link(value, field).map(Some)
}

/// A public https link: no other scheme, a real host, no password in it
pub(crate) fn required_link(value: &str, field: &str) -> Result<String> {
    let value = value.trim();
    let valid = reqwest::Url::parse(value).is_ok_and(|url| {
        url.scheme() == "https"
            && url.host_str().is_some_and(|host| !host.is_empty())
            && url.username().is_empty()
            && url.password().is_none()
    });
    if !valid || value.contains(char::is_whitespace) {
        return Err(failed_validation(vec![ValidationProblem::new(field, "https")]));
    }
    Ok(value.to_string())
}

/// The Verified Bot Developer checklist for this bot and its owner: what
/// the team looks at, and the owner's own lines that stop a request
async fn checklist(db: &Database, user: &User, bot_id: &str) -> Result<revolt_database::ProgramEligibility> {
    let programs = revolt_config::config().await.api.badge_programs;
    revolt_database::program_eligibility(
        db,
        &programs,
        revolt_database::BadgeProgram::VerifiedBot,
        user,
        bot_id,
        false,
        false,
        now_ms(),
    )
    .await
}

fn check_views(checklist: &revolt_database::ProgramEligibility) -> Vec<v0::ProgramCheck> {
    checklist.items.iter().map(crate::routes::badges::programs::check_view).collect()
}

async fn state(db: &Database, bot_id: &str, verified: bool, checks: Vec<v0::ProgramCheck>) -> Result<v0::BotVerificationState> {
    let latest = db.fetch_bot_verifications_for_bot(bot_id).await?.into_iter().next();
    let can_apply_at = latest.as_ref().and_then(|r| match r.status {
        BotVerificationStatus::Denied | BotVerificationStatus::Revoked => r
            .decided_at
            .map(|at| at + BOT_VERIFICATION_RETRY_MS)
            .filter(|at| *at > now_ms()),
        _ => None,
    });
    Ok(v0::BotVerificationState {
        verified,
        request: latest.map(owner_view),
        can_apply_at,
        checks,
    })
}

/// # Bot verification state
///
/// Whether the bot is verified and the latest request. Owner only.
#[openapi(tag = "Bots")]
#[get("/<target>/verification")]
pub async fn verification_state(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
) -> Result<Json<v0::BotVerificationState>> {
    let bot = target.as_bot(db).await?;
    if bot.owner != user.id {
        return Err(create_error!(NotFound));
    }
    let verified = bot.flags.unwrap_or_default() & VERIFIED != 0;
    // a verified bot has nothing left to ask
    let checks = if verified { vec![] } else { check_views(&checklist(db, &user, &bot.id).await?) };
    state(db, &bot.id, verified, checks).await.map(Json)
}

/// The bot's own link, or `None` when it has none
fn own(link: &str) -> Option<String> {
    Some(link.trim()).filter(|l| !l.is_empty()).map(str::to_string)
}

/// The request's copy of the bot's links, as they are now: a reviewer
/// always sees what the bot shows
fn copy_links(request: &mut BotVerification, bot: &Bot) {
    request.privacy_policy_url = own(&bot.privacy_policy_url);
    request.terms_of_service_url = own(&bot.terms_of_service_url);
    request.website = own(&bot.website_url);
    request.support = own(&bot.support_url);
}

/// People and reviewers read what the bot does on its profile: a request
/// needs a description there
async fn needs_description(db: &Database, bot: &Bot) -> Result<()> {
    let user = db.fetch_user(&bot.id).await?;
    let described = user
        .profile
        .as_ref()
        .and_then(|p| p.content.as_deref())
        .is_some_and(|c| !c.trim().is_empty());
    if !described {
        return Err(failed_validation(vec![ValidationProblem::new("description", "required")]));
    }
    Ok(())
}

/// The bot's open request (waiting, or sent back for changes), if any
async fn open_request(db: &Database, bot_id: &str) -> Result<Option<BotVerification>> {
    Ok(db
        .fetch_bot_verifications_for_bot(bot_id)
        .await?
        .into_iter()
        .next()
        .filter(|r| is_open(r.status)))
}

/// Privileged intents named in a request: only the three, nothing else
fn check_intents(intents: i64) -> Result<i64> {
    if intents < 0 || intents as u64 & !GatewayIntents::PRIVILEGED != 0 {
        return Err(create_error!(InvalidOperation));
    }
    Ok(intents)
}

/// The statement as stored, or why it is refused
fn check_statement(text: &str) -> Result<String> {
    let statement = clean(text);
    let length = statement.chars().count();
    if !(20..=BOT_VERIFICATION_STATEMENT_MAX).contains(&length) {
        return Err(failed_validation(vec![ValidationProblem::length(
            "statement",
            20,
            BOT_VERIFICATION_STATEMENT_MAX,
        )]));
    }
    Ok(statement)
}

/// The owner changed the bot's links: an open request takes them (so the
/// reviewer sees them), and on a verified bot the team hears of it so it
/// can look again. Nothing is locked and the mark stays.
pub(crate) async fn bot_links_changed(db: &Database, bot: &Bot, changed: &[&str]) {
    if changed.is_empty() {
        return;
    }
    match open_request(db, &bot.id).await {
        Ok(Some(mut request)) => {
            let expected = request.status;
            copy_links(&mut request, bot);
            request.updated_at = Some(now_ms());
            if let Err(error) = db.decide_bot_verification(&request, expected).await {
                log::warn!("verification {} kept its old links: {error:?}", request.id);
            }
        }
        Ok(None) => {}
        Err(error) => log::warn!("verification of {} not read: {error:?}", bot.id),
    }
    if bot.flags.unwrap_or_default() & VERIFIED != 0 {
        revolt_database::util::staff_inbox::announce(
            db,
            "verification",
            format!(
                "🔁 A verified bot changed its {} · <@{}> — look again if needed (`/desk-review bot view bot:{}`)",
                changed.join(", "),
                bot.id,
                bot.id
            ),
        )
        .await;
    }
}

/// # Apply for verification
///
/// Ask Zrzur to verify your bot, and to approve the privileged intents it
/// needs past 100 servers. Any bot may ask, whatever its number of servers;
/// you need a confirmed e-mail and to be 16 or older. The bot needs a
/// privacy policy and terms of service (https): set them on the bot with
/// `PATCH /bots/{id}`, or send them here and they are saved on the bot.
/// One open request at a time; after a denial you can apply again a week
/// later. A verified bot may ask again only for privileged intents it does
/// not have yet.
#[openapi(tag = "Bots")]
#[post("/<target>/verification", data = "<data>")]
pub async fn apply_verification(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
    data: Json<v0::DataBotVerification>,
) -> Result<Json<v0::BotVerificationState>> {
    if user.bot.is_some() {
        return Err(create_error!(IsBot));
    }
    let data = data.into_inner();
    data.validate().map_err(|error| revolt_database::util::validation::validation_failed(&error))?;
    let intents = check_intents(data.intents.unwrap_or_default())?;
    let mut bot = target.as_bot(db).await?;
    if bot.owner != user.id {
        return Err(create_error!(NotFound));
    }
    let flags = bot.flags.unwrap_or_default();
    let verified = flags & VERIFIED != 0;
    // a verified bot asks again only for intents it was not given yet
    if verified && intents & !bot.approved_intents == 0 {
        return Err(create_error!(NoEffect));
    }
    if flags & SUSPENDED != 0 {
        return Err(create_error!(InvalidOperation));
    }
    let current = state(db, &bot.id, verified, vec![]).await?;
    let open = current
        .request
        .as_ref()
        .is_some_and(|r| r.status == "Pending" || r.status == "ChangesRequested");
    if open || current.can_apply_at.is_some() {
        return Err(create_error!(InvalidOperation));
    }
    let statement = check_statement(&data.statement)?;
    // links sent here go on the bot (older clients); otherwise the bot's own
    let sent = |value: &str| Some(value.trim()).filter(|v| !v.is_empty()).map(str::to_string);
    let privacy_policy_url = match sent(&data.privacy_policy_url) {
        Some(link) => Some(required_link(&link, "privacy_policy_url")?),
        None => None,
    };
    let terms_of_service_url = match sent(&data.terms_of_service_url) {
        Some(link) => Some(required_link(&link, "terms_of_service_url")?),
        None => None,
    };
    let website_url = optional_link(data.website.as_deref(), "website")?;
    let support_url = optional_link(data.support.as_deref(), "support")?;
    if privacy_policy_url.is_none() && own(&bot.privacy_policy_url).is_none() {
        return Err(failed_validation(vec![ValidationProblem::new("privacy_policy_url", "https")]));
    }
    if terms_of_service_url.is_none() && own(&bot.terms_of_service_url).is_none() {
        return Err(failed_validation(vec![ValidationProblem::new("terms_of_service_url", "https")]));
    }
    needs_description(db, &bot).await?;
    // asking needs the owner, a bot that is not suspended, and an adult with
    // a confirmed e-mail; the bot's servers and age are for the team to weigh
    // (they never block asking)
    let checklist = checklist(db, &user, &bot.id).await?;
    let missing = checklist.missing();
    if !missing.is_empty() {
        return Err(create_error!(FailedValidation {
            error: format!("not_eligible:{}", missing.join(","))
        }));
    }
    if privacy_policy_url.is_some() || terms_of_service_url.is_some() || website_url.is_some() || support_url.is_some() {
        bot.update(
            db,
            PartialBot {
                privacy_policy_url,
                terms_of_service_url,
                website_url,
                support_url,
                ..Default::default()
            },
            vec![],
        )
        .await?;
    }
    let mut request = BotVerification {
        id: Ulid::new().to_string(),
        bot_id: bot.id.clone(),
        owner_id: user.id.clone(),
        statement,
        website: None,
        support: None,
        privacy_policy_url: None,
        terms_of_service_url: None,
        intents,
        status: BotVerificationStatus::Pending,
        created_at: now_ms(),
        updated_at: None,
        decided_at: None,
        decided_by: None,
        decision_note: None,
    };
    copy_links(&mut request, &bot);
    db.insert_bot_verification(&request).await?;
    revolt_database::util::staff_inbox::announce(
        db,
        "verification",
        format!(
            "✅ Bot verification asked · <@{}> — `/desk-review verification decide request:{}`",
            request.bot_id, request.id
        ),
    )
    .await;
    let checks = if verified { vec![] } else { check_views(&checklist) };
    state(db, &bot.id, verified, checks).await.map(Json)
}

/// # Edit a verification request
///
/// Change the request that is waiting for a reviewer, or the one a
/// reviewer sent back with changes asked for. `resubmit` sends a request
/// that was sent back to the queue again (no waiting time). The links are
/// always the bot's own, as they are now. Owner only.
#[openapi(tag = "Bots")]
#[patch("/<target>/verification", data = "<data>")]
pub async fn edit_verification(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
    data: Json<v0::DataEditBotVerification>,
) -> Result<Json<v0::BotVerificationState>> {
    if user.bot.is_some() {
        return Err(create_error!(IsBot));
    }
    let data = data.into_inner();
    data.validate().map_err(|error| revolt_database::util::validation::validation_failed(&error))?;
    let bot = target.as_bot(db).await?;
    if bot.owner != user.id {
        return Err(create_error!(NotFound));
    }
    let Some(mut request) = open_request(db, &bot.id).await? else {
        return Err(create_error!(InvalidOperation));
    };
    let expected = request.status;
    if let Some(statement) = data.statement.as_deref() {
        request.statement = check_statement(statement)?;
    }
    if let Some(intents) = data.intents {
        request.intents = check_intents(intents)?;
    }
    let verified = bot.flags.unwrap_or_default() & VERIFIED != 0;
    let resubmit = data.resubmit && expected == BotVerificationStatus::ChangesRequested;
    if data.resubmit && !resubmit {
        // a waiting request is in the queue already
        return Err(create_error!(NoEffect));
    }
    let mut checks = vec![];
    if !verified {
        let checklist = checklist(db, &user, &bot.id).await?;
        if resubmit {
            let missing = checklist.missing();
            if !missing.is_empty() {
                return Err(create_error!(FailedValidation {
                    error: format!("not_eligible:{}", missing.join(","))
                }));
            }
        }
        checks = check_views(&checklist);
    }
    if resubmit {
        if own(&bot.privacy_policy_url).is_none() {
            return Err(failed_validation(vec![ValidationProblem::new("privacy_policy_url", "https")]));
        }
        if own(&bot.terms_of_service_url).is_none() {
            return Err(failed_validation(vec![ValidationProblem::new("terms_of_service_url", "https")]));
        }
        needs_description(db, &bot).await?;
        // back in the queue; the reviewer's note stays for the next look
        request.status = BotVerificationStatus::Pending;
    }
    copy_links(&mut request, &bot);
    request.updated_at = Some(now_ms());
    if !db.decide_bot_verification(&request, expected).await? {
        // a reviewer decided meanwhile
        return Err(create_error!(InvalidOperation));
    }
    let line = if resubmit {
        format!(
            "🔁 Bot verification sent again after changes · <@{}> — `/desk-review verification decide request:{}`",
            request.bot_id, request.id
        )
    } else {
        format!("✏️ Bot verification request updated · <@{}> (request {})", request.bot_id, request.id)
    };
    revolt_database::util::staff_inbox::announce(db, "verification", line).await;
    state(db, &bot.id, verified, checks).await.map(Json)
}

/// # Withdraw a verification request
///
/// Take back the request that is waiting or was sent back for changes.
/// You can apply again at once. Owner only.
#[openapi(tag = "Bots")]
#[delete("/<target>/verification")]
pub async fn withdraw_verification(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
) -> Result<Json<v0::BotVerificationState>> {
    if user.bot.is_some() {
        return Err(create_error!(IsBot));
    }
    let bot = target.as_bot(db).await?;
    if bot.owner != user.id {
        return Err(create_error!(NotFound));
    }
    let Some(mut request) = open_request(db, &bot.id).await? else {
        return Err(create_error!(NoEffect));
    };
    let expected = request.status;
    request.status = BotVerificationStatus::Withdrawn;
    request.decided_at = Some(now_ms());
    request.decided_by = None;
    request.decision_note = None;
    if !db.decide_bot_verification(&request, expected).await? {
        return Err(create_error!(InvalidOperation));
    }
    let verified = bot.flags.unwrap_or_default() & VERIFIED != 0;
    let checks = if verified { vec![] } else { check_views(&checklist(db, &user, &bot.id).await?) };
    state(db, &bot.id, verified, checks).await.map(Json)
}
