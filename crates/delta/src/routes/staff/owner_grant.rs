//! The owners give a program badge directly, with two people.
//!
//! A plain `badge give` refuses Partner, Content Creator and the other
//! program badges unless their record backs them (`badge_eligibility`). Only
//! this path gives one without it: one staff Owner proposes, the other
//! Owner confirms, both with a fresh TOTP step-up, neither of them the
//! person (nor any other Owner). The proposal is void after 7 days, as an
//! official mark proposal is. Every step goes to the audit log with its
//! reason, and the grant is recorded as `OwnerGrant` with both owners' ids.
//! It gives only the badges in [`revolt_database::OWNER_GRANT_BADGES`] and
//! changes nothing outside badges.
//!
//! Given directly (owner, 2026-11-30: the leadership acts without anyone
//! else's approval): [`give_directly`] lets an Owner, or someone holding the
//! Leadership rank, give the same badges at once, with a fresh code and the
//! same checks, recorded as a proposal confirmed by the same person.

use revolt_database::{
    AuditOutcome, AuditRecord, BadgeSource, Database, OWNER_GRANT_REQUEST_TTL_MS, OwnerGrantRequest,
    OwnerGrantStatus, StaffPermission, badge_definition, badge_eligibility, grant_badge,
    held_badges, owner_grant_badge, owner_grant_open, owner_grant_source_ref,
    owner_grant_subject_refusal, record_platform_audit,
};
use revolt_result::{Error, Result, create_error};
use serde::{Deserialize, Serialize};
use ulid::Ulid;

use super::audited::{audited, audited_noting};
use super::{StaffContext, reason};

/// The permission the desk commands are listed under; the Owner role is
/// checked on top of it
const PERMISSION: StaffPermission = StaffPermission::BadgesManage;

/// Start of the audit actions
const ACTION: &str = "staff.badge.owner_grant";

const DAY_MS: i64 = 24 * 60 * 60 * 1000;

/// The longest a badge given this way can last, as `badge give` allows
pub const OWNER_GRANT_MAX_DAYS: i64 = 3650;

/// The inbox mark of a proposal: the desk bot turns the line into a card
/// with Confirm and Refuse buttons
pub const OWNER_GRANT_MARK: &str = "owner-grant";

/// A proposal, as the desk shows it
#[derive(Serialize, Debug)]
pub struct OwnerGrantView {
    pub id: String,
    pub user_id: String,
    pub username: Option<String>,
    pub badge: String,
    pub reason: String,
    pub days: Option<i64>,
    pub requested_by: String,
    pub requested_by_name: Option<String>,
    /// Pending, Confirmed, Refused, Withdrawn or Expired
    pub status: &'static str,
    pub created_at: i64,
    pub expires_at: i64,
    pub decided_by: Option<String>,
    pub decided_at: Option<i64>,
}

pub(super) fn status_of(request: &OwnerGrantRequest, now: i64) -> &'static str {
    match request.status {
        OwnerGrantStatus::Pending if owner_grant_open(request, now) => "Pending",
        OwnerGrantStatus::Pending => "Expired",
        OwnerGrantStatus::Confirmed => "Confirmed",
        OwnerGrantStatus::Refused => "Refused",
        OwnerGrantStatus::Withdrawn => "Withdrawn",
    }
}

async fn name_of(db: &Database, id: &str) -> Option<String> {
    db.fetch_user(id)
        .await
        .ok()
        .map(|user| revolt_models::v0::user_handle(&user.username, &user.discriminator))
}

pub(super) async fn view(db: &Database, request: &OwnerGrantRequest, now: i64) -> OwnerGrantView {
    OwnerGrantView {
        id: request.id.clone(),
        user_id: request.user_id.clone(),
        username: name_of(db, &request.user_id).await,
        badge: request.badge.clone(),
        reason: request.reason.clone(),
        days: request.days,
        requested_by: request.requested_by.clone(),
        requested_by_name: name_of(db, &request.requested_by).await,
        status: status_of(request, now),
        created_at: request.created_at,
        expires_at: request.expires_at,
        decided_by: request.decided_by.clone(),
        decided_at: request.decided_at,
    }
}

