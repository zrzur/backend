//! The team's ranks: one ladder for all of Zrzur (owner, 2026-11-30).
//!
//! A rank is what a person is on the team (Leadership, Head of Support,
//! Reviewer, Trial...). It is the same thing in Haris (the staff bot), in
//! every staff server's roles and here, and it gives the staff roles below
//! (`TeamRank::roles`). The ladder is code, like the roles: a changed
//! document can't widen what a rank means.
//!
//! Levels: the owner (an `Owner` grant) is above everyone; 1 Leadership,
//! 2 the heads, 3 senior staff, 4 staff, 5 trial. A rank manages the ranks
//! strictly below it that share one of its parts (a trial belongs to every
//! part); Leadership manages every rank below it. Only levels 1 to 3 manage.
//!
//! Pure functions, so routes, the desk and tests use the same rules.

use std::collections::BTreeSet;

use crate::{staff_role_permissions, StaffPermission, StaffRole};

/// One rank of the ladder
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TeamRank {
    pub key: &'static str,
    pub name: &'static str,
    pub level: u8,
    /// The parts of Zrzur it works in; `all` is every part
    pub depts: &'static [&'static str],
    /// The staff roles it gives on the platform
    pub roles: &'static [StaffRole],
}

use StaffRole as R;

const fn rank(
    key: &'static str,
    name: &'static str,
    level: u8,
    depts: &'static [&'static str],
    roles: &'static [StaffRole],
) -> TeamRank {
    TeamRank {
        key,
        name,
        level,
        depts,
        roles,
    }
}

/// The ladder, highest first. Haris reads it from `/staff/desk/ranks`.
pub const TEAM_RANKS: &[TeamRank] = &[
    // full authority without approvals, the Owner role aside
    rank(
        "leadership",
        "Leadership",
        1,
        &["all"],
        &[
            R::Security,
            R::Operations,
            R::TrustSafety,
            R::SeniorSupport,
            R::Billing,
            R::Auditor,
            R::Reviewer,
        ],
    ),
    rank("team_lead", "Team Lead", 2, &["team", "translation"], &[]),
    rank(
        "head_trust_safety",
        "Head of Trust & Safety",
        2,
        &["safety"],
        &[R::TrustSafety],
    ),
    rank(
        "head_support",
        "Head of Support",
        2,
        &["support", "billing"],
        &[R::Support],
    ),
    rank("designs_lead", "Designs Lead", 2, &["designs"], &[R::Reviewer]),
    rank(
        "developers_lead",
        "Developers Lead",
        2,
        &["developers"],
        &[R::Reviewer],
    ),
    rank("discover_lead", "Discover Lead", 2, &["discover"], &[R::Reviewer]),
    rank("senior_moderator", "Senior Moderator", 3, &["safety"], &[]),
    // badges stay with Leadership: Support's roles, not Senior Support's
    rank("senior_support", "Senior Support", 3, &["support"], &[R::Support]),
    rank(
        "senior_reviewer",
        "Senior Reviewer",
        3,
        &["designs", "developers", "discover"],
        &[R::Reviewer],
    ),
    rank("trust_safety", "Trust & Safety", 4, &["safety"], &[R::TrustSafety]),
    rank(
        "reviewer",
        "Reviewer",
        4,
        &["designs", "developers", "discover"],
        &[R::Reviewer],
    ),
    rank("support", "Support", 4, &["support"], &[R::Support]),
    rank("billing", "Billing", 4, &["billing"], &[R::Billing]),
    rank("moderator", "Community Moderator", 4, &["safety"], &[]),
    rank("translator", "Translator", 4, &["translation"], &[]),
    rank("trial", "Trial", 5, &["all"], &[]),
];

/// At most this many ranks per person
pub const MAX_RANKS: usize = 6;

pub fn team_rank(key: &str) -> Option<&'static TeamRank> {
    TEAM_RANKS.iter().find(|r| r.key == key)
}

fn share_part(a: &TeamRank, b: &TeamRank) -> bool {
    a.depts.contains(&"all")
        || b.depts.contains(&"all")
        || a.depts.iter().any(|d| b.depts.contains(d))
}

