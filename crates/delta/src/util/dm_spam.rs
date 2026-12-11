//! Spam folders and automatic limits on requests (proposal 0026, part 2;
//! `[features.dm_spam]`, off unless enabled).
//!
//! - A new message request or friend request is **marked spam** when its
//!   sender looks like a mass sender: the account is younger than
//!   `young_account_hours`, or sent more than `spam_after_daily` requests of
//!   that kind in 24 hours. A message request is also marked when the sender
//!   sends a link while it waits and their account is younger than
//!   `link_account_days`. Marked requests wait in the recipient's Spam
//!   folder and send no notification; accepting one clears the mark. These
//!   are written rules, not a model.
//! - Over the hourly or daily **soft limit** the next request needs a
//!   captcha (`VerificationRequired { requirement: "captcha" }`), only when a
//!   captcha is configured: without one the soft limit is not enforced.
//! - Over the daily **hard limit** the account gets **limited access** for
//!   `limited_hours`: an automatic Trust & Safety action
//!   ([`SafetyActionKind::LimitContact`]) with a statement of reasons, which
//!   staff can revoke and the person can appeal. While it lasts the person
//!   starts no message requests, sends no friend requests and adds nobody
//!   who is not a friend to a group (`ContactLimited { until }`). It never
//!   counts against standing.
//!
//! Bots, official accounts and privileged accounts are never counted.
//! Accepting a request, and writing to friends, never counts.

use std::time::Duration;

use revolt_config::config;
use revolt_database::{
    safety_now, Database, RatelimitClaim, RatelimitEvent, RatelimitEventType, User,
};
use revolt_models::v0::{
    default_territorial_scope, SafetyAction, SafetyActionBasis, SafetyActionKind, SafetyCategory,
    SafetyGround, SafetyTarget, SafetyTargetKind,
};
use revolt_result::{create_error, Result};
use ulid::Ulid;

use crate::util::on_heap::on_heap;

const HOUR: Duration = Duration::from_secs(60 * 60);
const DAY: Duration = Duration::from_secs(24 * 60 * 60);

/// What is being asked for
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestKind {
    /// A new conversation with someone who is not a friend
    Message,
    /// A friend request
    Friend,
}

/// What a person with limited access reads, and the facts of the statement
/// Kept in English on the action (for staff); the person reads it in their
/// language (`official::shown_text`)
pub const LIMIT_REASON: &str =
    "Too many message or friend requests in a short time. New requests are paused for a while.";
pub const LIMIT_FACTS: &str = "This account sent more message requests or friend requests in 24 hours than our limit allows. Sending many requests to people you don't know is how spam starts, so our systems paused new requests from this account for a while. Your friends, servers and conversations keep working. If this was a mistake, you can appeal.";

/// Whether the feature is on
pub async fn enabled() -> bool {
    config().await.features.dm_spam.enabled
}

/// Whether the account was made less than `hours` ago
pub fn younger_than(user: &User, hours: u64) -> bool {
    Ulid::from_string(&user.id)
        .ok()
        .and_then(|id| id.datetime().elapsed().ok())
        .is_some_and(|age| age < Duration::from_secs(hours * 3600))
}

/// Accounts whose requests are never counted or marked
fn exempt(user: &User) -> bool {
    user.bot.is_some() || user.official || user.privileged
}

/// When the person's limited access ends, if they have it now
pub async fn limited_until(db: &Database, user_id: &str) -> Result<Option<i64>> {
    let now = safety_now();
    Ok(db
        .fetch_safety_actions_for_user(user_id)
        .await?
        .into_iter()
        .filter(|action| {
            action.kind == SafetyActionKind::LimitContact
                && action.revoked.is_none()
                && action.subject_user_id.as_deref() == Some(user_id)
        })
        .filter_map(|action| action.expires_at)
        .filter(|until| *until > now)
        .max())
}

/// The window the hard limit counts in: a day, or only the time since staff
/// lifted a limited access within the last day (the requests before the
/// lift must not bring it straight back)
async fn hard_window(db: &Database, user_id: &str) -> Result<Duration> {
    let now = safety_now();
    let day = DAY.as_millis() as i64;
    let lifted = db
        .fetch_safety_actions_for_user(user_id)
        .await?
        .into_iter()
        .filter(|action| {
            action.kind == SafetyActionKind::LimitContact
                && action.subject_user_id.as_deref() == Some(user_id)
        })
        .filter_map(|action| action.revoked.map(|revoked| revoked.at))
        .max();
    Ok(match lifted {
        Some(at) if now - at < day => Duration::from_millis((now - at).max(0) as u64),
        _ => DAY,
    })
}

/// Refuse with `ContactLimited` while the person has limited access (no
/// effect when the feature is off)
pub async fn assert_not_limited(db: &Database, user: &User) -> Result<()> {
    if !enabled().await || exempt(user) {
        return Ok(());
    }
    match limited_until(db, &user.id).await? {
        Some(until) => Err(create_error!(ContactLimited { until })),
        None => Ok(()),
    }
}

/// A captcha is configured (without one there is nothing to ask for)
async fn captcha_configured() -> bool {
    !config()
        .await
        .api
        .security
        .captcha
        .turnstile_secret
        .is_empty()
}

