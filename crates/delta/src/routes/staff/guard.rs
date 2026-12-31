//! The `StaffContext` request guard. Every `/staff` request needs both the
//! ordinary session (`x-session-token`) and the staff session it opened
//! (`x-staff-session`); permissions are read from the database on every
//! request, so a revoked role stops working at once.

use std::collections::BTreeSet;

use revolt_config::config;
use revolt_database::{
    panel_admits, record_platform_audit, staff_now, staff_token_hash, AuditOutcome, AuditRecord, Database,
    Session, StaffGrant, StaffPanelGate, StaffPermission, StaffSession, StaffSessionKind, User,
    STAFF_SESSION_IDLE_MS,
};
use revolt_result::{create_error, Error, Result};
use rocket::{
    http::{Method, Status},
    request::{FromRequest, Outcome},
    Request,
};

pub const STAFF_HEADER: &str = "x-staff-session";

/// The name an Owner-only refusal gives (`MissingPlatformPermission`): no
/// permission anyone can be given, it names the Owner role
pub const OWNER_ONLY: &str = "platform.owner";

/// Only write `last_seen_at` once a minute
pub(crate) const TOUCH_EVERY_MS: i64 = 60 * 1000;

/// Requests from a browser must come from a configured admin origin.
/// Requests without an `Origin` header (curl, server-side) still need
/// both tokens.
pub async fn origin_allowed(request: &Request<'_>) -> bool {
    match request.headers().get_one("origin") {
        None => true,
        Some(origin) => config()
            .await
            .api
            .security
            .staff_origins
            .iter()
            .any(|allowed| allowed == origin),
    }
}

#[derive(Clone)]
pub struct StaffContext {
    pub user: User,
    pub session: StaffSession,
    pub grant: StaffGrant,
    pub permissions: BTreeSet<StaffPermission>,
    pub now: i64,
    /// Request path (no query string), for denied-access records
    pub path: String,
}

/// Does the panel gate let the holder of `grant` in now? Owners and the
/// founder always; anyone else only while the owner has opened the gate to
/// one of their ranks. A read error is an error (fails closed).
pub(crate) async fn gate_open_for(db: &Database, grant: &StaffGrant, now: i64) -> Result<bool> {
    let config = config().await;
    panel_admits(db, grant, config.api.users.founder(), now).await
}

/// The refusal for someone the gate does not let in. `platform.panel` is
/// no permission anyone can be given: it names the gate.
pub(crate) fn gate_closed_error() -> Error {
    create_error!(MissingPlatformPermission {
        permission: "platform.panel".to_string()
    })
}

/// Record a refusal by the gate (`staff.panel.closed`)
pub(crate) async fn record_gate_closed(
    db: &Database,
    user_id: &str,
    staff_session_id: Option<String>,
    summary: &str,
) -> Result<()> {
    let record = AuditRecord {
        actor_id: user_id.to_string(),
        action: "staff.panel.closed".to_string(),
        target_kind: Some("user".to_string()),
        target_id: Some(user_id.to_string()),
        staff_session_id,
        summary: Some(summary.to_string()),
        ..Default::default()
    };
    record_platform_audit(db, record, AuditOutcome::Denied).await?;
    Ok(())
}

/// A request that changes something: anything but a read. Signing out,
/// stepping up (it is the code) and testing a text against the word list
/// (a read sent as POST) are not changes.
pub(crate) fn is_change(method: Method, path: &str) -> bool {
    match method {
        Method::Get | Method::Head | Method::Options => false,
        Method::Delete if path.ends_with("/staff/session") => false,
        Method::Post if path.ends_with("/staff/session/step-up") => false,
        Method::Post if path.ends_with("/staff/words/check") => false,
        _ => true,
    }
}

fn unauthorized<T>() -> Outcome<T, Error> {
    Outcome::Error((Status::Unauthorized, create_error!(InvalidSession)))
}

#[rocket::async_trait]
impl<'r> FromRequest<'r> for StaffContext {
    type Error = Error;

