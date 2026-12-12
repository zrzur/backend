//! Zrzur's transactional emails: one email in the reader's language, in the
//! layout the owner approved (`.claude/email-previews`): a short heading, a
//! few plain sentences, at most one button, a reference line and a small
//! footer. English and German read left to right, Arabic right to left.
//!
//! The words live in `assets/mail/<language>.json`, one entry per email
//! (`mails`) and the sentences several emails share (`shared`). A text may
//! hold `{name}` placeholders, filled with [`Mail::var`] and HTML-escaped on
//! the way in, `{@key}` for a shared sentence, `{rules}` for the link to the
//! rules a decision refers to, `{support}` for the support address and
//! `{hi}` for the greeting (with the person's name when there is one). The
//! only markup a text may carry is `<b>`.
//!
//! [`send`] never panics and never holds up the caller for long: it skips
//! quietly when mail is not set up or the address is not one, renders and
//! sends on a blocking thread, and logs a failure.

use std::{collections::HashMap, sync::LazyLock};

use futures::future::BoxFuture;

pub mod account;
pub mod billing;
mod render;

pub use render::Rendered;

/// Languages we write emails in; the first is the fallback
pub const LANGUAGES: &[&str] = &["en", "ar", "de"];

const FILES: &[(&str, &str)] = &[
    ("en", include_str!("../../../assets/mail/en.json")),
    ("ar", include_str!("../../../assets/mail/ar.json")),
    ("de", include_str!("../../../assets/mail/de.json")),
];

/// Every email of the set, by key (the tests check each one in every language)
pub const KEYS: &[&str] = &[
    "verify",
    "welcome",
    "reset",
    "reset-existing",
    "email-change",
    "email-changed",
    "email-changed-again",
    "password-changed",
    "new-sign-in",
    "mfa-on",
    "mfa-off",
    "passkey-added",
    "passkey-removed",
    "recovery-codes",
    "deletion-confirm",
    "deletion-scheduled",
    "deletion-cancelled",
    "deletion-done",
    "data-export",
    "account-change",
    "receipt",
    "renewal",
    "payment-failed",
    "feather-cancelled",
    "feather-ended",
    "gift-received",
    "refund",
    "vanity-ending",
    "support-reply",
    "report-received",
    "discover-approved",
    "discover-denied",
    "bot-verified",
    "creator-approved",
    "server-transferred",
    "team-notice",
    "ban",
    "suspension",
    "warning",
    "message-removed",
    "design-removed",
    "discover-removed",
    "bot-disabled",
    "decision-reversed",
    "appeal-accepted",
    "appeal-upheld",
    "report-action-taken",
    "report-no-violation",
    "message",
];

/// Emails signed by the Trust & Safety team; every other one by the Zrzur team
pub const SAFETY_KEYS: &[&str] = &[
    "ban",
    "suspension",
    "warning",
    "message-removed",
    "design-removed",
    "discover-removed",
    "bot-disabled",
    "decision-reversed",
    "appeal-accepted",
    "appeal-upheld",
    "report-action-taken",
    "report-no-violation",
    "report-received",
];

#[derive(serde::Deserialize)]
struct TextFile {
    shared: HashMap<String, String>,
    months: Vec<String>,
    mails: HashMap<String, Entry>,
}

/// The words of one email in one language
#[derive(serde::Deserialize, Default, Clone)]
#[serde(default)]
struct Entry {
    subject: String,
    preheader: String,
    heading: String,
    body: Vec<String>,
    /// `[id, label]`: shown in this order, each only when given a value
    rows: Vec<(String, String)>,
    body2: Vec<String>,
    button: Option<String>,
    after: Option<String>,
}

static TEXTS: LazyLock<HashMap<&'static str, TextFile>> = LazyLock::new(|| {
    FILES
        .iter()
        .map(|(code, json)| (*code, serde_json::from_str(json).expect("valid mail text file")))
        .collect()
});

fn texts(language: &str) -> &'static TextFile {
    TEXTS.get(language).unwrap_or(&TEXTS[LANGUAGES[0]])
}

/// Our language for a locale such as `de-DE` (`ar`, `en` or `de`), English
/// when we don't write in it yet
pub fn language(locale: Option<&str>) -> &'static str {
    let wanted = locale.unwrap_or_default().trim().to_lowercase();
    let base = wanted.split(['-', '_']).next().unwrap_or_default().to_string();
    LANGUAGES
        .iter()
        .copied()
        .find(|code| *code == wanted || *code == base)
        .unwrap_or(LANGUAGES[0])
}

