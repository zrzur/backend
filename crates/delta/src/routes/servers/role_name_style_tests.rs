//! Role name styles (proposal 0052): a role can carry the name part of a
//! profile style (font, colours, effect). The same allow-lists as a
//! person's style; only someone with Manage Roles above the role sets it;
//! an empty style removes it; a server can switch role styles off.

use crate::util::test::TestHarness;
use revolt_database::{Member, PartialMember, Server, Session, User};
use revolt_permissions::{ChannelPermission, OverrideField};
use rocket::http::{ContentType, Header, Status};
use serde_json::Value;

const MANAGE_ROLE: i64 = ChannelPermission::ManageRole as i64;

struct Setup {
    harness: TestHarness,
    server: Server,
    owner: Session,
    /// rank 0: a role above the manager
    top_role: String,
    /// holds the rank 1 role with Manage Roles
    manager: Session,
    /// rank 2: below the manager
    low_role: String,
    /// no role at all
    member: Session,
}

async fn member_with_role(
    harness: &TestHarness,
    server: &Server,
    role: Option<&str>,
) -> (Session, User) {
    let (_, session, user) = harness.new_user().await;
    let (mut member, _) = Member::create(&harness.db, server, &user, None)
        .await
        .unwrap();
    if let Some(role) = role {
        member
            .update(
                &harness.db,
                PartialMember {
                    roles: Some(vec![role.to_string()]),
                    ..Default::default()
                },
                vec![],
            )
            .await
            .unwrap();
    }
    (session, user)
}

async fn setup() -> Setup {
    let harness = TestHarness::new().await;
    let (_, owner, owner_user) = harness.new_user().await;
    let (server, _) = harness.new_server(&owner_user).await;
    let top = harness.new_role(&server, 0, None).await;
    let server = harness.db.fetch_server(&server.id).await.unwrap();
    let manager_role = harness
        .new_role(
            &server,
            1,
            Some(OverrideField {
                a: MANAGE_ROLE,
                d: 0,
            }),
        )
        .await;
    let server = harness.db.fetch_server(&server.id).await.unwrap();
    let low = harness.new_role(&server, 2, None).await;
    let server = harness.db.fetch_server(&server.id).await.unwrap();
    let (manager, _) = member_with_role(&harness, &server, Some(&manager_role.id)).await;
    let (member, _) = member_with_role(&harness, &server, None).await;
    Setup {
        harness,
        server,
        owner,
        top_role: top.id,
        manager,
        low_role: low.id,
        member,
    }
}

impl Setup {
    async fn patch(&self, as_: &Session, path: &str, body: Value) -> (Status, Value) {
        let response = self
            .harness
            .client
            .patch(path.to_string())
            .header(ContentType::JSON)
            .header(Header::new("x-session-token", as_.token.to_string()))
            .body(body.to_string())
            .dispatch()
            .await;
        let status = response.status();
        let text = response.into_string().await.unwrap_or_default();
        (status, serde_json::from_str(&text).unwrap_or(Value::Null))
    }

    async fn edit_role(&self, as_: &Session, role: &str, body: Value) -> (Status, Value) {
        let path = format!("/servers/{}/roles/{role}", self.server.id);
        self.patch(as_, &path, body).await
    }

    async fn stored(&self, role: &str) -> Option<revolt_models::v0::RoleNameStyle> {
        let server = self.harness.db.fetch_server(&self.server.id).await.unwrap();
        server.roles[role].name_style.clone()
    }
}

fn style() -> Value {
    json!({ "name_font": "kufi", "name_colour": ["#ff7a45", "#ffd166"], "name_effect": "sheen" })
}

