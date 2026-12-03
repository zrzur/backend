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

/// How someone comes to hold a rank (owner, 2026-12-03)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RankClass {
    /// Anyone may apply: small powers, no personal data
    Open,
    /// Given only by the owner or Leadership, never applied for: 18 or
    /// older with a verified identity, two-factor on, and 90 days on the
    /// team (the owner may waive the days, nothing else)
    Appointed,
}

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
    pub class: RankClass,
    /// Needs a declared age of 18 or more even when open (moderation:
    /// reports can hold adult content). Appointed ranks always do.
    pub adult: bool,
    /// Can be given now. Billing ranks stay off (billing is the owner's
    /// alone, owner 2026-12-03); retired ranks are kept so the people who
    /// hold them can be read and moved, never given again.
    pub assignable: bool,
}

use StaffRole as R;

const fn make(
    key: &'static str,
    name: &'static str,
    level: u8,
    depts: &'static [&'static str],
    roles: &'static [StaffRole],
    class: RankClass,
    adult: bool,
    assignable: bool,
) -> TeamRank {
    TeamRank {
        key,
        name,
        level,
        depts,
        roles,
        class,
        adult,
        assignable,
    }
}

/// Open to applications
const fn open(
    key: &'static str,
    name: &'static str,
    level: u8,
    depts: &'static [&'static str],
    roles: &'static [StaffRole],
) -> TeamRank {
    make(key, name, level, depts, roles, RankClass::Open, false, true)
}

/// Open to applications from adults only
const fn open_adult(
    key: &'static str,
    name: &'static str,
    level: u8,
    depts: &'static [&'static str],
    roles: &'static [StaffRole],
) -> TeamRank {
    make(key, name, level, depts, roles, RankClass::Open, true, true)
}

/// By appointment only
const fn appointed(
    key: &'static str,
    name: &'static str,
    level: u8,
    depts: &'static [&'static str],
    roles: &'static [StaffRole],
) -> TeamRank {
    make(key, name, level, depts, roles, RankClass::Appointed, true, true)
}

/// Not given to anyone for now (billing)
const fn frozen(
    key: &'static str,
    name: &'static str,
    level: u8,
    depts: &'static [&'static str],
    roles: &'static [StaffRole],
) -> TeamRank {
    make(key, name, level, depts, roles, RankClass::Appointed, true, false)
}

/// From the first ladder: still read, never given again
const fn retired(
    key: &'static str,
    name: &'static str,
    level: u8,
    depts: &'static [&'static str],
    roles: &'static [StaffRole],
) -> TeamRank {
    make(key, name, level, depts, roles, RankClass::Appointed, true, false)
}

