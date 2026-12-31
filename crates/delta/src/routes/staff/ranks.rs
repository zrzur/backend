//! Team ranks (owner, 2026-11-30): a rank is given or taken in one step
//! that also sets the platform staff roles it carries, with a fresh code,
//! the rank rules (`check_rank_change`) and one audit record. Haris reads
//! the ladder and who holds what from `/staff/desk/ranks` and keeps every
//! staff server's roles to it.
//!
//! Only through Zrzur Desk (`/desk-staff staff rank`): there is no console
//! route, so the presser is always a person with a desk session.

use revolt_database::{
    AuditOutcome, Database, RankChange, RankClass, RankFacts, StaffGrant, StaffIdentityCheck,
    StaffPermission, StaffRanks, StaffRole, TEAM_RANKS, check_rank_change, check_rank_rules,
    TeamRank, manages_rank, rank_roles, record_platform_audit, roles_after_ranks,
    staff_role_permissions, team_rank,
};
use revolt_models::v0::AgeBand;
use revolt_result::{Result, create_error};
use rocket::{State, serde::json::Json};
use serde::{Deserialize, Serialize};

use super::form::{may, Form};
use super::{StaffContext, reason, totp_secret};

/// Whether this person holds the Leadership rank (full authority, no
/// second person: owner, 2026-11-30)
pub(super) async fn holds_leadership(db: &Database, user_id: &str) -> Result<bool> {
    Ok(db
        .fetch_staff_ranks(user_id)
        .await?
        .is_some_and(|r| r.ranks.iter().any(|k| k == "leadership")))
}

/// An Owner grant or the Leadership rank: acts without a second person
pub(super) async fn leads(db: &Database, staff: &StaffContext) -> Result<bool> {
    Ok(staff.grant.is_owner(staff.now) || holds_leadership(db, &staff.user.id).await?)
}

/// Give (`give: true`) or take one rank
#[derive(Deserialize, Debug, Clone)]
pub struct DataRank {
    pub rank: String,
    pub give: bool,
    pub reason: String,
}

/// What a rank change did
#[derive(Serialize, Debug, PartialEq)]
pub struct RankDone {
    pub user_id: String,
    pub ranks: Vec<String>,
    pub roles: Vec<String>,
}

fn names(roles: &[StaffRole]) -> String {
    if roles.is_empty() {
        return "none".to_string();
    }
    roles.iter().map(|r| r.name()).collect::<Vec<_>>().join(",")
}

/// The ranks after the change, sorted in ladder order
fn ranks_after(before: &[String], rank: &str, give: bool) -> Vec<String> {
    let mut out: Vec<String> = before.iter().filter(|k| k.as_str() != rank).cloned().collect();
    if give {
        out.push(rank.to_string());
    }
    out.sort_by_key(|key| TEAM_RANKS.iter().position(|r| r.key == key.as_str()).unwrap_or(usize::MAX));
    out
}

