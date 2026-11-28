//! The caps and paces on making and owning servers (2026-11-28,
//! Discord's caps where it publishes one). The suite's config turns the
//! paces off; these tests pass their own numbers.

use revolt_database::{RatelimitEvent, RatelimitEventType, PACE_DAY, PACE_WEEK};
use revolt_result::ErrorType;

use crate::{rocket, util::test::TestHarness};

#[rocket::async_test]
async fn a_pace_counts_its_own_window_and_says_when_it_frees() {
    let harness = TestHarness::new().await;
    let (_, _, user) = harness.new_user().await;
    let kind = RatelimitEventType::ServerCreation;
    assert_eq!(
        RatelimitEvent::pace(&harness.db, &user.id, kind.clone(), PACE_DAY, 2).await.unwrap(),
        None
    );
    for _ in 0..2 {
        RatelimitEvent::create(&harness.db, user.id.clone(), kind.clone()).await.unwrap();
    }
    let resets_at = RatelimitEvent::pace(&harness.db, &user.id, kind.clone(), PACE_DAY, 2)
        .await
        .unwrap()
        .expect("at the pace")
        .expect("the date");
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    const DAY: i64 = 24 * 60 * 60 * 1000;
    assert!(resets_at > now + DAY - 300_000 && resets_at <= now + DAY, "{resets_at}");
    // three a week is still room; 0 is no pace
    assert_eq!(
        RatelimitEvent::pace(&harness.db, &user.id, kind.clone(), PACE_WEEK, 3).await.unwrap(),
        None
    );
    assert_eq!(
        RatelimitEvent::pace(&harness.db, &user.id, kind, PACE_DAY, 0).await.unwrap(),
        None
    );
}

#[rocket::async_test]
async fn making_servers_is_paced_per_day_then_per_week() {
    let harness = TestHarness::new().await;
    let (_, _, user) = harness.new_user().await;
    for _ in 0..2 {
        user.can_create_server_within(&harness.db, 0, 2, 5).await.unwrap();
        user.record_server_creation(&harness.db).await.unwrap();
    }
    let error = user.can_create_server_within(&harness.db, 0, 2, 5).await.unwrap_err();
    let ErrorType::TooManyServerCreations { max, days, resets_at } = error.error_type else {
        panic!("wrong error: {:?}", error.error_type);
    };
    assert_eq!((max, days), (2, 1));
    assert!(resets_at.is_some());

    // with room left in the day, the week's pace still holds
    let error = user.can_create_server_within(&harness.db, 0, 10, 2).await.unwrap_err();
    assert!(
        matches!(error.error_type, ErrorType::TooManyServerCreations { max: 2, days: 7, .. }),
        "{:?}",
        error.error_type
    );
}

#[rocket::async_test]
async fn one_person_owns_at_most_the_cap() {
    let harness = TestHarness::new().await;
    let (_, _, user) = harness.new_user().await;
    harness.new_server(&user).await;
    harness.new_server(&user).await;
    user.can_create_server_within(&harness.db, 3, 0, 0).await.unwrap();
    let error = user.can_create_server_within(&harness.db, 2, 0, 0).await.unwrap_err();
    assert!(
        matches!(error.error_type, ErrorType::TooManyOwnedServers { max: 2 }),
        "{:?}",
        error.error_type
    );
}
