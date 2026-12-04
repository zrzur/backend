//! The e-mails the server sends, for Owners only: the emails it really
//! writes (`util::mail`, rendered in English with sample values), the log of what was sent (a masked
//! address and the subject, never a body or a link) and whether sending
//! works.
//!
//! Reading only; nothing here sends a mail. Anyone but an Owner or the
//! founder gets `MissingPlatformPermission`.

use revolt_config::config;
use revolt_database::{
    Database, EMAIL_KINDS, EmailLogEntry, staff_now,
    util::mail,
};
use revolt_result::{Result, create_error};
use rocket::{State, serde::json::Json};
use serde::Serialize;

use super::StaffContext;

const DAY: i64 = 24 * 60 * 60 * 1000;

/// One email, rendered with sample values
#[derive(Serialize)]
pub struct EmailTemplateView {
    /// `verify`, `reset`, `reset_existing`, `deletion`, `suspension`,
    /// `account_change`, `notice` or `statement` (the kinds of the log)
    pub key: String,
    /// The subject
    pub title: String,
    /// The sender address, when sending is set up
    pub from: Option<String>,
    pub text: String,
    pub html: Option<String>,
}

/// One entry of the e-mail log
#[derive(Serialize)]
pub struct EmailLogView {
    pub id: String,
    pub kind: String,
    pub user_id: Option<String>,
    pub address_masked: String,
    pub subject: String,
    pub ok: bool,
    /// The error type only
    pub error: Option<String>,
    pub at: i64,
}

impl From<EmailLogEntry> for EmailLogView {
    fn from(e: EmailLogEntry) -> Self {
        EmailLogView {
            id: e.id,
            kind: e.kind,
            user_id: e.user_id,
            address_masked: e.address_masked,
            subject: e.subject,
            ok: e.ok,
            error: e.error,
            at: e.at,
        }
    }
}

/// The newest failure
#[derive(Serialize)]
pub struct EmailFailure {
    pub at: i64,
    pub kind: String,
    pub error: Option<String>,
}

/// Whether sending works
#[derive(Serialize)]
pub struct EmailStatus {
    /// A mail server is set up
    pub configured: bool,
    /// The sender address
    pub from: Option<String>,
    /// In the last 24 hours
    pub sent_day: u64,
    pub failed_day: u64,
    /// In the last 7 days
    pub sent_week: u64,
    pub failed_week: u64,
    pub last_failure: Option<EmailFailure>,
}

/// The email each kind of the log is shown with
const TEMPLATES: [(&str, &str); 8] = [
    ("verify", "verify"),
    ("reset", "reset"),
    ("reset_existing", "reset-existing"),
    ("deletion", "deletion-confirm"),
    ("suspension", "suspension"),
    ("account_change", "account-change"),
    ("notice", "team-notice"),
    ("statement", "message"),
];

/// # E-mail templates (Owner only)
///
/// Every template the server sends, rendered with sample values.
#[get("/emails/templates")]
pub async fn templates(
    db: &State<Database>,
    staff: StaffContext,
) -> Result<Json<Vec<EmailTemplateView>>> {
    staff.require_owner(db).await?;
    let config = config().await;
    let from = (!config.api.smtp.host.is_empty()).then(|| config.api.smtp.from_address.clone());
    let views = TEMPLATES
        .iter()
        .map(|(kind, key)| {
            let rendered = mail::sample(key, mail::LANGUAGES[0], &config.hosts.app).render();
            EmailTemplateView {
                key: kind.to_string(),
                title: rendered.subject,
                from: from.clone(),
                text: rendered.text,
                html: Some(rendered.html),
            }
        })
        .collect();
    Ok(Json(views))
}

/// # The e-mail log (Owner only)
///
/// Newest first. `kind` is one of the kinds of the log or an email's key
/// (`util::mail::KEYS`); `before` is the `at`
/// of the last entry seen, for paging; `limit` is 100 at most (50 by
/// default).
#[get("/emails/log?<kind>&<before>&<limit>")]
pub async fn email_log(
    db: &State<Database>,
    staff: StaffContext,
    kind: Option<&str>,
    before: Option<i64>,
    limit: Option<usize>,
) -> Result<Json<Vec<EmailLogView>>> {
    staff.require_owner(db).await?;
    if kind.is_some_and(|k| !EMAIL_KINDS.contains(&k) && !mail::KEYS.contains(&k)) {
        return Err(create_error!(InvalidOperation));
    }
    let limit = limit.unwrap_or(50).clamp(1, 100);
    Ok(Json(
        db.fetch_email_log(kind, before, limit)
            .await?
            .into_iter()
            .map(Into::into)
            .collect(),
    ))
}

/// # Whether sending e-mail works (Owner only)
#[get("/emails/status")]
pub async fn status(db: &State<Database>, staff: StaffContext) -> Result<Json<EmailStatus>> {
    staff.require_owner(db).await?;
    let config = config().await;
    let configured = !config.api.smtp.host.is_empty();
    let now = staff_now();
    Ok(Json(EmailStatus {
        configured,
        from: configured.then(|| config.api.smtp.from_address.clone()),
        sent_day: db.count_email_log(now - DAY, true).await?,
        failed_day: db.count_email_log(now - DAY, false).await?,
        sent_week: db.count_email_log(now - 7 * DAY, true).await?,
        failed_week: db.count_email_log(now - 7 * DAY, false).await?,
        last_failure: db.fetch_last_email_failure().await?.map(|e| EmailFailure {
            at: e.at,
            kind: e.kind,
            error: e.error,
        }),
    }))
}
