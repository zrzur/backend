//! Account recovery by the support team, after the person proved who they
//! are: remove two-step sign-in, set the sign-in address, list and end
//! single sessions.
//!
//! - an Owner, or `platform.users.recover`, with a fresh step-up for each
//!   change; reading the sessions also with `platform.users.pii.read`
//! - every change carries a reason and an identity note (how the person
//!   proved who they are), both kept in the audit record, which is written
//!   first
//! - an Owner's or the founder's account only by that person; a staff
//!   account with permissions the caller lacks only by an Owner
//! - each change ends every session of the account and tells the person by
//!   e-mail

use revolt_config::config;
use revolt_database::{
    Account, AuditOutcome, Database, EmailVerification, MultiFactorAuthentication, StaffPermission,
    record_platform_audit,
    util::email::{normalise_email, validate_email},
    util::mail::{self, Mail},
};
use revolt_result::{Result, create_error};
use rocket::{State, serde::json::Json};
use serde::{Deserialize, Serialize};

use super::form::{may, Form};
use super::audited::audited;
use super::guard::OWNER_ONLY;
use super::{StaffContext, reason};

const REASON_MIN: usize = 5;
const REASON_MAX: usize = 500;
const NOTE_MIN: usize = 10;
const NOTE_MAX: usize = 1000;

fn length(field: &str, text: &str, min: usize, max: usize) -> Result<String> {
    let text = text.trim();
    let count = text.chars().count();
    if count < min || count > max {
        return Err(revolt_result::failed_validation(vec![
            revolt_result::ValidationProblem::length(field, min, max),
        ]));
    }
    Ok(text.to_string())
}

fn invalid(error: &str) -> revolt_result::Error {
    create_error!(FailedValidation {
        error: error.to_string()
    })
}

/// An Owner, or `platform.users.recover`; for a change also a fresh
/// step-up. A refusal is recorded.
pub(super) async fn require_recover(db: &Database, staff: &StaffContext, step_up: bool) -> Result<()> {
    if !staff.is_owner().await && !staff.has(StaffPermission::UsersRecover) {
        let mut record = staff.record("staff.access.denied", Some(StaffPermission::UsersRecover));
        record.summary = Some(staff.path.clone());
        record_platform_audit(db, record, AuditOutcome::Denied).await?;
        return Err(create_error!(MissingPlatformPermission {
            permission: StaffPermission::UsersRecover.name().to_string()
        }));
    }
    if step_up && !staff.stepped_up() {
        let mut record = staff.record("staff.step_up.missing", Some(StaffPermission::UsersRecover));
        record.summary = Some(staff.path.clone());
        record_platform_audit(db, record, AuditOutcome::Denied).await?;
        return Err(create_error!(NotElevated));
    }
    Ok(())
}

/// An Owner's or the founder's account, and the account of any staff member
/// whose permissions go beyond the caller's own, unless the caller is that
/// person (an Owner may recover any other staff account): refused and
/// recorded under `action`
pub(super) async fn protect_owner(db: &Database, staff: &StaffContext, id: &str, action: &str) -> Result<()> {
    if let Some(why) = recovery_refusal(db, &staff.user.id, id, staff.now).await? {
        let mut record = staff.record(action, Some(StaffPermission::UsersRecover));
        record.target_kind = Some("user".to_string());
        record.target_id = Some(id.to_string());
        record.summary = Some(why.to_string());
        record_platform_audit(db, record, AuditOutcome::Denied).await?;
        return Err(create_error!(NotPrivileged));
    }
    Ok(())
}