/// May someone holding `held` give or take `target`? (`owner`: an Owner
/// grant, who manages every rank.)
pub fn manages_rank(owner: bool, held: &[String], target: &str) -> bool {
    let Some(target) = team_rank(target) else {
        return false;
    };
    if owner {
        return true;
    }
    held.iter().filter_map(|key| team_rank(key)).any(|mine| {
        mine.level < target.level
            && mine.level <= 3
            && (mine.level == 1 || share_part(mine, target))
    })
}

/// The staff roles these ranks give, sorted, once each
pub fn rank_roles(keys: &[String]) -> Vec<StaffRole> {
    let set: BTreeSet<StaffRole> = keys
        .iter()
        .filter_map(|key| team_rank(key))
        .flat_map(|r| r.roles.iter().copied())
        .collect();
    set.into_iter().collect()
}

/// The roles a grant holds after its ranks change from `before` to
/// `after`: roles given some other way (the console, the command line) are
/// kept; the old ranks' roles are replaced by the new ranks'.
pub fn roles_after_ranks(current: &[StaffRole], before: &[String], after: &[String]) -> Vec<StaffRole> {
    let old: BTreeSet<StaffRole> = rank_roles(before).into_iter().collect();
    let mut out: BTreeSet<StaffRole> = current.iter().copied().filter(|r| !old.contains(r)).collect();
    out.extend(rank_roles(after));
    out.into_iter().collect()
}

/// Why a rank change was refused
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RankChangeDenied {
    /// Nobody changes their own rank
    SelfChange,
    /// The owner's ranks and roles are the command line's alone
    OwnerTarget,
    UnknownRank,
    TooManyRanks,
    /// The actor doesn't manage one of the ranks given or taken
    NotTheirRank,
    /// The roles that change carry a permission the actor doesn't hold
    BeyondOwnPermissions,
}

/// One rank change, for `check_rank_change`
pub struct RankChange<'a> {
    pub actor_id: &'a str,
    pub actor_owner: bool,
    pub actor_ranks: &'a [String],
    pub actor_permissions: &'a BTreeSet<StaffPermission>,
    pub target_id: &'a str,
    pub target_owner: bool,
    pub before: &'a [String],
    pub after: &'a [String],
    pub roles_before: &'a [StaffRole],
    pub roles_after: &'a [StaffRole],
}

