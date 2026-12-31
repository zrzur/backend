//! The admin panel's front door.
//!
//! - `GET /staff/access`: with the ordinary session only, whether the app
//!   should show the Admin entry and in which rank's look. It gives no
//!   power: every panel request still needs a staff session (TOTP), and
//!   the gate and permissions are checked again on each one.
//! - `GET/PUT /staff/panel-gate`: the owner opens or closes the panel (and
//!   Haris's desk) to ranks. Owner only; the change needs a step-up and is
//!   recorded.

use revolt_config::config;
use revolt_database::{
    record_platform_audit, staff_now, team_rank, AuditOutcome, Database, StaffPanelGate,
    StaffPermission, Totp, User, PANEL_GATE_ID, PANEL_GATE_MAX_LEVEL, TEAM_RANKS,
};
use revolt_result::{create_error, Result};
use rocket::{serde::json::Json, State};
use serde::{Deserialize, Serialize};

use super::form::{may, Form};
use super::{audited::audited, guard, StaffContext};

/// One rank, as the app shows it
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct AccessRank {
    pub key: String,
    pub name: String,
    pub level: u8,
    pub depts: Vec<String>,
}

/// What the app needs to know before showing the Admin entry
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct PanelAccess {
    /// Holds an active staff grant
    pub staff: bool,
    /// The gate lets them in now (they still need their code)
    pub admitted: bool,
    pub owner: bool,
    pub founder: bool,
    /// TOTP is on: without it no staff session can open
    pub totp: bool,
    /// Their team ranks, highest first (empty unless `staff`)
    pub ranks: Vec<AccessRank>,
}

impl PanelAccess {
    fn nobody() -> Self {
        PanelAccess {
            staff: false,
            admitted: false,
            owner: false,
            founder: false,
            totp: false,
            ranks: vec![],
        }
    }
}

/// # Admin panel access
///
/// For anyone signed in. Someone without an active staff grant learns only
/// `staff: false`, the same answer as for a bot.
#[get("/access")]
pub async fn access(db: &State<Database>, user: User) -> Result<Json<PanelAccess>> {
    if user.bot.is_some() {
        return Ok(Json(PanelAccess::nobody()));
    }
    let now = staff_now();
    let Some(grant) = db
        .fetch_staff_grant(&user.id)
        .await?
        .filter(|g| g.is_active(now))
    else {
        return Ok(Json(PanelAccess::nobody()));
    };
    let config = config().await;
    let founder = config.api.users.founder() == Some(user.id.as_str());
    let admitted = guard::gate_open_for(db, &grant, now).await?;
    let totp = matches!(
        db.fetch_account(&user.id).await.map(|a| a.mfa.totp_token),
        Ok(Totp::Enabled { .. })
    );
    let mut ranks: Vec<AccessRank> = db
        .fetch_staff_ranks(&user.id)
        .await?
        .map(|r| r.ranks)
        .unwrap_or_default()
        .iter()
        .filter_map(|key| team_rank(key))
        .map(|rank| AccessRank {
            key: rank.key.to_string(),
            name: rank.name.to_string(),
            level: rank.level,
            depts: rank.depts.iter().map(|d| d.to_string()).collect(),
        })
        .collect();
    ranks.sort_by_key(|r| r.level);
    Ok(Json(PanelAccess {
        staff: true,
        admitted,
        owner: grant.is_owner(now),
        founder,
        totp,
        ranks,
    }))
}

/// The gate, and what it can be set to
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct PanelGateView {
    pub open_level: u8,
    pub departments: Vec<String>,
    /// Send back with a change (optimistic concurrency); 0 before the first
    pub version: i64,
    pub updated_at: i64,
    pub updated_by: String,
    /// Every department there is, for the form
    pub known_departments: Vec<String>,
}

fn known_departments() -> Vec<String> {
    let mut all: Vec<String> = TEAM_RANKS
        .iter()
        .flat_map(|r| r.depts.iter())
        .filter(|d| **d != "all")
        .map(|d| d.to_string())
        .collect();
    all.sort();
    all.dedup();
    all
}

fn view(gate: StaffPanelGate) -> PanelGateView {
    PanelGateView {
        open_level: gate.open_level,
        departments: gate.departments,
        version: gate.version,
        updated_at: gate.updated_at,
        updated_by: gate.updated_by,
        known_departments: known_departments(),
    }
}

/// Owners only: the gate is above every permission, so no permission is
/// enough to touch it. The refusal is recorded.
async fn require_owner(db: &Database, staff: &StaffContext) -> Result<()> {
    if staff.grant.is_owner(staff.now) {
        return Ok(());
    }
    let mut record = staff.record("staff.access.denied", None);
    record.summary = Some(format!("{}: owner only", staff.path));
    record_platform_audit(db, record, AuditOutcome::Denied).await?;
    Err(create_error!(NotPrivileged))
}