/// The badge id for a record: only ids the catalogue knows, never typed
/// text
fn known(badge: &str) -> &'static str {
    badge_definition(badge.trim())
        .map(|d| d.id)
        .unwrap_or("unknown")
}

/// The audit record of one step, about one person
fn step_record(
    staff: &StaffContext,
    step: &str,
    user_id: &str,
    why: Option<String>,
    summary: String,
) -> AuditRecord {
    let mut record = staff.record(&format!("{ACTION}.{step}"), Some(PERMISSION));
    record.target_kind = Some("user".to_string());
    // only a real id: never text a caller typed in its place
    record.target_id = Ulid::from_string(user_id)
        .ok()
        .map(|_| user_id.to_string());
    record.reason = why;
    record.summary = Some(summary);
    record
}

/// Write a refusal (Denied, with its code) and give back its error
async fn denied(db: &Database, mut record: AuditRecord, code: &str, error: Error) -> Error {
    record.summary = Some(format!(
        "{} denied:{code}",
        record.summary.clone().unwrap_or_default()
    ));
    if let Err(failed) = record_platform_audit(db, record, AuditOutcome::Denied).await {
        return failed;
    }
    error
}

/// The permission, a fresh code (when `code`: the desk's card checks the
/// rest before the code is asked for) and the Owner role; refused with a
/// Denied record otherwise
async fn owner_only(
    db: &Database,
    staff: &StaffContext,
    record: &AuditRecord,
    code: bool,
) -> Result<()> {
    if code {
        staff.require_step_up(db, PERMISSION).await?;
    } else {
        staff.require(db, PERMISSION).await?;
    }
    if staff.grant.is_owner(staff.now) {
        return Ok(());
    }
    Err(denied(
        db,
        record.clone(),
        "owner_only",
        create_error!(NotPrivileged),
    )
    .await)
}

/// Like [`owner_only`], for the direct grant: an Owner or the Leadership rank
async fn leadership_only(
    db: &Database,
    staff: &StaffContext,
    record: &AuditRecord,
    code: bool,
) -> Result<()> {
    if code {
        staff.require_step_up(db, PERMISSION).await?;
    } else {
        staff.require(db, PERMISSION).await?;
    }
    if staff.grant.is_owner(staff.now) || holds_leadership(db, &staff.user.id).await? {
        return Ok(());
    }
    Err(denied(
        db,
        record.clone(),
        "leadership_only",
        create_error!(NotPrivileged),
    )
    .await)
}

/// Whether this person holds the Leadership rank
async fn holds_leadership(db: &Database, user_id: &str) -> Result<bool> {
    Ok(db
        .fetch_staff_ranks(user_id)
        .await?
        .is_some_and(|r| r.ranks.iter().any(|k| k == "leadership")))
}

/// Who may start an owner grant
#[derive(Clone, Copy, PartialEq, Eq)]
enum Gate {
    /// A proposal for the other Owner
    Owner,
    /// Given at once
    Leadership,
}

/// Whether this person holds an active Owner grant
async fn is_owner(db: &Database, user_id: &str, now: i64) -> Result<bool> {
    Ok(db
        .fetch_staff_grant(user_id)
        .await?
        .is_some_and(|grant| grant.is_owner(now)))
}

/// The error for a refused person
fn subject_error(code: &str) -> Error {
    match code {
        "bot" => create_error!(IsBot),
        "deleted_account" => create_error!(UnknownUser),
        _ => create_error!(NotPrivileged),
    }
}

