//! Linked roles (P7-15) through the real API. Accounts are saved straight
//! into the test database: no service is asked.

use revolt_database::{LinkedAccount, Member, Role};
use revolt_permissions::{ChannelPermission, OverrideField};
use rocket::http::{ContentType, Header, Status};
use serde_json::json;

use crate::util::test::TestHarness;

async fn link(h: &TestHarness, user_id: &str, service: &str) {
    h.db.save_linked_account(&LinkedAccount {
        id: LinkedAccount::key(user_id, service),
        user_id: user_id.into(),
        service: service.into(),
        external_id: format!("ext-{}", nanoid::nanoid!(10)),
        display_name: "Player".into(),
        ..Default::default()
    })
    .await
    .unwrap();
}

#[rocket::async_test]
async fn linked_roles_need_the_account_and_go_with_it() {
    let h = TestHarness::new().await;
    let (_, owner_session, owner) = h.new_user().await;
    let (_, session, user) = h.new_user().await;
    let (mut server, channels) = h.new_server(&owner).await;
    Member::create(&h.db, &server, &owner, Some(channels.clone())).await.unwrap();
    Member::create(&h.db, &server, &user, Some(channels)).await.unwrap();
    let role = Role::create(&h.db, &server, "Spotify listeners".into()).await.unwrap();
    server = h.db.fetch_server(&server.id).await.unwrap();

    let base = format!("/servers/{}/linked_roles", server.id);
    let put = |token: String, service: &str| {
        h.client
            .put(format!("{base}/{}", role.id))
            .header(ContentType::JSON)
            .header(Header::new("x-session-token", token))
            .body(json!({ "service": service }).to_string())
    };

    // members cannot set one, an unknown service is refused
    assert_eq!(put(session.token.clone(), "spotify").dispatch().await.status(), Status::Forbidden);
    assert_eq!(put(owner_session.token.clone(), "myspace").dispatch().await.status(), Status::BadRequest);
    assert_eq!(put(owner_session.token.clone(), "spotify").dispatch().await.status(), Status::Ok);

    let listed = h.client.get(&base)
        .header(Header::new("x-session-token", session.token.clone()))
        .dispatch().await;
    assert_eq!(listed.status(), Status::Ok);
    let listed: serde_json::Value = listed.into_json().await.unwrap();
    assert_eq!(listed, json!([{ "role": role.id, "service": "spotify" }]));

    // no Spotify linked: no role
    let claim = format!("{base}/{}/claim", role.id);
    let response = h.client.post(&claim)
        .header(Header::new("x-session-token", session.token.clone()))
        .dispatch().await;
    assert_eq!(response.status(), Status::Forbidden);

    link(&h, &user.id, "spotify").await;
    let response = h.client.post(&claim)
        .header(Header::new("x-session-token", session.token.clone()))
        .dispatch().await;
    assert_eq!(response.status(), Status::Ok);
    assert!(h.db.fetch_member(&server.id, &user.id).await.unwrap().roles.contains(&role.id));

    // unlinking takes the role back
    let response = h.client.delete("/users/@me/connections/spotify")
        .header(Header::new("x-session-token", session.token.clone()))
        .dispatch().await;
    assert_eq!(response.status(), Status::NoContent);
    assert!(h.db.fetch_linked_account(&user.id, "spotify").await.unwrap().is_none());
    assert!(!h.db.fetch_member(&server.id, &user.id).await.unwrap().roles.contains(&role.id));
    assert!(h.db.fetch_linked_role_claims(&user.id, "spotify").await.unwrap().is_empty());

    // taking and dropping it again by hand
    link(&h, &user.id, "spotify").await;
    for (method_post, expected) in [(true, Status::Ok), (false, Status::NoContent)] {
        let request = if method_post { h.client.post(&claim) } else { h.client.delete(&claim) };
        let response = request.header(Header::new("x-session-token", session.token.clone())).dispatch().await;
        assert_eq!(response.status(), expected);
    }
    assert!(!h.db.fetch_member(&server.id, &user.id).await.unwrap().roles.contains(&role.id));

    // removing the linked role: the role is no longer offered
    let response = h.client.delete(format!("{base}/{}", role.id))
        .header(Header::new("x-session-token", owner_session.token.clone()))
        .dispatch().await;
    assert_eq!(response.status(), Status::NoContent);
    let response = h.client.post(&claim)
        .header(Header::new("x-session-token", session.token.clone()))
        .dispatch().await;
    assert_eq!(response.status(), Status::NotFound);
}

#[rocket::async_test]
async fn a_linked_role_cannot_carry_moderator_rights() {
    let h = TestHarness::new().await;
    let (_, owner_session, owner) = h.new_user().await;
    let (_, session, user) = h.new_user().await;
    let (mut server, channels) = h.new_server(&owner).await;
    Member::create(&h.db, &server, &owner, Some(channels.clone())).await.unwrap();
    Member::create(&h.db, &server, &user, Some(channels)).await.unwrap();
    let role = Role::create(&h.db, &server, "Verified".into()).await.unwrap();
    server = h.db.fetch_server(&server.id).await.unwrap();
    let base = format!("/servers/{}/linked_roles/{}", server.id, role.id);

    let response = h.client.put(&base).header(ContentType::JSON)
        .header(Header::new("x-session-token", owner_session.token.clone()))
        .body(json!({ "service": "bluesky" }).to_string()).dispatch().await;
    assert_eq!(response.status(), Status::Ok);
    link(&h, &user.id, "bluesky").await;

    // the role gains a moderator right later: nobody can take it now
    server.set_role_permission(&h.db, &role.id, OverrideField { a: ChannelPermission::ManageMessages as i64, d: 0 })
        .await.unwrap();
    let response = h.client.post(format!("{base}/claim"))
        .header(Header::new("x-session-token", session.token.clone()))
        .dispatch().await;
    assert_eq!(response.status(), Status::BadRequest);
    // and it cannot be made a linked role again
    let response = h.client.put(&base).header(ContentType::JSON)
        .header(Header::new("x-session-token", owner_session.token))
        .body(json!({ "service": "bluesky" }).to_string()).dispatch().await;
    assert_eq!(response.status(), Status::BadRequest);
}