/// Why the staff member `by` may not change who controls the account `id`
/// (see [`protect_owner`]); `None`: they may
pub(crate) async fn recovery_refusal(
    db: &Database,
    by: &str,
    id: &str,
    now: i64,
) -> Result<Option<&'static str>> {
    if id == by {
        return Ok(None);
    }
    let config = config().await;
    let founder = config.api.users.founder();
    let grant = db.fetch_staff_grant(id).await?;
    if founder == Some(id) || grant.as_ref().is_some_and(|grant| grant.is_owner(now)) {
        return Ok(Some("an owner's account"));
    }
    // a recovery changes who controls the account, so nobody may recover an
    // account that can do more than they can themselves
    let held = grant.map(|grant| grant.effective(now)).unwrap_or_default();
    if held.is_empty() || founder == Some(by) {
        return Ok(None);
    }
    let beyond = db
        .fetch_staff_grant(by)
        .await?
        .is_none_or(|by| !by.is_owner(now) && !held.is_subset(&by.effective(now)));
    Ok(beyond.then_some("a staff account with more access than the caller"))
}

/// The account of a person (no bot)
async fn person(db: &Database, id: &str) -> Result<Account> {
    let user = db.fetch_user(id).await?;
    if user.bot.is_some() {
        return Err(create_error!(IsBot));
    }
    db.fetch_account(&user.id).await
}

/// What every change sends: a reason and how the person proved who they are
#[derive(Deserialize)]
pub struct DataRecovery {
    pub reason: String,
    pub identity_note: String,
}

#[derive(Deserialize)]
pub struct DataSetEmail {
    pub reason: String,
    pub identity_note: String,
    pub email: String,
}

/// A mail from Zrzur support in the person's language (`title` and `body`
/// in English, German and Arabic), best effort: the change is made already
async fn tell(
    db: &Database,
    user_id: &str,
    address: &str,
    title: [&str; 3],
    body: [&str; 3],
) {
    fn pick<'a>(language: &str, texts: [&'a str; 3]) -> &'a str {
        match language {
            "de" => texts[1],
            "ar" => texts[2],
            _ => texts[0],
        }
    }
    let language = mail::account::person(db, user_id).await.language;
    let mail = Mail::new("message", language)
        .var("subject", pick(language, title))
        .paragraph(pick(language, body))
        .log_as(db, Some(user_id), "account_change");
    mail::send(address.to_string(), mail).await;
}

#[derive(Serialize)]
pub struct RecoveryDone {
    pub user_id: String,
    /// Sessions that were ended
    pub sessions_ended: usize,
}

/// # Remove two-step sign-in (support)
///
/// Turns off the authenticator app and the recovery codes and ends every
/// session. Refused when the account has none.
#[post("/users/<id>/remove-2fa", data = "<data>")]
pub async fn remove_2fa(
    db: &State<Database>,
    staff: StaffContext,
    id: &str,
    data: Form<DataRecovery, may::Recover>,
) -> Result<Json<RecoveryDone>> {
    require_recover(db, &staff, true).await?;
    let why = length("reason", &data.reason, REASON_MIN, REASON_MAX)?;
    let note = length("identity_note", &data.identity_note, NOTE_MIN, NOTE_MAX)?;
    let mut account = person(db, id).await?;
    protect_owner(db, &staff, &account.id, "staff.user.remove_2fa").await?;
    if !account.mfa.is_active() && !account.mfa.has_recovery() {
        return Err(invalid("nothing would change: this account has no two-step sign-in"));
    }
    let sessions = db.fetch_sessions(&account.id).await.map(|s| s.len()).unwrap_or(0);
    let mut record = staff.record("staff.user.remove_2fa", Some(StaffPermission::UsersRecover));
    record.target_kind = Some("user".to_string());
    record.target_id = Some(account.id.clone());
    record.reason = Some(why);
    record.summary = Some(format!("{sessions} sessions ended; identity: {note}"));
    audited(db, record, async {
        account.mfa = MultiFactorAuthentication::default();
        account.save(db).await?;
        account.delete_all_sessions(db, None).await?;
        db.revoke_staff_sessions_for_user(&account.id, staff.now).await?;
        Ok(())
    })
    .await?;
    tell(
        db,
        &account.id,
        &account.email,
        [
            "Two-step sign-in was removed",
            "Die Zwei-Schritt-Anmeldung wurde entfernt",
            "تمت إزالة تسجيل الدخول بخطوتين",
        ],
        [
            "Two-step sign-in was removed from your account by Zrzur support, and every device was signed out. If you did not ask for this, contact support@zrzur.com at once.",
            "Der Zrzur-Support hat die Zwei-Schritt-Anmeldung deines Kontos entfernt und alle Geräte abgemeldet. Wenn du das nicht angefragt hast, schreib sofort an support@zrzur.com.",
            "أزال دعم Zrzur تسجيل الدخول بخطوتين من حسابك، وتم تسجيل الخروج من كل الأجهزة. إن لم تطلب ذلك فراسل support@zrzur.com فوراً.",
        ],
    )
    .await;
    Ok(Json(RecoveryDone {
        user_id: account.id,
        sessions_ended: sessions,
    }))
}