    async fn from_request(request: &'r Request<'_>) -> Outcome<Self, Self::Error> {
        let db = request.rocket().state::<Database>().expect("`Database`");
        let Outcome::Success(session) = request.guard::<Session>().await else {
            return unauthorized();
        };
        let Some(token) = request.headers().get_one(STAFF_HEADER) else {
            return unauthorized();
        };
        if !origin_allowed(request).await {
            log::warn!("staff request from a disallowed origin");
            return unauthorized();
        }
        let Ok(user) = db.fetch_user(&session.user_id).await else {
            return unauthorized();
        };
        if user.bot.is_some() {
            return unauthorized();
        }
        let Ok(Some(staff)) = db.fetch_staff_session_by_hash(&staff_token_hash(token)).await
        else {
            return unauthorized();
        };
        let now = staff_now();
        // a desk session is never accepted here (and has no ordinary
        // session to match anyway)
        let valid = staff.kind == StaffSessionKind::Console
            && staff.revoked_at.is_none()
            && now < staff.expires_at
            && now - staff.last_seen_at < STAFF_SESSION_IDLE_MS
            && staff.user_id == user.id
            && staff.session_id == session.id;
        if !valid {
            return unauthorized();
        }
        let grant = match db.fetch_staff_grant(&user.id).await {
            Ok(Some(grant)) if grant.is_active(now) => grant,
            Ok(_) => {
                // access was removed: this session is over
                let _ = db.revoke_staff_session(&staff.id, now).await;
                return unauthorized();
            }
            Err(_) => return unauthorized(),
        };
        // the gate, on every request: closing it ends the sessions it no
        // longer admits
        match gate_open_for(db, &grant, now).await {
            Ok(true) => {}
            Ok(false) => {
                let _ = db.revoke_staff_session(&staff.id, now).await;
                let _ = record_gate_closed(
                    db,
                    &user.id,
                    Some(staff.id.clone()),
                    "console: session ended, the panel is closed to this rank",
                )
                .await;
                return unauthorized();
            }
            Err(_) => return unauthorized(),
        }
        // every change needs a fresh code of its own: the step-up is used
        // up here, atomically, so one code allows exactly one change
        let path = request.uri().path().to_string();
        if is_change(request.method(), &path) {
            let gate = match db.fetch_staff_panel_gate().await {
                Ok(gate) => gate.unwrap_or_else(StaffPanelGate::closed),
                Err(_) => return unauthorized(),
            };
            if gate.each_change_needs_code {
                match db.consume_staff_step_up(&staff.id, now).await {
                    Ok(true) => {}
                    Ok(false) => {
                        let record = AuditRecord {
                            actor_id: user.id.clone(),
                            action: "staff.step_up.missing".to_string(),
                            staff_session_id: Some(staff.id.clone()),
                            summary: Some(format!("{} {path}: every change needs a code", request.method())),
                            ..Default::default()
                        };
                        let _ = record_platform_audit(db, record, AuditOutcome::Denied).await;
                        let error = create_error!(NotElevated);
                        request.local_cache(|| revolt_result::rocket::GuardRefusal(Some(error.clone())));
                        return Outcome::Error((Status::Forbidden, error));
                    }
                    Err(_) => return unauthorized(),
                }
            }
        }
        if now - staff.last_seen_at > TOUCH_EVERY_MS {
            let _ = db.touch_staff_session(&staff.id, now).await;
        }
        let staff = StaffContext {
            permissions: grant.effective(now),
            user,
            session: staff,
            grant,
            now,
            path,
        };
        // for the body, which is read after this
        if !matches!(request.method(), Method::Get | Method::Head | Method::Options) {
            request.local_cache(|| super::form::Asked(Some(staff.clone())));
        }
        Outcome::Success(staff)
    }
}

impl StaffContext {
    pub fn has(&self, permission: StaffPermission) -> bool {
        self.permissions.contains(&permission)
    }