/// The ladder, highest first. Haris reads it from `/staff/desk/ranks`.
///
/// Every department has the same steps: trial (5), member (4), senior (3),
/// head (2); all heads answer to Leadership (1), Leadership to the owner.
/// New ranks carry no staff role until their own narrow permissions exist
/// (plan step 2b): a role is a wide set of powers, and a reviewer of
/// designs must not decide Discover by way of it.
pub const TEAM_RANKS: &[TeamRank] = &[
    // full authority without approvals, the Owner role and billing aside
    appointed(
        "leadership",
        "Leadership",
        1,
        &["all"],
        &[
            R::Security,
            R::Operations,
            R::TrustSafety,
            R::SeniorSupport,
            R::Auditor,
            R::Reviewer,
        ],
    ),
    // heads
    appointed("team_lead", "Team Lead", 2, &["team"], &[]),
    appointed("head_trust_safety", "Head of Trust & Safety", 2, &["safety"], &[R::TrustSafety]),
    appointed("head_support", "Head of Support", 2, &["support"], &[R::Support]),
    appointed("designs_lead", "Designs Lead", 2, &["designs"], &[R::Reviewer]),
    appointed("developers_lead", "Developers Lead", 2, &["developers"], &[R::Reviewer]),
    appointed("discover_lead", "Discover Lead", 2, &["discover"], &[R::Reviewer]),
    appointed("community_lead", "Community Lead", 2, &["community"], &[]),
    appointed("translation_lead", "Translation Lead", 2, &["translation"], &[]),
    frozen("billing_lead", "Billing Lead", 2, &["billing"], &[R::Billing]),
    // seniors
    appointed("senior_moderator", "Senior Moderator", 3, &["safety"], &[]),
    // badges stay with Leadership: Support's roles, not Senior Support's
    appointed("senior_support", "Senior Support", 3, &["support"], &[R::Support]),
    appointed("senior_design_reviewer", "Senior Design Reviewer", 3, &["designs"], &[]),
    appointed("senior_bot_reviewer", "Senior Bot Reviewer", 3, &["developers"], &[]),
    appointed("senior_discover_reviewer", "Senior Discover Reviewer", 3, &["discover"], &[]),
    appointed("senior_community", "Senior Community Manager", 3, &["community"], &[]),
    appointed("senior_translator", "Senior Translator", 3, &["translation"], &[]),
    frozen("senior_billing", "Senior Billing", 3, &["billing"], &[R::Billing]),
    retired(
        "senior_reviewer",
        "Senior Reviewer",
        3,
        &["designs", "developers", "discover"],
        &[R::Reviewer],
    ),
    // members
    open_adult("moderator", "Moderator", 4, &["safety"], &[]),
    open("support", "Support Agent", 4, &["support"], &[R::Support]),
    open("design_reviewer", "Design Reviewer", 4, &["designs"], &[]),
    open("bot_reviewer", "Bot Reviewer", 4, &["developers"], &[]),
    open("discover_reviewer", "Discover Reviewer", 4, &["discover"], &[]),
    appointed("community_writer", "Community Writer", 4, &["community"], &[]),
    open("translator", "Translator", 4, &["translation"], &[]),
    frozen("billing", "Billing Agent", 4, &["billing"], &[R::Billing]),
    retired("trust_safety", "Trust & Safety", 4, &["safety"], &[R::TrustSafety]),
    retired(
        "reviewer",
        "Reviewer",
        4,
        &["designs", "developers", "discover"],
        &[R::Reviewer],
    ),
    // trial
    open_adult("trial_moderator", "Trial Moderator", 5, &["safety"], &[]),
    open("trial_helper", "Trial Helper", 5, &["support"], &[]),
    open("trial_design_reviewer", "Trial Design Reviewer", 5, &["designs"], &[]),
    open("trial_bot_reviewer", "Trial Bot Reviewer", 5, &["developers"], &[]),
    open("trial_discover_reviewer", "Trial Discover Reviewer", 5, &["discover"], &[]),
    open("trial_writer", "Trial Writer", 5, &["community"], &[]),
    open("trial_translator", "Trial Translator", 5, &["translation"], &[]),
    retired("trial", "Trial", 5, &["all"], &[]),
];

/// Days on the team before an appointed rank (the owner may waive them)
pub const APPOINTED_MIN_TEAM_DAYS: i64 = 90;

/// What `check_rank_rules` needs to know about one change
#[derive(Debug, Clone, Copy, Default)]
pub struct RankFacts {
    /// The actor holds an Owner grant
    pub actor_owner: bool,
    /// The actor is an owner or holds Leadership
    pub actor_leads: bool,
    /// The person's account says 18 or older
    pub target_adult: bool,
    /// The person's identity was checked by the owner or Leadership and
    /// says 18 or older
    pub target_identity_verified: bool,
    /// Two-factor (an authenticator app) is on
    pub target_totp: bool,
    /// Whole days since the person first held a rank (0: none or unknown)
    pub target_team_days: i64,
}

/// Why `check_rank_rules` refused
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RankRuleDenied {
    /// Billing and retired ranks are given to nobody
    NotAssignable,
    /// Leadership is given and taken by an owner only
    OwnerOnly,
    /// An appointed rank is given and taken by an owner or Leadership only
    LeadersOnly,
    NeedsTwoFactor,
    NeedsAdult,
    NeedsVerifiedIdentity,
    NeedsTeamDays,
}