/// # Set the sign-in address (support)
///
/// The address is checked and must be free; it counts as verified at
/// once. Every session ends; both addresses get a mail.
#[post("/users/<id>/set-email", data = "<data>")]
pub async fn set_email(
    db: &State<Database>,
    staff: StaffContext,
    id: &str,
    data: Form<DataSetEmail, may::Recover>,
) -> Result<Json<RecoveryDone>> {
    require_recover(db, &staff, true).await?;
    let why = length("reason", &data.reason, REASON_MIN, REASON_MAX)?;
    let note = length("identity_note", &data.identity_note, NOTE_MIN, NOTE_MAX)?;
    let email = data.email.trim().to_string();
    if email.len() > 254 {
        return Err(invalid("the address is too long"));
    }
    validate_email(&email)?;
    let normalised = normalise_email(email.clone());
    let mut account = person(db, id).await?;
    protect_owner(db, &staff, &account.id, "staff.user.set_email").await?;
    if account.email == email && matches!(account.verification, EmailVerification::Verified) {
        return Err(invalid("nothing would change: this is the address already"));
    }
    if db
        .fetch_account_by_normalised_email(&normalised)
        .await?
        .is_some_and(|other| other.id != account.id)
    {
        return Err(invalid("another account has this address"));
    }
    let old = account.email.clone();
    let sessions = db.fetch_sessions(&account.id).await.map(|s| s.len()).unwrap_or(0);
    let mut record = staff.record("staff.user.set_email", Some(StaffPermission::UsersRecover));
    record.target_kind = Some("user".to_string());
    record.target_id = Some(account.id.clone());
    record.reason = Some(why);
    // the addresses are personal data: the log says what happened only
    record.summary = Some(format!("address replaced, {sessions} sessions ended; identity: {note}"));
    audited(db, record, async {
        account.email = email.clone();
        account.email_normalised = normalised.clone();
        account.verification = EmailVerification::Verified;
        account.save(db).await?;
        account.delete_all_sessions(db, None).await?;
        db.revoke_staff_sessions_for_user(&account.id, staff.now).await?;
        Ok(())
    })
    .await?;
    tell(
        db,
        &account.id,
        &old,
        [
            "Your sign-in address was changed",
            "Deine Anmeldeadresse wurde geändert",
            "تم تغيير عنوان تسجيل الدخول",
        ],
        [
            "Zrzur support changed the e-mail address you sign in with, and every device was signed out. If you did not ask for this, contact support@zrzur.com at once.",
            "Der Zrzur-Support hat die E-Mail-Adresse geändert, mit der du dich anmeldest, und alle Geräte abgemeldet. Wenn du das nicht angefragt hast, schreib sofort an support@zrzur.com.",
            "غيّر دعم Zrzur عنوان البريد الذي تسجّل به الدخول، وتم تسجيل الخروج من كل الأجهزة. إن لم تطلب ذلك فراسل support@zrzur.com فوراً.",
        ],
    )
    .await;
    tell(
        db,
        &account.id,
        &email,
        [
            "This is now your sign-in address",
            "Das ist jetzt deine Anmeldeadresse",
            "هذا هو عنوان تسجيل الدخول الآن",
        ],
        [
            "Zrzur support set this address as the one you sign in to Zrzur with.",
            "Der Zrzur-Support hat diese Adresse als deine Anmeldeadresse bei Zrzur eingetragen.",
            "عيّن دعم Zrzur هذا العنوان ليكون عنوان تسجيل دخولك إلى Zrzur.",
        ],
    )
    .await;
    Ok(Json(RecoveryDone {
        user_id: account.id,
        sessions_ended: sessions,
    }))
}

