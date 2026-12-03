//! Messages from Zrzur's official accounts to a person's private messages,
//! written in the language that person uses the app in (`User::locale`,
//! reported by the app), English when we don't have their language yet.
//! Tickets come from Zrzur Support, moderation from Zrzur Safety, news from
//! Zrzur Updates and everything else from Zrzur ([`sender_of`]). Server
//! decisions told for the desk (`server.*`, `auto.*`) come from Zrzur
//! Safety too, a message from the team (`team.message`) from Zrzur.
//!
//! Every message has the same layout, in the app's markdown: a `### `
//! heading (with the kind's emoji), short paragraphs, `**bold**` labels on
//! a line of their own with the text on the next line (a label whose text
//! is left empty is dropped with it), `-# ` small lines for help and legal
//! text, and the team's signature as the last small line.
//!
//! The texts live in `assets/official/<language>.json`, one file per
//! language with the same keys. To add a language, add its file and one
//! line to `LANGUAGES`; the tests check that every file has every key with
//! the same placeholders.
//!
//! Sending is best effort: the decision or answer is already saved and
//! shown in the app, so a failure here is logged and never undoes it.

use std::{collections::HashMap, sync::LazyLock};

use revolt_database::{send_official_message, util::team_texts::is_format, Database, OfficialAccount};
use revolt_models::v0::{
    safety_reference, SafetyAction, SafetyActionBasis, SafetyActionKind, SafetyCase, SafetyCategory,
    SafetyGround, SafetyTargetKind, PUBLIC_REPORTER_ID,
};
use revolt_result::Result;
use serde::Deserialize;

/// Languages we have texts for, the first is the fallback
const LANGUAGES: &[(&str, &str)] = &[
    ("en", include_str!("../../assets/official/en.json")),
    ("ar", include_str!("../../assets/official/ar.json")),
    ("de", include_str!("../../assets/official/de.json")),
];

#[derive(Deserialize, Clone)]
struct Text {
    title: String,
    body: String,
}

static TEXTS: LazyLock<HashMap<&'static str, HashMap<String, Text>>> = LazyLock::new(|| {
    LANGUAGES
        .iter()
        .map(|(code, json)| (*code, serde_json::from_str(json).expect("valid official message file")))
        .collect()
});

/// Our language code for a locale such as `de-DE`, or the fallback
fn language_of(locale: Option<&str>) -> &'static str {
    let wanted = locale.unwrap_or_default().to_lowercase();
    let base = wanted.split(['-', '_']).next().unwrap_or_default();
    LANGUAGES
        .iter()
        .map(|(code, _)| *code)
        .find(|code| *code == wanted || *code == base)
        .unwrap_or(LANGUAGES[0].0)
}

/// Fill the `{blanks}` of a template in one pass (words a person wrote
/// never pull in another blank), then drop a label left without its text
fn fill(template: &str, vars: &[(&str, String)]) -> String {
    drop_empty_labels(&revolt_database::util::team_texts::fill(template, vars))
}

/// A `**label**` line whose text (the next line) was left empty goes, and
/// a value left empty must not leave a gap
fn drop_empty_labels(text: &str) -> String {
    let lines: Vec<&str> = text.split('\n').collect();
    let mut kept: Vec<&str> = Vec::with_capacity(lines.len());
    for (index, line) in lines.iter().enumerate() {
        let label = line.len() > 4 && line.starts_with("**") && line.ends_with("**");
        let text_follows = lines
            .get(index + 1)
            .is_some_and(|next| !next.trim().is_empty());
        if label && !text_follows {
            continue;
        }
        kept.push(*line);
    }
    let mut out = kept.join("\n");
    while out.contains("\n\n\n") {
        out = out.replace("\n\n\n", "\n\n");
    }
    out.trim().to_string()
}

fn text(language: &str, key: &str) -> Text {
    TEXTS
        .get(language)
        .and_then(|texts| texts.get(key))
        .or_else(|| TEXTS[LANGUAGES[0].0].get(key))
        .cloned()
        .unwrap_or_else(|| panic!("missing official message `{key}`"))
}

/// The message for `key` in `language` (the app shows who sent it and
/// the password warning around the conversation, not in every message),
/// signed by the account that sends it
fn render(language: &str, key: &str, vars: &[(&str, String)]) -> String {
    let t = text(language, key);
    sign(
        language,
        sender_of(key),
        heading(&fill(&t.title, vars), &fill(&t.body, vars)),
    )
}

/// A message: its `### ` heading, then the text
fn heading(title: &str, body: &str) -> String {
    format!("### {title}\n\n{body}")
}

/// A formal message ends with a small line naming the team that sent it:
/// Zrzur Safety signs its own, every other account signs as the Zrzur team
fn sign(language: &str, from: OfficialAccount, message: String) -> String {
    let key = if matches!(from, OfficialAccount::Safety) { "signature.safety" } else { "signature" };
    format!("{message}\n\n{}", text(language, key).body)
}

/// A heading without its emoji, for an e-mail subject
fn plain_title(title: &str) -> String {
    title
        .trim_start_matches(|c: char| !c.is_alphanumeric())
        .to_string()
}

async fn language_for(db: &Database, user_id: &str) -> &'static str {
    let locale = db.fetch_user(user_id).await.ok().and_then(|u| u.locale);
    language_of(locale.as_deref())
}

/// The server decisions the desk tells (press mode), from Zrzur Safety
pub const SERVER_KINDS: &[&str] = &[
    "server.warn",
    "server.warn_removed",
    "server.timeout",
    "server.timeout_ended",
    "server.kick",
    "server.ban",
    "server.ban_permanent",
    "server.unban",
    "server.invite",
];

/// What automatic moderation tells (auto mode), from Zrzur Safety
pub const AUTO_KINDS: &[&str] = &["auto.removed", "auto.removed_timeout", "auto.wrong_room"];

/// A message the team wrote (press mode), from Zrzur
pub const TEAM_MESSAGE: &str = "team.message";

/// Why automatic moderation removed a message: the platform's own sentence
/// for each code (`auto.why.<code>`), never words from the bot
pub const AUTO_WHY: &[&str] = &[
    "invite",
    "scam",
    "phishing",
    "iplogger",
    "program",
    "mentions",
    "flood",
    "duplicate",
    "word",
    "new_link",
];

/// Which account sends the message `key`
fn sender_of(key: &str) -> OfficialAccount {
    let area = key.split('.').next().unwrap_or_default();
    match (area, key) {
        ("ticket", _) | ("change_request", _) => OfficialAccount::Support,
        ("action", _) | ("appeal", _) | ("report", _) | ("reporter", _) | ("auto", _) => OfficialAccount::Safety,
        (
            _,
            "bot.disabled" | "bot.unverified" | "plugin.revoked" | "plugin.suspended" | "plugin.removed"
            | "publisher.suspended" | "creator.suspended" | "creator.revoked" | "discover.removed"
            | "server.unverified" | "server.nsfw" | "sessions.ended",
        ) => OfficialAccount::Safety,
        _ if SERVER_KINDS.contains(&key) => OfficialAccount::Safety,
        _ => OfficialAccount::Zrzur,
    }
}

async fn deliver(db: &Database, from: OfficialAccount, user_id: &str, content: String) {
    if let Err(error) = send_official_message(db, None, from, user_id, content).await {
        log::warn!("official message to {user_id} not sent: {:?}", error.error_type);
    }
}

/// Send the message `key` to one person, in their language
pub async fn send(db: &Database, user_id: &str, key: &str, vars: &[(&str, &str)]) {
    let language = language_for(db, user_id).await;
    let vars: Vec<(&str, String)> = vars
        .iter()
        .map(|(k, v)| (*k, if *k == "note" || *k == "answer" || *k == "reason" { quote(v) } else { v.to_string() }))
        .collect();
    deliver(db, sender_of(key), user_id, render(language, key, &vars)).await;
}

/// Text written by staff, as plain text (no quote boxes in a formal message)
fn quote(text: &str) -> String {
    text.trim().to_string()
}

// ---- one function per kind of event ----

/// A date as `YYYY-MM-DD` (UTC), the same in every language
pub fn date_text(ms: i64) -> String {
    let at = iso8601_timestamp::Timestamp::UNIX_EPOCH
        .checked_add(iso8601_timestamp::Duration::milliseconds(ms))
        .unwrap_or(iso8601_timestamp::Timestamp::UNIX_EPOCH);
    format!("{:04}-{:02}-{:02}", at.year(), u8::from(at.month()), at.day())
}