    pub fn record(&self, action: &str, permission: Option<StaffPermission>) -> AuditRecord {
        AuditRecord {
            actor_id: self.user.id.clone(),
            action: action.to_string(),
            permission,
            staff_session_id: Some(self.session.id.clone()),
            ..Default::default()
        }
    }

    /// Refuse (and record the attempt) unless the staff member holds
    /// `permission`. Permissions on the step-up list
    /// (`StaffPermission::needs_step_up`) also need a fresh TOTP; a missing
    /// one is recorded as `staff.step_up.missing` and answered `NotElevated`.
    pub async fn require(&self, db: &Database, permission: StaffPermission) -> Result<()> {
        self.require_protective(db, permission).await?;
        if permission.needs_step_up() && !self.stepped_up() {
            let mut record = self.record("staff.step_up.missing", Some(permission));
            record.summary = Some(self.path.clone());
            record_platform_audit(db, record, AuditOutcome::Denied).await?;
            return Err(create_error!(NotElevated));
        }
        Ok(())
    }

    /// The permission check alone, without a step-up, for "stop the harm
    /// now" actions. Only `revoke_member_sessions` uses it, and only on
    /// targets that are not Owners.
    pub async fn require_protective(&self, db: &Database, permission: StaffPermission) -> Result<()> {
        if self.has(permission) {
            return Ok(());
        }
        let mut record = self.record("staff.access.denied", Some(permission));
        record.summary = Some(self.path.clone());
        record_platform_audit(db, record, AuditOutcome::Denied).await?;
        Err(create_error!(MissingPlatformPermission {
            permission: permission.name().to_string()
        }))
    }

    /// `require`, plus a fresh TOTP (step-up) within the last few minutes,
    /// also for a permission that is not on the step-up list. (For a listed
    /// permission `require` already checked and recorded it.)
    pub async fn require_step_up(&self, db: &Database, permission: StaffPermission) -> Result<()> {
        self.require(db, permission).await?;
        if self.stepped_up() {
            return Ok(());
        }
        // Only reachable for a permission that is not on the step-up list
        // (`require` already recorded the listed ones), so one refusal is
        // recorded exactly once.
        let mut record = self.record("staff.step_up.missing", Some(permission));
        record.summary = Some(self.path.clone());
        record_platform_audit(db, record, AuditOutcome::Denied).await?;
        Err(create_error!(NotElevated))
    }

    /// Is the caller an Owner: the Owner role on an active grant, or the
    /// configured founder (the same test the panel gate uses)
    pub async fn is_owner(&self) -> bool {
        let config = config().await;
        self.grant.is_owner(self.now) || config.api.users.founder() == Some(self.user.id.as_str())
    }

    /// Refuse (and record the attempt) unless the caller is an Owner or the
    /// founder; anyone else gets `MissingPlatformPermission`
    pub async fn require_owner(&self, db: &Database) -> Result<()> {
        if self.is_owner().await {
            return Ok(());
        }
        let mut record = self.record("staff.access.denied", None);
        record.summary = Some(format!("{}: owners only", self.path));
        record_platform_audit(db, record, AuditOutcome::Denied).await?;
        Err(create_error!(MissingPlatformPermission {
            permission: OWNER_ONLY.to_string()
        }))
    }

    /// [`Self::require_owner`], plus a fresh TOTP (step-up), for an
    /// Owner-only change; a missing one is recorded as
    /// `staff.step_up.missing` and answered `NotElevated`
    pub async fn require_owner_step_up(&self, db: &Database) -> Result<()> {
        self.require_owner(db).await?;
        if self.stepped_up() {
            return Ok(());
        }
        let mut record = self.record("staff.step_up.missing", None);
        record.summary = Some(self.path.clone());
        record_platform_audit(db, record, AuditOutcome::Denied).await?;
        Err(create_error!(NotElevated))
    }

    pub(crate) fn stepped_up(&self) -> bool {
        self.session.step_up_until.is_some_and(|until| self.now < until)
    }
}