/// The one address people write to about their account, decisions,
/// appeals and reports. Set `ZRZUR_CONTACT_EMAIL`; until then the interim
/// address.
pub fn contact_email() -> String {
    std::env::var("ZRZUR_CONTACT_EMAIL")
        .ok()
        .map(|address| address.trim().to_string())
        .filter(|address| !address.is_empty())
        .unwrap_or_else(|| "support@zrzur.com".to_string())
}

/// Replace `{name}` in `template` with the given values (plain text)
fn fill(template: &str, vars: &[(&str, &str)]) -> String {
    let mut out = template.to_string();
    for (name, value) in vars {
        out = out.replace(&format!("{{{name}}}"), value);
    }
    out
}

/// A shared sentence in `language`, with `{support}` filled in; other
/// placeholders stay for [`phrase_with`]
pub fn phrase(language: &str, key: &str) -> String {
    let text = texts(language)
        .shared
        .get(key)
        .or_else(|| texts(LANGUAGES[0]).shared.get(key))
        .cloned()
        .unwrap_or_default();
    let contact = contact_email();
    fill(&text, &[("support", contact.as_str())])
}

/// A shared sentence with its placeholders filled in
pub fn phrase_with(language: &str, key: &str, vars: &[(&str, &str)]) -> String {
    fill(&phrase(language, key), vars)
}

// ---- dates, numbers and money, written the way each language writes them

/// (year, month 1-12, day, hour, minute) of a UTC time in milliseconds
fn civil(ms: i64) -> (i64, usize, u32, u32, u32) {
    let days = ms.div_euclid(86_400_000);
    let of_day = ms.rem_euclid(86_400_000) / 60_000;
    // days to a civil date (H. Hinnant, "chrono-Compatible Low-Level Date Algorithms")
    let z = days + 719_468;
    let era = (if z >= 0 { z } else { z - 146_096 }) / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = (if mp < 10 { mp + 3 } else { mp - 9 }) as usize;
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day, (of_day / 60) as u32, (of_day % 60) as u32)
}

fn month_name(language: &str, month: usize) -> String {
    texts(language)
        .months
        .get(month.saturating_sub(1))
        .cloned()
        .unwrap_or_else(|| month.to_string())
}

/// A day such as "5 December 2026" (UTC)
pub fn date(language: &str, ms: i64) -> String {
    let (year, month, day, _, _) = civil(ms);
    let (day, month, year) = (day.to_string(), month_name(language, month), year.to_string());
    phrase_with(language, "date", &[("day", day.as_str()), ("month", month.as_str()), ("year", year.as_str())])
}

/// A day without the year, such as "5 December" (UTC)
pub fn date_short(language: &str, ms: i64) -> String {
    let (_, month, day, _, _) = civil(ms);
    let (day, month) = (day.to_string(), month_name(language, month));
    phrase_with(language, "date_short", &[("day", day.as_str()), ("month", month.as_str())])
}

fn clock(ms: i64) -> String {
    let (_, _, _, hour, minute) = civil(ms);
    format!("{hour:02}:{minute:02}")
}

/// A moment in a sentence, such as "5 December 2026 at 14:30 UTC"
pub fn date_time(language: &str, ms: i64) -> String {
    let (day, time) = (date(language, ms), clock(ms));
    phrase_with(language, "datetime", &[("date", day.as_str()), ("time", time.as_str())])
}

/// A moment in a table row, such as "5 December 2026, 14:30 UTC"
pub fn date_time_row(language: &str, ms: i64) -> String {
    let (day, time) = (date(language, ms), clock(ms));
    phrase_with(language, "datetime_row", &[("date", day.as_str()), ("time", time.as_str())])
}

/// The form of a count: Arabic has one for 1, 2, 3 to 10 and the rest
fn counted(language: &str, base: &str, n: i64) -> String {
    let form = match n {
        1 => "one",
        2 => "two",
        3..=10 => "few",
        _ => "many",
    };
    let count = n.to_string();
    phrase_with(language, &format!("{base}_{form}"), &[("n", count.as_str())])
}

/// "7 days" in the language
pub fn days(language: &str, n: i64) -> String {
    counted(language, "days", n)
}

/// "3 months" in the language
pub fn months(language: &str, n: i64) -> String {
    counted(language, "months", n)
}