/// Move a proposal out of Pending, with the audit record written first.
///
/// `follow_up` is the change the decision stands for; if it fails, the
/// proposal is put back to Pending so it can be decided again.
async fn decide_audited<T>(
    db: &Database,
    record: AuditRecord,
    decided: OwnerGrantRequest,
    follow_up: impl std::future::Future<Output = Result<T>>,
) -> Result<T> {
    let mut open = decided.clone();
    open.status = OwnerGrantStatus::Pending;
    open.decided_by = None;
    open.decided_at = None;
    audited_noting(db, record, async {
        if !db
            .decide_owner_grant_request(&decided, OwnerGrantStatus::Pending)
            .await
            .map_err(|error| (error, None))?
        {
            return Err((create_error!(InvalidOperation), None));
        }
        match follow_up.await {
            Ok(value) => Ok(value),
            Err(error) => {
                let back = db.decide_owner_grant_request(&open, decided.status).await;
                if matches!(back, Ok(true)) {
                    Err((error, None))
                } else {
                    log::error!("owner grant request {} could not be put back", decided.id);
                    Err((error, Some("revert failed")))
                }
            }
        }
    })
    .await
}

#[derive(Deserialize)]
pub struct DataOwnerGrantProposal {
    /// One of `revolt_database::OWNER_GRANT_BADGES`
    pub badge: String,
    pub reason: String,
    /// The badge lasts this many days from the confirmation (none: for good)
    pub days: Option<i64>,
}

/// A proposal that passed every check, ready to be saved
pub(super) struct CheckedProposal {
    record: AuditRecord,
    pub(super) badge: &'static str,
    pub(super) user_id: String,
    why: String,
}

/// Every check of a proposal, refused with a Denied record. `code`: the
/// fresh code too (the desk's card asks for it afterwards).
pub(super) async fn proposal_checks(
    db: &Database,
    staff: &StaffContext,
    user_id: &str,
    data: &DataOwnerGrantProposal,
    code: bool,
) -> Result<CheckedProposal> {
    checks_as(db, staff, user_id, data, code, Gate::Owner).await
}

/// Every check of a direct grant (see [`give_directly`])
pub(super) async fn direct_checks(
    db: &Database,
    staff: &StaffContext,
    user_id: &str,
    data: &DataOwnerGrantProposal,
    code: bool,
) -> Result<CheckedProposal> {
    checks_as(db, staff, user_id, data, code, Gate::Leadership).await
}

async fn checks_as(
    db: &Database,
    staff: &StaffContext,
    user_id: &str,
    data: &DataOwnerGrantProposal,
    code: bool,
    gate: Gate,
) -> Result<CheckedProposal> {
    let mut record = step_record(
        staff,
        if gate == Gate::Owner { "propose" } else { "give" },
        user_id,
        None,
        format!("{} for {}", known(&data.badge), known_id(user_id)),
    );
    match gate {
        Gate::Owner => owner_only(db, staff, &record, code).await?,
        Gate::Leadership => leadership_only(db, staff, &record, code).await?,
    }
    let why = reason(&data.reason)?;
    record.reason = Some(why.clone());

    let Some(definition) = badge_definition(data.badge.trim()) else {
        return Err(denied(db, record, "unknown_badge", create_error!(NotFound)).await);
    };
    if !owner_grant_badge(definition) {
        return Err(denied(
            db,
            record,
            "not_a_program_badge",
            create_error!(InvalidOperation),
        )
        .await);
    }
    if data
        .days
        .is_some_and(|days| !(1..=OWNER_GRANT_MAX_DAYS).contains(&days))
    {
        return Err(denied(db, record, "bad_days", create_error!(InvalidOperation)).await);
    }
    let subject = match db.fetch_user(user_id).await {
        Ok(user) => user,
        Err(error) if matches!(error.error_type, revolt_result::ErrorType::NotFound) => {
            return Err(denied(db, record, "unknown_user", create_error!(UnknownUser)).await);
        }
        Err(error) => return Err(error),
    };
    if let Some(code) = owner_grant_subject_refusal(&subject, &[staff.user.id.as_str()]) {
        return Err(denied(db, record, code, subject_error(code)).await);
    }
    // the other Owner can't be the person either: nobody could confirm
    if is_owner(db, &subject.id, staff.now).await? {
        return Err(denied(db, record, "owner", create_error!(NotPrivileged)).await);
    }
    if held_badges(db, &subject.id).await?.contains(definition.id) {
        return Err(denied(db, record, "already_held", create_error!(NoEffect)).await);
    }
    // the record backs it: the ordinary `badge give` gives it
    if badge_eligibility(db, &subject.id, definition.id)
        .await?
        .is_none()
    {
        return Err(denied(
            db,
            record,
            "record_backs_it",
            create_error!(FailedValidation {
                error: "the record backs this badge: give it with badge give".to_string()
            }),
        )
        .await);
    }
    let open = db.fetch_pending_owner_grant_requests().await?;
    if open.iter().any(|r| {
        r.user_id == subject.id && r.badge == definition.id && owner_grant_open(r, staff.now)
    }) {
        return Err(denied(db, record, "already_open", create_error!(InvalidOperation)).await);
    }
    Ok(CheckedProposal {
        record,
        badge: definition.id,
        user_id: subject.id,
        why,
    })
}