/// Give or take a rank. Needs a step-up (whatever the actor's roles), and
/// either an Owner grant or a rank that manages this one.
pub async fn set_rank_core(
    db: &Database,
    staff: &StaffContext,
    target_id: &str,
    data: DataRank,
) -> Result<RankDone> {
    let mut record = staff.record(
        if data.give { "staff.rank.give" } else { "staff.rank.take" },
        Some(StaffPermission::StaffRead),
    );
    record.target_kind = Some("user".to_string());
    record.target_id = Some(target_id.to_string());
    if !staff.stepped_up() {
        let mut missing = staff.record("staff.step_up.missing", None);
        missing.summary = Some(staff.path.clone());
        record_platform_audit(db, missing, AuditOutcome::Denied).await?;
        return Err(create_error!(NotElevated));
    }
    let reason = reason(&data.reason)?;
    record.reason = Some(reason.clone());
    let rank = team_rank(&data.rank).ok_or_else(|| {
        create_error!(FailedValidation {
            error: format!("unknown rank {}", data.rank)
        })
    })?;
    let target = db.fetch_user(target_id).await?;
    if target.bot.is_some() {
        return Err(create_error!(IsBot));
    }

    let actor_ranks = db
        .fetch_staff_ranks(&staff.user.id)
        .await?
        .map(|r| r.ranks)
        .unwrap_or_default();
    let stored = db.fetch_staff_ranks(&target.id).await?;
    let before = stored.as_ref().map(|r| r.ranks.clone()).unwrap_or_default();
    let after = ranks_after(&before, rank.key, data.give);
    if after == before {
        return Err(create_error!(NoEffect));
    }
    let grant = db.fetch_staff_grant(&target.id).await?;
    let roles_before = grant.as_ref().map(|g| g.roles.clone()).unwrap_or_default();
    let roles_after = roles_after_ranks(&roles_before, &before, &after);
    record.summary = Some(format!(
        "ranks {} -> {}; roles {} -> {}",
        if before.is_empty() { "none".to_string() } else { before.join(",") },
        if after.is_empty() { "none".to_string() } else { after.join(",") },
        names(&roles_before),
        names(&roles_after),
    ));

    let checked = check_rank_change(&RankChange {
        actor_id: &staff.user.id,
        actor_owner: staff.grant.is_owner(staff.now),
        actor_ranks: &actor_ranks,
        actor_permissions: &staff.permissions,
        target_id: &target.id,
        target_owner: grant.as_ref().is_some_and(|g| g.is_owner(staff.now)),
        before: &before,
        after: &after,
        roles_before: &roles_before,
        roles_after: &roles_after,
    });
    if let Err(denied) = checked {
        let mut record = record;
        record.summary = Some(format!("{} ({denied:?})", record.summary.unwrap_or_default()));
        record_platform_audit(db, record, AuditOutcome::Denied).await?;
        return Err(create_error!(NotPrivileged));
    }
    // the rules for holding the rank (owner, 2026-12-03): who may give
    // it, and what the person needs
    let facts = rank_facts(db, staff, &target.id, stored.as_ref(), &before).await?;
    if let Err(denied) = check_rank_rules(rank, data.give, &facts) {
        let mut record = record;
        record.summary = Some(format!("{} ({denied:?})", record.summary.unwrap_or_default()));
        record_platform_audit(db, record, AuditOutcome::Denied).await?;
        return Err(create_error!(FailedValidation {
            error: format!("rank rule: {denied:?}")
        }));
    }
    let roles_change = roles_before != roles_after;
    if roles_change {
        // a disabled grant is switched on again only in the console
        if grant.as_ref().is_some_and(|g| g.disabled) {
            return Err(create_error!(FailedValidation {
                error: "this staff access is disabled: switch it on again in the console first".to_string()
            }));
        }
        // platform power only with an authenticator app (two-factor)
        if !roles_after.is_empty() {
            totp_secret(db, &target.id).await?;
        }
    }

    // the ranks, then the grant; no change without its record
    let ranks = StaffRanks {
        id: target.id.clone(),
        ranks: after.clone(),
        version: stored.as_ref().map(|r| r.version).unwrap_or(0) + 1,
        updated_at: staff.now,
        updated_by: staff.user.id.clone(),
        // time on the team runs from the first rank, while any is held
        since: if after.is_empty() {
            None
        } else {
            stored
                .as_ref()
                .and_then(|r| r.since)
                .filter(|_| !before.is_empty())
                .or(Some(staff.now))
        },
        identity_checked: stored.as_ref().and_then(|r| r.identity_checked.clone()),
    };
    if !db.save_staff_ranks(&ranks, stored.as_ref().map(|r| r.version)).await? {
        return Err(create_error!(InvalidOperation));
    }
    let mut saved_grant: Option<StaffGrant> = None;
    if roles_change {
        let expected = grant.as_ref().map(|g| g.version);
        let mut next = StaffGrant {
            id: target.id.clone(),
            roles: roles_after.clone(),
            disabled: false,
            expires_at: grant.as_ref().and_then(|g| g.expires_at),
            last_totp_step: grant.as_ref().map(|g| g.last_totp_step).unwrap_or(0),
            version: expected.unwrap_or(0) + 1,
            updated_at: staff.now,
            updated_by: staff.user.id.clone(),
            active_since: None,
            activated_by: None,
        };
        next.carry_activation(grant.as_ref(), staff.now, &staff.user.id);
        if !db.save_staff_grant(&next, expected).await? {
            undo_ranks(db, stored.as_ref(), &ranks).await?;
            return Err(create_error!(InvalidOperation));
        }
        saved_grant = Some(next);
    }
    if let Err(error) = record_platform_audit(db, record, AuditOutcome::Success).await {
        if let Some(next) = &saved_grant {
            undo_grant(db, grant.as_ref(), next).await?;
        }
        undo_ranks(db, stored.as_ref(), &ranks).await?;
        return Err(error);
    }
    if let Some(next) = &saved_grant {
        // new power or less of it: signed in again with it
        db.revoke_staff_sessions_for_user(&target.id, staff.now).await?;
        if next.roles.is_empty() {
            revolt_database::end_staff_badge_with_grant(db, &staff.user.id, &target.id, &reason)
                .await?;
        }
    }
    Ok(RankDone {
        user_id: target.id,
        ranks: after,
        roles: roles_after.iter().map(|r| r.name().to_string()).collect(),
    })
}