/// # The panel gate
#[get("/panel-gate")]
pub async fn gate(db: &State<Database>, staff: StaffContext) -> Result<Json<PanelGateView>> {
    require_owner(db, &staff).await?;
    let gate = db
        .fetch_staff_panel_gate()
        .await?
        .unwrap_or_else(StaffPanelGate::closed);
    Ok(Json(view(gate)))
}

/// A change to the gate
#[derive(Deserialize, Debug, Clone)]
pub struct DataPanelGate {
    /// 0 closes it to everyone but owners and the founder
    pub open_level: u8,
    #[serde(default)]
    pub departments: Vec<String>,
    /// The version read (0 before the first change)
    pub version: i64,
    /// Why (kept in the audit log)
    pub reason: String,
}

/// Check a change: a known level, known departments (each once, sorted),
/// a reason. Returns the departments to store.
pub(crate) fn check_gate_change(data: &DataPanelGate) -> Result<Vec<String>> {
    if data.open_level > PANEL_GATE_MAX_LEVEL {
        return Err(create_error!(InvalidOperation));
    }
    let reason = data.reason.trim();
    if reason.is_empty() || reason.chars().count() > 500 {
        return Err(create_error!(InvalidOperation));
    }
    let known = known_departments();
    let mut departments = data.departments.clone();
    if departments.len() > known.len() || departments.iter().any(|d| !known.contains(d)) {
        return Err(create_error!(InvalidOperation));
    }
    departments.sort();
    departments.dedup();
    Ok(departments)
}

/// # Open or close the panel
///
/// Owner only, with a step-up. Closing ends, on their next request, the
/// staff sessions the gate no longer admits.
#[put("/panel-gate", data = "<data>")]
pub async fn set_gate(
    db: &State<Database>,
    staff: StaffContext,
    data: Form<DataPanelGate, may::Own>,
) -> Result<Json<PanelGateView>> {
    require_owner(db, &staff).await?;
    staff.require_step_up(db, StaffPermission::SettingsManage).await?;
    let data = data.into_inner();
    let departments = check_gate_change(&data)?;
    let current = db.fetch_staff_panel_gate().await?;
    let expected = current.as_ref().map(|g| g.version);
    if expected.unwrap_or(0) != data.version {
        return Err(create_error!(InvalidOperation));
    }
    let gate = StaffPanelGate {
        id: PANEL_GATE_ID.to_string(),
        open_level: data.open_level,
        departments: departments.clone(),
        // not the API's to turn off
        each_change_needs_code: current
            .as_ref()
            .map(|g| g.each_change_needs_code)
            .unwrap_or(true),
        version: data.version + 1,
        updated_at: staff.now,
        updated_by: staff.user.id.clone(),
    };
    let mut record = staff.record("staff.panel.gate", Some(StaffPermission::SettingsManage));
    record.target_kind = Some("setting".to_string());
    record.target_id = Some(PANEL_GATE_ID.to_string());
    record.reason = Some(data.reason.trim().to_string());
    record.summary = Some(format!(
        "open_level {} departments [{}]",
        gate.open_level,
        departments.join(",")
    ));
    let saved = audited(db, record, async {
        if db.save_staff_panel_gate(&gate, expected).await? {
            Ok(())
        } else {
            Err(create_error!(InvalidOperation))
        }
    })
    .await;
    saved?;
    Ok(Json(view(gate)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn change(level: u8, departments: &[&str], reason: &str) -> DataPanelGate {
        DataPanelGate {
            open_level: level,
            departments: departments.iter().map(|d| d.to_string()).collect(),
            version: 0,
            reason: reason.to_string(),
        }
    }

    #[test]
    fn gate_changes_are_checked() {
        assert!(check_gate_change(&change(0, &[], "closed for now")).is_ok());
        assert!(check_gate_change(&change(PANEL_GATE_MAX_LEVEL, &[], "everyone")).is_ok());
        assert!(check_gate_change(&change(PANEL_GATE_MAX_LEVEL + 1, &[], "x")).is_err());
        assert!(check_gate_change(&change(1, &[], "   ")).is_err());
        assert!(check_gate_change(&change(2, &["nope"], "x")).is_err());
        // "all" is no department one can open alone
        assert!(check_gate_change(&change(2, &["all"], "x")).is_err());
        let kept = check_gate_change(&change(3, &["support", "safety", "support"], "x")).unwrap();
        assert_eq!(kept, vec!["safety".to_string(), "support".to_string()]);
    }
}