/// One Owner proposes giving a program badge without its record. Nothing
/// changes until the other Owner confirms; the staff inbox gets one line
/// with the mark `‹zr:owner-grant:<id>›`.
pub(super) async fn propose_owner_grant(
    db: &Database,
    staff: &StaffContext,
    user_id: &str,
    data: DataOwnerGrantProposal,
) -> Result<OwnerGrantView> {
    let checked = proposal_checks(db, staff, user_id, &data, true).await?;
    let mut record = checked.record;
    let request = OwnerGrantRequest {
        id: Ulid::new().to_string(),
        user_id: checked.user_id,
        badge: checked.badge.to_string(),
        reason: checked.why,
        days: data.days,
        requested_by: staff.user.id.clone(),
        status: OwnerGrantStatus::Pending,
        created_at: staff.now,
        expires_at: staff.now + OWNER_GRANT_REQUEST_TTL_MS,
        decided_by: None,
        decided_at: None,
    };
    record.summary = Some(format!(
        "{} for {} request {}",
        request.badge, request.user_id, request.id
    ));
    audited(db, record, db.insert_owner_grant_request(&request)).await?;
    revolt_database::util::staff_inbox::announce(db, "badges", inbox_line(&request)).await;
    Ok(view(db, &request, staff.now).await)
}

/// An Owner or the Leadership gives a program badge at once, without its
/// record and without a second person (owner, 2026-11-30): the same checks
/// as a proposal, a fresh code, then the proposal is saved and confirmed by
/// the same person in one go. Two records: `give`, then `confirm`.
pub(super) async fn give_directly(
    db: &Database,
    staff: &StaffContext,
    user_id: &str,
    data: DataOwnerGrantProposal,
) -> Result<OwnerGrantView> {
    let checked = direct_checks(db, staff, user_id, &data, true).await?;
    let badge = checked.badge;
    let mut record = checked.record;
    let mut request = OwnerGrantRequest {
        id: Ulid::new().to_string(),
        user_id: checked.user_id,
        badge: badge.to_string(),
        reason: checked.why,
        days: data.days,
        requested_by: staff.user.id.clone(),
        status: OwnerGrantStatus::Pending,
        created_at: staff.now,
        expires_at: staff.now + OWNER_GRANT_REQUEST_TTL_MS,
        decided_by: None,
        decided_at: None,
    };
    record.summary = Some(format!(
        "{} for {} request {} (given directly)",
        request.badge, request.user_id, request.id
    ));
    audited(db, record, db.insert_owner_grant_request(&request)).await?;

    let source_ref = owner_grant_source_ref(&request, &staff.user.id);
    let expires_at = request.days.map(|days| staff.now + days * DAY_MS);
    let confirm = step_record(
        staff,
        "confirm",
        &request.user_id,
        Some(request.reason.clone()),
        format!(
            "{badge} for {} via owner grant {}; given directly by {} (no second person)",
            request.user_id, request.id, staff.user.id
        ),
    );
    request.status = OwnerGrantStatus::Confirmed;
    request.decided_by = Some(staff.user.id.clone());
    request.decided_at = Some(staff.now);
    let user = request.user_id.clone();
    let note = request.reason.clone();
    decide_audited(
        db,
        confirm,
        request.clone(),
        grant_badge(
            db,
            &user,
            badge,
            BadgeSource::OwnerGrant,
            Some(source_ref),
            &staff.user.id,
            Some(note.clone()),
            expires_at,
        ),
    )
    .await?;
    crate::util::official::badge(db, &user, true, badge, &note).await;
    revolt_database::util::staff_inbox::announce(
        db,
        "badges",
        format!(
            "🏅 Badge given directly `{}` · {} for `{}` by `{}`",
            request.id, badge, request.user_id, staff.user.id
        ),
    )
    .await;
    Ok(view(db, &request, staff.now).await)
}