/// A whole number with the language's thousands separator ("1,000")
pub fn number(language: &str, n: i64) -> String {
    let digits = n.unsigned_abs().to_string();
    let separator = phrase(language, "thousands");
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push_str(&separator);
        }
        out.push(c);
    }
    if n < 0 {
        out.insert(0, '-');
    }
    out
}

/// An amount in cents, such as "$4.99", "4.99 دولار" or "4,99 $"
pub fn money(language: &str, cents: i64, currency: &str) -> String {
    let amount = format!(
        "{}{}{:02}",
        number(language, cents.abs() / 100),
        phrase(language, "decimal"),
        cents.abs() % 100
    );
    let amount = if cents < 0 { format!("-{amount}") } else { amount };
    let currency_code = currency.to_uppercase();
    if currency_code == "USD" {
        phrase_with(language, "money_usd", &[("amount", amount.as_str())])
    } else {
        phrase_with(language, "money", &[("amount", amount.as_str()), ("currency", currency_code.as_str())])
    }
}

/// An address with most of its name hidden: `m•••@example.com`
pub fn mask_email(address: &str) -> String {
    match address.split_once('@') {
        Some((name, domain)) => {
            let first: String = name.chars().take(1).collect();
            format!("{first}•••@{domain}")
        }
        None => "•••".to_string(),
    }
}

/// Now, in milliseconds since 1970 (UTC)
pub fn now_ms() -> i64 {
    crate::epoch_ms(iso8601_timestamp::Timestamp::now_utc())
}

// ---- the email itself

/// Which rules a decision refers to
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rulebook {
    Guidelines,
    Developer,
    Discover,
}

impl Rulebook {
    fn key(self) -> &'static str {
        match self {
            Rulebook::Guidelines => "rules_guidelines",
            Rulebook::Developer => "rules_developer",
            Rulebook::Discover => "rules_discover",
        }
    }

    fn url(self) -> &'static str {
        match self {
            Rulebook::Guidelines => "https://zrzur.com/legal/community-guidelines",
            Rulebook::Developer => "https://zrzur.com/legal/developer-terms",
            Rulebook::Discover => "https://zrzur.com/legal/discover-guidelines",
        }
    }
}

/// A value for a placeholder
#[derive(Clone, Debug)]
enum Value {
    /// Shown as written (escaped in HTML)
    Plain(String),
    /// A reviewer's reason followed by the rules it refers to, linked:
    /// "Scams aren't allowed (Community Guidelines)."
    WithRules(String),
}

/// One email, built from its key and the reader's language
#[derive(Clone, Debug)]
pub struct Mail {
    key: String,
    language: &'static str,
    vars: Vec<(String, Value)>,
    rows: Vec<(String, String)>,
    paragraphs: Vec<String>,
    quote: Option<String>,
    button_url: Option<String>,
    button_label: Option<String>,
    reference: Option<(String, i64)>,
    about: Option<(String, bool)>,
    rules: Rulebook,
    safety: bool,
    report_footer: bool,
    token: Option<String>,
    /// Where to write it down when it is sent or fails, the account it is
    /// for and the kind it is written down as (see [`Mail::log`])
    log: Option<(crate::Database, Option<String>, Option<&'static str>)>,
}

impl Mail {
    /// The email `key` in `language` (`en`, `ar` or `de`; a locale such as
    /// `de-DE` works too)
    pub fn new(key: &str, language: &str) -> Mail {
        Mail {
            key: key.to_string(),
            language: self::language(Some(language)),
            vars: Vec::new(),
            rows: Vec::new(),
            paragraphs: Vec::new(),
            quote: None,
            button_url: None,
            button_label: None,
            reference: None,
            about: None,
            rules: if key == "bot-disabled" { Rulebook::Developer } else { Rulebook::Guidelines },
            safety: SAFETY_KEYS.contains(&key),
            report_footer: key == "report-received",
            token: None,
            log: None,
        }
    }

    pub fn key(&self) -> &str {
        &self.key
    }

    pub fn language(&self) -> &'static str {
        self.language
    }

    /// Fill `{name}` with `value` (escaped in HTML)
    pub fn var(mut self, name: &str, value: impl Into<String>) -> Mail {
        self.vars.push((name.to_string(), Value::Plain(value.into())));
        self
    }

    /// Fill `{name}` with a reviewer's reason, followed by a link to the
    /// rules it refers to
    pub fn reason(mut self, name: &str, reason: impl Into<String>) -> Mail {
        self.vars.push((name.to_string(), Value::WithRules(reason.into())));
        self
    }