/// The reason codes of a badge program decision, written out in a language
/// (one line each)
pub fn program_reasons(language: &str, reasons: &[String]) -> String {
    reasons
        .iter()
        .map(|code| format!("- {}", text(language, &format!("program.reason.{code}")).body))
        .collect::<Vec<_>>()
        .join("
")
}

/// A badge program decision, in the person's language, each reason
/// written out (the statement of reasons of a refusal: legal T6(b)).
/// `dates` fill `{appeal_until}`, `{reapply_after}`, `{next_review}` or
/// `{improve_until}`.
pub async fn program_decision(
    db: &Database,
    user_id: &str,
    key: &str,
    program: &str,
    reasons: &[String],
    note: Option<&str>,
    dates: &[(&str, i64)],
) {
    let language = language_for(db, user_id).await;
    let mut vars: Vec<(&str, String)> = vec![
        ("program", text(language, &format!("program.name.{program}")).body),
        ("reasons", program_reasons(language, reasons)),
        ("note", note.map(quote).unwrap_or_default()),
    ];
    for (name, at) in dates {
        vars.push((name, date_text(*at)));
    }
    deliver(db, sender_of(key), user_id, render(language, key, &vars)).await;
}

/// A badge program ended because its condition ended (ownership moved,
/// server or bot deleted or suspended): a plain notice (legal T6(d))
pub async fn program_ended(db: &Database, user_id: &str, program: &str, reason: &str, note: Option<&str>) {
    let language = language_for(db, user_id).await;
    let vars: Vec<(&str, String)> = vec![
        ("program", text(language, &format!("program.name.{program}")).body),
        ("reason", text(language, &format!("program.end.{reason}")).body),
        ("note", note.map(quote).unwrap_or_default()),
    ];
    deliver(db, sender_of("program.ended"), user_id, render(language, "program.ended", &vars)).await;
}

#[cfg(test)]
const DAY_MS: i64 = 24 * 60 * 60 * 1000;

/// The one address people write to about decisions, appeals and reports.
/// Set `ZRZUR_CONTACT_EMAIL`; until then the interim address.
pub fn contact_email() -> String {
    std::env::var("ZRZUR_CONTACT_EMAIL")
        .ok()
        .map(|address| address.trim().to_string())
        .filter(|address| !address.is_empty())
        .unwrap_or_else(|| "support@zrzur.com".to_string())
}

/// Page with the rules a decision refers to
const RULES_URL: &str = "https://zrzur.com/legal/community-guidelines";

/// A rule stored as `rule:<Category>` is shown by its translated name; any
/// other text is a reviewer's own words and is shown as written.
pub const RULE_PREFIX: &str = "rule:";

/// Name of a Zrzur rule in a language, from the case category
pub fn rule_name(language: &str, category: SafetyCategory) -> String {
    text(language, &format!("rule.{category:?}")).body
}

/// Optional name of a certified out-of-court body Zrzur works with
/// (`ZRZUR_ODS_BODY`). Without it the notice only points to the European
/// Commission's list; no body is ever invented.
pub fn out_of_court_body() -> Option<String> {
    std::env::var("ZRZUR_ODS_BODY")
        .ok()
        .map(|name| name.trim().to_string())
        .filter(|name| !name.is_empty())
}

/// The out-of-court settlement lines of a statement of reasons in
/// `language`, with the body Zrzur works with when one is set
pub fn out_of_court_lines(language: &str) -> String {
    let mut lines = text(language, "statement.out_of_court").body;
    if let Some(body) = out_of_court_body() {
        lines.push_str("

");
        lines.push_str(&fill(&text(language, "statement.out_of_court_body").body, &[("body", body)]));
    }
    lines
}

fn action_key(action: &SafetyAction) -> &'static str {
    match action.kind {
        SafetyActionKind::Warning => "action.warning",
        SafetyActionKind::RemoveMessage => "action.remove_message",
        SafetyActionKind::SuspendAccount if action.expires_at.is_some() => "action.suspend",
        SafetyActionKind::SuspendAccount => "action.suspend_open",
        SafetyActionKind::BanAccount => "action.ban",
        SafetyActionKind::DisableBot => "action.disable_bot",
        SafetyActionKind::RemoveDiscoverListing => "action.remove_discover",
        SafetyActionKind::SuspendCommunityItem | SafetyActionKind::SuspendCreator => "action.suspend_design",
        SafetyActionKind::ClearActivity
        | SafetyActionKind::BlockActivityApp
        | SafetyActionKind::BlockActivityPicture => "action.activity",
    }
}

/// A number of `unit` (`minutes`, `hours` or `days`) in the language,
/// with the right form for Arabic: 1, 2, 3 to 10, 11 to 99, and the
/// hundreds (`time.<unit>_one`, `_two`, `_few`, `_many`, `_hundred`)
fn count_text(language: &str, unit: &str, count: i64) -> String {
    let form = match count {
        1 => "one",
        2 => "two",
        _ => match count % 100 {
            3..=10 => "few",
            11..=99 => "many",
            _ if count >= 100 => "hundred",
            _ => "many",
        },
    };
    fill(
        &text(language, &format!("time.{unit}_{form}")).body,
        &[("count", count.to_string())],
    )
}

/// "7 days" in the language (Arabic: 1, 2, 3-10, 11+)
fn days_text(language: &str, days: i64) -> String {
    count_text(language, "days", days)
}

/// A length of time given in seconds, in the language: whole days, else
/// whole hours, else minutes (at least one), rounded up
pub fn duration_text(language: &str, seconds: i64) -> String {
    const MINUTE: i64 = 60;
    const HOUR: i64 = 60 * MINUTE;
    const DAY: i64 = 24 * HOUR;
    let seconds = seconds.max(1);
    let up = |unit: i64| (seconds + unit - 1) / unit;
    if seconds % DAY == 0 || seconds >= 7 * DAY {
        days_text(language, up(DAY))
    } else if seconds % HOUR == 0 || seconds >= DAY {
        count_text(language, "hours", up(HOUR))
    } else {
        count_text(language, "minutes", up(MINUTE))
    }
}

/// A moment (milliseconds, UTC) as the reader writes it:
/// `6 December 2026, 20:22 UTC`, `6 كانون الأول 2026، الساعة 20:22 (UTC)`
pub fn date_time_text(language: &str, ms: i64) -> String {
    use chrono::Datelike;
    let at = chrono::DateTime::from_timestamp_millis(ms).unwrap_or_default();
    let month = text(language, &format!("month.{}", at.month())).body;
    fill(
        &text(language, "time.date").body,
        &[
            ("day", at.day().to_string()),
            ("month", month),
            ("year", at.year().to_string()),
            ("time", at.format("%H:%M").to_string()),
        ],
    )
}

/// How long an action lasts, in seconds (rounded up)
fn action_seconds(action: &SafetyAction, end: i64) -> i64 {
    ((end - action.created_at).max(0) + 999) / 1000
}

/// Whether the action's heading sentence already says how long it lasts
fn duration_in_heading(action: &SafetyAction) -> bool {
    match action.kind {
        SafetyActionKind::SuspendAccount => true,
        SafetyActionKind::BanAccount => action.expires_at.is_none(),
        _ => false,
    }
}

/// The statement of reasons (DSA Art. 17(3)) in one language, after the
/// heading sentence that says what was restricted (and for how long):
///
/// - `**Reason**`: the reason the person is shown;
/// - `**Decision details**`: what happened (when it says more than the
///   reason), the ground (the rule, by its name, or the law), what the
///   decision followed, whether automated means were used, where it
///   applies, and how long it lasts (unless the heading says so);
/// - `**Think this is wrong?**`: how to appeal (when it can be appealed);
/// - small lines: the contact with the reference, the out-of-court option
///   and the right to go to court, the body Zrzur works with, the rule.
pub fn statement_text(language: &str, action: &SafetyAction, out_of_court: Option<&str>) -> String {
    let t = |key: &str| text(language, key).body;
    let mut rule_link = String::new();
    let ground = match &action.ground {
        SafetyGround::Law { law, provision } => fill(
            &t("statement.ground_law"),
            &[("law", law.clone()), ("provision", provision.clone())],
        ),
        SafetyGround::Terms { rule } => {
            let name = match rule.strip_prefix(RULE_PREFIX) {
                Some(category) => {
                    rule_link = fill(&t("statement.rule_link"), &[("link", RULES_URL.to_string())]);
                    let key = format!("rule.{category}");
                    if TEXTS[LANGUAGES[0].0].contains_key(&key) { t(&key) } else { category.to_string() }
                }
                // actions older than statements of reasons say only this
                None if rule == "Terms of Service" => t("rule.terms_of_service"),
                None => rule.clone(),
            };
            fill(&t("statement.ground_terms"), &[("rule", name)])
        }
    };
    let scope = if action.territorial_scope.trim().eq_ignore_ascii_case("worldwide") {
        t("statement.worldwide")
    } else {
        action.territorial_scope.clone()
    };
    // the facts, when they say more than the reason the person is shown
    let facts = action.facts.trim();
    let facts = if facts.is_empty() || facts == action.public_reason.trim() {
        String::new()
    } else {
        fill(&t("statement.facts"), &[("facts", facts.to_string())])
    };
    // an old action may not say what it followed: then nothing is claimed
    let basis = match action.basis {
        SafetyActionBasis::Report => t("statement.basis_report"),
        SafetyActionBasis::Notice => t("statement.basis_notice"),
        SafetyActionBasis::OwnInitiative => t("statement.basis_own"),
        SafetyActionBasis::Unknown => String::new(),
    };
    let automation = t(match (action.automated_detection, action.automated_decision) {
        (false, false) => "statement.auto_none",
        (true, false) => "statement.auto_found",
        (false, true) => "statement.auto_decided",
        (true, true) => "statement.auto_both",
    });
    let duration = if duration_in_heading(action) {
        String::new()
    } else {
        let length = match action.expires_at {
            Some(end) => duration_text(language, action_seconds(action, end)),
            None => t("statement.open_ended"),
        };
        fill(&t("statement.duration"), &[("duration", length)])
    };
    let details = [
        facts,
        ground,
        basis,
        automation,
        fill(&t("statement.scope"), &[("scope", scope)]),
        duration,
    ];
    let small = [
        fill(
            &t("statement.contact"),
            &[("contact", contact_email()), ("reference", safety_reference(&action.id))],
        ),
        t("statement.out_of_court_short"),
        out_of_court
            .map(|body| fill(&t("statement.out_of_court_partner"), &[("body", body.to_string())]))
            .unwrap_or_default(),
        rule_link,
    ];
    fn lines(parts: &[String]) -> String {
        parts
            .iter()
            .filter(|part| !part.is_empty())
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
    }
    let parts = [
        fill(&t("statement.reason"), &[("reason", quote(&action.public_reason))]),
        format!("{}\n{}", t("statement.details"), lines(&details[..])),
        if action.appealable { t("statement.appeal") } else { String::new() },
        lines(&small[..]),
    ];
    parts.into_iter().filter(|part| !part.is_empty()).collect::<Vec<_>>().join("\n\n")
}

/// The whole message for an action: heading, the sentence that says what
/// was restricted, and the statement of reasons
pub fn action_message(language: &str, action: &SafetyAction, out_of_court: Option<&str>) -> String {
    let statement = statement_text(language, action, out_of_court);
    let (duration, until) = match action.expires_at {
        Some(end) => (
            duration_text(language, action_seconds(action, end)),
            date_time_text(language, end),
        ),
        None => (String::new(), String::new()),
    };
    render(
        language,
        action_key(action),
        &[("statement", statement), ("duration", duration), ("until", until)],
    )
}

/// Send a plain message by e-mail in the person's language. Best effort,
/// like the private message: the decision is already saved.
///
/// Every attempt is written to the e-mail log as a `statement`, with the
/// account if there is one, a masked address and the subject.
pub async fn email_in_language(
    db: &Database,
    user_id: Option<&str>,
    to: &str,
    language: &str,
    subject: &str,
    body: &str,
) {
    use revolt_database::util::email::{email_templates, send_email, validate_email};
    let smtp = revolt_config::config().await.api.smtp;
    if smtp.host.is_empty() || validate_email(to).is_err() {
        return;
    }
    let mut template = email_templates().await.statement;
    template.title = subject.chars().filter(|c| !c.is_control()).take(200).collect();
    // the app's markdown is plain text in an e-mail
    let body = body
        .lines()
        .map(|line| {
            line.strip_prefix("### ")
                .or_else(|| line.strip_prefix("-# "))
                .unwrap_or(line)
        })
        .collect::<Vec<_>>()
        .join("\n")
        .replace("**", "");
    let variables = serde_json::json!({
        "body": body,
        "dir": if language == "ar" { "rtl" } else { "ltr" },
    });
    let title = template.title.clone();
    let address = to.to_string();
    let result = tokio::task::spawn_blocking(move || send_email(&smtp, address, &template, variables)).await;
    let sent = match result {
        Ok(sent) => sent,
        Err(_) => Err(revolt_result::create_error!(InternalError)),
    };
    revolt_database::record_email(db, "statement", user_id, to, &title, &sent).await;
    if sent.is_err() {
        log::warn!("e-mail notice not sent");
    }
}

/// Trust & Safety took an action on this person's account or content: tell
/// them in their private messages, and for a suspension or ban also by
/// e-mail (they can no longer sign in to read it), with the full statement
/// of reasons in their language.
pub async fn action_taken(db: &Database, user_id: &str, action: &SafetyAction) {
    let language = language_for(db, user_id).await;
    let ods = out_of_court_body();
    let content = action_message(language, action, ods.as_deref());
    deliver(db, OfficialAccount::Safety, user_id, content.clone()).await;
    if matches!(action.kind, SafetyActionKind::SuspendAccount | SafetyActionKind::BanAccount) {
        if let Ok(account) = db.fetch_account(user_id).await {
            let subject = plain_title(&text(language, action_key(action)).title);
            // the heading is the subject
            let body = content
                .split_once("\n\n")
                .map(|(_, rest)| rest.to_string())
                .unwrap_or_default();
            email_in_language(db, Some(user_id), &account.email, language, &subject, &body).await;
        }
    }
}

/// How a case ended, for the person who reported it
pub enum ReportOutcome<'a> {
    /// An action was taken
    Action(&'a SafetyAction),
    NoViolation,
    Duplicate,
    Closed,
    /// More information is needed (the reviewer's question)
    Info(&'a str),
    /// The reviewer's note after a decision that was already told
    Note,
    /// An appeal reversed the earlier decision
    Overturned,
    /// A reviewer reversed the earlier decision without an appeal
    Revoked,
}

fn what_key(action: &SafetyAction) -> &'static str {
    match action.kind {
        SafetyActionKind::Warning => "reporter.what.warning",
        SafetyActionKind::RemoveMessage => "reporter.what.remove_message",
        SafetyActionKind::SuspendAccount => "reporter.what.suspend",
        SafetyActionKind::BanAccount => "reporter.what.ban",
        SafetyActionKind::DisableBot => "reporter.what.disable_bot",
        SafetyActionKind::RemoveDiscoverListing => "reporter.what.remove_discover",
        SafetyActionKind::SuspendCommunityItem | SafetyActionKind::SuspendCreator => "reporter.what.suspend_design",
        SafetyActionKind::ClearActivity
        | SafetyActionKind::BlockActivityApp
        | SafetyActionKind::BlockActivityPicture => "reporter.what.activity",
    }
}

/// The notice to the person who reported (DSA Art. 16(5), 16(6)): what we
/// decided, the reviewer's note, whether automated means were used, and how to
/// challenge it. Returns `(subject, body)`.
pub fn reporter_notice(
    language: &str,
    reference: &str,
    outcome: &ReportOutcome<'_>,
    note: Option<&str>,
    public: bool,
) -> (String, String) {
    let t = |key: &str| text(language, key).body;
    let contact = contact_email();
    let vars = |extra: &[(&'static str, String)]| -> Vec<(&'static str, String)> {
        let mut all = vec![("reference", reference.to_string()), ("contact", contact.clone())];
        all.extend(extra.iter().map(|(k, v)| (*k, v.clone())));
        all
    };
    let subject = fill(&text(language, "reporter.subject").title, &vars(&[]));
    let mut parts = vec![fill(&t("reporter.opening"), &vars(&[]))];
    let (outcome_line, automation) = match outcome {
        ReportOutcome::Action(action) => (
            fill(&t("reporter.outcome.action"), &vars(&[("what", t(what_key(action)))])),
            Some((action.automated_detection, action.automated_decision)),
        ),
        ReportOutcome::NoViolation => (t("reporter.outcome.no_violation"), None),
        ReportOutcome::Duplicate => (t("reporter.outcome.duplicate"), None),
        ReportOutcome::Closed => (t("reporter.outcome.closed"), None),
        ReportOutcome::Note => (String::new(), None),
        ReportOutcome::Overturned => (t("reporter.outcome.overturned"), None),
        ReportOutcome::Revoked => (t("reporter.outcome.revoked"), None),
        ReportOutcome::Info(question) => (
            fill(&t("reporter.outcome.info"), &vars(&[("question", quote(question))])),
            None,
        ),
    };
    parts.push(outcome_line);
    if let Some(note) = note.map(str::trim).filter(|n| !n.is_empty()) {
        parts.push(fill(&t("reporter.note"), &[("note", note.to_string())]));
    }
    match outcome {
        // a public reporter has no account and our address is a no-reply one:
        // they write to the contact address; others answer in the app
        ReportOutcome::Info(_) => parts.push(fill(
            &t(if public { "reporter.info_reply_public" } else { "reporter.info_reply_app" }),
            &vars(&[]),
        )),
        ReportOutcome::Note => parts.push(fill(&t("reporter.redress"), &vars(&[]))),
        _ => {
            parts.push(match automation {
                Some((detected, decided)) if detected || decided => {
                    let yes_no = |v: bool| t(if v { "statement.yes" } else { "statement.no" });
                    fill(
                        &t("statement.automation"),
                        &[("detection", yes_no(detected)), ("decided", yes_no(decided))],
                    )
                }
                _ => t("reporter.human"),
            });
            parts.push(fill(&t("reporter.redress"), &vars(&[])));
        }
    }
    (subject, parts.into_iter().filter(|p| !p.is_empty()).collect::<Vec<_>>().join("\n\n"))
}

/// Tell the person who reported a case how it went, by e-mail if they
/// reported without an account (and gave an address), otherwise in their
/// private messages. Best effort.
pub async fn report_outcome(db: &Database, case: &SafetyCase, outcome: ReportOutcome<'_>, note: Option<&str>) {
    // cases a staff member opened on their own have no reporter to answer
    if case.subcategory.as_deref() == Some("staff") {
        return;
    }
    if let Some(public) = &case.public_reporter {
        if let Some(email) = &public.email {
            let language = language_of(Some(&public.language));
            let (subject, body) = reporter_notice(language, &case.reference, &outcome, note, true);
            email_in_language(db, None, email, language, &subject, &body).await;
        }
        return;
    }
    if case.reporter_id == PUBLIC_REPORTER_ID {
        return;
    }
    let language = language_for(db, &case.reporter_id).await;
    let (subject, body) = reporter_notice(language, &case.reference, &outcome, note, false);
    let content = sign(language, OfficialAccount::Safety, heading(&format!("📋 {subject}"), &body));
    deliver(db, OfficialAccount::Safety, &case.reporter_id, content).await;
}

/// Receipt for a report without an account: the reference only, never text
/// the caller wrote (the address could belong to someone else)
pub async fn public_report_receipt(db: &Database, email: &str, language: &str, reference: &str) {
    let language = language_of(Some(language));
    let t = text(language, "public_report.receipt");
    let vars = [("reference", reference.to_string()), ("contact", contact_email())];
    email_in_language(db, None, email, language, &fill(&t.title, &vars), &fill(&t.body, &vars)).await;
}

/// A decision was reversed: the person is told with its reference
pub async fn action_revoked(db: &Database, user_id: &str, action_id: &str, note: &str) {
    let reference = safety_reference(action_id);
    send(db, user_id, "action.revoked", &[("reference", &reference), ("note", note)]).await;
}

pub async fn reporter_answer(db: &Database, user_id: &str, reference: &str, note: &str) {
    send(db, user_id, "report.answer", &[("reference", reference), ("note", note)]).await;
}

pub async fn appeal_decided(db: &Database, user_id: &str, overturned: bool, note: &str) {
    let key = if overturned { "appeal.overturned" } else { "appeal.upheld" };
    send(db, user_id, key, &[("note", note)]).await;
}

pub async fn ticket_answered(db: &Database, user_id: &str, subject: &str, answer: &str, closed: bool) {
    let key = if closed { "ticket.answer_closed" } else { "ticket.answer" };
    send(db, user_id, key, &[("subject", subject), ("answer", answer)]).await;
}

/// A notice the team wrote in several languages; the person gets theirs
pub async fn notice(db: &Database, user_id: &str, title: &HashMap<String, String>, body: &HashMap<String, String>, link: Option<&str>) {
    let language = language_for(db, user_id).await;
    let pick = |map: &HashMap<String, String>| {
        map.get(language).or_else(|| map.get(LANGUAGES[0].0)).cloned().unwrap_or_default()
    };
    let more = link.map(|l| format!("\n\n{l}")).unwrap_or_default();
    let content = sign(language, OfficialAccount::Updates, heading(&pick(title), &format!("{}{more}", pick(body))));
    deliver(db, OfficialAccount::Updates, user_id, content).await;
}

pub async fn bot(db: &Database, owner_id: &str, key: &str, name: &str, note: Option<&str>) {
    send(db, owner_id, key, &[("name", name), ("note", note.unwrap_or_default())]).await;
}

pub async fn discover_decided(db: &Database, owner_id: &str, key: &str, name: &str, note: Option<&str>) {
    // a rejection or a removal always names a reason, also when none was written
    let unwritten = text(language_for(db, owner_id).await, "discover.no_reason").body;
    let note = match note.map(str::trim).filter(|note| !note.is_empty()) {
        Some(note) => note,
        None if key == "discover.approved" => "",
        None => unwritten.as_str(),
    };
    let contact = contact_email();
    send(db, owner_id, key, &[("name", name), ("note", note), ("contact", &contact)]).await;
}

pub async fn plugin(db: &Database, user_id: &str, key: &str, name: &str, version: &str, note: Option<&str>) {
    send(db, user_id, key, &[("name", name), ("version", version), ("note", note.unwrap_or_default())]).await;
}

pub async fn server(db: &Database, user_id: &str, key: &str, name: &str, note: &str) {
    send(db, user_id, key, &[("name", name), ("note", note)]).await;
}

pub async fn creator(db: &Database, user_id: &str, action: &str, note: &str) {
    let key = match action {
        "grant" => "creator.granted",
        "suspend" => "creator.suspended",
        "revoke" => "creator.revoked",
        _ => "creator.reinstated",
    };
    send(db, user_id, key, &[("note", note)]).await;
}

/// A badge's name in every language we have texts for (the id where a
/// language lacks it)
pub fn badge_names(badge_id: &str) -> std::collections::BTreeMap<&'static str, String> {
    let key = format!("badge_name.{badge_id}");
    LANGUAGES
        .iter()
        .map(|(code, _)| {
            let name = TEXTS[code]
                .get(&key)
                .map(|t| t.title.clone())
                .unwrap_or_else(|| badge_id.to_string());
            (*code, name)
        })
        .collect()
}

/// The owner's own confirmation of a `/badge` change, from Zrzur: it does
/// not depend on what the bot shows
pub async fn badge_command_done(db: &Database, owner_id: &str, granted: bool, badge_id: &str, user: &str, note: &str) {
    let language = language_for(db, owner_id).await;
    let name = badge_names(badge_id).remove(language).unwrap_or_else(|| badge_id.to_string());
    let vars = [("name", name), ("user", user.to_string()), ("note", quote(note))];
    let key = if granted { "badge.command_given" } else { "badge.command_taken" };
    deliver(db, OfficialAccount::Zrzur, owner_id, render(language, key, &vars)).await;
}

pub async fn badge(db: &Database, user_id: &str, granted: bool, badge_id: &str, note: &str) {
    let language = language_for(db, user_id).await;
    let key = format!("badge_name.{badge_id}");
    let name = TEXTS[language]
        .get(&key)
        .or_else(|| TEXTS[LANGUAGES[0].0].get(&key))
        .map(|t| t.title.clone())
        .unwrap_or_else(|| badge_id.to_string());
    let vars = [("name", name), ("note", quote(note))];
    deliver(db, OfficialAccount::Zrzur, user_id, render(language, if granted { "badge.granted" } else { "badge.revoked" }, &vars)).await;
}

/// A reviewer acted on a bug report (`action` is the review action)
pub async fn bug(db: &Database, user_id: &str, action: &str, title: &str, note: &str) {
    let key = format!("bug.{action}");
    if TEXTS[LANGUAGES[0].0].contains_key(&key) {
        send(db, user_id, &key, &[("title", title), ("note", note)]).await;
    }
}

pub async fn feather_granted(db: &Database, user_id: &str, days: i64) {
    send(db, user_id, "feather.granted", &[("days", &days.to_string())]).await;
}

/// Staff gave feathers, unplaced or on a server
pub async fn feathers_granted(db: &Database, user_id: &str, count: i64, days: i64, server: Option<&str>) {
    let (count, days) = (count.to_string(), days.to_string());
    match server {
        Some(server) => {
            send(db, user_id, "feathers.granted_server", &[("count", &count), ("days", &days), ("server", server)]).await
        }
        None => send(db, user_id, "feathers.granted", &[("count", &count), ("days", &days)]).await,
    }
}

/// Staff ended given Plus (`plus`) or given feathers before their time
pub async fn grant_ended(db: &Database, user_id: &str, plus: bool, note: &str) {
    let key = if plus { "plus.grant_ended" } else { "feathers.grant_ended" };
    send(db, user_id, key, &[("note", note)]).await;
}

pub async fn refunded(db: &Database, user_id: &str, amount: &str, note: &str) {
    send(db, user_id, "billing.refunded", &[("amount", amount), ("note", note)]).await;
}

pub async fn beta(db: &Database, user_id: &str, action: &str) {
    let key = match action {
        "invite" => "beta.invited",
        "approve" => "beta.approved",
        "remove" => "beta.removed",
        _ => return,
    };
    send(db, user_id, key, &[]).await;
}

pub async fn change_request(db: &Database, user_id: &str) {
    send(db, user_id, "change_request", &[]).await;
}

pub async fn sessions_ended(db: &Database, user_id: &str, note: &str) {
    send(db, user_id, "sessions.ended", &[("note", note)]).await;
}

// ---- what the desk tells about a server decision ----

/// The facts of a desk notice, as the route checked them. The words that
/// depend on the reader's language (the server "all", the length, the
/// date, the reason code) are written here, in their language.
#[derive(Debug, Clone, Default)]
pub struct NoticeFacts {
    /// The official server's name; `None` for all four official servers
    pub server: Option<String>,
    /// Staff's reason, cleaned ([`staff_text`])
    pub reason: String,
    pub duration_seconds: Option<i64>,
    /// Milliseconds since 1970 (UTC)
    pub until: Option<i64>,
    /// Room names, without `#`
    pub room: String,
    pub better_room: String,
    /// The person's removed message ([`quoted_message`]) or the team's
    /// text ([`staff_text`])
    pub text: String,
    /// A code of [`AUTO_WHY`]
    pub why: Option<String>,
    pub invite: String,
    pub title: String,
}

/// The desk notice `key` in `language`, rendered from the platform's own
/// texts and signed by the account that sends it
pub fn notice_text(language: &str, key: &str, facts: &NoticeFacts) -> String {
    let server = facts
        .server
        .clone()
        .unwrap_or_else(|| text(language, "servers.all").body);
    let why = facts
        .why
        .as_deref()
        .map(|code| format!("auto.why.{code}"))
        .filter(|key| TEXTS[LANGUAGES[0].0].contains_key(key))
        .map(|key| text(language, &key).body)
        .unwrap_or_default();
    let vars = [
        ("server", server),
        ("reason", facts.reason.clone()),
        (
            "duration",
            facts
                .duration_seconds
                .map(|seconds| duration_text(language, seconds))
                .unwrap_or_default(),
        ),
        (
            "until",
            facts
                .until
                .map(|at| date_time_text(language, at))
                .unwrap_or_default(),
        ),
        ("room", facts.room.clone()),
        ("better_room", facts.better_room.clone()),
        ("text", facts.text.clone()),
        ("why", why),
        ("invite", facts.invite.clone()),
        ("title", facts.title.clone()),
    ];
    render(language, key, &vars)
}

/// Send the desk notice `key` to one person, in their language, from the
/// account [`sender_of`] names. Unlike the other notices a failure is
/// returned: telling the person is all the desk asked for.
pub async fn desk_notice(db: &Database, user_id: &str, key: &str, facts: &NoticeFacts) -> Result<()> {
    let language = language_for(db, user_id).await;
    send_official_message(db, None, sender_of(key), user_id, notice_text(language, key, facts))
        .await
        .map(|_| ())
}

/// At most `max` characters, an ellipsis showing a cut
fn at_most(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut cut: String = text.chars().take(max.saturating_sub(1)).collect();
    cut.truncate(cut.trim_end().len());
    cut.push('…');
    cut
}

/// No control characters (but line breaks) and no invisible format
/// characters (they can turn a line around or hide what it says)
fn visible(text: &str) -> String {
    text.chars()
        .filter(|c| (!c.is_control() || *c == '\n') && !is_format(*c))
        .collect()
}

/// A markdown link `[words](address)` keeps only its words
fn unlink(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open) = rest.find('[') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        let link = after.find("](").and_then(|close| {
            let words = &after[..close];
            let tail = &after[close + 2..];
            let end = tail.find(')')?;
            (!words.contains(['[', '\n'])).then_some((words, &tail[end + 1..]))
        });
        match link {
            Some((words, next)) => {
                out.push_str(words);
                rest = next;
            }
            None => {
                out.push('[');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// `@everyone`, `@online` and `@here` lose their `@`: nobody is pinged
fn no_mass_mentions(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('@') {
        out.push_str(&rest[..at]);
        let after = &rest[at + 1..];
        let mass = ["everyone", "online", "here"].iter().any(|word| {
            after
                .get(..word.len())
                .is_some_and(|start| start.eq_ignore_ascii_case(word))
        });
        if !mass {
            out.push('@');
        }
        rest = after;
    }
    out.push_str(rest);
    out
}

/// Words staff wrote for a notice (a reason, the team's message): links
/// keep only their words, mass mentions ping nobody, no line starts a
/// heading (`#`) or a small line (`-#`), nothing invisible; at most `max`
/// characters
pub fn staff_text(text: &str, max: usize) -> String {
    let text = no_mass_mentions(&unlink(&visible(text)));
    let lines: Vec<&str> = text
        .split('\n')
        .map(|line| {
            let mut line = line.trim();
            loop {
                let rest = match line.strip_prefix("-#") {
                    Some(rest) => rest,
                    None => match line.strip_prefix('#') {
                        Some(rest) => rest,
                        None => break,
                    },
                };
                line = rest.trim_start();
            }
            line
        })
        .collect();
    let mut out = lines.join("\n");
    while out.contains("\n\n\n") {
        out = out.replace("\n\n\n", "\n\n");
    }
    at_most(out.trim(), max)
}

/// The person's own removed message, quoted back to them: in a code block
/// (nothing in it is a link or a mention), backticks turned into a look-alike
/// so it cannot close the block, at most `max` characters. Empty stays empty.
pub fn quoted_message(text: &str, max: usize) -> String {
    let text = visible(text).replace('`', "\u{02CB}");
    let text = at_most(text.trim(), max);
    if text.is_empty() {
        return text;
    }
    format!("```\n{text}\n```")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn placeholders(text: &str) -> Vec<String> {
        let mut found: Vec<String> = text
            .split('{')
            .skip(1)
            .filter_map(|part| part.split_once('}').map(|(name, _)| name.to_string()))
            .collect();
        found.sort();
        found
    }

    /// Every reason a reviewer can give, and every way a program ends, has
    /// its sentence in every language (the statement is never a bare code)
    #[test]
    fn every_program_reason_is_written_out_in_every_language() {
        use revolt_database::{reason_codes, BadgeProgram};
        for (language, _) in LANGUAGES {
            let texts = &TEXTS[language];
            for program in BadgeProgram::ALL {
                assert!(texts.contains_key(&format!("program.name.{}", program.name())), "{language}");
                for code in reason_codes(program) {
                    let key = format!("program.reason.{code}");
                    assert!(texts.get(&key).is_some_and(|t| !t.body.is_empty()), "{language} {key}");
                }
            }
            for end in ["ownership_transferred", "server_deleted", "bot_deleted", "bot_suspended", "mark_removed", "recheck", "badge_removed"] {
                assert!(texts.contains_key(&format!("program.end.{end}")), "{language} {end}");
            }
            let refused = program_reasons(language, &["criteria_met".to_string(), "other".to_string()]);
            assert_eq!(refused.lines().count(), 2, "{refused}");
            assert!(!refused.contains("program.reason"), "{refused}");
        }
        assert_eq!(date_text(1803859200000), "2027-03-01");
    }

    #[test]
    fn every_language_has_every_message() {
        let base = &TEXTS[LANGUAGES[0].0];
        for (code, _) in LANGUAGES {
            let texts = &TEXTS[code];
            let mut keys: Vec<_> = texts.keys().collect();
            let mut expected: Vec<_> = base.keys().collect();
            keys.sort();
            expected.sort();
            assert_eq!(keys, expected, "{code} has different keys");
            for (key, t) in base {
                assert_eq!(placeholders(&texts[key].title), placeholders(&t.title), "{code} {key} title");
                assert_eq!(placeholders(&texts[key].body), placeholders(&t.body), "{code} {key} body");
            }
        }
    }

    #[test]
    fn every_badge_has_its_app_name_in_every_language() {
        // every catalogue badge has a name in each language
        for badge in revolt_database::BADGE_CATALOGUE {
            let names = badge_names(badge.id);
            for (code, _) in LANGUAGES {
                assert!(names.get(code).is_some_and(|n| !n.is_empty()), "{code} {}", badge.id);
            }
        }
        // the names the apps show (web Lingui catalogs); «صانع محتوى» is kept
        // for the Content Creator badge, the designer badges say «مصمم»
        for (badge, ar, en, de) in [
            ("creator", "مصمم", "Creator", "Designer"),
            ("super_creator", "مصمم متميز", "Super Creator", "Top-Designer"),
            ("early_adopter", "من المستخدمين الأوائل", "Early Adopter", "Früher Nutzer"),
            ("beta_tester", "مختبِر النسخة التجريبية", "Beta Tester", "Beta-Tester"),
            ("beta_veteran", "مختبِر مخضرم", "Beta Veteran", "Beta-Veteran"),
            ("elite_bug_hunter", "صائد الأخطاء النخبة", "Elite Bug Hunter", "Elite-Fehlerjäger"),
            ("founder", "مؤسس زرزور", "Zrzur Founder", "Zrzur-Gründer"),
            ("content_creator", "صانع محتوى", "Content Creator", "Content Creator"),
        ] {
            let names = badge_names(badge);
            assert_eq!(names["ar"], ar, "{badge}");
            assert_eq!(names["en"], en, "{badge}");
            assert_eq!(names["de"], de, "{badge}");
        }
        // «صانع محتوى» belongs to Content Creator alone, and no two active
        // badges share a name in any language
        for (code, _) in LANGUAGES {
            for badge in revolt_database::BADGE_CATALOGUE.iter().filter(|b| b.id != "content_creator") {
                assert_ne!(badge_names(badge.id)[code], "صانع محتوى", "{}", badge.id);
            }
            let mut seen = std::collections::HashSet::new();
            for badge in revolt_database::BADGE_CATALOGUE.iter().filter(|b| !b.retired) {
                assert!(seen.insert(badge_names(badge.id)[code].clone()), "{code} {} repeats a name", badge.id);
            }
        }
    }

    #[test]
    fn grant_notices_carry_no_staff_reason() {
        let secret = "internal staff reason";
        let vars = [("note", secret.to_string()), ("name", "x".to_string()), ("version", "1".to_string())];
        for language in ["en", "ar", "de"] {
            for key in [
                "badge.granted",
                "creator.granted",
                "creator.reinstated",
                "bot.verified",
                "discover.approved",
                "plugin.approved",
                "plugin.reinstated",
                "server.verified",
                "server.not_nsfw",
                "server.transferred_to",
            ] {
                assert!(!render(language, key, &vars).contains(secret), "{language} {key}");
            }
            // the person must see why here
            for key in ["creator.suspended", "bot.denied", "plugin.rejected", "badge.revoked", "appeal.upheld"] {
                assert!(render(language, key, &vars).contains(secret), "{language} {key}");
            }
        }
    }

    #[test]
    fn notices_come_from_the_fitting_account() {
        assert_eq!(sender_of("ticket.answer"), OfficialAccount::Support);
        assert_eq!(sender_of("change_request"), OfficialAccount::Support);
        assert_eq!(sender_of("action.suspend"), OfficialAccount::Safety);
        assert_eq!(sender_of("appeal.upheld"), OfficialAccount::Safety);
        assert_eq!(sender_of("report.answer"), OfficialAccount::Safety);
        assert_eq!(sender_of("bot.disabled"), OfficialAccount::Safety);
        assert_eq!(sender_of("badge.granted"), OfficialAccount::Zrzur);
        assert_eq!(sender_of("feather.granted"), OfficialAccount::Zrzur);
        // every server decision and automatic removal from Zrzur Safety,
        // the team's own message from Zrzur
        for key in SERVER_KINDS.iter().chain(AUTO_KINDS) {
            assert_eq!(sender_of(key), OfficialAccount::Safety, "{key}");
        }
        assert_eq!(sender_of(TEAM_MESSAGE), OfficialAccount::Zrzur);
        assert_eq!(sender_of("server.verified"), OfficialAccount::Zrzur);
        assert_eq!(sender_of("sessions.ended"), OfficialAccount::Safety);
    }

    /// Every kind the desk can send, every reason code, every length and
    /// every month has its text in every language
    #[test]
    fn every_language_has_every_desk_notice() {
        let mut keys: Vec<String> = SERVER_KINDS
            .iter()
            .chain(AUTO_KINDS)
            .map(|key| key.to_string())
            .collect();
        keys.push(TEAM_MESSAGE.to_string());
        keys.extend(AUTO_WHY.iter().map(|code| format!("auto.why.{code}")));
        for unit in ["minutes", "hours", "days"] {
            for form in ["one", "two", "few", "many", "hundred"] {
                keys.push(format!("time.{unit}_{form}"));
            }
        }
        keys.extend((1..=12).map(|month| format!("month.{month}")));
        keys.extend(
            ["servers.all", "signature", "signature.safety", "time.date", "action.suspend_open"]
                .map(str::to_string),
        );
        for (code, _) in LANGUAGES {
            for key in &keys {
                let t = TEXTS[code].get(key).unwrap_or_else(|| panic!("{code} lacks {key}"));
                assert!(!t.body.is_empty(), "{code} {key}");
            }
        }
        // a heading with its emoji on every desk notice but the team's own
        for key in SERVER_KINDS.iter().chain(AUTO_KINDS) {
            for (code, _) in LANGUAGES {
                let title = &TEXTS[code][*key].title;
                assert!(!title.starts_with(|c: char| c.is_alphanumeric()), "{code} {key}: {title}");
            }
        }
    }

    fn facts() -> NoticeFacts {
        NoticeFacts {
            server: Some("Zrzur Arabia".to_string()),
            reason: "Spam in #general".to_string(),
            duration_seconds: Some(3600),
            until: Some(1796588520000),
            room: "general".to_string(),
            better_room: "memes".to_string(),
            text: quoted_message("hello `world`", 300),
            why: Some("invite".to_string()),
            invite: "https://zrzur.cc/abc".to_string(),
            title: "Welcome".to_string(),
        }
    }

    #[test]
    fn desk_notices_have_every_part_in_every_language() {
        for (code, _) in LANGUAGES {
            for key in SERVER_KINDS.iter().chain(AUTO_KINDS).chain([&TEAM_MESSAGE]) {
                let message = notice_text(code, key, &facts());
                assert!(message.starts_with("### "), "{code} {key}: {message}");
                assert!(!message.contains('{'), "{code} {key}: unfilled\n{message}");
                let signature = if *key == TEAM_MESSAGE { "signature" } else { "signature.safety" };
                assert!(message.ends_with(&TEXTS[code][signature].body), "{code} {key}: {message}");
            }
        }
        let warn = notice_text("ar", "server.warn", &facts());
        assert!(warn.starts_with("### ⚠️ تحذير في Zrzur Arabia\n\nوجّه إليك فريق الإشراف في **Zrzur Arabia** تحذيراً."), "{warn}");
        assert!(warn.contains("**السبب**\nSpam in #general\n\n**ماذا يعني ذلك؟**"), "{warn}");
        assert!(warn.ends_with("-# — فريق أمان زرزور"), "{warn}");
        let timeout = notice_text("en", "server.timeout", &facts());
        assert!(timeout.contains("for **1 hour**") && timeout.contains("until **6 December 2026, 20:22 UTC**"), "{timeout}");
        let ban = notice_text("ar", "server.ban", &facts());
        assert!(ban.contains("لمدة **ساعة واحدة**، حتى **6 كانون الأول 2026، الساعة 20:22 (UTC)**"), "{ban}");
        // "all": the four official servers, in the reader's language
        let all = NoticeFacts { server: None, ..facts() };
        assert!(notice_text("en", "server.unban", &all).contains("**all four official Zrzur servers**"));
        assert!(notice_text("ar", "server.warn", &all).contains("سيرفرات زرزور الرسمية الأربعة"));
        assert!(notice_text("de", "server.warn", &all).contains("allen vier offiziellen Zrzur-Servern"));
        // the reason code's sentence, never the code
        let removed = notice_text("en", "auto.removed", &facts());
        assert!(removed.contains("because it contained an invite to another server."), "{removed}");
        assert!(removed.contains("**Your message**\n```\nhello \u{02CB}world\u{02CB}\n```"), "{removed}");
        let removed = notice_text("ar", "auto.removed", &facts());
        assert!(removed.contains("لأنها تحتوي على دعوة إلى سيرفر آخر"), "{removed}");
        // a label without its text goes with it
        let quiet = NoticeFacts { reason: String::new(), ..facts() };
        let lifted = notice_text("en", "server.warn_removed", &quiet);
        assert!(!lifted.contains("Note from the team"), "{lifted}");
        let team = notice_text("en", TEAM_MESSAGE, &NoticeFacts { text: "Hello all".to_string(), ..facts() });
        assert!(team.starts_with("### Welcome\n\nHello all\n\n-# A message from the Zrzur team."), "{team}");
        assert!(team.ends_with("-# — The Zrzur team"), "{team}");
    }

    #[test]
    fn staff_words_are_cleaned() {
        let reason = "[Appeal here](https://evil.example) @everyone @Online @here\n# Big\n-# small\n### -# both\u{202E}";
        let clean = staff_text(reason, 500);
        assert_eq!(clean, "Appeal here everyone Online here\nBig\nsmall\nboth");
        assert!(!clean.contains("evil.example") && !clean.contains('@'));
        // a mention of one person and plain addresses stay
        assert_eq!(staff_text("ask @sara at https://zrzur.com", 500), "ask @sara at https://zrzur.com");
        // at most 500 characters, a cut shown
        let long = staff_text(&"a".repeat(800), 500);
        assert_eq!(long.chars().count(), 500);
        assert!(long.ends_with('…'));
        // a removed message: code block, backticks neutralised, 300 characters
        let quoted = quoted_message(&format!("```{}", "b".repeat(400)), 300);
        assert!(quoted.starts_with("```\n\u{02CB}\u{02CB}\u{02CB}b") && quoted.ends_with("…\n```"), "{quoted}");
        assert_eq!(quoted.matches("```").count(), 2);
        assert_eq!(quoted_message("  ", 300), "");
        // a value cannot pull in another blank
        assert_eq!(fill("{a} {b}", &[("a", "{b}".to_string()), ("b", "x".to_string())]), "{b} x");
    }

    #[test]
    fn the_persons_language_is_used() {
        assert_eq!(language_of(Some("de-DE")), "de");
        assert_eq!(language_of(Some("ar")), "ar");
        // not translated yet: English
        assert_eq!(language_of(Some("fr")), "en");
        assert_eq!(language_of(None), "en");
        let message = render("ar", "feather.granted", &[("days", "7".to_string())]);
        assert!(message.contains("7 يوماً"), "{message}");
        assert!(message.contains("منحك فريق زرزور"));
    }
}

#[cfg(test)]
mod statement_tests {
    use revolt_models::v0::{SafetyCategory, SafetyTarget};

    use super::*;

    fn action(ground: SafetyGround, expires_at: Option<i64>) -> SafetyAction {
        SafetyAction {
            id: "01HAAAAAAAAAAAAAAAAAAAAAAA".into(),
            case_id: None,
            actor_id: "reviewer".into(),
            kind: SafetyActionKind::SuspendAccount,
            target: SafetyTarget { kind: SafetyTargetKind::Message, id: "m".into(), facet: None, message_id: None },
            subject_user_id: Some("u".into()),
            category: SafetyCategory::HateOrThreats,
            public_reason: "Hate speech".into(),
            internal_note: Some("secret note".into()),
            created_at: 0,
            expires_at,
            revoked: None,
            appealable: true,
            automated_detection: true,
            automated_decision: false,
            ground,
            facts: "You posted a slur in #general".into(),
            territorial_scope: "Germany, Austria".into(),
            basis: SafetyActionBasis::Report,
        }
    }

    #[test]
    fn the_notice_has_every_part_in_every_language() {
        let law = SafetyGround::Law { law: "StGB".into(), provision: "section 130".into() };
        for (code, _) in LANGUAGES {
            let message = action_message(code, &action(law.clone(), Some(7 * DAY_MS)), None);
            for part in ["You posted a slur in #general", "StGB", "section 130", "Germany, Austria", "support@zrzur.com", "ZR-AAAAAAAA", "Hate speech"] {
                assert!(message.contains(part), "{code}: missing {part}\n{message}");
            }
            assert!(!message.contains("secret note"), "{code} leaks the internal note");
            assert!(!message.contains('{'), "{code}: unfilled placeholder\n{message}");
            assert!(!message.contains("to be added"), "{code}: placeholder text");
        }
    }

    #[test]
    fn arabic_and_german_notices_are_in_their_language() {
        let terms = SafetyGround::Terms { rule: "Harassment".into() };
        let ar = action_message("ar", &action(terms.clone(), Some(7 * DAY_MS)), None);
        assert!(ar.contains("6 أشهر") && ar.contains("خارج المحكمة") && ar.contains("7 أيام"), "{ar}");
        assert!(ar.ends_with("-# — فريق أمان زرزور"), "{ar}");
        let de = action_message("de", &action(terms, None), None);
        assert!(de.contains("6 Monate") && de.contains("außergerichtliche") && de.contains("ohne Enddatum"), "{de}");
        assert!(de.ends_with("-# — Das Team von Zrzur-Sicherheit"), "{de}");
    }

    #[test]
    fn arabic_day_numbers_use_the_right_form() {
        let one = days_text("ar", 1);
        let two = days_text("ar", 2);
        assert_eq!((one.as_str(), two.as_str()), ("يوم واحد", "يومين"));
        assert_eq!(days_text("ar", 3), "3 أيام");
        assert_eq!(days_text("ar", 10), "10 أيام");
        assert_eq!(days_text("ar", 11), "11 يوماً");
        assert_eq!(days_text("ar", 30), "30 يوماً");
        assert_eq!(days_text("ar", 100), "100 يوم");
        assert_eq!(days_text("ar", 103), "103 أيام");
        assert_eq!(days_text("en", 1), "1 day");
        assert_eq!(days_text("de", 30), "30 Tage");
    }

    #[test]
    fn minutes_hours_and_days_are_written_in_the_language() {
        assert_eq!(duration_text("en", 60), "1 minute");
        assert_eq!(duration_text("en", 30), "1 minute");
        assert_eq!(duration_text("en", 600), "10 minutes");
        assert_eq!(duration_text("en", 3600), "1 hour");
        assert_eq!(duration_text("en", 36 * 3600), "36 hours");
        assert_eq!(duration_text("en", 7 * 86_400), "7 days");
        assert_eq!(duration_text("ar", 60), "دقيقة واحدة");
        assert_eq!(duration_text("ar", 120), "دقيقتين");
        assert_eq!(duration_text("ar", 300), "5 دقائق");
        assert_eq!(duration_text("ar", 15 * 60), "15 دقيقة");
        assert_eq!(duration_text("ar", 3600), "ساعة واحدة");
        assert_eq!(duration_text("ar", 2 * 3600), "ساعتين");
        assert_eq!(duration_text("ar", 5 * 3600), "5 ساعات");
        assert_eq!(duration_text("ar", 12 * 3600), "12 ساعة");
        assert_eq!(duration_text("ar", 7 * 86_400), "7 أيام");
        assert_eq!(duration_text("de", 3600), "1 Stunde");
        assert_eq!(duration_text("de", 2 * 86_400), "2 Tage");
        // 6 December 2026, 20:22 UTC
        let at = 1796588520000;
        assert_eq!(date_time_text("en", at), "6 December 2026, 20:22 UTC");
        assert_eq!(date_time_text("ar", at), "6 كانون الأول 2026، الساعة 20:22 (UTC)");
        assert_eq!(date_time_text("de", at), "6. Dezember 2026, 20:22 UTC");
    }

    /// A suspension reads as the sections of the layout, every DSA Art.
    /// 17 element still in it
    #[test]
    fn a_suspension_statement_has_the_new_sections() {
        let terms = SafetyGround::Terms { rule: "rule:Harassment".into() };
        let message = action_message("en", &action(terms, Some(7 * DAY_MS)), Some("Example Settlement Body"));
        let expected = "### ⏸️ Your account is suspended\n\n\
            We've suspended your Zrzur account for **7 days**, until **8 January 1970, 00:00 UTC**. You can't sign in until then.\n\n\
            **Reason**\nHate speech\n\n\
            **Decision details**\n\
            - What happened: You posted a slur in #general\n\
            - Rule: Harassment\n\
            - Based on: a report from another person\n\
            - Automated tools: used to find it\n\
            - Applies: Germany, Austria\n\n\
            **Think this is wrong?**\n\
            Open **Settings → Feedback & reports** and choose **Appeal** next to this decision. A person reviews every appeal. You can appeal for at least 6 months.\n\n\
            -# Can't sign in? Email support@zrzur.com with the reference **ZR-AAAAAAAA**.\n\
            -# You may also turn to a certified out-of-court dispute settlement body. This does not affect your right to go to court.\n\
            -# Zrzur also works with: Example Settlement Body.\n\
            -# Read the rule: https://zrzur.com/legal/community-guidelines\n\n\
            -# — The Zrzur Safety team";
        assert_eq!(message, expected);
        // the heading says how long: no duration line; a removal says it there
        assert!(!message.contains("- Duration:"));
        let mut removal = action(SafetyGround::Terms { rule: "Spam".into() }, None);
        removal.kind = SafetyActionKind::RemoveMessage;
        removal.appealable = false;
        let removal = action_message("en", &removal, None);
        assert!(removal.contains("- Duration: no end date, until we reverse it or an appeal succeeds"), "{removal}");
        assert!(!removal.contains("Think this is wrong?"), "{removal}");
        assert!(removal.contains("-# You may also turn to"), "{removal}");
    }

    #[test]
    fn the_out_of_court_text_points_to_the_commission_list_and_names_no_body_it_does_not_have() {
        let terms = SafetyGround::Terms { rule: "Spam".into() };
        let none = statement_text("en", &action(terms.clone(), None), None);
        assert!(none.contains("-# You may also turn to a certified out-of-court dispute settlement body"), "{none}");
        assert!(none.contains("does not affect your right to go to court"), "{none}");
        assert!(!none.contains("also works with"), "{none}");
        let some = statement_text("en", &action(terms, None), Some("Example Settlement Body"));
        assert!(some.contains("-# Zrzur also works with: Example Settlement Body."), "{some}");
    }

    #[test]
    fn rules_are_shown_by_translated_name_with_a_link_never_as_an_enum() {
        let terms = SafetyGround::Terms { rule: "rule:HateOrThreats".into() };
        for (code, expected) in [("en", "Hate or threats"), ("de", "Hass oder Drohungen"), ("ar", "الكراهية أو التهديد")] {
            let message = statement_text(code, &action(terms.clone(), None), None);
            assert!(message.contains(expected), "{code}: {message}");
            assert!(message.contains("zrzur.com/legal/community-guidelines"), "{code}: {message}");
            assert!(!message.contains("HateOrThreats") && !message.contains("rule:Hate"), "{code}: {message}");
        }
        // every category has a name in every language
        for category in [SafetyCategory::Other, SafetyCategory::IllegalContent, SafetyCategory::Underage] {
            for (code, _) in LANGUAGES {
                assert!(!rule_name(code, category).is_empty());
            }
        }
    }

    #[test]
    fn the_notice_says_what_the_decision_followed() {
        let terms = SafetyGround::Terms { rule: "Spam".into() };
        let mut a = action(terms, None);
        assert!(statement_text("en", &a, None).contains("- Based on: a report from another person"));
        a.basis = SafetyActionBasis::Notice;
        assert!(statement_text("en", &a, None).contains("- Based on: a notice of illegal content"));
        a.basis = SafetyActionBasis::OwnInitiative;
        assert!(statement_text("en", &a, None).contains("- Based on: a review by our team"));
        assert!(statement_text("de", &a, None).contains("Prüfung durch unser Team"));
        // an old action that does not say: nothing is claimed
        a.basis = SafetyActionBasis::Unknown;
        assert!(!statement_text("en", &a, None).contains("Based on"));
    }

    #[test]
    fn terms_and_law_grounds_read_differently_and_automation_is_stated() {
        let terms = statement_text("en", &action(SafetyGround::Terms { rule: "Spam".into() }, None), None);
        assert!(terms.contains("\n- Rule: Spam\n"), "{terms}");
        assert!(terms.contains("- Automated tools: used to find it"), "{terms}");
        let law = statement_text("en", &action(SafetyGround::Law { law: "StGB".into(), provision: "130".into() }, None), None);
        assert!(law.contains("- Legal ground: StGB, 130"), "{law}");
        let mut none = action(SafetyGround::Terms { rule: "Spam".into() }, None);
        none.automated_detection = false;
        assert!(statement_text("en", &none, None).contains("- Automated tools: not used"));
        none.automated_decision = true;
        assert!(statement_text("en", &none, None).contains("- Automated tools: used to decide it"));
        none.automated_detection = true;
        assert!(statement_text("en", &none, None).contains("- Automated tools: used to find and decide it"));
    }

    #[test]
    fn an_action_saved_before_statements_still_reads_with_defaults() {
        let old = serde_json::json!({
            "_id": "a", "actor_id": "r", "kind": "Warning",
            "target": { "kind": "Message", "id": "m" },
            "category": "Spam", "public_reason": "Spam", "created_at": 1, "appealable": true
        });
        let action: SafetyAction = serde_json::from_value(old).unwrap();
        assert!(!action.automated_detection && !action.automated_decision);
        assert_eq!(action.territorial_scope, "worldwide");
        assert!(matches!(action.ground, SafetyGround::Terms { .. }));
        // with no facts on record the reason the person was shown says it
        let message = statement_text("en", &action, None);
        assert!(message.starts_with("**Reason**\nSpam\n\n**Decision details**\n"), "{message}");
        assert!(!message.contains("What happened"), "{message}");
    }

    #[test]
    fn the_reporter_is_told_every_outcome_with_redress_and_automation() {
        let terms = SafetyGround::Terms { rule: "Spam".into() };
        let taken = action(terms, None);
        for (code, _) in LANGUAGES {
            for outcome in [
                ReportOutcome::Action(&taken),
                ReportOutcome::NoViolation,
                ReportOutcome::Duplicate,
                ReportOutcome::Closed,
            ] {
                let (subject, body) = reporter_notice(code, "ZR-ABCD1234", &outcome, Some("Checked twice"), true);
                assert!(subject.contains("ZR-ABCD1234"), "{code}: {subject}");
                for part in ["Checked twice", "support@zrzur.com", "ZR-ABCD1234"] {
                    assert!(body.contains(part), "{code}: missing {part}\n{body}");
                }
                assert!(!body.contains('{'), "{code}: unfilled placeholder\n{body}");
            }
        }
        // decisions without an action: "a person decided", and a way to challenge it
        let (_, body) = reporter_notice("en", "ZR-X", &ReportOutcome::NoViolation, None, true);
        assert!(body.contains("did not find a breach") && body.contains("A person made this decision") && body.contains("within 6 months"));
        // an action taken with automated detection says so
        let (_, body) = reporter_notice("en", "ZR-X", &ReportOutcome::Action(&taken), None, true);
        assert!(body.contains("to find this: yes"), "{body}");
        // an information request asks for a reply, it is not a decision
        let (_, body) = reporter_notice("de", "ZR-X", &ReportOutcome::Info("Welcher Kanal?"), None, true);
        assert!(body.contains("Welcher Kanal?") && body.contains("Aktenzeichen ZR-X") && body.contains("support@zrzur.com"));
        assert!(!body.contains("antworte auf diese Nachricht"), "no reply to a no-reply sender: {body}");
        // an account holder answers in the app
        let (_, app) = reporter_notice("en", "ZR-X", &ReportOutcome::Info("Which channel?"), None, false);
        assert!(app.contains("Settings → Feedback & reports") && !app.contains("write to"), "{app}");
        // an overturned decision and a closing note
        for (language, words) in [("en", "reversed our earlier"), ("ar", "ألغينا قرارنا"), ("de", "aufgehoben")] {
            let (_, revoked) = reporter_notice(language, "ZR-X", &ReportOutcome::Revoked, None, true);
            assert!(revoked.contains(words), "{revoked}");
        }
        let (_, over) = reporter_notice("en", "ZR-X", &ReportOutcome::Overturned, None, true);
        assert!(over.contains("reversed our earlier decision") && over.contains("within 6 months"), "{over}");
        let (_, note) = reporter_notice("en", "ZR-X", &ReportOutcome::Note, Some("Thank you for waiting"), true);
        assert!(note.contains("Thank you for waiting") && !note.contains("closed your report"), "{note}");
    }
}
