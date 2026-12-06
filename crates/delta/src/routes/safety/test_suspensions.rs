//! A suspension that runs out never lifts a ban or an account closed for a
//! longer time.

use iso8601_timestamp::Timestamp;
use revolt_database::{expire_safety_suspensions, safety_now, PartialUser};
use revolt_models::v0::{
    SafetyAction, SafetyActionKind, SafetyCategory, SafetyTarget, SafetyTargetKind, UserFlags,
};
use ulid::Ulid;

use crate::util::test::TestHarness;

/// A suspension of `user_id` that ended `ended_ago_ms` ago
fn suspension(user_id: &str, ended_ago_ms: i64) -> SafetyAction {
    SafetyAction {
        id: Ulid::new().to_string(),
        case_id: None,
        actor_id: "staff".to_string(),
        kind: SafetyActionKind::SuspendAccount,
        target: SafetyTarget {
            kind: SafetyTargetKind::User,
            id: user_id.to_string(),
            facet: None,
            message_id: None,
        },
        subject_user_id: Some(user_id.to_string()),
        category: SafetyCategory::Other,
        public_reason: "test".to_string(),
        internal_note: None,
        created_at: safety_now() - ended_ago_ms - 1000,
        expires_at: Some(safety_now() - ended_ago_ms),
        revoked: None,
        appealable: true,
        automated_detection: false,
        automated_decision: false,
        ground: Default::default(),
        territorial_scope: "worldwide".to_string(),
        basis: Default::default(),
        facts: "test".to_string(),
    }
}

#[rocket::async_test]
async fn a_suspension_running_out_does_not_lift_a_ban() {
    let harness = TestHarness::new().await;
    let db = &harness.db;
    let (_, _, mut user) = harness.new_user().await;
    db.insert_safety_action(&suspension(&user.id, 60_000)).await.unwrap();
    user.suspend(db, Some(1)).await.unwrap();

    // later banned: closed, marked banned, the suspension still on record
    let mut account = db.fetch_account(&user.id).await.unwrap();
    account.disable(db).await.unwrap();
    let flags = user.flags.unwrap_or_default() | UserFlags::Banned as i32;
    user.update(db, PartialUser { flags: Some(flags), ..Default::default() }, vec![])
        .await
        .unwrap();

    // its timer is past, as the old suspension's end is
    user.suspended_until = Some(Timestamp::now_utc() - iso8601_timestamp::Duration::minutes(1));
    db.update_user(
        &user.id,
        &PartialUser { suspended_until: user.suspended_until, ..Default::default() },
        vec![],
    )
    .await
    .unwrap();
    expire_safety_suspensions(db).await.unwrap();

    assert!(db.fetch_account(&user.id).await.unwrap().disabled, "the ban holds");
    let user = db.fetch_user(&user.id).await.unwrap();
    assert!(user.flags.unwrap_or_default() & UserFlags::Banned as i32 != 0);
}

#[rocket::async_test]
async fn an_earlier_suspension_running_out_does_not_end_a_later_one() {
    let harness = TestHarness::new().await;
    let db = &harness.db;
    let (_, _, mut user) = harness.new_user().await;
    db.insert_safety_action(&suspension(&user.id, 60_000)).await.unwrap();
    // suspended for 30 days after the first one was given
    user.suspend(db, Some(30)).await.unwrap();

    expire_safety_suspensions(db).await.unwrap();

    assert!(db.fetch_account(&user.id).await.unwrap().disabled, "still suspended");
    let user = db.fetch_user(&user.id).await.unwrap();
    assert!(user.suspended_until.is_some());
}

#[rocket::async_test]
async fn a_shorter_suspension_never_shortens_a_longer_one() {
    let harness = TestHarness::new().await;
    let db = &harness.db;
    let (_, _, mut user) = harness.new_user().await;
    user.suspend(db, Some(30)).await.unwrap();
    let mut again = db.fetch_user(&user.id).await.unwrap();
    again.suspend(db, Some(1)).await.unwrap();

    let user = db.fetch_user(&user.id).await.unwrap();
    let until = user.suspended_until.unwrap();
    assert!(
        until > Timestamp::now_utc() + iso8601_timestamp::Duration::days(29),
        "the 30 days stand"
    );
}