    /// The value of the row `id` (rows without a value are left out)
    pub fn row(mut self, id: &str, value: impl Into<String>) -> Mail {
        self.rows.push((id.to_string(), value.into()));
        self
    }

    /// A paragraph of the caller's own words, after the email's own body
    pub fn paragraph(mut self, text: impl Into<String>) -> Mail {
        self.paragraphs.push(text.into());
        self
    }

    /// Words someone wrote, shown set apart (a support answer, a reason)
    pub fn quote(mut self, text: impl Into<String>) -> Mail {
        let text = text.into();
        self.quote = (!text.trim().is_empty()).then(|| text.trim().to_string());
        self
    }

    /// Where the button goes; without one the button is left out
    pub fn button_url(mut self, url: impl Into<String>) -> Mail {
        self.button_url = Some(url.into());
        self
    }

    /// The button writes an email to support about `reference` (for people
    /// who can no longer sign in)
    pub fn appeal_button(mut self, reference: &str) -> Mail {
        let subject = phrase_with(self.language, "appeal_subject", &[("reference", reference)]);
        self.button_url = Some(format!("mailto:{}?subject={}", contact_email(), percent_encode(&subject)));
        self
    }

    /// Label the button with a shared sentence instead of the email's own
    pub fn button_phrase(mut self, key: &str) -> Mail {
        self.button_label = Some(phrase(self.language, key));
        self
    }

    /// The reference line under the email: the reference and its day
    pub fn reference(mut self, reference: &str, at_ms: i64) -> Mail {
        self.reference = Some((reference.to_string(), at_ms));
        self
    }

    /// "About this decision", followed by the out-of-court sentence
    pub fn about(mut self, text: impl Into<String>) -> Mail {
        self.about = Some((text.into(), true));
        self
    }

    /// "About this decision" exactly as given
    pub fn about_final(mut self, text: impl Into<String>) -> Mail {
        self.about = Some((text.into(), false));
        self
    }

    /// The rules `{rules}` links to
    pub fn rules(mut self, rules: Rulebook) -> Mail {
        self.rules = rules;
        self
    }

    /// Signed by the Trust & Safety team
    pub fn from_safety(mut self) -> Mail {
        self.safety = true;
        self
    }

    /// The footer for someone who reported without an account
    pub fn reporter_footer(mut self) -> Mail {
        self.report_footer = true;
        self
    }

    /// The one-time token the email carries in its link. The automated tests
    /// (`TEST_DB`) read it from the plain text as `[[token]]`.
    pub fn token(mut self, token: &str) -> Mail {
        self.token = Some(token.to_string());
        self
    }

    /// Write this email down in the e-mail log (`email_log`) once it is sent
    /// or fails: its kind, a masked address and the subject, never the body
    /// or a link
    pub fn log(mut self, db: &crate::Database, user_id: Option<&str>) -> Mail {
        self.log = Some((db.clone(), user_id.map(str::to_string), None));
        self
    }

    /// [`Mail::log`], written down as `kind` instead of [`log_kind`]
    pub fn log_as(mut self, db: &crate::Database, user_id: Option<&str>, kind: &'static str) -> Mail {
        self.log = Some((db.clone(), user_id.map(str::to_string), Some(kind)));
        self
    }

    /// Subject, HTML and plain text
    pub fn render(&self) -> Rendered {
        render::render(self, texts(self.language))
    }
}

/// The kind an email is written down as in the e-mail log: the names the
/// log had before this module (the owners' e-mail page reads them), else
/// the email's own key
pub fn log_kind(key: &str) -> &str {
    match key {
        "email-change" => "verify",
        "reset-existing" => "reset_existing",
        "deletion-confirm" => "deletion",
        "account-change" => "account_change",
        "team-notice" | "data-export" => "notice",
        "message" => "statement",
        other => other,
    }
}

/// Every `{placeholder}` a text of `key` uses, in English, without the
/// ones the renderer fills itself
fn placeholders(key: &str) -> Vec<String> {
    let Some(entry) = texts(LANGUAGES[0]).mails.get(key) else {
        return Vec::new();
    };
    let mut all = vec![entry.subject.clone(), entry.preheader.clone(), entry.heading.clone()];
    all.extend(entry.body.iter().cloned());
    all.extend(entry.body2.iter().cloned());
    all.extend(entry.button.iter().cloned());
    all.extend(entry.after.iter().cloned());
    let mut found: Vec<String> = all
        .iter()
        .flat_map(|text| {
            text.split('{')
                .skip(1)
                .filter_map(|part| part.split_once('}').map(|(name, _)| name.to_string()))
                .collect::<Vec<_>>()
        })
        .filter(|name| !name.starts_with('@') && !["rules", "support", "hi"].contains(&name.as_str()))
        .collect();
    found.sort();
    found.dedup();
    found
}

