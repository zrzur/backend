//! The owners' own grant of a program badge.
//!
//! A program badge (Partner, Content Creator, Creator, ...) is normally given
//! only when its record backs it ([`crate::badge_eligibility`]): a plain
//! `badge give` keeps refusing without it. The owners may give one directly,
//! with two people: one staff Owner proposes, the other Owner confirms, both
//! with a fresh code, neither of them the person. The grant is recorded as
//! [`crate::BadgeSource::OwnerGrant`] with both owners' ids, so it is never mistaken
//! for a program-backed one. Nothing outside badges changes.

use crate::{BadgeDefinition, OwnerGrantRequest, OwnerGrantStatus, User};

/// The badges an owner grant may give: the ones `badge_eligibility` refuses
/// without their program application or record. No other badge.
pub const OWNER_GRANT_BADGES: [&str; 7] = [
    "partner",
    "content_creator",
    "creator",
    "super_creator",
    "verified_bot_developer",
    "elite_bug_hunter",
    "beta_veteran",
];

/// Whether an owner grant may give this badge (listed and not retired)
pub fn owner_grant_badge(definition: &BadgeDefinition) -> bool {
    OWNER_GRANT_BADGES.contains(&definition.id) && !definition.retired
}

/// Why this person can't get an owner grant: a bot, a deleted account, or
/// one of the two owners. `None`: they can.
pub fn owner_grant_subject_refusal(subject: &User, owners: &[&str]) -> Option<&'static str> {
    if subject.bot.is_some() {
        return Some("bot");
    }
    if subject.flags.unwrap_or_default() & revolt_models::v0::UserFlags::Deleted as i32 != 0 {
        return Some("deleted_account");
    }
    if owners.contains(&subject.id.as_str()) {
        return Some("self");
    }
    None
}

/// Whether a proposal still waits for the other owner
pub fn owner_grant_open(request: &OwnerGrantRequest, now: i64) -> bool {
    request.status == OwnerGrantStatus::Pending && now < request.expires_at
}

/// What the grant record keeps about where it came from: the proposal and
/// both owners
pub fn owner_grant_source_ref(request: &OwnerGrantRequest, confirmer: &str) -> String {
    format!(
        "owner_grant:{}:{}:{}",
        request.id, request.requested_by, confirmer
    )
}