/// The rules for holding `rank` (owner, 2026-12-03), on top of who may
/// change it (`check_rank_change`). Taking a rank only needs the right
/// actor: nobody is kept in a rank by these rules.
pub fn check_rank_rules(rank: &TeamRank, give: bool, facts: &RankFacts) -> Result<(), RankRuleDenied> {
    if rank.key == "leadership" && !facts.actor_owner {
        return Err(RankRuleDenied::OwnerOnly);
    }
    if rank.class == RankClass::Appointed && !facts.actor_leads {
        return Err(RankRuleDenied::LeadersOnly);
    }
    if !give {
        return Ok(());
    }
    if !rank.assignable {
        return Err(RankRuleDenied::NotAssignable);
    }
    if !facts.target_totp {
        return Err(RankRuleDenied::NeedsTwoFactor);
    }
    if (rank.adult || rank.class == RankClass::Appointed) && !facts.target_adult {
        return Err(RankRuleDenied::NeedsAdult);
    }
    if rank.class == RankClass::Appointed {
        if !facts.target_identity_verified {
            return Err(RankRuleDenied::NeedsVerifiedIdentity);
        }
        if !facts.actor_owner && facts.target_team_days < APPOINTED_MIN_TEAM_DAYS {
            return Err(RankRuleDenied::NeedsTeamDays);
        }
    }
    Ok(())
}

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

    fn facts() -> RankFacts {
        RankFacts {
            actor_owner: false,
            actor_leads: true,
            target_adult: true,
            target_identity_verified: true,
            target_totp: true,
            target_team_days: APPOINTED_MIN_TEAM_DAYS,
        }
    }

    #[test]
    fn every_department_has_its_whole_ladder() {
        for dept in ["safety", "support", "designs", "developers", "discover", "community", "translation"] {
            for level in 2..=5u8 {
                assert!(
                    TEAM_RANKS
                        .iter()
                        .any(|r| r.assignable && r.level == level && r.depts == [dept]),
                    "{dept} has no rank at level {level}"
                );
            }
        }
        // billing exists, and is given to nobody
        assert!(TEAM_RANKS.iter().any(|r| r.depts == ["billing"]));
        assert!(TEAM_RANKS.iter().filter(|r| r.depts == ["billing"]).all(|r| !r.assignable));
        // Leadership carries no billing power
        assert!(!team_rank("leadership").unwrap().roles.contains(&StaffRole::Billing));
        // heads and seniors are appointed; trial ranks are open
        for rank in TEAM_RANKS {
            if rank.level <= 3 {
                assert_eq!(rank.class, RankClass::Appointed, "{}", rank.key);
            }
            if rank.level == 5 && rank.assignable {
                assert_eq!(rank.class, RankClass::Open, "{}", rank.key);
            }
        }
    }

    #[test]
    fn rules_for_open_ranks() {
        let helper = team_rank("trial_helper").unwrap();
        let mut f = facts();
        f.actor_leads = false;
        f.target_identity_verified = false;
        f.target_team_days = 0;
        f.target_adult = false;
        assert_eq!(check_rank_rules(helper, true, &f), Ok(()));
        f.target_totp = false;
        assert_eq!(check_rank_rules(helper, true, &f), Err(RankRuleDenied::NeedsTwoFactor));
        // moderation needs an adult, even on trial
        let mut f = facts();
        f.target_adult = false;
        assert_eq!(
            check_rank_rules(team_rank("trial_moderator").unwrap(), true, &f),
            Err(RankRuleDenied::NeedsAdult)
        );
    }

    #[test]
    fn rules_for_appointed_ranks() {
        let head = team_rank("head_support").unwrap();
        assert_eq!(check_rank_rules(head, true, &facts()), Ok(()));
        let mut f = facts();
        f.actor_leads = false;
        assert_eq!(check_rank_rules(head, true, &f), Err(RankRuleDenied::LeadersOnly));
        assert_eq!(check_rank_rules(head, false, &f), Err(RankRuleDenied::LeadersOnly));
        let mut f = facts();
        f.target_identity_verified = false;
        assert_eq!(check_rank_rules(head, true, &f), Err(RankRuleDenied::NeedsVerifiedIdentity));
        let mut f = facts();
        f.target_adult = false;
        assert_eq!(check_rank_rules(head, true, &f), Err(RankRuleDenied::NeedsAdult));
        // too new: Leadership may not, the owner may waive the days only
        let mut f = facts();
        f.target_team_days = 10;
        assert_eq!(check_rank_rules(head, true, &f), Err(RankRuleDenied::NeedsTeamDays));
        f.actor_owner = true;
        assert_eq!(check_rank_rules(head, true, &f), Ok(()));
        f.target_identity_verified = false;
        assert_eq!(check_rank_rules(head, true, &f), Err(RankRuleDenied::NeedsVerifiedIdentity));
    }

    #[test]
    fn leadership_billing_and_retired_ranks() {
        let lead = team_rank("leadership").unwrap();
        assert_eq!(check_rank_rules(lead, true, &facts()), Err(RankRuleDenied::OwnerOnly));
        let mut owner = facts();
        owner.actor_owner = true;
        assert_eq!(check_rank_rules(lead, true, &owner), Ok(()));
        for key in ["billing", "senior_billing", "billing_lead", "trial", "reviewer", "trust_safety"] {
            let rank = team_rank(key).unwrap();
            assert_eq!(check_rank_rules(rank, true, &owner), Err(RankRuleDenied::NotAssignable), "{key}");
            // a retired rank can still be taken away
            assert_eq!(check_rank_rules(rank, false, &owner), Ok(()), "{key}");
        }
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