const DAY_MS: i64 = 24 * 60 * 60 * 1000;

/// What the rank rules need to know, read now
async fn rank_facts(
    db: &Database,
    staff: &StaffContext,
    target_id: &str,
    stored: Option<&StaffRanks>,
    before: &[String],
) -> Result<RankFacts> {
    let account = db.fetch_account(target_id).await.ok();
    Ok(RankFacts {
        actor_owner: staff.grant.is_owner(staff.now),
        actor_leads: leads(db, staff).await?,
        target_adult: account
            .as_ref()
            .is_some_and(|a| a.age_band() == AgeBand::AdultDeclared),
        target_identity_verified: stored.is_some_and(|r| r.identity_checked.is_some()),
        target_totp: totp_secret(db, target_id).await.is_ok(),
        target_team_days: stored
            .and_then(|r| r.since)
            .filter(|_| !before.is_empty())
            .map(|since| (staff.now - since).max(0) / DAY_MS)
            .unwrap_or(0),
    })
}

async fn undo_ranks(db: &Database, old: Option<&StaffRanks>, saved: &StaffRanks) -> Result<()> {
    let mut back = old.cloned().unwrap_or(StaffRanks {
        id: saved.id.clone(),
        ranks: vec![],
        version: 0,
        updated_at: saved.updated_at,
        updated_by: saved.updated_by.clone(),
        since: None,
        identity_checked: None,
    });
    back.version = saved.version + 1;
    db.save_staff_ranks(&back, Some(saved.version)).await?;
    Ok(())
}

async fn undo_grant(db: &Database, old: Option<&StaffGrant>, saved: &StaffGrant) -> Result<()> {
    let mut back = match old {
        Some(old) => old.clone(),
        None => {
            let mut empty = saved.clone();
            empty.roles = vec![];
            empty
        }
    };
    back.version = saved.version + 1;
    db.save_staff_grant(&back, Some(saved.version)).await?;
    Ok(())
}

/// One rank of the ladder, for the bot
#[derive(Serialize, Debug, PartialEq)]
pub struct RankInfo {
    pub key: &'static str,
    pub name: &'static str,
    pub level: u8,
    pub depts: Vec<&'static str>,
    pub roles: Vec<&'static str>,
    /// `open` (anyone may apply) or `appointed` (owner or Leadership only)
    pub class: &'static str,
    /// Needs 18 or older
    pub adult: bool,
    /// Can be given now (billing and retired ranks can't)
    pub assignable: bool,
    /// The panel's group: `leadership`, `safety`, `support`, `review`,
    /// `community` or `engineering`
    pub section: &'static str,
    /// Who may give it: `owner` first (an Owner gives every rank), then
    /// the keys of the ranks that may, by the ladder and the rank rules.
    /// Empty when nobody may (billing and retired ranks).
    pub who_grants: Vec<&'static str>,
    /// The platform permissions its roles carry
    pub permissions: Vec<&'static str>,
}

/// The panel's group of a rank, from its parts of Zrzur
pub fn rank_section(rank: &TeamRank) -> &'static str {
    if rank.key == "leadership" {
        return "leadership";
    }
    match rank.depts.first().copied().unwrap_or("all") {
        "safety" => "safety",
        "support" => "support",
        "designs" | "discover" => "review",
        "developers" => "engineering",
        "community" | "translation" => "community",
        _ => "leadership",
    }
}

