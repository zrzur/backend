//! Team ranks (owner, 2026-11-30): a rank is given or taken in one step
//! that also sets the platform staff roles it carries, with a fresh code,
//! the rank rules (`check_rank_change`) and one audit record. Haris reads
//! the ladder and who holds what from `/staff/desk/ranks` and keeps every
//! staff server's roles to it.
//!
//! Only through Zrzur Desk (`/desk-staff staff rank`): there is no console
//! route, so the presser is always a person with a desk session.

use revolt_database::{
    AuditOutcome, Database, RankChange, StaffGrant, StaffPermission, StaffRanks, StaffRole,
    TEAM_RANKS, check_rank_change, rank_roles, record_platform_audit, roles_after_ranks, team_rank,
};
use revolt_result::{Result, create_error};
use rocket::serde::json::Json;
use serde::Serialize;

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

async fn undo_ranks(db: &Database, old: Option<&StaffRanks>, saved: &StaffRanks) -> Result<()> {
    let mut back = old.cloned().unwrap_or(StaffRanks {
        id: saved.id.clone(),
        ranks: vec![],
        version: 0,
        updated_at: saved.updated_at,
        updated_by: saved.updated_by.clone(),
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
        let moderator = ladder.iter().find(|r| r.key == "moderator").unwrap();
        assert!(moderator.roles.is_empty());
    }
}