/// Count one new request from `sender` and say whether it goes to the
/// Spam folder. Fails with `ContactLimited` (limited access, now or from
/// this request on), `VerificationRequired { requirement: "captcha" }`
/// (soft limit, no captcha given) or `CaptchaFailed`. Always `Ok(false)`
/// when the feature is off.
pub async fn new_request(
    db: &Database,
    sender: &User,
    kind: RequestKind,
    captcha: Option<&str>,
) -> Result<bool> {
    if !enabled().await || exempt(sender) {
        return Ok(false);
    }
    if let Some(until) = limited_until(db, &sender.id).await? {
        return Err(create_error!(ContactLimited { until }));
    }

    let settings = config().await.features.dm_spam;
    let young = younger_than(sender, settings.young_account_hours);
    let (event, hourly, daily, hard) = match kind {
        RequestKind::Message => (
            RatelimitEventType::MessageRequest,
            if young {
                settings.dm_hourly_young
            } else {
                settings.dm_hourly
            },
            settings.dm_daily,
            settings.dm_daily_hard,
        ),
        RequestKind::Friend => (
            RatelimitEventType::FriendRequest,
            settings.friend_hourly,
            settings.friend_daily,
            settings.friend_daily_hard,
        ),
    };

    // soft limit: a person can go on after a captcha
    if captcha_configured().await {
        let over = RatelimitEvent::pace(db, &sender.id, event.clone(), HOUR, hourly)
            .await?
            .is_some()
            || RatelimitEvent::pace(db, &sender.id, event.clone(), DAY, daily)
                .await?
                .is_some();
        if over {
            match captcha.map(str::trim).filter(|token| !token.is_empty()) {
                None => {
                    return Err(create_error!(VerificationRequired {
                        requirement: "captcha".to_string(),
                        wait_seconds: None,
                    }))
                }
                Some(token) => revolt_database::util::captcha::check_captcha(Some(token)).await?,
            }
        }
    }

    // hard limit: limited access
    let window = hard_window(db, &sender.id).await?;
    if let RatelimitClaim::Over { .. } =
        RatelimitEvent::claim(db, &sender.id, event.clone(), &[(window, hard)]).await?
    {
        let until = on_heap(|| limit(db, sender)).await?;
        return Err(create_error!(ContactLimited { until }));
    }

    // this one counted: more than `spam_after_daily` in a day is spam
    let many = settings.spam_after_daily > 0
        && RatelimitEvent::pace(db, &sender.id, event, DAY, settings.spam_after_daily + 1)
            .await?
            .is_some();
    Ok(young || many)
}

/// Whether a link `sender` sends in a waiting request puts it in the Spam
/// folder (the feature is on and the account is young enough)
pub async fn link_marks_spam(sender: &User, content: Option<&str>) -> bool {
    if exempt(sender) || !enabled().await {
        return false;
    }
    let days = config().await.features.dm_spam.link_account_days;
    younger_than(sender, days * 24)
        && content.is_some_and(revolt_database::util::link_safety::has_link)
}

/// Give `user` limited access (an automatic Trust & Safety action, told to
/// them with its statement of reasons). Returns when it ends.
async fn limit(db: &Database, user: &User) -> Result<i64> {
    // two requests at once: only one action
    if let Some(until) = limited_until(db, &user.id).await? {
        return Ok(until);
    }
    let hours = config().await.features.dm_spam.limited_hours.max(1);
    let now = safety_now();
    let until = now + (hours as i64) * 60 * 60 * 1000;
    let action = SafetyAction {
        id: Ulid::new().to_string(),
        case_id: None,
        actor_id: crate::routes::safety::SYSTEM_ACTOR.to_string(),
        kind: SafetyActionKind::LimitContact,
        target: SafetyTarget {
            kind: SafetyTargetKind::User,
            id: user.id.clone(),
            facet: None,
            message_id: None,
        },
        subject_user_id: Some(user.id.clone()),
        category: SafetyCategory::Spam,
        public_reason: LIMIT_REASON.to_string(),
        internal_note: Some("Automatic: hard limit on requests in 24 hours".to_string()),
        created_at: now,
        expires_at: Some(until),
        revoked: None,
        appealable: true,
        automated_detection: true,
        automated_decision: true,
        ground: SafetyGround::Terms {
            rule: format!("{}{:?}", crate::util::official::RULE_PREFIX, SafetyCategory::Spam),
        },
        facts: LIMIT_FACTS.to_string(),
        territorial_scope: default_territorial_scope(),
        basis: SafetyActionBasis::OwnInitiative,
    };
    db.insert_safety_action(&action).await?;
    crate::util::official::action_taken(db, &user.id, &action).await;
    Ok(until)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn age_is_read_from_the_id() {
        let mut user = User {
            id: Ulid::new().to_string(),
            ..Default::default()
        };
        assert!(younger_than(&user, 1));
        let old = std::time::SystemTime::now() - Duration::from_secs(10 * 24 * 3600);
        user.id = Ulid::from_datetime(old).to_string();
        assert!(!younger_than(&user, 72));
        assert!(younger_than(&user, 24 * 11));
    }
}