/// Check a rank change. The owner may give or take any rank; anyone else
/// only ranks they manage, and only roles whose every permission they hold
/// (nobody hands out more than they have). The Owner role is never touched.
pub fn check_rank_change(change: &RankChange) -> Result<(), RankChangeDenied> {
    if change.actor_id == change.target_id {
        return Err(RankChangeDenied::SelfChange);
    }
    if change.target_owner
        || change.roles_before.contains(&StaffRole::Owner) != change.roles_after.contains(&StaffRole::Owner)
    {
        return Err(RankChangeDenied::OwnerTarget);
    }
    if change.after.iter().any(|key| team_rank(key).is_none()) {
        return Err(RankChangeDenied::UnknownRank);
    }
    if change.after.len() > MAX_RANKS {
        return Err(RankChangeDenied::TooManyRanks);
    }
    let before: BTreeSet<&String> = change.before.iter().collect();
    let after: BTreeSet<&String> = change.after.iter().collect();
    for key in before.symmetric_difference(&after) {
        if !manages_rank(change.actor_owner, change.actor_ranks, key) {
            return Err(RankChangeDenied::NotTheirRank);
        }
    }
    if !change.actor_owner {
        let old: BTreeSet<StaffRole> = change.roles_before.iter().copied().collect();
        let new: BTreeSet<StaffRole> = change.roles_after.iter().copied().collect();
        let touched = staff_role_permissions(old.symmetric_difference(&new));
        if !touched.is_subset(change.actor_permissions) {
            return Err(RankChangeDenied::BeyondOwnPermissions);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(list: &[&str]) -> Vec<String> {
        list.iter().map(|k| k.to_string()).collect()
    }

    #[test]
    fn the_ladder_is_whole() {
        let mut seen = BTreeSet::new();
        for rank in TEAM_RANKS {
            assert!(seen.insert(rank.key), "{} twice", rank.key);
            assert!((1..=5).contains(&rank.level), "{}", rank.key);
            assert!(!rank.depts.is_empty(), "{}", rank.key);
            assert!(!rank.roles.contains(&StaffRole::Owner), "{} gives Owner", rank.key);
        }
        // highest first
        assert!(TEAM_RANKS.windows(2).all(|w| w[0].level <= w[1].level));
    }

    #[test]
    fn who_manages_whom() {
        assert!(manages_rank(true, &[], "leadership"));
        assert!(manages_rank(false, &keys(&["leadership"]), "head_support"));
        assert!(!manages_rank(false, &keys(&["leadership"]), "leadership"));
        assert!(manages_rank(false, &keys(&["head_trust_safety"]), "moderator"));
        assert!(manages_rank(false, &keys(&["head_trust_safety"]), "trial"));
        assert!(!manages_rank(false, &keys(&["head_trust_safety"]), "support"));
        assert!(manages_rank(false, &keys(&["senior_support"]), "support"));
        assert!(!manages_rank(false, &keys(&["senior_support"]), "billing"));
        assert!(!manages_rank(false, &keys(&["support"]), "trial"));
        assert!(!manages_rank(true, &[], "nonsense"));
    }

    #[test]
    fn roles_given_another_way_are_kept() {
        let current = vec![StaffRole::Analyst, StaffRole::Support];
        let after = roles_after_ranks(&current, &keys(&["support"]), &keys(&["reviewer"]));
        assert_eq!(after, vec![StaffRole::Analyst, StaffRole::Reviewer]);
        assert_eq!(roles_after_ranks(&after, &keys(&["reviewer"]), &[]), vec![StaffRole::Analyst]);
    }

    fn change<'a>(
        actor_ranks: &'a [String],
        perms: &'a BTreeSet<StaffPermission>,
        before: &'a [String],
        after: &'a [String],
        roles_before: &'a [StaffRole],
        roles_after: &'a [StaffRole],
    ) -> RankChange<'a> {
        RankChange {
            actor_id: "a",
            actor_owner: false,
            actor_ranks,
            actor_permissions: perms,
            target_id: "t",
            target_owner: false,
            before,
            after,
            roles_before,
            roles_after,
        }
    }

    #[test]
    fn a_head_gives_their_own_ranks_and_nothing_more() {
        let held = keys(&["head_trust_safety"]);
        let perms = staff_role_permissions(&[StaffRole::TrustSafety]);
        let after = keys(&["moderator"]);
        assert_eq!(check_rank_change(&change(&held, &perms, &[], &after, &[], &[])), Ok(()));
        let ts = keys(&["trust_safety"]);
        let roles = [StaffRole::TrustSafety];
        assert_eq!(check_rank_change(&change(&held, &perms, &[], &ts, &[], &roles)), Ok(()));
        let support = keys(&["support"]);
        assert_eq!(
            check_rank_change(&change(&held, &perms, &[], &support, &[], &[StaffRole::Support])),
            Err(RankChangeDenied::NotTheirRank)
        );
        // Leadership with fewer permissions than the roles it gives: refused
        let lead = keys(&["leadership"]);
        let few = staff_role_permissions(&[StaffRole::Support]);
        assert_eq!(
            check_rank_change(&change(&lead, &few, &[], &ts, &[], &roles)),
            Err(RankChangeDenied::BeyondOwnPermissions)
        );
        let unknown = keys(&["emperor"]);
        assert_eq!(
            check_rank_change(&change(&lead, &perms, &[], &unknown, &[], &[])),
            Err(RankChangeDenied::UnknownRank)
        );
    }

    #[test]
    fn nobody_touches_themselves_or_the_owner() {
        let perms = BTreeSet::new();
        let after = keys(&["trial"]);
        let mut own = change(&[], &perms, &[], &after, &[], &[]);
        own.actor_owner = true;
        own.target_id = "a";
        assert_eq!(check_rank_change(&own), Err(RankChangeDenied::SelfChange));
        let mut owner = change(&[], &perms, &[], &after, &[], &[]);
        owner.actor_owner = true;
        owner.target_owner = true;
        assert_eq!(check_rank_change(&owner), Err(RankChangeDenied::OwnerTarget));
    }
}