/// Who may give `rank`: an Owner, and every assignable rank that manages
/// it and may give it under the rank rules (an appointed rank: Leadership
/// only; Leadership itself: the Owner only)
pub fn who_grants(rank: &TeamRank) -> Vec<&'static str> {
    if !rank.assignable {
        return vec![];
    }
    let mut out = vec!["owner"];
    if rank.key == "leadership" {
        return out;
    }
    for giver in TEAM_RANKS.iter().filter(|g| g.assignable) {
        if !manages_rank(false, &[giver.key.to_string()], rank.key) {
            continue;
        }
        if rank.class == RankClass::Appointed && giver.key != "leadership" {
            continue;
        }
        out.push(giver.key);
    }
    out
}

/// Who holds which ranks
#[derive(Serialize, Debug, PartialEq)]
pub struct RankHolder {
    pub user: String,
    pub ranks: Vec<String>,
    /// Their platform access is on now
    pub active: bool,
}

#[derive(Serialize, Debug, PartialEq)]
pub struct RanksFeed {
    pub ladder: Vec<RankInfo>,
    pub members: Vec<RankHolder>,
    /// The owners (an active Owner grant): above every rank
    pub owners: Vec<String>,
}

pub fn ladder_info() -> Vec<RankInfo> {
    TEAM_RANKS
        .iter()
        .map(|r| RankInfo {
            key: r.key,
            name: r.name,
            level: r.level,
            depts: r.depts.to_vec(),
            roles: rank_roles(&[r.key.to_string()]).iter().map(|role| role.name()).collect(),
            class: match r.class {
                RankClass::Open => "open",
                RankClass::Appointed => "appointed",
            },
            adult: r.adult || r.class == RankClass::Appointed,
            assignable: r.assignable,
            section: rank_section(r),
            who_grants: who_grants(r),
            permissions: staff_role_permissions(r.roles.iter())
                .into_iter()
                .map(|p| p.name())
                .collect(),
        })
        .collect()
}

pub async fn ranks_feed(db: &Database, now: i64) -> Result<RanksFeed> {
    let grants = db.fetch_staff_grants().await?;
    let active = |user: &str| grants.iter().any(|g| g.id == user && g.is_active(now));
    let members = db
        .fetch_all_staff_ranks()
        .await?
        .into_iter()
        .filter(|r| !r.ranks.is_empty())
        .map(|r| RankHolder {
            active: active(&r.id),
            user: r.id,
            ranks: r.ranks,
        })
        .collect();
    let owners = grants
        .iter()
        .filter(|g| g.is_owner(now))
        .map(|g| g.id.clone())
        .collect();
    Ok(RanksFeed {
        ladder: ladder_info(),
        members,
        owners,
    })
}

/// # The ladder and who holds what (admin panel)
#[get("/ranks")]
pub async fn ranks(db: &State<Database>, staff: StaffContext) -> Result<Json<RanksFeed>> {
    staff.require(db, StaffPermission::StaffRead).await?;
    Ok(Json(ranks_feed(db, staff.now).await?))
}

/// # Give or take a rank (admin panel)
///
/// The same rules as the desk: a fresh code, who manages the rank, and
/// what the person needs for it.
#[post("/members/<id>/ranks", data = "<data>")]
pub async fn set_rank(
    db: &State<Database>,
    staff: StaffContext,
    id: &str,
    data: Form<DataRank, may::GiveRanks>,
) -> Result<Json<RankDone>> {
    Ok(Json(set_rank_core(db, &staff, id, data.into_inner()).await?))
}

/// An identity check: done (`checked: true`) or withdrawn
#[derive(Deserialize, Debug, Clone)]
pub struct DataIdentityCheck {
    pub checked: bool,
    pub reason: String,
}