/// A user id for a record: only a real id, never typed text
fn known_id(user_id: &str) -> String {
    Ulid::from_string(user_id)
        .ok()
        .map(|_| user_id.to_string())
        .unwrap_or_else(|| "unknown".to_string())
}

/// The staff inbox line of a new proposal: ids and the catalogue's badge id
/// only, never the reason. Ends with the mark `‹zr:owner-grant:<id>›`.
pub(super) fn inbox_line(request: &OwnerGrantRequest) -> String {
    format!(
        "🏅 Owner grant proposed `{}` · {} for `{}` — the other owner confirms or refuses{}",
        request.id,
        request.badge,
        request.user_id,
        revolt_database::util::staff_inbox::tag(OWNER_GRANT_MARK, &request.id)
    )
}

/// A confirmation that passed every check, ready to be made
pub(super) struct CheckedConfirmation {
    record: AuditRecord,
    pub(super) request: OwnerGrantRequest,
    badge: &'static str,
}

/// Every check of a confirmation, refused with a Denied record. `code`: the
/// fresh code too (the desk's card asks for it afterwards).
pub(super) async fn confirmation_checks(
    db: &Database,
    staff: &StaffContext,
    id: &str,
    code: bool,
) -> Result<CheckedConfirmation> {
    let request = db.fetch_owner_grant_request(id).await?;
    let record = step_record(
        staff,
        "confirm",
        &request.user_id,
        Some(request.reason.clone()),
        format!(
            "{} for {} request {} proposed by {}",
            known(&request.badge),
            request.user_id,
            request.id,
            request.requested_by
        ),
    );
    owner_only(db, staff, &record, code).await?;
    // the two-person rule: never your own proposal, never about you
    if request.requested_by == staff.user.id {
        return Err(denied(db, record, "same_person", create_error!(NotPrivileged)).await);
    }
    if request.user_id == staff.user.id {
        return Err(denied(db, record, "self", create_error!(NotPrivileged)).await);
    }
    if !owner_grant_open(&request, staff.now) {
        return Err(denied(db, record, "not_pending", create_error!(InvalidOperation)).await);
    }
    // the proposer is still an Owner
    if !is_owner(db, &request.requested_by, staff.now).await? {
        return Err(denied(
            db,
            record,
            "proposer_not_owner",
            create_error!(NotPrivileged),
        )
        .await);
    }
    let Some(definition) = badge_definition(&request.badge).filter(|d| owner_grant_badge(d)) else {
        return Err(denied(
            db,
            record,
            "not_a_program_badge",
            create_error!(InvalidOperation),
        )
        .await);
    };
    let subject = db.fetch_user(&request.user_id).await?;
    let owners = [request.requested_by.as_str(), staff.user.id.as_str()];
    if let Some(code) = owner_grant_subject_refusal(&subject, &owners) {
        return Err(denied(db, record, code, subject_error(code)).await);
    }
    if is_owner(db, &subject.id, staff.now).await? {
        return Err(denied(db, record, "owner", create_error!(NotPrivileged)).await);
    }
    if held_badges(db, &subject.id).await?.contains(definition.id) {
        return Err(denied(db, record, "already_held", create_error!(NoEffect)).await);
    }
    Ok(CheckedConfirmation {
        record,
        request,
        badge: definition.id,
    })
}

