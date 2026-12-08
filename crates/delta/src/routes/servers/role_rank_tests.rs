//! A new role goes below every role that exists, also after earlier roles
//! were deleted and left a gap in the ranks.

use crate::util::test::TestHarness;
use revolt_database::Role;

#[rocket::async_test]
async fn a_new_role_ranks_below_all_others_after_a_deletion() {
    let h = TestHarness::new().await;
    let (_, _, owner) = h.new_user().await;
    let (server, _) = h.new_server(&owner).await;
    let first = Role::create(&h.db, &server, "A".into()).await.unwrap();
    let server = h.db.fetch_server(&server.id).await.unwrap();
    let second = Role::create(&h.db, &server, "B".into()).await.unwrap();
    let server = h.db.fetch_server(&server.id).await.unwrap();
    let third = Role::create(&h.db, &server, "C".into()).await.unwrap();
    assert!(first.rank < second.rank && second.rank < third.rank);

    // deleting a senior role leaves ranks 1 and 2
    first.delete(&h.db, &server.id).await.unwrap();
    let server = h.db.fetch_server(&server.id).await.unwrap();
    assert_eq!(server.roles.len(), 2);
    let fourth = Role::create(&h.db, &server, "D".into()).await.unwrap();
    assert!(
        fourth.rank > second.rank && fourth.rank > third.rank,
        "new role rank {} second {} third {}",
        fourth.rank,
        second.rank,
        third.rank
    );
}