/// # Record an identity check (admin panel)
///
/// The owner or Leadership saw an identity document showing who the person
/// is and that they are 18 or older. Only that it was checked is kept,
/// never the document. The person's "About you" must say 18 or older too.
#[post("/members/<id>/identity-check", data = "<data>")]
pub async fn identity_check(
    db: &State<Database>,
    staff: StaffContext,
    id: &str,
    data: Form<DataIdentityCheck, may::Lead>,
) -> Result<Json<Option<StaffIdentityCheck>>> {
    let data = data.into_inner();
    let mut record = staff.record(
        if data.checked { "staff.identity.check" } else { "staff.identity.uncheck" },
        Some(StaffPermission::StaffRead),
    );
    record.target_kind = Some("user".to_string());
    record.target_id = Some(id.to_string());
    if !leads(db, &staff).await? || staff.user.id == id {
        record.summary = Some("owner or Leadership only, never oneself".to_string());
        record_platform_audit(db, record, AuditOutcome::Denied).await?;
        return Err(create_error!(NotPrivileged));
    }
    if !staff.stepped_up() {
        let mut missing = staff.record("staff.step_up.missing", None);
        missing.summary = Some(staff.path.clone());
        record_platform_audit(db, missing, AuditOutcome::Denied).await?;
        return Err(create_error!(NotElevated));
    }
    record.reason = Some(reason(&data.reason)?);
    let target = db.fetch_user(id).await?;
    if target.bot.is_some() {
        return Err(create_error!(IsBot));
    }
    if data.checked {
        let adult_identity = db
            .fetch_team_identity(id)
            .await?
            .is_some_and(|identity| identity.age >= 18);
        let adult_account = db
            .fetch_account(id)
            .await
            .is_ok_and(|a| a.age_band() == AgeBand::AdultDeclared);
        if !adult_identity || !adult_account {
            return Err(create_error!(FailedValidation {
                error: "the person's About you and account must both say 18 or older".to_string()
            }));
        }
    }
    let stored = db.fetch_staff_ranks(id).await?;
    let check = data.checked.then(|| StaffIdentityCheck {
        by: staff.user.id.clone(),
        at: staff.now,
    });
    let next = StaffRanks {
        id: id.to_string(),
        ranks: stored.as_ref().map(|r| r.ranks.clone()).unwrap_or_default(),
        version: stored.as_ref().map(|r| r.version).unwrap_or(0) + 1,
        updated_at: staff.now,
        updated_by: staff.user.id.clone(),
        since: stored.as_ref().and_then(|r| r.since),
        identity_checked: check.clone(),
    };
    super::audited::audited(db, record, async {
        if db.save_staff_ranks(&next, stored.as_ref().map(|r| r.version)).await? {
            Ok(())
        } else {
            Err(create_error!(InvalidOperation))
        }
    })
    .await?;
    Ok(Json(check))
}

/// # Zrzur Desk: the team's ranks
///
/// The ladder, who holds which ranks and who the owners are, for the desk
/// bot to keep the staff servers' roles to them. User ids and rank keys
/// only.
#[get("/desk/ranks")]
pub async fn desk_ranks(
    db: &rocket::State<Database>,
    user: revolt_database::User,
) -> Result<Json<RanksFeed>> {
    super::desk::settings(&user).await?;
    Ok(Json(ranks_feed(db, revolt_database::staff_now()).await?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranks_stay_in_ladder_order() {
        let before = vec!["trial".to_string(), "support".to_string()];
        assert_eq!(ranks_after(&before, "leadership", true), vec!["leadership", "support", "trial"]);
        assert_eq!(ranks_after(&before, "trial", false), vec!["support"]);
        assert_eq!(ranks_after(&before, "support", true), vec!["support", "trial"]);
    }

    #[test]
    fn the_feed_lists_every_rank_with_its_roles() {
        let ladder = ladder_info();
        assert_eq!(ladder.len(), TEAM_RANKS.len());
        let lead = ladder.iter().find(|r| r.key == "leadership").unwrap();
        assert!(lead.roles.contains(&"trust_safety") && !lead.roles.contains(&"owner"));
        // the community moderator acts on reports only (no suspensions)
        let moderator = ladder.iter().find(|r| r.key == "moderator").unwrap();
        assert_eq!(moderator.roles, vec!["moderator"]);
        // a translator has no power on the platform
        let translator = ladder.iter().find(|r| r.key == "translator").unwrap();
        assert!(translator.roles.is_empty());
    }
}