/// One session of an account, as support sees it: never its token
#[derive(Serialize)]
pub struct AccountSession {
    pub id: String,
    /// The device's name
    pub name: String,
    /// Milliseconds; to within about an hour
    pub last_seen: Option<i64>,
    /// Milliseconds, from the id
    pub created_at: Option<i64>,
}

/// # An account's sessions (support)
///
/// Needs `platform.users.pii.read` or `platform.users.recover` (or an
/// Owner). The look is recorded.
#[get("/users/<id>/sessions")]
pub async fn sessions(
    db: &State<Database>,
    staff: StaffContext,
    id: &str,
) -> Result<Json<Vec<AccountSession>>> {
    if !staff.has(StaffPermission::UsersPiiRead) {
        require_recover(db, &staff, false).await?;
    }
    let user = db.fetch_user(id).await?;
    if user.bot.is_some() {
        return Err(create_error!(IsBot));
    }
    let mut list: Vec<AccountSession> = db
        .fetch_sessions(&user.id)
        .await?
        .into_iter()
        .map(|s| AccountSession {
            created_at: ulid::Ulid::from_string(&s.id)
                .ok()
                .map(|u| u.timestamp_ms() as i64),
            last_seen: Some(
                s.last_seen
                    .duration_since(revolt_database::iso8601_timestamp::Timestamp::UNIX_EPOCH)
                    .whole_milliseconds() as i64,
            ),
            name: s.name,
            id: s.id,
        })
        .collect();
    list.sort_by(|a, b| b.last_seen.cmp(&a.last_seen));
    let mut record = staff.record("staff.user.view_sessions", None);
    record.target_kind = Some("user".to_string());
    record.target_id = Some(user.id.clone());
    record_platform_audit(db, record, AuditOutcome::Success).await?;
    Ok(Json(list))
}

/// # End one session (support)
///
/// An Owner, `platform.users.recover` or `platform.users.sessions.revoke`,
/// with a fresh step-up. An Owner's sessions are ended by an Owner only.
#[post("/users/<id>/sessions/<session_id>/revoke", data = "<data>")]
pub async fn revoke_session(
    db: &State<Database>,
    staff: StaffContext,
    id: &str,
    session_id: &str,
    data: Form<super::DataReason, may::SignOutOrRecover>,
) -> Result<()> {
    if staff.has(StaffPermission::UsersSessionsRevoke) {
        staff.require_step_up(db, StaffPermission::UsersSessionsRevoke).await?;
    } else {
        require_recover(db, &staff, true).await?;
    }
    let why = reason(&data.reason)?;
    let user = db.fetch_user(id).await?;
    if user.bot.is_some() {
        return Err(create_error!(IsBot));
    }
    let target_is_owner = db
        .fetch_staff_grant(&user.id)
        .await?
        .is_some_and(|g| g.is_owner(staff.now));
    if target_is_owner && user.id != staff.user.id && !staff.is_owner().await {
        let mut record = staff.record("staff.user.revoke_session", None);
        record.target_kind = Some("user".to_string());
        record.target_id = Some(user.id.clone());
        record.summary = Some(format!("{OWNER_ONLY}: an owner's session"));
        record_platform_audit(db, record, AuditOutcome::Denied).await?;
        return Err(create_error!(NotPrivileged));
    }
    let session = db.fetch_session(session_id).await?;
    if session.user_id != user.id {
        return Err(create_error!(NotFound));
    }
    let mut record = staff.record("staff.user.revoke_session", None);
    record.target_kind = Some("user".to_string());
    record.target_id = Some(user.id.clone());
    record.reason = Some(why);
    record.summary = Some(format!("session {}", session.id));
    audited(db, record, session.delete(db)).await?;
    Ok(())
}
