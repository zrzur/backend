//! The e-mails the server sends, for Owners only: the templates it really
//! uses (rendered with sample values), the log of what was sent (a masked
//! address and the subject, never a body or a link) and whether sending
//! works.
//!
//! Reading only; nothing here sends a mail. Anyone but an Owner or the
//! founder gets `MissingPlatformPermission`.

use revolt_config::config;
use revolt_database::{
    Database, EMAIL_KINDS, EmailLogEntry, staff_now,
    util::email::{Template, email_templates},
};
use revolt_result::{Result, create_error};
use rocket::{State, serde::json::Json};
use serde::Serialize;

use super::StaffContext;

const DAY: i64 = 24 * 60 * 60 * 1000;

/// One template, rendered with sample values
#[derive(Serialize)]
pub struct EmailTemplateView {
    /// `verify`, `reset`, `reset_existing`, `deletion`, `suspension`,
    /// `account_change`, `notice` or `statement`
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

/// The values a template is shown with: made up, never a real link
fn sample_variables(app: &str) -> serde_json::Value {
    serde_json::json!({
        "url": format!("{app}/example"),
        "email": "someone@example.com",
        "title_ar": "عنوان تجريبي",
        "title_en": "A sample title",
        "title_de": "Ein Beispieltitel",
        "body_ar": "نص تجريبي من فريق زرزور.",
        "body_en": "A sample text from the Zrzur team.",
        "body_de": "Ein Beispieltext vom Zrzur-Team.",
        "body": "A sample text from the Zrzur team.",
        "dir": "ltr",
        "link": format!("{app}/example"),
        "what": "two-factor authentication",
        "what_ar": "المصادقة الثنائية",
        "what_de": "Zwei-Faktor-Authentifizierung",
        "reason": "A sample reason",
        "list": "A sample reason",
        "duration": 7,
        "duration_display": "block",
        "grace_days": 7,
        "contact": "support@example.com",
    })
}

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
    let variables = sample_variables(&config.hosts.app);
    let all = email_templates().await;
    let list: [(&str, &Template); 8] = [
        ("verify", &all.verify),
        ("reset", &all.reset),
        ("reset_existing", &all.reset_existing),
        ("deletion", &all.deletion),
        ("suspension", &all.suspension),
        ("account_change", &all.account_change),
        ("notice", &all.notice),
        ("statement", &all.statement),
    ];
    let mut views = Vec::with_capacity(list.len());
    for (key, template) in list {
        let (text, html) = template.render(&variables)?;
        views.push(EmailTemplateView {
            key: key.to_string(),
            title: template.title.clone(),
            from: from.clone(),
            text,
            html,
        });
    }
    Ok(Json(views))
}

/// # The e-mail log (Owner only)
///
/// Newest first. `kind` is one of the template keys; `before` is the `at`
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
    if kind.is_some_and(|k| !EMAIL_KINDS.contains(&k)) {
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