/// The other Owner confirms a proposal: the badge is given now, recorded as
/// `OwnerGrant` with both owners' ids, and the person gets the usual
/// "badge given" message.
pub(super) async fn confirm_owner_grant(
    db: &Database,
    staff: &StaffContext,
    id: &str,
) -> Result<OwnerGrantView> {
    let checked = confirmation_checks(db, staff, id, true).await?;
    let (mut record, mut request, badge) = (checked.record, checked.request, checked.badge);
    let source_ref = owner_grant_source_ref(&request, &staff.user.id);
    let expires_at = request.days.map(|days| staff.now + days * DAY_MS);
    record.summary = Some(format!(
        "{badge} for {} via owner grant {}; proposed by {}, confirmed by {}",
        request.user_id, request.id, request.requested_by, staff.user.id
    ));
    request.status = OwnerGrantStatus::Confirmed;
    request.decided_by = Some(staff.user.id.clone());
    request.decided_at = Some(staff.now);
    let user_id = request.user_id.clone();
    let note = request.reason.clone();
    decide_audited(
        db,
        record,
        request.clone(),
        grant_badge(
            db,
            &user_id,
            badge,
            BadgeSource::OwnerGrant,
            Some(source_ref),
            &staff.user.id,
            Some(note.clone()),
            expires_at,
        ),
    )
    .await?;
    crate::util::official::badge(db, &user_id, true, badge, &note).await;
    Ok(view(db, &request, staff.now).await)
}

#[derive(Deserialize)]
pub struct DataOwnerGrantRefusal {
    pub reason: String,
}

/// Every check of a refusal (or withdrawal), refused with a Denied record;
/// gives the proposal. `code`: the fresh code too.
pub(super) async fn refusal_checks(
    db: &Database,
    staff: &StaffContext,
    id: &str,
    code: bool,
) -> Result<(OwnerGrantRequest, AuditRecord)> {
    let request = db.fetch_owner_grant_request(id).await?;
    let own = request.requested_by == staff.user.id;
    let record = step_record(
        staff,
        if own { "withdraw" } else { "refuse" },
        &request.user_id,
        None,
        format!(
            "{} for {} request {}",
            known(&request.badge),
            request.user_id,
            request.id
        ),
    );
    owner_only(db, staff, &record, code).await?;
    if request.user_id == staff.user.id {
        return Err(denied(db, record, "self", create_error!(NotPrivileged)).await);
    }
    if !owner_grant_open(&request, staff.now) {
        return Err(denied(db, record, "not_pending", create_error!(InvalidOperation)).await);
    }
    Ok((request, record))
}

/// The other Owner refuses a proposal, or its proposer withdraws it:
/// nothing changes and the proposal ends
pub(super) async fn refuse_owner_grant(
    db: &Database,
    staff: &StaffContext,
    id: &str,
    data: DataOwnerGrantRefusal,
) -> Result<OwnerGrantView> {
    let (mut request, mut record) = refusal_checks(db, staff, id, true).await?;
    record.reason = Some(reason(&data.reason)?);
    request.status = if request.requested_by == staff.user.id {
        OwnerGrantStatus::Withdrawn
    } else {
        OwnerGrantStatus::Refused
    };
    request.decided_by = Some(staff.user.id.clone());
    request.decided_at = Some(staff.now);
    decide_audited(db, record, request.clone(), async { Ok(()) }).await?;
    Ok(view(db, &request, staff.now).await)
}

/// The proposals still waiting for the other Owner, newest first (Owners
/// only)
pub(super) async fn pending_owner_grants(
    db: &Database,
    staff: &StaffContext,
) -> Result<Vec<OwnerGrantView>> {
    let mut record = staff.record(&format!("{ACTION}.pending"), Some(PERMISSION));
    record.summary = Some("pending".to_string());
    owner_only(db, staff, &record, false).await?;
    let mut list = vec![];
    for request in db.fetch_pending_owner_grant_requests().await? {
        if owner_grant_open(&request, staff.now) {
            list.push(view(db, &request, staff.now).await);
        }
    }
    Ok(list)
}