#[rocket::async_test]
async fn a_role_takes_a_name_style_and_loses_it_again() {
    let s = setup().await;
    let (status, body) = s
        .edit_role(&s.owner, &s.low_role, json!({ "name_style": style() }))
        .await;
    assert_eq!(status, Status::Ok, "{body}");
    assert_eq!(body["name_style"], style(), "{body}");
    let stored = s.stored(&s.low_role).await.expect("stored");
    assert_eq!(stored.name_font.as_deref(), Some("kufi"));
    assert_eq!(stored.name_colour.len(), 2);

    // another edit leaves the style alone
    let (status, body) = s
        .edit_role(&s.owner, &s.low_role, json!({ "name": "Renamed" }))
        .await;
    assert_eq!(status, Status::Ok, "{body}");
    assert!(s.stored(&s.low_role).await.is_some());

    // an empty style removes it, like `remove: ["NameStyle"]`
    let (status, body) = s
        .edit_role(&s.owner, &s.low_role, json!({ "name_style": {} }))
        .await;
    assert_eq!(status, Status::Ok, "{body}");
    assert!(body.get("name_style").is_none(), "{body}");
    assert!(s.stored(&s.low_role).await.is_none());

    s.edit_role(&s.owner, &s.low_role, json!({ "name_style": style() }))
        .await;
    let (status, body) = s
        .edit_role(&s.owner, &s.low_role, json!({ "remove": ["NameStyle"] }))
        .await;
    assert_eq!(status, Status::Ok, "{body}");
    assert!(s.stored(&s.low_role).await.is_none());
}

#[rocket::async_test]
async fn a_role_name_style_is_checked_like_a_profile_style() {
    let s = setup().await;
    for bad in [
        json!({ "name_font": "comic-sans" }),
        json!({ "name_effect": "glow; color: red" }),
        json!({ "name_colour": ["red"] }),
        json!({ "name_colour": ["#000000", "#000000", "#000000", "#000000", "#000000", "#000000"] }),
    ] {
        let (status, body) = s
            .edit_role(&s.owner, &s.low_role, json!({ "name_style": bad }))
            .await;
        assert_eq!(status, Status::BadRequest, "{body}");
        assert_eq!(body["type"], "FailedValidation", "{body}");
    }
    assert!(s.stored(&s.low_role).await.is_none());
}

#[rocket::async_test]
async fn only_role_managers_above_the_role_set_its_name_style() {
    let s = setup().await;
    // a member without Manage Roles
    let (status, body) = s
        .edit_role(&s.member, &s.low_role, json!({ "name_style": style() }))
        .await;
    assert_eq!(status, Status::Forbidden, "{body}");
    // a manager on a role above their own
    let (status, body) = s
        .edit_role(&s.manager, &s.top_role, json!({ "name_style": style() }))
        .await;
    assert_eq!(status, Status::Forbidden, "{body}");
    assert_eq!(body["type"], "NotElevated", "{body}");
    assert!(s.stored(&s.top_role).await.is_none());
    // a manager on a role below their own
    let (status, body) = s
        .edit_role(&s.manager, &s.low_role, json!({ "name_style": style() }))
        .await;
    assert_eq!(status, Status::Ok, "{body}");
    assert!(s.stored(&s.low_role).await.is_some());
}

#[rocket::async_test]
async fn a_server_can_switch_role_name_styles_off() {
    let s = setup().await;
    let path = format!("/servers/{}", s.server.id);
    let (status, body) = s
        .patch(
            &s.member,
            &path,
            json!({ "role_name_styles_disabled": true }),
        )
        .await;
    assert_eq!(status, Status::Forbidden, "{body}");

    let (status, body) = s
        .patch(
            &s.owner,
            &path,
            json!({ "role_name_styles_disabled": true }),
        )
        .await;
    assert_eq!(status, Status::Ok, "{body}");
    assert_eq!(body["role_name_styles_disabled"], true, "{body}");
    let server = s.harness.db.fetch_server(&s.server.id).await.unwrap();
    assert!(server.role_name_styles_disabled);

    let (status, body) = s
        .patch(
            &s.owner,
            &path,
            json!({ "role_name_styles_disabled": false }),
        )
        .await;
    assert_eq!(status, Status::Ok, "{body}");
    // off is the default and is left out of the object
    assert!(body.get("role_name_styles_disabled").is_none(), "{body}");
}