/// `key` in `language` with made-up values in every placeholder and row,
/// for the owners' e-mail page: never a real link or token (`app` is the
/// app's address, the button goes to `{app}/example`)
pub fn sample(key: &str, language: &str, app: &str) -> Mail {
    let mut mail = Mail::new(key, language).button_url(format!("{app}/example"));
    for name in placeholders(key) {
        let value = match name.as_str() {
            "email" => "someone@example.com".to_string(),
            "name" => "Sam".to_string(),
            "username" => "sam".to_string(),
            "contact" => contact_email(),
            "subject" | "title" => "A sample title".to_string(),
            "preview" => "A sample text from the Zrzur team.".to_string(),
            other => format!("[{other}]"),
        };
        mail = mail.var(&name, value);
    }
    if let Some(entry) = texts(LANGUAGES[0]).mails.get(key) {
        for (id, _) in &entry.rows {
            mail = mail.row(id, format!("[{id}]"));
        }
    }
    if matches!(key, "message" | "team-notice") {
        mail = mail.paragraph("A sample text from the Zrzur team.");
    }
    if SAFETY_KEYS.contains(&key) {
        mail = mail.reference("ZR-EXAMPLE1", now_ms());
    }
    mail
}

/// Percent-encode a mailto or URL component (RFC 3986): everything but
/// letters, digits and `-._~`, byte by byte, so an Arabic or German subject
/// reaches the mail app intact
pub fn percent_encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// What became of an email
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Sent,
    /// Mail is not set up, or the address is not one
    Skipped,
    Failed,
}

/// Send `mail` to `to`. Skips quietly when mail is not set up or `to` is not
/// an address; renders and talks to the mail server on a blocking thread;
/// logs a failure, and writes a sent or failed email down in the e-mail log
/// when it was given one ([`Mail::log`]). Never panics.
pub fn send(to: String, mail: Mail) -> BoxFuture<'static, Outcome> {
    Box::pin(async move {
        let smtp = revolt_config::config().await.api.smtp;
        if smtp.host.is_empty() {
            return Outcome::Skipped;
        }
        let to = to.trim().to_string();
        if !validator::validate_email(to.as_str()) {
            log::info!("mail `{}` skipped: not an address", mail.key);
            return Outcome::Skipped;
        }
        let key = mail.key.clone();
        let log_to = mail.log.clone();
        let address = to.clone();
        let sent = tokio::task::spawn_blocking(move || {
            let rendered = mail.render();
            let result =
                crate::util::email::send_raw(&smtp, &to, &rendered.subject, rendered.text, rendered.html);
            (rendered.subject, result)
        })
        .await;
        let (subject, result) = match sent {
            Ok((subject, Ok(()))) => (subject, Ok(())),
            Ok((subject, Err(error))) => {
                log::warn!("mail `{key}` not sent");
                (subject, Err(error))
            }
            Err(error) => {
                log::error!("mail `{key}` not sent: {error}");
                (String::new(), Err(create_error!(EmailFailed)))
            }
        };
        if let Some((db, user_id, kind)) = log_to {
            let kind = match kind {
                Some(kind) => kind,
                None => log_kind(&key),
            };
            crate::record_email(&db, kind, user_id.as_deref(), &address, &subject, &result).await;
        }
        if result.is_ok() {
            Outcome::Sent
        } else {
            Outcome::Failed
        }
    })
}

/// [`send`] without waiting for the mail server: for a notice sent while a
/// request is answered (a sign-in, a password change), so a slow mail server
/// never holds the request up. Test runs (`TEST_DB`) still wait, so the
/// emails reach the test mail box in the order they were sent.
pub async fn send_soon(to: String, mail: Mail) {
    if std::env::var("TEST_DB").is_ok() {
        send(to, mail).await;
    } else {
        tokio::spawn(send(to, mail));
    }
}

/// [`send`] for an email that must arrive (it carries a link the person
/// needs): a failure is an error for the caller, a skip is not
pub async fn send_required(to: String, mail: Mail) -> revolt_result::Result<()> {
    match send(to, mail).await {
        Outcome::Failed => Err(create_error!(EmailFailed)),
        Outcome::Sent | Outcome::Skipped => Ok(()),
    }
}

#[cfg(test)]
mod tests;
