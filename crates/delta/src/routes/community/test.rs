use revolt_database::{
    CreatorStanding, File, Metadata, PlatformPermission, PlatformRole, Session, User,
};
use revolt_models::v0;
use rocket::http::{ContentType, Header, Status};

use crate::util::test::TestHarness;

async fn upload(harness: &TestHarness, user: &User) -> String {
    let id = TestHarness::rand_string();
    harness
        .db
        .insert_attachment(&File {
            id: id.clone(),
            tag: "decorations".to_string(),
            filename: "frame.png".to_string(),
            hash: None,
            uploaded_at: None,
            uploader_id: Some(user.id.clone()),
            used_for: None,
            deleted: None,
            reported: None,
            purged: None,
            metadata: Metadata::Image {
                width: 128,
                height: 128,
                thumbhash: None,
                animated: None,
            },
            content_type: "image/png".to_string(),
            size: 100,
            message_id: None,
            user_id: None,
            server_id: None,
            object_id: None,
            forwarded_from: None,
        })
        .await
        .expect("attachment");
    id
}

async fn set_role(
    harness: &TestHarness,
    user: &User,
    permissions: Vec<PlatformPermission>,
    creator: Option<CreatorStanding>,
) {
    harness
        .db
        .save_platform_role(&PlatformRole {
            id: user.id.clone(),
            permissions,
            creator,
            show_public_name: false,
            updated_at: 0,
            updated_by: "test".to_string(),
        })
        .await
        .unwrap();
    // the admin routes ask for an authenticator app
    harness.enable_totp(&user.id).await;
}

async fn creator(harness: &TestHarness) -> (Session, User) {
    let (_, session, user) = harness.new_user().await;
    set_role(
        harness,
        &user,
        vec![
            PlatformPermission::CosmeticsSubmit,
            PlatformPermission::CosmeticsManageOwn,
        ],
        Some(CreatorStanding::Active),
    )
    .await;
    // the rank is 16+
    declare_age(harness, &user, 30).await;
    (session, user)
}

async fn reviewer(harness: &TestHarness) -> (Session, User) {
    let (_, session, user) = harness.new_user().await;
    set_role(
        harness,
        &user,
        vec![PlatformPermission::CosmeticsReview],
        None,
    )
    .await;
    (session, user)
}

async fn create_design(
    harness: &TestHarness,
    session: &Session,
    user: &User,
    name: &str,
    submit: bool,
) -> (Status, Option<v0::CommunityItem>) {
    let file = upload(harness, user).await;
    let res = harness
        .client
        .post("/community/decorations")
        .header(ContentType::JSON)
        .header(Header::new("x-session-token", session.token.clone()))
        .body(json!({ "name": name, "file": file, "submit": submit, "rights": promise() }).to_string())
        .dispatch()
        .await;
    let status = res.status();
    let body = if status == Status::Ok {
        res.into_json::<v0::CommunityItem>().await
    } else {
        None
    };
    (status, body)
}

/// Create and publish in one step, as the Creator Studio does
async fn submit_design(
    harness: &TestHarness,
    session: &Session,
    user: &User,
    name: &str,
) -> (Status, Option<v0::CommunityItem>) {
    create_design(harness, session, user, name, true).await
}

async fn public_list(harness: &TestHarness, session: &Session) -> v0::CommunityPage {
    harness
        .client
        .get("/community/decorations")
        .header(Header::new("x-session-token", session.token.clone()))
        .dispatch()
        .await
        .into_json::<v0::CommunityPage>()
        .await
        .expect("page")
}

async fn act(
    harness: &TestHarness,
    session: &Session,
    id: &str,
    action: &str,
    reason: Option<&str>,
) -> Status {
    harness
        .client
        .post(format!("/community/items/{id}/{action}"))
        .header(ContentType::JSON)
        .header(Header::new("x-session-token", session.token.clone()))
        .body(json!({ "reason": reason }).to_string())
        .dispatch()
        .await
        .status()
}

async fn wear(harness: &TestHarness, session: &Session, id: &str) -> Status {
    harness
        .client
        .patch("/users/@me")
        .header(ContentType::JSON)
        .header(Header::new("x-session-token", session.token.clone()))
        .body(json!({ "style": { "decoration": format!("c:{id}") } }).to_string())
        .dispatch()
        .await
        .status()
}

fn listed(page: &v0::CommunityPage, id: &str) -> bool {
    page.items.iter().any(|i| i.id == id)
}

#[rocket::async_test]
async fn normal_user_cannot_create() {
    let harness = TestHarness::new().await;
    let (_, session, user) = harness.new_user().await;
    let (status, _) = submit_design(&harness, &session, &user, "Mine").await;
    assert_eq!(status, Status::Forbidden);

    // Plus, feathers or a server role never matter: only platform roles do
    let res = harness
        .client
        .get("/community/mine")
        .header(Header::new("x-session-token", session.token.clone()))
        .dispatch()
        .await;
    assert_eq!(res.status(), Status::Forbidden);
}

#[rocket::async_test]
async fn revoked_creator_cannot_create_but_keeps_published() {
    let harness = TestHarness::new().await;
    let (session, user) = creator(&harness).await;
    let (rs, _) = reviewer(&harness).await;

    let (status, item) = submit_design(&harness, &session, &user, "Ring").await;
    assert_eq!(status, Status::Ok);
    let item = item.unwrap();
    let (_, draft) = create_design(&harness, &session, &user, "Later", false).await;
    let draft = draft.unwrap();

    set_role(
        &harness,
        &user,
        vec![PlatformPermission::CosmeticsManageOwn],
        Some(CreatorStanding::Revoked),
    )
    .await;
    let (status, _) = submit_design(&harness, &session, &user, "Another").await;
    assert_eq!(status, Status::Forbidden);
    // nor publish a draft made before
    assert_eq!(
        act(&harness, &session, &draft.id, "submit", None).await,
        Status::Forbidden
    );

    let list = public_list(&harness, &rs).await;
    assert!(listed(&list, &item.id));
    assert!(!listed(&list, &draft.id));
}

#[rocket::async_test]
async fn reviewer_cannot_grant_creators() {
    let harness = TestHarness::new().await;
    let (rs, _) = reviewer(&harness).await;
    let (_, _, someone) = harness.new_user().await;
    let res = harness
        .client
        .post("/admin/creators")
        .header(ContentType::JSON)
        .header(Header::new("x-session-token", rs.token.clone()))
        .body(json!({ "user": someone.id, "action": "grant" }).to_string())
        .dispatch()
        .await;
    assert_eq!(res.status(), Status::Forbidden);

    // and can't hand out permissions either
    let res = harness
        .client
        .post("/admin/permissions")
        .header(ContentType::JSON)
        .header(Header::new("x-session-token", rs.token.clone()))
        .body(json!({ "user": someone.id, "permissions": ["cosmetics.submit"] }).to_string())
        .dispatch()
        .await;
    assert_eq!(res.status(), Status::Forbidden);
}

#[rocket::async_test]
async fn admin_grants_and_revokes_creators() {
    let harness = TestHarness::new().await;
    let (_, admin_session, admin) = harness.new_user().await;
    set_role(
        &harness,
        &admin,
        vec![PlatformPermission::CosmeticsManageCreators],
        None,
    )
    .await;
    let (_, session, user) = harness.new_user().await;

    let grant = |action: &'static str| {
        harness
            .client
            .post("/admin/creators")
            .header(ContentType::JSON)
            .header(Header::new("x-session-token", admin_session.token.clone()))
            .body(json!({ "user": user.id, "action": action, "reason": "test" }).to_string())
            .dispatch()
    };
    assert_eq!(grant("grant").await.status(), Status::Ok);
    let (status, _) = submit_design(&harness, &session, &user, "Halo").await;
    assert_eq!(status, Status::Ok);

    assert_eq!(grant("revoke").await.status(), Status::Ok);
    let (status, _) = submit_design(&harness, &session, &user, "Halo 2").await;
    assert_eq!(status, Status::Forbidden);

    let history = harness.db.fetch_creator_logs(&user.id).await.unwrap();
    assert_eq!(history.len(), 2);
}

#[rocket::async_test]
async fn creators_publish_directly() {
    let harness = TestHarness::new().await;
    let (session, user) = creator(&harness).await;
    let (rs, _) = reviewer(&harness).await;

    // submitting publishes straight away and logs it as the creator's own
    let (status, item) = submit_design(&harness, &session, &user, "Live").await;
    assert_eq!(status, Status::Ok);
    let item = item.unwrap();
    assert!(matches!(item.status, v0::CommunityItemStatus::Published));
    assert!(item.published_at.is_some());
    let log = harness.db.fetch_community_reviews(&item.id).await.unwrap();
    assert_eq!(log.len(), 1);
    assert_eq!(log[0].action, revolt_database::CommunityReviewAction::Publish);
    assert_eq!(log[0].actor_id, user.id);

    let page = public_list(&harness, &rs).await;
    assert!(listed(&page, &item.id));
    assert!(page.creators.iter().any(|c| c.id == user.id && c.verified));
    assert_eq!(wear(&harness, &rs, &item.id).await, Status::Ok);

    // a draft stays private until the creator publishes it
    let (_, draft) = create_design(&harness, &session, &user, "Draft", false).await;
    let draft = draft.unwrap();
    assert!(matches!(draft.status, v0::CommunityItemStatus::Draft));
    assert!(!listed(&public_list(&harness, &rs).await, &draft.id));
    assert_eq!(wear(&harness, &rs, &draft.id).await, Status::BadRequest);
    let res = harness
        .client
        .get("/community/decorations?query=Draft")
        .header(Header::new("x-session-token", rs.token.clone()))
        .dispatch()
        .await
        .into_json::<v0::CommunityPage>()
        .await
        .unwrap();
    assert!(res.items.is_empty());

    assert_eq!(act(&harness, &session, &draft.id, "submit", None).await, Status::Ok);
    assert!(listed(&public_list(&harness, &rs).await, &draft.id));
    // publishing twice does nothing
    assert_eq!(
        act(&harness, &session, &draft.id, "submit", None).await,
        Status::BadRequest
    );

    // only the creator publishes their own work
    let (other_session, other) = creator(&harness).await;
    let _ = other;
    let (_, mine) = create_design(&harness, &session, &user, "Mine", false).await;
    assert_eq!(
        act(&harness, &other_session, &mine.unwrap().id, "submit", None).await,
        Status::NotFound
    );
}

#[rocket::async_test]
async fn reviewers_can_still_take_designs_down() {
    let harness = TestHarness::new().await;
    let (session, user) = creator(&harness).await;
    let (rs, _) = reviewer(&harness).await;
    let (_, item) = submit_design(&harness, &session, &user, "Loud").await;
    let item = item.unwrap();
    assert_eq!(wear(&harness, &rs, &item.id).await, Status::Ok);

    // a reason is required
    assert_eq!(
        act(&harness, &rs, &item.id, "suspend", None).await,
        Status::BadRequest
    );
    assert_eq!(
        act(&harness, &rs, &item.id, "suspend", Some("not original")).await,
        Status::Ok
    );
    assert!(!listed(&public_list(&harness, &session).await, &item.id));
    assert_eq!(wear(&harness, &session, &item.id).await, Status::BadRequest);

    // the creator can't put it back up; a reviewer can
    assert_eq!(
        act(&harness, &session, &item.id, "submit", None).await,
        Status::BadRequest
    );
    let mine = harness
        .client
        .get("/community/mine")
        .header(Header::new("x-session-token", session.token.clone()))
        .dispatch()
        .await
        .into_json::<Vec<v0::CommunityItem>>()
        .await
        .unwrap();
    assert!(mine
        .iter()
        .any(|i| i.review_note.as_deref() == Some("not original")));
    assert_eq!(act(&harness, &rs, &item.id, "approve", None).await, Status::Ok);
    assert!(listed(&public_list(&harness, &session).await, &item.id));

    // an admin can archive it for good
    let (_, admin_session, admin) = harness.new_user().await;
    set_role(
        &harness,
        &admin,
        vec![PlatformPermission::CosmeticsManageAll],
        None,
    )
    .await;
    assert_eq!(
        act(&harness, &admin_session, &item.id, "archive", None).await,
        Status::Ok
    );
    assert!(!listed(&public_list(&harness, &session).await, &item.id));
}

#[rocket::async_test]
async fn concurrent_decisions_count_once() {
    let harness = TestHarness::new().await;
    let (session, user) = creator(&harness).await;
    let (first, _) = reviewer(&harness).await;
    let (second, _) = reviewer(&harness).await;
    let (_, item) = create_design(&harness, &session, &user, "Race", false).await;
    let item = item.unwrap();

    // Two writes of the same version at the same moment: the conditional
    // update lets exactly one through. (Rocket's tracked local client can't
    // dispatch two requests at once, so the race is run against the
    // database the routes use.)
    let read = harness.db.fetch_community_item(&item.id).await.unwrap();
    let mut published = read.clone();
    published.status = revolt_database::CommunityItemStatus::Published;
    published.version = read.version + 1;
    let (a, b) = rocket::tokio::join!(
        harness.db.update_community_item(&published, read.version, false),
        harness.db.update_community_item(&published, read.version, false),
    );
    assert_eq!([a.unwrap(), b.unwrap()].iter().filter(|ok| **ok).count(), 1);

    // through the API: the first suspension wins, a second one is refused
    let (_, item) = submit_design(&harness, &session, &user, "Race 2").await;
    let item = item.unwrap();
    let a = act(&harness, &first, &item.id, "suspend", Some("one")).await;
    let b = act(&harness, &second, &item.id, "suspend", Some("two")).await;
    assert_eq!(a, Status::Ok);
    assert!(b == Status::Conflict || b == Status::BadRequest, "{b}");
    let suspensions = harness
        .db
        .fetch_community_reviews(&item.id)
        .await
        .unwrap()
        .into_iter()
        .filter(|r| r.action == revolt_database::CommunityReviewAction::Suspend)
        .count();
    assert_eq!(suspensions, 1);
}

#[rocket::async_test]
async fn edits_go_live_when_published() {
    let harness = TestHarness::new().await;
    let (session, user) = creator(&harness).await;
    let (rs, _) = reviewer(&harness).await;
    let (_, item) = submit_design(&harness, &session, &user, "Glow").await;
    let item = item.unwrap();
    assert_eq!(wear(&harness, &rs, &item.id).await, Status::Ok);

    let edit = |body: serde_json::Value| {
        harness
            .client
            .patch(format!("/community/items/{}", item.id))
            .header(ContentType::JSON)
            .header(Header::new("x-session-token", session.token.clone()))
            .body(body.to_string())
            .dispatch()
    };

    // saved without publishing: the public version stays as it was
    let new_file = upload(&harness, &user).await;
    let res = edit(json!({ "file": new_file, "name": "Glow v2" })).await;
    assert_eq!(res.status(), Status::Ok);
    let page = public_list(&harness, &rs).await;
    let public = page.items.iter().find(|i| i.id == item.id).unwrap();
    assert_eq!(public.file.id, item.file.id);
    assert_eq!(public.name, "Glow");

    // the new image came without a promise: it does not go out by the button
    assert_eq!(act(&harness, &session, &item.id, "submit", None).await, Status::BadRequest);
    assert_eq!(edit(json!({ "rights": promise() })).await.status(), Status::Ok);
    // published: live at once, and people wearing it get the new image
    assert_eq!(act(&harness, &session, &item.id, "submit", None).await, Status::Ok);
    let page = public_list(&harness, &rs).await;
    let public = page.items.iter().find(|i| i.id == item.id).unwrap();
    assert_eq!(public.file.id, new_file);
    assert_eq!(public.name, "Glow v2");
    assert_eq!(public.revision, 2);
    let wearer = harness.db.fetch_user(&rs.user_id).await.unwrap();
    let style = wearer.style.unwrap();
    assert_eq!(style.decoration_file.as_deref(), Some(new_file.as_str()));

    // edit and publish in one step
    let newer = upload(&harness, &user).await;
    // a new image without a new promise stays where it is
    assert_eq!(edit(json!({ "file": newer, "submit": true })).await.status(), Status::BadRequest);
    assert_eq!(
        edit(json!({ "file": newer, "submit": true, "rights": promise() })).await.status(),
        Status::Ok
    );
    let page = public_list(&harness, &rs).await;
    let public = page.items.iter().find(|i| i.id == item.id).unwrap();
    assert_eq!(public.file.id, newer);
    assert_eq!(public.revision, 3);
}

#[rocket::async_test]
async fn reviewers_cannot_reinstate_their_own() {
    let harness = TestHarness::new().await;
    let (_, session, user) = harness.new_user().await;
    set_role(
        &harness,
        &user,
        vec![
            PlatformPermission::CosmeticsSubmit,
            PlatformPermission::CosmeticsReview,
        ],
        Some(CreatorStanding::Active),
    )
    .await;
    let (rs, _) = reviewer(&harness).await;
    let (_, item) = submit_design(&harness, &session, &user, "Self").await;
    let item = item.unwrap();
    assert_eq!(
        act(&harness, &rs, &item.id, "suspend", Some("too bright")).await,
        Status::Ok
    );
    assert_eq!(
        act(&harness, &session, &item.id, "approve", None).await,
        Status::Forbidden
    );
}

/// The public Designs site: visitors without an account see published
/// designs, a design's page and its creator, never a draft
#[rocket::async_test]
async fn visitors_see_published_designs_only() {
    let harness = TestHarness::new().await;
    let (session, user) = creator(&harness).await;
    let (_, live) = submit_design(&harness, &session, &user, "Live").await;
    let live = live.unwrap();
    let (_, draft) = create_design(&harness, &session, &user, "Draft", false).await;
    let draft = draft.unwrap();

    let page = harness
        .client
        .get("/community/decorations")
        .dispatch()
        .await
        .into_json::<v0::CommunityPage>()
        .await
        .expect("page");
    assert!(listed(&page, &live.id));
    assert!(!listed(&page, &draft.id));
    assert!(page.items.iter().all(|item| !item.favourite));

    let res = harness
        .client
        .get(format!("/community/items/{}", live.id))
        .dispatch()
        .await;
    assert_eq!(res.status(), Status::Ok);
    let details = res.into_json::<v0::CommunityItemDetails>().await.unwrap();
    assert!(details.history.is_empty() && details.reporters.is_empty());
    // creator names are off for visitors until the creator agrees
    assert!(details.creator.is_none());
    assert!(details.item.creator_id.is_empty());
    assert!(page.creators.is_empty());
    assert!(page.items.iter().all(|item| item.creator_id.is_empty()));

    let res = harness
        .client
        .get(format!("/community/items/{}", draft.id))
        .dispatch()
        .await;
    assert_eq!(res.status(), Status::NotFound);

    let res = harness
        .client
        .get(format!("/community/creators/{}", user.id))
        .dispatch()
        .await;
    assert_eq!(res.status(), Status::NotFound);
    let res = harness
        .client
        .get(format!("/community/decorations?creator={}", user.id))
        .dispatch()
        .await;
    assert_eq!(res.status(), Status::NotFound);

    // the creator opts in: now the visitor sees the name and profile
    let res = harness
        .client
        .put("/community/creators/@me/public-name")
        .header(ContentType::JSON)
        .header(Header::new("x-session-token", session.token.clone()))
        .body(r#"{"show_public_name":true}"#)
        .dispatch()
        .await;
    assert_eq!(res.status(), Status::NoContent);
    let res = harness
        .client
        .get(format!("/community/items/{}", live.id))
        .dispatch()
        .await;
    let details = res.into_json::<v0::CommunityItemDetails>().await.unwrap();
    assert_eq!(details.creator.map(|c| c.id), Some(user.id.clone()));
    let res = harness
        .client
        .get(format!("/community/creators/{}", user.id))
        .dispatch()
        .await;
    assert_eq!(res.status(), Status::Ok);

    // a non-creator cannot switch it on
    let (_, other_session, _) = harness.new_user().await;
    let res = harness
        .client
        .put("/community/creators/@me/public-name")
        .header(ContentType::JSON)
        .header(Header::new("x-session-token", other_session.token.clone()))
        .body(r#"{"show_public_name":true}"#)
        .dispatch()
        .await;
    assert_eq!(res.status(), Status::NotFound);

    // saving a favourite still needs an account
    let res = harness
        .client
        .put(format!("/community/items/{}/favourite", live.id))
        .dispatch()
        .await;
    assert_eq!(res.status(), Status::Unauthorized);
}

async fn change_creator(harness: &TestHarness, user: &User, action: &str, reason: Option<&str>) {
    super::admin::creator_change(
        &harness.db,
        "01ACTOR0000000000000000000",
        v0::DataCreatorAction {
            user: user.id.clone(),
            action: action.to_string(),
            reason: reason.map(str::to_string),
        },
    )
    .await
    .expect("creator change");
}

async fn file_access(
    harness: &TestHarness,
    file_id: &str,
    viewer: Option<&User>,
) -> revolt_database::CommunityFileAccess {
    let file = harness.db.fetch_attachment("decorations", file_id).await.unwrap();
    revolt_database::community_file_access(&harness.db, &file, viewer)
        .await
        .unwrap()
}

async fn get_status(harness: &TestHarness, path: &str, session: Option<&Session>) -> Status {
    let mut request = harness.client.get(path.to_string());
    if let Some(session) = session {
        request = request.header(Header::new("x-session-token", session.token.clone()));
    }
    request.dispatch().await.status()
}

async fn standing_of(harness: &TestHarness, session: &Session) -> v0::CommunityCreatorStanding {
    harness
        .client
        .get("/community/creators/@me/standing")
        .header(Header::new("x-session-token", session.token.clone()))
        .dispatch()
        .await
        .into_json()
        .await
        .expect("standing")
}

#[rocket::async_test]
async fn suspended_creators_designs_are_hidden_and_come_back() {
    use revolt_database::CommunityFileAccess::{Denied, Private, Public};

    let harness = TestHarness::new().await;
    let (session, user) = creator(&harness).await;
    let (_, other, other_user) = harness.new_user().await;
    let (_, item) = submit_design(&harness, &session, &user, "Ring").await;
    let item = item.unwrap();
    let details = format!("/community/items/{}", item.id);
    let profile = format!("/community/creators/{}", user.id);
    assert_eq!(wear(&harness, &other, &item.id).await, Status::Ok);
    assert_eq!(file_access(&harness, &item.file.id, None).await, Public);

    change_creator(&harness, &user, "suspend", Some("stolen art")).await;

    assert!(!listed(&public_list(&harness, &other).await, &item.id));
    assert_eq!(get_status(&harness, &details, Some(&other)).await, Status::NotFound);
    assert_eq!(get_status(&harness, &details, None).await, Status::NotFound);
    assert_eq!(get_status(&harness, &profile, Some(&other)).await, Status::NotFound);
    // the file answers nobody but its creator, and that answer is not stored
    assert_eq!(file_access(&harness, &item.file.id, None).await, Denied);
    assert_eq!(file_access(&harness, &item.file.id, Some(&other_user)).await, Denied);
    assert_eq!(file_access(&harness, &item.file.id, Some(&user)).await, Private);
    // nobody keeps wearing it, or can put it on
    let worn = harness.db.fetch_user(&other_user.id).await.unwrap();
    assert!(
        worn.style.as_ref().is_none_or(|s| s.decoration.is_none()),
        "still worn: {:?}",
        worn.style
    );
    assert_eq!(wear(&harness, &other, &item.id).await, Status::BadRequest);
    // saving it is refused too
    let res = harness
        .client
        .put(format!("/community/items/{}/favourite", item.id))
        .header(Header::new("x-session-token", other.token.clone()))
        .dispatch()
        .await;
    assert_eq!(res.status(), Status::NotFound);
    // the creator still sees their own
    assert_eq!(get_status(&harness, &details, Some(&session)).await, Status::Ok);
    assert_eq!(get_status(&harness, "/community/mine", Some(&session)).await, Status::Ok);

    change_creator(&harness, &user, "reinstate", Some("cleared")).await;

    assert!(listed(&public_list(&harness, &other).await, &item.id));
    assert_eq!(get_status(&harness, &details, Some(&other)).await, Status::Ok);
    assert_eq!(file_access(&harness, &item.file.id, None).await, Public);
}

#[rocket::async_test]
async fn a_design_suspended_on_its_own_stays_down_after_reinstating() {
    let harness = TestHarness::new().await;
    let (session, user) = creator(&harness).await;
    let (rs, _) = reviewer(&harness).await;
    let (_, item) = submit_design(&harness, &session, &user, "Ring").await;
    let item = item.unwrap();
    assert_eq!(act(&harness, &rs, &item.id, "suspend", Some("bad")).await, Status::Ok);

    change_creator(&harness, &user, "suspend", Some("x")).await;
    change_creator(&harness, &user, "reinstate", Some("y")).await;

    assert!(!listed(&public_list(&harness, &rs).await, &item.id));
}

#[rocket::async_test]
async fn suspended_creators_cannot_publish_edit_or_withdraw() {
    let harness = TestHarness::new().await;
    let (session, user) = creator(&harness).await;
    let (_, draft) = create_design(&harness, &session, &user, "Later", false).await;
    let draft = draft.unwrap();
    let (_, live) = submit_design(&harness, &session, &user, "Live").await;
    let live = live.unwrap();
    change_creator(&harness, &user, "suspend", Some("stolen art")).await;

    let (status, _) = submit_design(&harness, &session, &user, "Another").await;
    assert_eq!(status, Status::Forbidden);
    assert_eq!(act(&harness, &session, &draft.id, "submit", None).await, Status::Forbidden);
    assert_eq!(act(&harness, &session, &live.id, "archive", None).await, Status::Forbidden);
    let edit = harness
        .client
        .patch(format!("/community/items/{}", draft.id))
        .header(ContentType::JSON)
        .header(Header::new("x-session-token", session.token.clone()))
        .body(json!({ "name": "Changed" }).to_string())
        .dispatch()
        .await;
    assert_eq!(edit.status(), Status::Forbidden);
}

#[rocket::async_test]
async fn suspending_needs_a_reason() {
    let harness = TestHarness::new().await;
    let (_, user) = creator(&harness).await;
    for reason in [None, Some("   ".to_string())] {
        let result = super::admin::creator_change(
            &harness.db,
            "01ACTOR0000000000000000000",
            v0::DataCreatorAction {
                user: user.id.clone(),
                action: "suspend".to_string(),
                reason,
            },
        )
        .await;
        assert!(result.is_err());
    }
}

#[rocket::async_test]
async fn suspended_creator_reads_the_reason_and_appeals() {
    let harness = TestHarness::new().await;
    let (session, user) = creator(&harness).await;
    let (_, item) = submit_design(&harness, &session, &user, "Ring").await;
    let item = item.unwrap();

    let before = standing_of(&harness, &session).await;
    assert_eq!(before.standing, "Active");
    assert!(before.reason.is_none() && !before.can_appeal);

    change_creator(&harness, &user, "suspend", Some("stolen art")).await;
    let standing = standing_of(&harness, &session).await;
    assert_eq!(standing.standing, "Suspended");
    assert_eq!(standing.reason.as_deref(), Some("stolen art"));
    assert!(standing.can_appeal);
    let action_id = standing.action_id.expect("action to appeal against");

    let appeal = harness
        .client
        .post(format!("/safety/standing/{action_id}/appeal"))
        .header(ContentType::JSON)
        .header(Header::new("x-session-token", session.token.clone()))
        .body(json!({ "statement": "I drew this myself" }).to_string())
        .dispatch()
        .await;
    assert_eq!(appeal.status(), Status::Ok);
    let standing = standing_of(&harness, &session).await;
    assert!(!standing.can_appeal);
    assert_eq!(standing.appeal_status, Some(v0::SafetyAppealStatus::Pending));

    // an overturned appeal puts the creator and their designs back
    let action = harness.db.fetch_safety_action(&action_id).await.unwrap();
    let (_, _, staff) = harness.new_user().await;
    crate::routes::safety::actions::revoke_action(&harness.db, &staff, action, "overturned".into())
        .await
        .unwrap();
    assert_eq!(standing_of(&harness, &session).await.standing, "Active");
    assert_eq!(
        file_access(&harness, &item.file.id, None).await,
        revolt_database::CommunityFileAccess::Public
    );
}

#[rocket::async_test]
async fn reinstating_closes_the_suspension() {
    let harness = TestHarness::new().await;
    let (session, user) = creator(&harness).await;
    change_creator(&harness, &user, "suspend", Some("stolen art")).await;
    let action_id = standing_of(&harness, &session).await.action_id.unwrap();
    change_creator(&harness, &user, "reinstate", Some("cleared")).await;
    let action = harness.db.fetch_safety_action(&action_id).await.unwrap();
    assert!(action.revoked.is_some());
}

#[rocket::async_test]
async fn only_the_creator_gets_a_download_link() {
    let harness = TestHarness::new().await;
    let (session, user) = creator(&harness).await;
    let (_, other, _) = harness.new_user().await;
    let (_, item) = submit_design(&harness, &session, &user, "Ring").await;
    let item = item.unwrap();
    change_creator(&harness, &user, "suspend", Some("stolen art")).await;

    let path = format!("/community/items/{}/download", item.id);
    assert_eq!(get_status(&harness, &path, Some(&other)).await, Status::NotFound);
    let res = harness
        .client
        .get(path)
        .header(Header::new("x-session-token", session.token.clone()))
        .dispatch()
        .await;
    assert_eq!(res.status(), Status::Ok);
    let copy: v0::CommunityItemDownload = res.into_json().await.expect("download");
    assert_eq!(copy.filename, "frame.png");
    assert!(copy.url.ends_with(&format!("/decorations/{}/original", item.file.id)), "{}", copy.url);
}

#[rocket::async_test]
async fn the_image_leaves_the_cdn_when_it_leaves_the_public() {
    use revolt_database::CommunityItemStatus::{Published, Suspended};

    let harness = TestHarness::new().await;
    let (session, user) = creator(&harness).await;
    let (_, item) = submit_design(&harness, &session, &user, "Ring").await;
    let before = harness.db.fetch_community_item(&item.unwrap().id).await.unwrap();
    assert_eq!(before.status, Published);

    let mut suspended = before.clone();
    suspended.status = Suspended;
    assert_eq!(super::left_public(&before, &suspended).map(|f| f.id), Some(before.file.id.clone()));

    let mut new_image = before.clone();
    new_image.file.id = "another".to_string();
    assert_eq!(super::left_public(&before, &new_image).map(|f| f.id), Some(before.file.id.clone()));

    let mut renamed = before.clone();
    renamed.name = "Band".to_string();
    assert!(super::left_public(&before, &renamed).is_none());
    assert!(super::left_public(&suspended, &before).is_none());
}

async fn show_name(harness: &TestHarness, session: &Session, show: bool) {
    let res = harness
        .client
        .put("/community/creators/@me/public-name")
        .header(ContentType::JSON)
        .header(Header::new("x-session-token", session.token.clone()))
        .body(json!({ "show_public_name": show }).to_string())
        .dispatch()
        .await;
    assert_eq!(res.status(), Status::NoContent);
}

#[rocket::async_test]
async fn the_public_never_gets_a_handle() {
    let harness = TestHarness::new().await;
    let (session, user) = creator(&harness).await;
    let (_, other, _) = harness.new_user().await;
    let (_, item) = submit_design(&harness, &session, &user, "Ring").await;
    let item = item.unwrap();

    let raw = harness
        .client
        .get("/community/decorations")
        .header(Header::new("x-session-token", other.token.clone()))
        .dispatch()
        .await
        .into_string()
        .await
        .unwrap();
    assert!(!raw.contains("discriminator") && !raw.contains("\"username\""), "{raw}");
    assert!(!raw.contains(&format!("#{}", user.discriminator)), "{raw}");

    // no display name: the username, without the tag
    let page = public_list(&harness, &other).await;
    let card = page.creators.iter().find(|c| c.id == user.id).unwrap();
    assert_eq!(card.display_name, user.username);
    assert!(!card.open_page);

    let details = harness
        .client
        .get(format!("/community/items/{}", item.id))
        .header(Header::new("x-session-token", other.token.clone()))
        .dispatch()
        .await
        .into_string()
        .await
        .unwrap();
    assert!(!details.contains("discriminator"), "{details}");
}

#[rocket::async_test]
async fn a_display_name_goes_first() {
    let harness = TestHarness::new().await;
    let (session, mut user) = creator(&harness).await;
    user.update(
        &harness.db,
        revolt_database::PartialUser {
            display_name: Some("Layla".to_string()),
            ..Default::default()
        },
        vec![],
    )
    .await
    .unwrap();
    submit_design(&harness, &session, &user, "Ring").await;
    let page = public_list(&harness, &session).await;
    let card = page.creators.iter().find(|c| c.id == user.id).unwrap();
    assert_eq!(card.display_name, "Layla");
}

#[rocket::async_test]
async fn a_creators_page_opens_only_if_they_turn_it_on() {
    let harness = TestHarness::new().await;
    let (session, user) = creator(&harness).await;
    let (_, other, _) = harness.new_user().await;
    submit_design(&harness, &session, &user, "Ring").await;
    let profile = format!("/community/creators/{}", user.id);
    let by_creator = format!("/community/decorations?creator={}", user.id);

    // off: nobody but the creator, whether signed in or not
    assert_eq!(get_status(&harness, &profile, None).await, Status::NotFound);
    assert_eq!(get_status(&harness, &profile, Some(&other)).await, Status::NotFound);
    assert_eq!(get_status(&harness, &by_creator, Some(&other)).await, Status::NotFound);
    assert_eq!(get_status(&harness, &profile, Some(&session)).await, Status::Ok);
    assert_eq!(get_status(&harness, &by_creator, Some(&session)).await, Status::Ok);
    // and searching their username finds nothing that links them to it
    let search = format!("/community/decorations?query={}", user.username);
    let found: v0::CommunityPage = harness
        .client
        .get(search)
        .header(Header::new("x-session-token", other.token.clone()))
        .dispatch()
        .await
        .into_json()
        .await
        .unwrap();
    assert!(found.items.is_empty());

    show_name(&harness, &session, true).await;
    assert_eq!(get_status(&harness, &profile, Some(&other)).await, Status::Ok);
    assert_eq!(get_status(&harness, &by_creator, Some(&other)).await, Status::Ok);
    let page = public_list(&harness, &other).await;
    assert!(page.creators.iter().find(|c| c.id == user.id).unwrap().open_page);
}

#[rocket::async_test]
async fn staff_keep_the_handle() {
    let harness = TestHarness::new().await;
    let (_, user) = creator(&harness).await;
    let record = super::admin::creator_change(
        &harness.db,
        "01ACTOR0000000000000000000",
        v0::DataCreatorAction {
            user: user.id.clone(),
            action: "reinstate".to_string(),
            reason: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(record.user.username, user.username);
    assert_eq!(record.user.discriminator, user.discriminator);
}

const TERMS: &str = revolt_database::CREATOR_TERMS_VERSION;

async fn upload_effect(harness: &TestHarness, user: &User) -> String {
    let id = upload(harness, user).await;
    let mut file = harness.db.fetch_attachment("decorations", &id).await.unwrap();
    let new_id = TestHarness::rand_string();
    file.id = new_id.clone();
    file.tag = "effects".to_string();
    file.filename = "effect.gif".to_string();
    harness.db.insert_attachment(&file).await.unwrap();
    new_id
}

async fn post_effect(
    harness: &TestHarness,
    session: &Session,
    file: &str,
    name: &str,
    rights: serde_json::Value,
    submit: bool,
) -> (Status, Option<v0::CommunityItem>) {
    let res = harness
        .client
        .post("/community/effects")
        .header(ContentType::JSON)
        .header(Header::new("x-session-token", session.token.clone()))
        .body(json!({ "name": name, "file": file, "submit": submit, "rights": rights }).to_string())
        .dispatch()
        .await;
    let status = res.status();
    let body = if status == Status::Ok {
        res.into_json::<v0::CommunityItem>().await
    } else {
        None
    };
    (status, body)
}

fn promise() -> serde_json::Value {
    json!({ "confirmed": true, "terms_version": TERMS, "ai_parts": "none" })
}

/// An effect sent by its creator: live at once, as every design
async fn approved_effect(harness: &TestHarness, session: &Session, user: &User, name: &str) -> v0::CommunityItem {
    let file = upload_effect(harness, user).await;
    let (status, item) = post_effect(harness, session, &file, name, promise(), true).await;
    assert_eq!(status, Status::Ok);
    let item = item.unwrap();
    assert_eq!(item.status, v0::CommunityItemStatus::Published);
    item
}

/// An effect sent before effects went live at once (2026-11-29): it still
/// waits in the review queue, and a reviewer decides it as before
async fn waiting_effect(harness: &TestHarness, session: &Session, user: &User) -> String {
    let file = upload_effect(harness, user).await;
    let (status, item) = post_effect(harness, session, &file, "Snow", promise(), false).await;
    assert_eq!(status, Status::Ok);
    let id = item.unwrap().id;
    let mut stored = harness.db.fetch_community_item(&id).await.unwrap();
    let version = stored.version;
    stored.status = revolt_database::CommunityItemStatus::PendingReview;
    stored.version += 1;
    assert!(harness.db.update_community_item(&stored, version, false).await.unwrap());
    id
}

async fn effects_list(harness: &TestHarness) -> v0::CommunityPage {
    harness
        .client
        .get("/community/effects")
        .dispatch()
        .await
        .into_json::<v0::CommunityPage>()
        .await
        .expect("page")
}

async fn wear_effect(harness: &TestHarness, session: &Session, id: &str) -> Status {
    harness
        .client
        .patch("/users/@me")
        .header(ContentType::JSON)
        .header(Header::new("x-session-token", session.token.clone()))
        .body(json!({ "style": { "effect": format!("c:{id}") } }).to_string())
        .dispatch()
        .await
        .status()
}

#[rocket::async_test]
// owner, 2026-11-29: an effect waited for a reviewer, unlike its siblings
async fn an_effect_goes_live_at_once_then_anyone_can_wear_it() {
    let harness = TestHarness::new().await;
    let (session, user) = creator(&harness).await;
    let (_, wearer_session, wearer) = harness.new_user().await;

    let file = upload_effect(&harness, &user).await;
    let (status, item) = post_effect(&harness, &session, &file, "Snow", promise(), true).await;
    assert_eq!(status, Status::Ok);
    let item = item.unwrap();
    assert_eq!(item.status, v0::CommunityItemStatus::Published);
    assert!(item.published_at.is_some());
    assert_eq!(item.rights.as_ref().unwrap().terms_version, TERMS);
    assert!(item.rights.as_ref().unwrap().confirmed_at > 0);

    let page = effects_list(&harness).await;
    assert!(listed(&page, &item.id));
    // what the creator promised stays between them and the reviewers
    assert!(page.items[0].rights.is_none());

    assert_eq!(wear_effect(&harness, &wearer_session, &item.id).await, Status::Ok);
    let worn = harness.db.fetch_user(&wearer.id).await.unwrap();
    let style = worn.style.unwrap();
    assert_eq!(style.effect, Some(format!("c:{}", item.id)));
    assert_eq!(style.effect_file, Some(file));
    assert_eq!(harness.db.fetch_community_item(&item.id).await.unwrap().popularity, 1);
}

#[rocket::async_test]
async fn an_effect_needs_the_creators_promise() {
    let harness = TestHarness::new().await;
    let (session, user) = creator(&harness).await;

    let file = upload_effect(&harness, &user).await;
    for rights in [
        serde_json::Value::Null,
        json!({ "confirmed": false, "terms_version": TERMS }),
        json!({ "confirmed": true, "terms_version": "1999-01-01" }),
    ] {
        let (status, _) = post_effect(&harness, &session, &file, "Snow", rights, true).await;
        assert_ne!(status, Status::Ok);
    }
    // a draft can wait for it, but can't be sent without it
    let (status, item) =
        post_effect(&harness, &session, &file, "Snow", serde_json::Value::Null, false).await;
    assert_eq!(status, Status::Ok);
    let item = item.unwrap();
    let res = harness
        .client
        .post(format!("/community/items/{}/submit", item.id))
        .header(Header::new("x-session-token", session.token.clone()))
        .dispatch()
        .await;
    assert_ne!(res.status(), Status::Ok);
}

#[rocket::async_test]
async fn a_new_file_needs_a_new_promise() {
    let harness = TestHarness::new().await;
    let (session, user) = creator(&harness).await;
    let file = upload_effect(&harness, &user).await;
    let (_, item) = post_effect(&harness, &session, &file, "Snow", promise(), true).await;
    let item = item.unwrap();

    let new_file = upload_effect(&harness, &user).await;
    let refused = harness
        .client
        .patch(format!("/community/items/{}", item.id))
        .header(ContentType::JSON)
        .header(Header::new("x-session-token", session.token.clone()))
        .body(json!({ "file": new_file, "submit": true }).to_string())
        .dispatch()
        .await;
    assert_ne!(refused.status(), Status::Ok);
    let sent = harness
        .client
        .patch(format!("/community/items/{}", item.id))
        .header(ContentType::JSON)
        .header(Header::new("x-session-token", session.token.clone()))
        .body(json!({ "file": new_file, "submit": true, "rights": promise() }).to_string())
        .dispatch()
        .await;
    assert_eq!(sent.status(), Status::Ok);
    // sent with the promise, the new file is live at once
    let stored = harness.db.fetch_community_item(&item.id).await.unwrap();
    assert_eq!(stored.file.id, new_file);
    assert_eq!(stored.status, revolt_database::CommunityItemStatus::Published);
    assert!(stored.pending.is_none());
}

#[rocket::async_test]
async fn an_effect_only_takes_a_file_from_the_effects_tag() {
    let harness = TestHarness::new().await;
    let (session, user) = creator(&harness).await;
    let decoration_file = upload(&harness, &user).await;
    let (status, _) = post_effect(&harness, &session, &decoration_file, "Snow", promise(), true).await;
    assert_eq!(status, Status::NotFound);
}

#[rocket::async_test]
async fn an_effect_cannot_use_blocked_names() {
    let harness = TestHarness::new().await;
    let (session, user) = creator(&harness).await;
    for name in ["Zrzur snow", "زرزور", "Official rain", "Staff glow"] {
        let file = upload_effect(&harness, &user).await;
        let (status, _) = post_effect(&harness, &session, &file, name, promise(), true).await;
        assert_ne!(status, Status::Ok, "{name}");
    }
    let file = upload_effect(&harness, &user).await;
    let res = harness
        .client
        .post("/community/effects")
        .header(ContentType::JSON)
        .header(Header::new("x-session-token", session.token.clone()))
        .body(json!({ "name": "Snow", "file": file, "tags": ["discord"] }).to_string())
        .dispatch()
        .await;
    assert_ne!(res.status(), Status::Ok);
}

#[rocket::async_test]
async fn taking_an_effect_down_tells_the_creator_who_can_appeal() {
    let harness = TestHarness::new().await;
    let (session, user) = creator(&harness).await;
    let (boss, _) = reviewer(&harness).await;
    let (_, wearer_session, wearer) = harness.new_user().await;
    let item = approved_effect(&harness, &session, &user, "Snow").await;
    assert_eq!(wear_effect(&harness, &wearer_session, &item.id).await, Status::Ok);

    assert_eq!(act(&harness, &boss, &item.id, "suspend", Some("Breaks the rules")).await, Status::Ok);

    let actions = harness.db.fetch_safety_actions_for_user(&user.id).await.unwrap();
    assert_eq!(actions.len(), 1);
    let action = &actions[0];
    assert_eq!(action.kind, v0::SafetyActionKind::SuspendCommunityItem);
    assert!(action.appealable);
    assert!(!action.automated_decision);
    assert_eq!(action.public_reason, "Breaks the rules");
    assert!(action.case_id.is_some());

    let worn = harness.db.fetch_user(&wearer.id).await.unwrap();
    assert!(worn.style.and_then(|style| style.effect).is_none());
    assert!(!listed(&effects_list(&harness).await, &item.id));
}

#[rocket::async_test]
async fn five_reports_hide_an_effect_for_now_and_say_it_was_automatic() {
    let harness = TestHarness::new().await;
    let (session, user) = creator(&harness).await;
    let item = approved_effect(&harness, &session, &user, "Snow").await;

    for _ in 0..revolt_database::COMMUNITY_REPORTS_TO_HIDE {
        let (_, reporter, _) = harness.new_user().await;
        let res = harness
            .client
            .post(format!("/community/items/{}/report", item.id))
            .header(Header::new("x-session-token", reporter.token.clone()))
            .dispatch()
            .await;
        assert_eq!(res.status(), Status::NoContent);
    }

    let actions = harness.db.fetch_safety_actions_for_user(&user.id).await.unwrap();
    assert_eq!(actions.len(), 1);
    assert!(actions[0].automated_decision && actions[0].automated_detection);
    let case = harness.db.fetch_safety_case(actions[0].case_id.as_ref().unwrap()).await.unwrap();
    assert!(case.status.is_open(), "a person still has to look");
    assert_eq!(case.priority, v0::SafetyPriority::Urgent);
}

#[rocket::async_test]
async fn decorations_still_go_live_at_once_with_the_promise() {
    let harness = TestHarness::new().await;
    let (session, user) = creator(&harness).await;
    let (status, item) = submit_design(&harness, &session, &user, "Official ring").await;
    assert_eq!(status, Status::Ok);
    let item = item.unwrap();
    assert_eq!(item.status, v0::CommunityItemStatus::Published);
    assert_eq!(item.rights.unwrap().terms_version, TERMS);
}

async fn post_design(harness: &TestHarness, session: &Session, kind: &str, body: serde_json::Value) -> Status {
    harness
        .client
        .post(format!("/community/{kind}"))
        .header(ContentType::JSON)
        .header(Header::new("x-session-token", session.token.clone()))
        .body(body.to_string())
        .dispatch()
        .await
        .status()
}

/// Every kind is published with the creator's promise, not only effects
/// (Creator Terms: accepted before the first submission; parts by others and
/// AI parts are named in the submission)
#[rocket::async_test]
async fn no_design_is_published_without_the_promise() {
    let harness = TestHarness::new().await;
    let (session, user) = creator(&harness).await;

    for kind in ["decorations", "nameplates"] {
        // publishing in one step
        let file = upload(&harness, &user).await;
        let body = json!({ "name": "Ring", "file": file, "submit": true });
        assert_eq!(post_design(&harness, &session, kind, body).await, Status::BadRequest);
        // an old version of the terms, or an unticked box, is no promise
        for rights in [
            json!({ "confirmed": false, "terms_version": TERMS }),
            json!({ "confirmed": true, "terms_version": "2020-01-01" }),
        ] {
            let body = json!({ "name": "Ring", "file": file, "submit": true, "rights": rights });
            assert_eq!(post_design(&harness, &session, kind, body).await, Status::BadRequest);
        }
        // the refused upload is still usable: a draft needs no promise yet
        let body = json!({ "name": "Ring", "file": file });
        assert_eq!(post_design(&harness, &session, kind, body).await, Status::Ok);
    }

    // a draft without the promise does not publish by the button either
    let mine = harness.db.fetch_community_items(revolt_database::CommunityItemQuery {
        creator_id: Some(&user.id),
        limit: 10,
        ..Default::default()
    });
    let draft = mine.await.unwrap().pop().unwrap();
    assert!(draft.rights.is_none());
    assert_eq!(act(&harness, &session, &draft.id, "submit", None).await, Status::BadRequest);
    // given with an edit, it publishes
    let sent = json!({ "rights": promise(), "submit": true });
    assert_eq!(edit_design(&harness, &session, &draft.id, sent).await, Status::Ok);
    let stored = harness.db.fetch_community_item(&draft.id).await.unwrap();
    assert_eq!(stored.status, revolt_database::CommunityItemStatus::Published);
    assert!(stored.rights.is_some());
}

/// A design published before the promise was asked of every kind stays up,
/// and a reviewer can still reinstate it; its next version needs the promise
#[rocket::async_test]
async fn a_design_from_before_the_promise_stays_but_its_next_version_needs_one() {
    let harness = TestHarness::new().await;
    let (session, user) = creator(&harness).await;
    let (rs, _) = reviewer(&harness).await;
    let (_, live) = submit_design(&harness, &session, &user, "Old ring").await;
    let live = live.unwrap();
    let mut stored = harness.db.fetch_community_item(&live.id).await.unwrap();
    let version = stored.version;
    stored.rights = None;
    stored.version += 1;
    assert!(harness.db.update_community_item(&stored, version, false).await.unwrap());

    assert_eq!(act(&harness, &rs, &live.id, "suspend", Some("looking")).await, Status::Ok);
    assert_eq!(act(&harness, &rs, &live.id, "approve", None).await, Status::Ok);

    // a promise given under older terms does not publish a draft either (L-42)
    let (_, draft) = create_design(&harness, &session, &user, "Under old terms", false).await;
    let draft = draft.unwrap();
    let mut old = harness.db.fetch_community_item(&draft.id).await.unwrap();
    let version = old.version;
    old.rights.as_mut().unwrap().terms_version = "2020-01-01".to_string();
    old.version += 1;
    assert!(harness.db.update_community_item(&old, version, false).await.unwrap());
    assert_eq!(act(&harness, &session, &draft.id, "submit", None).await, Status::BadRequest);
    let again = json!({ "submit": true });
    assert_eq!(edit_design(&harness, &session, &draft.id, again).await, Status::BadRequest);
    let promised = json!({ "submit": true, "rights": promise() });
    assert_eq!(edit_design(&harness, &session, &draft.id, promised).await, Status::Ok);

    let renamed = json!({ "name": "Old ring 2", "submit": true });
    assert_eq!(edit_design(&harness, &session, &live.id, renamed.clone()).await, Status::BadRequest);
    let mut with_promise = renamed;
    with_promise["rights"] = promise();
    assert_eq!(edit_design(&harness, &session, &live.id, with_promise).await, Status::Ok);
}

/// A withdrawn design comes back as a draft with everything it had, and is
/// published again like any draft (Creator Terms: "so you can publish it
/// again"). Nobody else can take it back, and nothing else is restored.
#[rocket::async_test]
async fn a_creator_takes_a_withdrawn_design_back() {
    let harness = TestHarness::new().await;
    let (session, user) = creator(&harness).await;
    let (other_session, _) = creator(&harness).await;
    let (rs, _) = reviewer(&harness).await;
    let (_, live) = submit_design(&harness, &session, &user, "Ring").await;
    let live = live.unwrap();

    // only a withdrawn design
    assert_eq!(act(&harness, &session, &live.id, "restore", None).await, Status::BadRequest);
    assert_eq!(act(&harness, &session, &live.id, "archive", None).await, Status::Ok);
    assert_eq!(act(&harness, &other_session, &live.id, "restore", None).await, Status::NotFound);

    assert_eq!(act(&harness, &session, &live.id, "restore", None).await, Status::Ok);
    let stored = harness.db.fetch_community_item(&live.id).await.unwrap();
    assert_eq!(stored.status, revolt_database::CommunityItemStatus::Draft);
    assert_eq!(stored.name, "Ring");
    assert_eq!(stored.file.id, live.file.id);
    // a draft: not in the gallery
    assert!(public_list(&harness, &rs).await.items.iter().all(|i| i.id != live.id));
    // and it is published again like any draft
    assert_eq!(act(&harness, &session, &live.id, "submit", None).await, Status::Ok);
    assert!(public_list(&harness, &rs).await.items.iter().any(|i| i.id == live.id));

    // a design a reviewer took down is not the creator's to bring back
    assert_eq!(act(&harness, &rs, &live.id, "suspend", Some("reported")).await, Status::Ok);
    assert_eq!(act(&harness, &session, &live.id, "restore", None).await, Status::BadRequest);

    // a design staff withdrew is a takedown: the creator cannot bring it back
    let (admin_session, admin) = creator(&harness).await;
    set_role(&harness, &admin, vec![PlatformPermission::CosmeticsManageAll], None).await;
    let (_, pulled) = submit_design(&harness, &session, &user, "Pulled").await;
    let pulled = pulled.unwrap();
    assert_eq!(act(&harness, &admin_session, &pulled.id, "archive", None).await, Status::Ok);
    assert_eq!(act(&harness, &session, &pulled.id, "restore", None).await, Status::BadRequest);
    let stored = harness.db.fetch_community_item(&pulled.id).await.unwrap();
    assert_eq!(stored.status, revolt_database::CommunityItemStatus::Archived);

    // staff withdrawing a draft nobody saw is a decision too: the creator
    // gets a statement with the reason and can appeal (D-49)
    let (_, sketch) = create_design(&harness, &session, &user, "Sketch", false).await;
    let sketch = sketch.unwrap();
    assert_eq!(
        act(&harness, &admin_session, &sketch.id, "archive", Some("copied artwork")).await,
        Status::Ok
    );
    let actions = harness.db.fetch_safety_actions_for_user(&user.id).await.unwrap();
    let statement = actions.iter().find(|a| a.target.id == sketch.id).expect("a statement");
    assert_eq!(statement.public_reason, "copied artwork");
    assert!(statement.appealable);

    // the creator reads what happened in the history, not who of staff did
    // it; their own entries keep their id (P-89)
    let res = harness
        .client
        .get(format!("/community/items/{}", pulled.id))
        .header(Header::new("x-session-token", session.token.clone()))
        .dispatch()
        .await;
    let details = res.into_json::<v0::CommunityItemDetails>().await.unwrap();
    let by = |action: &str| {
        details.history.iter().find(|entry| entry.action == action).map(|entry| entry.actor_id.clone())
    };
    assert_eq!(by("Publish").as_deref(), Some(user.id.as_str()));
    assert_eq!(by("Archive").as_deref(), Some(""));

    // nothing changes while the creator is suspended
    let (_, gone) = submit_design(&harness, &session, &user, "Gone").await;
    let gone = gone.unwrap();
    assert_eq!(act(&harness, &session, &gone.id, "archive", None).await, Status::Ok);
    change_creator(&harness, &user, "suspend", Some("stolen art")).await;
    assert_eq!(act(&harness, &session, &gone.id, "restore", None).await, Status::Forbidden);
}

#[rocket::async_test]
async fn a_suspended_creator_cannot_send_or_change_an_effect() {
    let harness = TestHarness::new().await;
    let (session, user) = creator(&harness).await;
    let file = upload_effect(&harness, &user).await;
    let (_, draft) = post_effect(&harness, &session, &file, "Snow", promise(), false).await;
    let draft = draft.unwrap();

    change_creator(&harness, &user, "suspend", Some("Rules")).await;

    let other = upload_effect(&harness, &user).await;
    let (status, _) = post_effect(&harness, &session, &other, "Rain", promise(), true).await;
    assert_ne!(status, Status::Ok);
    let res = harness
        .client
        .post(format!("/community/items/{}/submit", draft.id))
        .header(Header::new("x-session-token", session.token.clone()))
        .dispatch()
        .await;
    assert_ne!(res.status(), Status::Ok);
    // they still see their own work
    let res = harness
        .client
        .get("/community/mine")
        .header(Header::new("x-session-token", session.token.clone()))
        .dispatch()
        .await;
    assert_eq!(res.status(), Status::Ok);
}

async fn profile_of(harness: &TestHarness, session: &Session, id: &str) -> v0::UserProfile {
    harness
        .client
        .get(format!("/users/{id}/profile"))
        .header(Header::new("x-session-token", session.token.clone()))
        .dispatch()
        .await
        .into_json::<v0::UserProfile>()
        .await
        .expect("profile")
}

async fn creations_of(harness: &TestHarness, session: &Session, id: &str) -> (Status, String) {
    let res = harness
        .client
        .get(format!("/community/creators/{id}/designs"))
        .header(Header::new("x-session-token", session.token.clone()))
        .dispatch()
        .await;
    (res.status(), res.into_string().await.unwrap_or_default())
}

async fn friends(harness: &TestHarness, user: &User, other: &User) {
    let mut a = harness.db.fetch_user(&user.id).await.unwrap();
    let mut b = harness.db.fetch_user(&other.id).await.unwrap();
    #[allow(clippy::disallowed_methods)]
    a.apply_relationship(
        &harness.db,
        &mut b,
        revolt_database::RelationshipStatus::Friend,
        revolt_database::RelationshipStatus::Friend,
    )
    .await
    .unwrap();
}

#[rocket::async_test]
async fn a_closed_page_keeps_their_creations_and_its_name_closed() {
    let harness = TestHarness::new().await;
    let (session, user) = creator(&harness).await;
    let (_, viewer_session, viewer) = harness.new_user().await;
    friends(&harness, &user, &viewer).await;
    let (_, item) = submit_design(&harness, &session, &user, "Ring").await;
    let item = item.unwrap();

    // the page stays closed, as it does for anyone who never opened it
    let page = harness
        .client
        .get(format!("/community/creators/{}", user.id))
        .header(Header::new("x-session-token", viewer_session.token.clone()))
        .dispatch()
        .await;
    assert_eq!(page.status(), Status::NotFound);

    assert!(profile_of(&harness, &viewer_session, &user.id).await.creator);
    assert!(profile_of(&harness, &session, &user.id).await.creator);
    let (status, body) = creations_of(&harness, &viewer_session, &user.id).await;
    assert_eq!(status, Status::Ok);
    let items: Vec<v0::CommunityItem> = serde_json::from_str(&body).unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].id, item.id);
    // nothing but the designs: no name, no avatar, no open-page flag
    for word in ["display_name", "username", "avatar", "open_page"] {
        assert!(!body.contains(word), "{word} in {body}");
    }
}

#[rocket::async_test]
async fn only_an_active_creator_counts_on_a_profile() {
    let harness = TestHarness::new().await;
    let (_session, user) = creator(&harness).await;
    let (_, viewer_session, viewer) = harness.new_user().await;
    friends(&harness, &user, &viewer).await;

    change_creator(&harness, &user, "suspend", Some("Rules")).await;
    assert!(!profile_of(&harness, &viewer_session, &user.id).await.creator);
    assert_eq!(creations_of(&harness, &viewer_session, &user.id).await.0, Status::NotFound);

    change_creator(&harness, &user, "reinstate", None).await;
    assert!(profile_of(&harness, &viewer_session, &user.id).await.creator);

    change_creator(&harness, &user, "revoke", None).await;
    assert!(!profile_of(&harness, &viewer_session, &user.id).await.creator);
    assert_eq!(creations_of(&harness, &viewer_session, &user.id).await.0, Status::NotFound);

    let (_, plain_session, plain) = harness.new_user().await;
    assert!(!profile_of(&harness, &plain_session, &plain.id).await.creator);
}

#[rocket::async_test]
async fn a_minors_creations_stop_where_their_links_stop() {
    let harness = TestHarness::new().await;
    let (_session, user) = creator(&harness).await;
    let (_, friend_session, friend) = harness.new_user().await;
    let (_, stranger_session, _stranger) = harness.new_user().await;
    friends(&harness, &user, &friend).await;

    // no stated age counts as a minor, the safe side
    assert!(profile_of(&harness, &friend_session, &user.id).await.creator);
    let seen = harness
        .client
        .get(format!("/users/{}/profile", user.id))
        .header(Header::new("x-session-token", stranger_session.token.clone()))
        .dispatch()
        .await;
    if seen.status() == Status::Ok {
        let profile = seen.into_json::<v0::UserProfile>().await.unwrap();
        assert!(!profile.creator);
    }
    assert_ne!(creations_of(&harness, &stranger_session, &user.id).await.0, Status::Ok);
}

/// Someone of this age, by the month and year of birth they declared
async fn declare_age(harness: &TestHarness, user: &User, age: i32) {
    let now = iso8601_timestamp::Timestamp::now_utc();
    let mut account = harness.db.fetch_account(&user.id).await.unwrap();
    account.age = Some(revolt_database::AccountAge::declare((
        now.year() - age - 1,
        u8::from(now.month()),
    )));
    account.save(&harness.db).await.unwrap();
}

fn says_adults_only(error: revolt_result::Error) {
    match error.error_type {
        revolt_result::ErrorType::FailedValidation { fields, .. } => {
            assert_eq!(fields[0].rule, "age16");
        }
        other => panic!("refused with {other:?}"),
    }
}

async fn manager(harness: &TestHarness) -> (Session, User) {
    let (_, session, user) = harness.new_user().await;
    set_role(harness, &user, vec![PlatformPermission::CosmeticsManageAll], None).await;
    (session, user)
}

#[rocket::async_test]
async fn only_someone_who_declared_16_can_be_given_the_rank() {
    let harness = TestHarness::new().await;
    // under the minimum age of an account (an old or corrected age)
    let (_, _, teen) = harness.new_user().await;
    declare_age(&harness, &teen, 15).await;
    let (_, _, unknown) = harness.new_user_without_age().await;
    let (admin, _) = manager(&harness).await;

    for user in [&teen, &unknown] {
        for action in ["grant", "reinstate"] {
            let error = super::admin::creator_change(
                &harness.db,
                "01ACTOR0000000000000000000",
                v0::DataCreatorAction {
                    user: user.id.clone(),
                    action: action.to_string(),
                    reason: None,
                },
            )
            .await
            .expect_err("a minor is refused");
            says_adults_only(error);
        }
        // the permission route is a way to the same rank
        let res = harness
            .client
            .post("/admin/permissions")
            .header(ContentType::JSON)
            .header(Header::new("x-session-token", admin.token.clone()))
            .body(json!({ "user": user.id, "permissions": ["cosmetics.submit"] }).to_string())
            .dispatch()
            .await;
        assert_eq!(res.status(), Status::BadRequest);
        assert!(harness.db.fetch_platform_role(&user.id).await.unwrap().is_none());
    }

    // sixteen is enough (owner, 2026-11-30; it was eighteen)
    let (_, _, sixteen) = harness.new_user().await;
    declare_age(&harness, &sixteen, 16).await;
    change_creator(&harness, &sixteen, "grant", None).await;
}

#[rocket::async_test]
async fn a_minor_who_has_the_rank_cannot_publish() {
    let harness = TestHarness::new().await;
    let (session, user) = creator(&harness).await;
    let (status, live) = submit_design(&harness, &session, &user, "Older design").await;
    assert_eq!(status, Status::Ok);
    let live = live.unwrap();
    let (_, draft) = create_design(&harness, &session, &user, "Draft", false).await;
    let draft = draft.unwrap();
    declare_age(&harness, &user, 15).await;

    assert_eq!(
        create_design(&harness, &session, &user, "New design", true).await.0,
        Status::Forbidden
    );
    let submit = harness
        .client
        .post(format!("/community/items/{}/submit", draft.id))
        .header(Header::new("x-session-token", session.token.clone()))
        .dispatch()
        .await;
    assert_eq!(submit.status(), Status::Forbidden);
    let edit = harness
        .client
        .patch(format!("/community/items/{}", live.id))
        .header(ContentType::JSON)
        .header(Header::new("x-session-token", session.token.clone()))
        .body(json!({ "name": "Changed" }).to_string())
        .dispatch()
        .await;
    assert_eq!(edit.status(), Status::Forbidden);

    // uploads ask the same question, and the app is told
    let fresh = harness.db.fetch_user(&user.id).await.unwrap();
    let perms = revolt_database::platform_permissions(&harness.db, &fresh).await.unwrap();
    assert!(!perms.has(PlatformPermission::CosmeticsSubmit));
    assert!(perms.has(PlatformPermission::CosmeticsManageOwn));
    let told = harness
        .client
        .get("/community/permissions")
        .header(Header::new("x-session-token", session.token.clone()))
        .dispatch()
        .await
        .into_json::<v0::CommunityPermissions>()
        .await
        .unwrap();
    assert!(!told.permissions.iter().any(|p| p == "cosmetics.submit"));
}

#[rocket::async_test]
async fn no_stated_age_cannot_publish_either() {
    let harness = TestHarness::new().await;
    let (_, session, user) = harness.new_user_without_age().await;
    set_role(
        &harness,
        &user,
        vec![PlatformPermission::CosmeticsSubmit, PlatformPermission::CosmeticsManageOwn],
        Some(CreatorStanding::Active),
    )
    .await;
    let perms = revolt_database::platform_permissions(&harness.db, &user).await.unwrap();
    assert!(!perms.has(PlatformPermission::CosmeticsSubmit));
    // the session itself is asked for an age first: the rule above still holds
    assert_ne!(create_design(&harness, &session, &user, "Design", true).await.0, Status::Ok);
}

/// A creator with one design in each state that matters: live, worn and
/// saved with a new image still waiting, sent to a reviewer, and a draft
struct Erasable {
    user: User,
    wearer: User,
    items: Vec<String>,
    files: Vec<String>,
}

async fn erasable(harness: &TestHarness) -> Erasable {
    let (session, user) = creator(harness).await;
    let (_, wearer_session, wearer) = harness.new_user().await;

    let live = submit_design(harness, &session, &user, "Live").await.1.unwrap();
    let old_file = live.file.id.clone();
    let new_file = upload(harness, &user).await;
    let res = harness
        .client
        .patch(format!("/community/items/{}", live.id))
        .header(ContentType::JSON)
        .header(Header::new("x-session-token", session.token.clone()))
        .body(json!({ "file": new_file }).to_string())
        .dispatch()
        .await;
    assert_eq!(res.status(), Status::Ok);
    assert_eq!(wear(harness, &wearer_session, &live.id).await, Status::Ok);
    let res = harness
        .client
        .put(format!("/community/items/{}/favourite", live.id))
        .header(Header::new("x-session-token", wearer_session.token.clone()))
        .dispatch()
        .await;
    assert_eq!(res.status(), Status::NoContent);

    let effect = upload_effect(harness, &user).await;
    let (status, pending) = post_effect(harness, &session, &effect, "Waiting", promise(), true).await;
    assert_eq!(status, Status::Ok);
    let pending = pending.unwrap();
    let draft = create_design(harness, &session, &user, "Draft", false).await.1.unwrap();

    Erasable {
        user,
        wearer,
        files: vec![old_file, new_file, effect, draft.file.id.clone()],
        items: vec![live.id, pending.id, draft.id],
    }
}

async fn assert_erased(harness: &TestHarness, what: &Erasable) {
    for id in &what.items {
        assert!(harness.db.fetch_community_item(id).await.is_err(), "{id} stayed");
        assert!(harness.db.fetch_community_reviews(id).await.unwrap().is_empty());
    }
    let released = harness.db.fetch_deleted_attachments().await.unwrap();
    for id in &what.files {
        assert!(released.iter().any(|file| &file.id == id), "{id} not released");
    }
    assert!(harness
        .db
        .fetch_community_items(revolt_database::CommunityItemQuery {
            creator_id: Some(&what.user.id),
            limit: 10,
            ..Default::default()
        })
        .await
        .unwrap()
        .is_empty());

    let worn = harness.db.fetch_user(&what.wearer.id).await.unwrap();
    assert!(worn
        .style
        .is_none_or(|style| style.decoration.is_none() && style.decoration_file.is_none()));
    assert!(harness.db.fetch_community_favourites(&what.wearer.id).await.unwrap().is_empty());
}

#[rocket::async_test]
async fn erasing_an_account_removes_its_designs_and_their_files() {
    let harness = TestHarness::new().await;
    let what = erasable(&harness).await;

    // what the crond task does for an account that is due
    let mut account = harness.db.fetch_account(&what.user.id).await.unwrap();
    let mut user = harness.db.fetch_user(&what.user.id).await.unwrap();
    user.delete(&harness.db).await.unwrap();
    account.mark_deleted(&harness.db).await.unwrap();
    assert_erased(&harness, &what).await;
    let role = harness.db.fetch_platform_role(&what.user.id).await.unwrap().unwrap();
    assert!(role.creator.is_none() && role.permissions.is_empty() && !role.show_public_name);

    // crond tries again after a failure further on: nothing goes wrong
    account.mark_deleted(&harness.db).await.unwrap();
    assert_erased(&harness, &what).await;
}

#[rocket::async_test]
async fn a_full_erasure_removes_the_designs_too() {
    let harness = TestHarness::new().await;
    let what = erasable(&harness).await;
    let mut account = harness.db.fetch_account(&what.user.id).await.unwrap();
    account.erase_completely(&harness.db).await.unwrap();
    assert_erased(&harness, &what).await;
}

#[rocket::async_test]
async fn a_takedown_of_an_erased_design_can_still_be_undone() {
    let harness = TestHarness::new().await;
    let (session, user) = creator(&harness).await;
    let (boss, boss_user) = reviewer(&harness).await;
    let item = approved_effect(&harness, &session, &user, "Snow").await;
    assert_eq!(act(&harness, &boss, &item.id, "suspend", Some("Rules")).await, Status::Ok);
    let action = harness.db.fetch_safety_actions_for_user(&user.id).await.unwrap().remove(0);
    let mut account = harness.db.fetch_account(&user.id).await.unwrap();
    account.mark_deleted(&harness.db).await.unwrap();

    crate::routes::safety::actions::revoke_action(&harness.db, &boss_user, action, "Mistake".to_string())
        .await
        .expect("nothing left to put back");
}

async fn post_kind(harness: &TestHarness, session: &Session, user: &User, kind: &str) -> v0::CommunityItem {
    let file = upload(harness, user).await;
    let res = harness
        .client
        .post(format!("/community/{kind}"))
        .header(ContentType::JSON)
        .header(Header::new("x-session-token", session.token.clone()))
        .body(json!({ "name": "Frame", "file": file, "submit": true, "rights": promise() }).to_string())
        .dispatch()
        .await;
    assert_eq!(res.status(), Status::Ok);
    res.into_json::<v0::CommunityItem>().await.unwrap()
}

#[rocket::async_test]
async fn taking_any_design_down_comes_with_a_statement_and_an_appeal() {
    let harness = TestHarness::new().await;
    for kind in ["decorations", "nameplates"] {
        let (session, user) = creator(&harness).await;
        let (boss, _) = reviewer(&harness).await;
        let item = post_kind(&harness, &session, &user, kind).await;

        assert_eq!(act(&harness, &boss, &item.id, "suspend", Some("Breaks the rules")).await, Status::Ok);

        let actions = harness.db.fetch_safety_actions_for_user(&user.id).await.unwrap();
        assert_eq!(actions.len(), 1, "{kind}");
        let action = &actions[0];
        assert_eq!(action.kind, v0::SafetyActionKind::SuspendCommunityItem);
        assert!(action.appealable && !action.automated_decision);
        assert_eq!(action.public_reason, "Breaks the rules");
        let case = harness.db.fetch_safety_case(action.case_id.as_ref().unwrap()).await.unwrap();
        assert_eq!(case.status, v0::SafetyStatus::ActionTaken);
    }
}

#[test]
fn wearers_are_told_what_left_their_profile() {
    use crate::routes::safety::actions::wearer_notice;
    use revolt_database::CommunityItemKind::{Decoration, Effect, Frame, Nameplate};
    for language in ["en", "ar", "de"] {
        let titles: std::collections::HashSet<_> = [Decoration, Nameplate, Effect, Frame]
            .iter()
            .map(|kind| wearer_notice(kind).0[language].clone())
            .collect();
        assert_eq!(titles.len(), 4, "{language}");
    }
    assert!(wearer_notice(&Frame).1["en"].contains("frame around your profile"));
    assert!(wearer_notice(&Nameplate).1["en"].contains("nameplate"));
    assert!(wearer_notice(&Decoration).1["de"].contains("Avatar-Rahmen"));
    assert!(wearer_notice(&Effect).1["ar"].contains("المؤثر"));
}

#[rocket::async_test]
async fn five_reports_on_a_decoration_stay_an_open_case() {
    let harness = TestHarness::new().await;
    let (session, user) = creator(&harness).await;
    let item = post_kind(&harness, &session, &user, "decorations").await;
    for _ in 0..revolt_database::COMMUNITY_REPORTS_TO_HIDE {
        let (_, reporter, _) = harness.new_user().await;
        harness
            .client
            .post(format!("/community/items/{}/report", item.id))
            .header(Header::new("x-session-token", reporter.token.clone()))
            .dispatch()
            .await;
    }
    let actions = harness.db.fetch_safety_actions_for_user(&user.id).await.unwrap();
    assert_eq!(actions.len(), 1);
    assert!(actions[0].automated_decision && actions[0].automated_detection);
    let case = harness.db.fetch_safety_case(actions[0].case_id.as_ref().unwrap()).await.unwrap();
    assert!(case.status.is_open(), "a person still has to look");
}

async fn edit_design(harness: &TestHarness, session: &Session, id: &str, body: serde_json::Value) -> Status {
    harness
        .client
        .patch(format!("/community/items/{id}"))
        .header(ContentType::JSON)
        .header(Header::new("x-session-token", session.token.clone()))
        .body(body.to_string())
        .dispatch()
        .await
        .status()
}

#[rocket::async_test]
async fn changing_a_waiting_effect_takes_it_out_of_review() {
    let harness = TestHarness::new().await;
    let (session, user) = creator(&harness).await;
    let (boss, _) = reviewer(&harness).await;
    let id = waiting_effect(&harness, &session, &user).await;

    assert_eq!(edit_design(&harness, &session, &id, json!({ "name": "Other" })).await, Status::Ok);
    let item = harness.db.fetch_community_item(&id).await.unwrap();
    assert_eq!(item.status, revolt_database::CommunityItemStatus::Draft);
    assert_ne!(act(&harness, &boss, &id, "approve", None).await, Status::Ok);

    // sending it again puts it live, as any design
    assert_eq!(act(&harness, &session, &id, "submit", None).await, Status::Ok);
    let item = harness.db.fetch_community_item(&id).await.unwrap();
    assert_eq!(item.status, revolt_database::CommunityItemStatus::Published);
    assert_eq!(item.name, "Other");
}

#[rocket::async_test]
async fn changing_a_waiting_new_version_takes_it_out_of_review() {
    let harness = TestHarness::new().await;
    let (session, user) = creator(&harness).await;
    let (boss, _) = reviewer(&harness).await;
    let item = approved_effect(&harness, &session, &user, "Snow").await;

    // a new version sent goes live at once; one only saved waits as a draft
    let sent = json!({ "name": "Frost", "submit": true });
    assert_eq!(edit_design(&harness, &session, &item.id, sent).await, Status::Ok);
    let later = json!({ "name": "Unseen" });
    assert_eq!(edit_design(&harness, &session, &item.id, later).await, Status::Ok);

    let stored = harness.db.fetch_community_item(&item.id).await.unwrap();
    assert_eq!(stored.name, "Frost");
    assert_eq!(stored.pending.unwrap().status, revolt_database::CommunityItemStatus::Draft);
    assert_ne!(act(&harness, &boss, &item.id, "approve", None).await, Status::Ok);
    let stored = harness.db.fetch_community_item(&item.id).await.unwrap();
    assert_eq!(stored.name, "Frost");
}

#[rocket::async_test]
async fn an_effect_without_the_promise_is_not_approved() {
    let harness = TestHarness::new().await;
    let (session, user) = creator(&harness).await;
    let (boss, _) = reviewer(&harness).await;
    let id = waiting_effect(&harness, &session, &user).await;

    let mut stored = harness.db.fetch_community_item(&id).await.unwrap();
    let version = stored.version;
    stored.rights = None;
    stored.version += 1;
    assert!(harness.db.update_community_item(&stored, version, false).await.unwrap());

    assert_eq!(act(&harness, &boss, &id, "approve", None).await, Status::BadRequest);
    let stored = harness.db.fetch_community_item(&id).await.unwrap();
    assert_eq!(stored.status, revolt_database::CommunityItemStatus::PendingReview);
}

#[rocket::async_test]
async fn hiding_the_creations_section_hides_them_and_the_rank() {
    let harness = TestHarness::new().await;
    let (session, user) = creator(&harness).await;
    let (_, viewer_session, viewer) = harness.new_user().await;
    friends(&harness, &user, &viewer).await;
    assert_eq!(submit_design(&harness, &session, &user, "Ring").await.0, Status::Ok);
    assert!(profile_of(&harness, &viewer_session, &user.id).await.creator);

    let res = harness
        .client
        .patch("/users/@me")
        .header(ContentType::JSON)
        .header(Header::new("x-session-token", session.token.clone()))
        .body(json!({ "profile": { "hidden_sections": ["creations"] } }).to_string())
        .dispatch()
        .await;
    assert_eq!(res.status(), Status::Ok);

    assert!(!profile_of(&harness, &viewer_session, &user.id).await.creator);
    assert_eq!(creations_of(&harness, &viewer_session, &user.id).await.0, Status::NotFound);
    // the owner still has both
    assert!(profile_of(&harness, &session, &user.id).await.creator);
    assert_eq!(creations_of(&harness, &session, &user.id).await.0, Status::Ok);
}

#[rocket::async_test]
async fn a_holder_under_16_is_not_shown_as_a_creator() {
    let harness = TestHarness::new().await;
    let (session, user) = creator(&harness).await;
    let (_, viewer_session, _) = harness.new_user().await;
    declare_age(&harness, &user, 30).await;
    let (_, item) = submit_design(&harness, &session, &user, "Ring").await;
    let id = item.unwrap().id;
    let mut role = harness.db.fetch_platform_role(&user.id).await.unwrap().unwrap();
    role.show_public_name = true;
    harness.db.save_platform_role(&role).await.unwrap();

    let page = |token: String| {
        let client = &harness.client;
        let path = format!("/community/creators/{}", user.id);
        async move {
            client
                .get(path)
                .header(Header::new("x-session-token", token))
                .dispatch()
                .await
                .status()
        }
    };
    assert_eq!(page(viewer_session.token.clone()).await, Status::Ok);
    let shown = public_list(&harness, &viewer_session).await;
    let card = shown.creators.iter().find(|c| c.id == user.id).unwrap();
    assert!(card.verified && card.open_page);

    // 17 is shown now (owner, 2026-11-30)
    declare_age(&harness, &user, 17).await;
    assert_eq!(page(viewer_session.token.clone()).await, Status::Ok);
    declare_age(&harness, &user, 15).await;
    assert_eq!(page(viewer_session.token.clone()).await, Status::NotFound);
    let shown = public_list(&harness, &viewer_session).await;
    assert!(listed(&shown, &id));
    let card = shown.creators.iter().find(|c| c.id == user.id).unwrap();
    assert!(!card.verified && !card.open_page);
}

#[rocket::async_test]
async fn the_promise_is_kept_when_given_by_an_edit_and_dropped_with_the_file() {
    let harness = TestHarness::new().await;
    let (session, user) = creator(&harness).await;
    let file = upload_effect(&harness, &user).await;
    let (status, item) = post_effect(&harness, &session, &file, "Snow", json!(null), false).await;
    assert_eq!(status, Status::Ok);
    let id = item.unwrap().id;

    let promised = json!({ "rights": promise() });
    assert_eq!(edit_design(&harness, &session, &id, promised).await, Status::Ok);
    let stored = harness.db.fetch_community_item(&id).await.unwrap();
    assert!(stored.rights.is_some());

    // the old promise was about the old file
    let new_file = upload_effect(&harness, &user).await;
    let changed = json!({ "file": new_file });
    assert_eq!(edit_design(&harness, &session, &id, changed).await, Status::Ok);
    let stored = harness.db.fetch_community_item(&id).await.unwrap();
    assert!(stored.rights.is_none());

    // promised again and sent, it is live
    let sent = json!({ "rights": promise(), "submit": true });
    assert_eq!(edit_design(&harness, &session, &id, sent).await, Status::Ok);
    let stored = harness.db.fetch_community_item(&id).await.unwrap();
    assert_eq!(stored.status, revolt_database::CommunityItemStatus::Published);
}

async fn delete(harness: &TestHarness, session: &Session, id: &str) -> Status {
    harness
        .client
        .delete(format!("/community/items/{id}"))
        .header(Header::new("x-session-token", session.token.clone()))
        .dispatch()
        .await
        .status()
}

/// A creator can delete a design they withdrew, and its file goes with it
/// (Creator Terms, CT-2). A published or taken-down design is withdrawn or
/// decided first; nobody else can delete it.
#[rocket::async_test]
async fn a_creator_deletes_a_withdrawn_design() {
    let harness = TestHarness::new().await;
    let (session, user) = creator(&harness).await;
    let (other_session, _) = creator(&harness).await;
    let (_, live) = submit_design(&harness, &session, &user, "Ring").await;
    let live = live.unwrap();

    assert_eq!(act(&harness, &session, &live.id, "archive", None).await, Status::Ok);
    // not someone else's to delete
    assert_eq!(delete(&harness, &other_session, &live.id).await, Status::NotFound);

    assert_eq!(delete(&harness, &session, &live.id).await, Status::NoContent);
    assert!(harness.db.fetch_community_item(&live.id).await.is_err());
    let file = harness.db.fetch_attachment("decorations", &live.file.id).await;
    assert!(file.map_or(true, |file| file.deleted == Some(true)), "the file goes too");
    assert_eq!(delete(&harness, &session, &live.id).await, Status::NotFound);

    // a draft that was never public can go straight away
    let (_, draft) = create_design(&harness, &session, &user, "Sketch", false).await;
    assert_eq!(delete(&harness, &session, &draft.unwrap().id).await, Status::NoContent);

    // a design a reviewer took down stays until it is decided
    let (rs, _) = reviewer(&harness).await;
    let (_, taken) = submit_design(&harness, &session, &user, "Taken").await;
    let taken = taken.unwrap();
    assert_eq!(act(&harness, &rs, &taken.id, "suspend", Some("reported")).await, Status::Ok);
    assert_eq!(delete(&harness, &session, &taken.id).await, Status::BadRequest);

    // nothing changes while the creator is suspended
    let (_, sketch) = create_design(&harness, &session, &user, "Later", false).await;
    change_creator(&harness, &user, "suspend", Some("stolen art")).await;
    assert_eq!(delete(&harness, &session, &sketch.unwrap().id).await, Status::Forbidden);
}


/// A community frame: an upload of the given size, still or moving
async fn upload_frame(harness: &TestHarness, user: &User, width: isize, height: isize, animated: bool) -> String {
    let id = upload(harness, user).await;
    let mut file = harness.db.fetch_attachment("decorations", &id).await.unwrap();
    let new_id = TestHarness::rand_string();
    file.id = new_id.clone();
    file.metadata = Metadata::Image {
        width,
        height,
        thumbhash: None,
        animated: Some(animated),
    };
    harness.db.insert_attachment(&file).await.unwrap();
    new_id
}

async fn wear_frame(harness: &TestHarness, session: &Session, value: &str) -> Status {
    harness
        .client
        .patch("/users/@me")
        .header(ContentType::JSON)
        .header(Header::new("x-session-token", session.token.clone()))
        .body(json!({ "style": { "profile_frame": value } }).to_string())
        .dispatch()
        .await
        .status()
}

#[rocket::async_test]
async fn a_frame_must_be_a_picture_of_the_template_size() {
    let harness = TestHarness::new().await;
    let (session, user) = creator(&harness).await;
    let (w, h) = v0::PROFILE_FRAME_FILE_SIZE;
    let (w, h) = (w as isize, h as isize);

    for (width, height, animated) in [(128, 128, false), (w, h + 2, false), (w / 2, h / 2, false), (w, h + 2, true)] {
        let file = upload_frame(&harness, &user, width, height, animated).await;
        let body = json!({ "name": "Arch", "file": file, "submit": true, "rights": promise() });
        assert_eq!(
            post_design(&harness, &session, "frames", body).await,
            Status::BadRequest,
            "{width}x{height} animated={animated}"
        );
    }

    let file = upload_frame(&harness, &user, w, h, false).await;
    let body = json!({ "name": "Arch", "file": file, "submit": true, "rights": promise() });
    assert_eq!(post_design(&harness, &session, "frames", body).await, Status::Ok);

    // it is listed with the frames, and only there
    let frames = harness
        .client
        .get("/community/frames")
        .header(Header::new("x-session-token", session.token.clone()))
        .dispatch()
        .await
        .into_json::<v0::CommunityPage>()
        .await
        .unwrap();
    assert_eq!(frames.items.len(), 1);
    assert_eq!(frames.items[0].kind, v0::CommunityItemKind::Frame);
    assert!(public_list(&harness, &session).await.items.is_empty());
}

#[rocket::async_test]
async fn a_moving_frame_of_the_template_size_is_published() {
    let harness = TestHarness::new().await;
    let (session, user) = creator(&harness).await;
    let (w, h) = v0::PROFILE_FRAME_FILE_SIZE;
    let file = upload_frame(&harness, &user, w as isize, h as isize, true).await;
    let body = json!({ "name": "Lantern", "file": file, "submit": true, "rights": promise() });
    assert_eq!(post_design(&harness, &session, "frames", body).await, Status::Ok);
}

#[rocket::async_test]
async fn a_community_frame_is_worn_and_comes_off_with_a_takedown() {
    let harness = TestHarness::new().await;
    let (session, user) = creator(&harness).await;
    let (boss, _) = reviewer(&harness).await;
    let (_, wearer_session, wearer) = harness.new_user().await;
    let (w, h) = v0::PROFILE_FRAME_FILE_SIZE;
    let file = upload_frame(&harness, &user, w as isize, h as isize, false).await;
    let res = harness
        .client
        .post("/community/frames")
        .header(ContentType::JSON)
        .header(Header::new("x-session-token", session.token.clone()))
        .body(json!({ "name": "Arch", "file": file, "submit": true, "rights": promise() }).to_string())
        .dispatch()
        .await;
    assert_eq!(res.status(), Status::Ok);
    let item = res.into_json::<v0::CommunityItem>().await.unwrap();

    // a former built-in frame, an unknown one and a decoration in the frame
    // field (the built-in frames became community designs on 2026-11-26)
    assert_eq!(wear_frame(&harness, &wearer_session, "crystal").await, Status::BadRequest);
    assert_eq!(wear_frame(&harness, &wearer_session, "golden").await, Status::BadRequest);
    let decoration = post_kind(&harness, &session, &user, "decorations").await;
    assert_ne!(wear_frame(&harness, &wearer_session, &format!("c:{}", decoration.id)).await, Status::Ok);

    // the community frame: its file is filled in by the server
    assert_eq!(wear_frame(&harness, &wearer_session, &format!("c:{}", item.id)).await, Status::Ok);
    let stored = harness.db.fetch_user(&wearer.id).await.unwrap();
    let style = stored.style.unwrap();
    assert_eq!(style.profile_frame.as_deref(), Some(format!("c:{}", item.id).as_str()));
    assert_eq!(style.profile_frame_file.as_deref(), Some(item.file.id.as_str()));

    // a takedown takes it off the wearer
    assert_eq!(act(&harness, &boss, &item.id, "suspend", Some("Breaks the rules")).await, Status::Ok);
    let stored = harness.db.fetch_user(&wearer.id).await.unwrap();
    assert!(stored.style.and_then(|s| s.profile_frame).is_none());
}

async fn erase(harness: &TestHarness, session: &Session, id: &str, reason: Option<&str>) -> Status {
    harness
        .client
        .post(format!("/community/items/{id}/erase"))
        .header(ContentType::JSON)
        .header(Header::new("x-session-token", session.token.clone()))
        .body(json!({ "reason": reason }).to_string())
        .dispatch()
        .await
        .status()
}

/// Platform audit records of staff erasing one design
async fn erase_records(harness: &TestHarness, id: &str) -> Vec<revolt_database::PlatformAuditEntry> {
    harness
        .db
        .fetch_platform_audit(revolt_database::PlatformAuditQuery {
            limit: 100,
            target_id: Some(id.to_string()),
            ..Default::default()
        })
        .await
        .unwrap()
        .into_iter()
        .filter(|entry| entry.action == "community.item.erase")
        .collect()
}

/// Staff delete any creator's design for good, with a reason (owner,
/// 2026-11-25). It leaves the gallery and its wearers, the creator gets a
/// statement of reasons they can appeal, the image stays only as evidence,
/// and the audit log says who, what and why.
#[rocket::async_test]
async fn staff_erase_a_published_design_with_a_reason() {
    let harness = TestHarness::new().await;
    let (session, user) = creator(&harness).await;
    let (staff, staff_user) = manager(&harness).await;
    let (_, wearer_session, wearer) = harness.new_user().await;
    let live = submit_design(&harness, &session, &user, "Ring").await.1.unwrap();
    assert_eq!(wear(&harness, &wearer_session, &live.id).await, Status::Ok);

    assert_eq!(erase(&harness, &staff, &live.id, Some("Copied art")).await, Status::NoContent);

    assert!(harness.db.fetch_community_item(&live.id).await.is_err());
    assert!(!listed(&public_list(&harness, &wearer_session).await, &live.id));
    let worn = harness.db.fetch_user(&wearer.id).await.unwrap();
    assert!(worn
        .style
        .is_none_or(|style| style.decoration.is_none() && style.decoration_file.is_none()));

    // the creator's statement of reasons, with an appeal
    let actions = harness.db.fetch_safety_actions_for_user(&user.id).await.unwrap();
    assert_eq!(actions.len(), 1);
    let action = &actions[0];
    assert_eq!(action.kind, v0::SafetyActionKind::SuspendCommunityItem);
    assert_eq!(action.actor_id, staff_user.id);
    assert_eq!(action.public_reason, "Copied art");
    assert!(action.appealable && !action.automated_decision);
    let case_id = action.case_id.clone().unwrap();
    let case = harness.db.fetch_safety_case(&case_id).await.unwrap();
    assert_eq!(case.status, v0::SafetyStatus::ActionTaken);
    assert_eq!(case.target_owner_id.as_deref(), Some(user.id.as_str()));

    // the image is kept as evidence for the case, never released for deletion
    let evidence = harness.db.fetch_safety_evidence(&case_id).await.unwrap();
    assert!(evidence.iter().any(|e| e.files.iter().any(|f| f.id == live.file.id)));
    let file = harness.db.fetch_attachment("decorations", &live.file.id).await.unwrap();
    assert_eq!((file.deleted, file.reported), (Some(true), Some(true)));
    let released = harness.db.fetch_deleted_attachments().await.unwrap();
    assert!(!released.iter().any(|f| f.id == live.file.id), "evidence released");

    // who, what and why
    let records = erase_records(&harness, &live.id).await;
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].actor_id, staff_user.id);
    assert_eq!(records[0].outcome, revolt_database::AuditOutcome::Success);
    assert_eq!(records[0].reason.as_deref(), Some("Copied art"));
    assert_eq!(records[0].target_kind.as_deref(), Some("community_item"));

    // gone means gone
    assert_eq!(erase(&harness, &staff, &live.id, Some("again")).await, Status::NotFound);
}

/// Staff erase a design in any state, one a reviewer already took down too
#[rocket::async_test]
async fn staff_erase_designs_in_every_state() {
    let harness = TestHarness::new().await;
    let (session, user) = creator(&harness).await;
    let (staff, _) = manager(&harness).await;
    let (rs, _) = reviewer(&harness).await;

    let taken = submit_design(&harness, &session, &user, "Taken").await.1.unwrap();
    assert_eq!(act(&harness, &rs, &taken.id, "suspend", Some("reported")).await, Status::Ok);
    let draft = create_design(&harness, &session, &user, "Draft", false).await.1.unwrap();
    let withdrawn = submit_design(&harness, &session, &user, "Gone").await.1.unwrap();
    assert_eq!(act(&harness, &session, &withdrawn.id, "archive", None).await, Status::Ok);

    for id in [&taken.id, &draft.id, &withdrawn.id] {
        assert_eq!(erase(&harness, &staff, id, Some("Rules")).await, Status::NoContent, "{id}");
        assert!(harness.db.fetch_community_item(id).await.is_err(), "{id} stayed");
    }

    // a privileged account (with its staff session) has the permission too
    let (_, owner_session, owner) = harness.new_user().await;
    harness.make_privileged(&owner.id).await;
    harness.enable_totp(&owner.id).await;
    let live = submit_design(&harness, &session, &user, "Live").await.1.unwrap();
    assert_eq!(erase(&harness, &owner_session, &live.id, Some("Rules")).await, Status::NoContent);
}

/// No reason, no erasure; and nobody without the permission erases
/// someone else's design
#[rocket::async_test]
async fn staff_erasing_needs_a_reason_and_the_permission() {
    let harness = TestHarness::new().await;
    let (session, user) = creator(&harness).await;
    let (other_creator, _) = creator(&harness).await;
    let (staff, _) = manager(&harness).await;
    let (rs, _) = reviewer(&harness).await;
    let (_, normal, _) = harness.new_user().await;
    let live = submit_design(&harness, &session, &user, "Ring").await.1.unwrap();

    assert_eq!(erase(&harness, &staff, &live.id, None).await, Status::BadRequest);
    assert_eq!(erase(&harness, &staff, &live.id, Some("   ")).await, Status::BadRequest);
    for who in [&normal, &other_creator, &rs] {
        assert_eq!(erase(&harness, who, &live.id, Some("Rules")).await, Status::Forbidden);
    }
    // not even their own: creators use DELETE, which keeps its holds
    assert_eq!(erase(&harness, &session, &live.id, Some("Mine")).await, Status::Forbidden);

    let kept = harness.db.fetch_community_item(&live.id).await.unwrap();
    assert_eq!(kept.status, revolt_database::CommunityItemStatus::Published);
    assert!(erase_records(&harness, &live.id).await.is_empty(), "a refusal was logged");
    assert!(harness.db.fetch_safety_actions_for_user(&user.id).await.unwrap().is_empty());
}

/// Platform audit records of creators deleting their own design
async fn delete_records(harness: &TestHarness, id: &str) -> Vec<revolt_database::PlatformAuditEntry> {
    harness
        .db
        .fetch_platform_audit(revolt_database::PlatformAuditQuery {
            limit: 100,
            target_id: Some(id.to_string()),
            ..Default::default()
        })
        .await
        .unwrap()
        .into_iter()
        .filter(|entry| entry.action == "community.item.delete")
        .collect()
}

/// A creator deletes their own published design in one step (owner,
/// 2026-11-25: "anything they publish, they can delete"), without a reason.
/// It leaves the gallery and everyone wearing it, its file goes, and staff can
/// see who deleted what. Nobody else can delete it this way.
#[rocket::async_test]
async fn a_creator_deletes_their_own_published_design() {
    let harness = TestHarness::new().await;
    let (session, user) = creator(&harness).await;
    let (other_creator, _) = creator(&harness).await;
    let (staff, _) = manager(&harness).await;
    let (_, wearer_session, wearer) = harness.new_user().await;
    let live = submit_design(&harness, &session, &user, "Ring").await.1.unwrap();
    assert_eq!(wear(&harness, &wearer_session, &live.id).await, Status::Ok);

    // not anyone else's to delete through the creator's route, staff included
    for who in [&other_creator, &staff, &wearer_session] {
        assert_eq!(delete(&harness, who, &live.id).await, Status::NotFound);
    }
    assert!(delete_records(&harness, &live.id).await.is_empty(), "a refusal was logged");

    assert_eq!(delete(&harness, &session, &live.id).await, Status::NoContent);
    assert!(harness.db.fetch_community_item(&live.id).await.is_err());
    assert!(!listed(&public_list(&harness, &wearer_session).await, &live.id));
    let worn = harness.db.fetch_user(&wearer.id).await.unwrap();
    assert!(worn
        .style
        .is_none_or(|style| style.decoration.is_none() && style.decoration_file.is_none()));
    let released = harness.db.fetch_deleted_attachments().await.unwrap();
    assert!(released.iter().any(|file| file.id == live.file.id), "the file stays");
    // their own choice: no takedown, no statement of reasons
    assert!(harness.db.fetch_safety_actions_for_user(&user.id).await.unwrap().is_empty());

    let records = delete_records(&harness, &live.id).await;
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].actor_id, user.id);
    assert_eq!(records[0].outcome, revolt_database::AuditOutcome::Success);
    let summary = records[0].summary.as_deref().unwrap_or_default();
    assert!(summary.contains("Published") && !summary.contains("Ring"), "{summary}");

    assert_eq!(delete(&harness, &session, &live.id).await, Status::NotFound);
}

/// A creator's own delete keeps a file held as Safety evidence stored
#[rocket::async_test]
async fn a_creators_delete_keeps_a_file_held_as_evidence() {
    let harness = TestHarness::new().await;
    let (session, user) = creator(&harness).await;
    let live = submit_design(&harness, &session, &user, "Held").await.1.unwrap();
    harness.db.mark_attachment_as_reported(&live.file.id).await.unwrap();

    assert_eq!(delete(&harness, &session, &live.id).await, Status::NoContent);
    let file = harness.db.fetch_attachment("decorations", &live.file.id).await.unwrap();
    assert_eq!((file.deleted, file.reported), (Some(true), Some(true)));
    let released = harness.db.fetch_deleted_attachments().await.unwrap();
    assert!(!released.iter().any(|f| f.id == live.file.id), "evidence released");
}

/// Give someone a rank (a badge grant), held, revoked or expired
async fn give_rank(harness: &TestHarness, user: &User, badge: &str, revoked: bool, expires_at: Option<i64>) {
    harness
        .db
        .save_badge_grant(&revolt_database::BadgeGrant {
            id: format!("{}:{badge}", user.id),
            user_id: user.id.clone(),
            badge: badge.to_string(),
            source: revolt_database::BadgeSource::Admin,
            source_ref: None,
            granted_by: "test".to_string(),
            granted_at: 0,
            reason: None,
            expires_at,
            revoked_at: revoked.then_some(1),
            revoked_by: revoked.then(|| "test".to_string()),
            revoke_reason: None,
            hidden: false,
        })
        .await
        .unwrap();
}

async fn may_delete_any(harness: &TestHarness, session: &Session) -> bool {
    harness
        .client
        .get("/community/permissions")
        .header(Header::new("x-session-token", session.token.clone()))
        .dispatch()
        .await
        .into_json::<v0::CommunityPermissions>()
        .await
        .unwrap()
        .can_delete_any
}

/// The owner decided (2026-11-25) that Founder, Zrzur Staff and Platform
/// Moderator may delete anyone's design: held now, not revoked, not expired
#[rocket::async_test]
async fn the_owners_ranks_delete_anyones_design() {
    let harness = TestHarness::new().await;
    let (session, user) = creator(&harness).await;
    let (_, wearer_session, wearer) = harness.new_user().await;
    let (_, normal, _) = harness.new_user().await;
    let (rs, _) = reviewer(&harness).await;
    assert!(!may_delete_any(&harness, &normal).await);
    assert!(!may_delete_any(&harness, &rs).await);
    let (manager_session, _) = manager(&harness).await;
    assert!(may_delete_any(&harness, &manager_session).await);

    for rank in ["founder", "staff", "platform_moderator"] {
        let (_, holder, holder_user) = harness.new_user().await;
        give_rank(&harness, &holder_user, rank, false, None).await;
        harness.enable_totp(&holder_user.id).await;
        assert!(may_delete_any(&harness, &holder).await, "{rank}");
        let live = submit_design(&harness, &session, &user, rank).await.1.unwrap();
        assert_eq!(wear(&harness, &wearer_session, &live.id).await, Status::Ok);
        assert_eq!(erase(&harness, &holder, &live.id, Some("Copied art")).await, Status::NoContent, "{rank}");
        assert!(harness.db.fetch_community_item(&live.id).await.is_err(), "{rank}");
        let worn = harness.db.fetch_user(&wearer.id).await.unwrap();
        assert!(worn.style.is_none_or(|style| style.decoration.is_none()), "{rank}");
        assert_eq!(erase_records(&harness, &live.id).await[0].actor_id, holder_user.id);
    }
    // every one came with a statement of reasons for the creator
    assert_eq!(harness.db.fetch_safety_actions_for_user(&user.id).await.unwrap().len(), 3);

    // a taken-down design too
    let (_, holder, holder_user) = harness.new_user().await;
    give_rank(&harness, &holder_user, "platform_moderator", false, Some(i64::MAX)).await;
    harness.enable_totp(&holder_user.id).await;
    let taken = submit_design(&harness, &session, &user, "Taken").await.1.unwrap();
    assert_eq!(act(&harness, &rs, &taken.id, "suspend", Some("reported")).await, Status::Ok);
    assert_eq!(erase(&harness, &holder, &taken.id, Some("Rules")).await, Status::NoContent);

    // a rank taken away or run out gives nothing; nor does any other badge
    let live = submit_design(&harness, &session, &user, "Kept").await.1.unwrap();
    for (badge, revoked, expires) in [
        ("staff", true, None),
        ("founder", false, Some(1)),
        ("creator", false, None),
        ("verified_bot_developer", false, None),
    ] {
        let (_, who, who_user) = harness.new_user().await;
        give_rank(&harness, &who_user, badge, revoked, expires).await;
        assert!(!may_delete_any(&harness, &who).await, "{badge}");
        assert_eq!(erase(&harness, &who, &live.id, Some("Rules")).await, Status::Forbidden, "{badge}");
    }
    assert!(harness.db.fetch_community_item(&live.id).await.is_ok());
}

/// Fill a creator's last 24 hours with `count` designs, archived ones too
/// (archiving does not give a day's design back)
async fn made_today(harness: &TestHarness, template: &v0::CommunityItem, count: usize) {
    let stored = harness.db.fetch_community_item(&template.id).await.unwrap();
    for _ in 0..count {
        let mut copy = stored.clone();
        copy.id = ulid::Ulid::new().to_string();
        copy.status = revolt_database::CommunityItemStatus::Archived;
        harness.db.insert_community_item(&copy).await.unwrap();
    }
}

#[rocket::async_test]
async fn creators_have_a_daily_limit() {
    let harness = TestHarness::new().await;
    let (session, user) = creator(&harness).await;
    let (status, first) = create_design(&harness, &session, &user, "First", false).await;
    assert_eq!(status, Status::Ok);
    let per_day = revolt_config::config().await.features.community.max_items_per_day;
    made_today(&harness, &first.unwrap(), per_day - 1).await;

    let (status, _) = create_design(&harness, &session, &user, "One more", false).await;
    assert_eq!(status, Status::TooManyRequests);

    // the studio shows how many are left today
    let perms = harness
        .client
        .get("/community/permissions")
        .header(Header::new("x-session-token", session.token.clone()))
        .dispatch()
        .await
        .into_json::<v0::CommunityPermissions>()
        .await
        .unwrap();
    assert!(!perms.unlimited_designs);
    assert_eq!(perms.max_designs_per_day, Some(per_day));
    assert_eq!(perms.designs_today, Some(per_day));
}

#[rocket::async_test]
async fn top_ranks_have_no_limits() {
    let harness = TestHarness::new().await;
    let (session, user) = creator(&harness).await;
    harness.make_privileged(&user.id).await;
    let (_, first) = create_design(&harness, &session, &user, "First", false).await;
    let per_day = revolt_config::config().await.features.community.max_items_per_day;
    made_today(&harness, &first.unwrap(), per_day + 5).await;

    let (status, _) = create_design(&harness, &session, &user, "Still fine", false).await;
    assert_eq!(status, Status::Ok);

    let perms = harness
        .client
        .get("/community/permissions")
        .header(Header::new("x-session-token", session.token.clone()))
        .dispatch()
        .await
        .into_json::<v0::CommunityPermissions>()
        .await
        .unwrap();
    assert!(perms.unlimited_designs);
    assert_eq!(perms.max_designs, None);
    assert_eq!(perms.designs_today, None);
}

/// Open galleries hear about a design joining, changing and leaving the
/// public gallery on the shared `designs` topic
#[rocket::async_test]
async fn open_galleries_hear_designs_come_and_go() {
    use crate::util::test::PubSubTestHelper;
    use revolt_database::events::client::EventV1;

    let harness = TestHarness::new().await;
    let mut designs = PubSubTestHelper::new(revolt_database::DESIGNS_TOPIC).await;
    let (session, user) = creator(&harness).await;
    let (rs, _) = reviewer(&harness).await;

    // a draft is nobody's business
    let (_, draft) = create_design(&harness, &session, &user, "Quiet", false).await;
    let draft = draft.unwrap();

    let (_, item) = submit_design(&harness, &session, &user, "Live").await;
    let item = item.unwrap();
    let id = item.id.clone();
    let created = designs
        .wait_for_event(|e| matches!(e, EventV1::CommunityItemCreate(i) if i.id == id))
        .await;
    if let EventV1::CommunityItemCreate(public) = created {
        assert_eq!(public.name, "Live");
        // only the public view travels
        assert!(public.version.is_none() && public.rights.is_none());
    }

    // someone puts it on: the count moves
    assert_eq!(wear(&harness, &rs, &id).await, Status::Ok);
    designs
        .wait_for_event(|e| {
            matches!(e, EventV1::CommunityItemPopularity { id: i, popularity: 1 } if *i == id)
        })
        .await;

    // taken down, then put back by a reviewer
    assert_eq!(
        act(&harness, &rs, &id, "suspend", Some("not original")).await,
        Status::Ok
    );
    designs
        .wait_for_event(|e| matches!(e, EventV1::CommunityItemDelete { id: i } if *i == id))
        .await;
    assert_eq!(act(&harness, &rs, &id, "approve", None).await, Status::Ok);
    designs
        .wait_for_event(|e| matches!(e, EventV1::CommunityItemCreate(i) if i.id == id))
        .await;

    // the draft never showed up: look at everything heard so far (a
    // predicate that never matches reads the buffer, then waits)
    let draft_id = draft.id.clone();
    let seen = std::cell::Cell::new(false);
    let _ = tokio::time::timeout(
        std::time::Duration::from_millis(300),
        designs.wait_for_event(|e| {
            if matches!(e, EventV1::CommunityItemCreate(i) | EventV1::CommunityItemUpdate(i) if i.id == draft_id) {
                seen.set(true);
            }
            false
        }),
    )
    .await;
    assert!(!seen.get(), "a draft was announced");
}

async fn sets_page(
    harness: &TestHarness,
    session: Option<&Session>,
    query: &str,
) -> (Status, Option<v0::CommunityDesignSetPage>) {
    let mut asked = harness.client.get(format!("/community/sets?{query}"));
    if let Some(session) = session {
        asked = asked.header(Header::new("x-session-token", session.token.clone()));
    }
    let res = asked.dispatch().await;
    (res.status(), res.into_json().await)
}

#[rocket::async_test]
async fn designs_with_one_name_make_a_set() {
    let harness = TestHarness::new().await;
    let (session, user) = creator(&harness).await;
    let name = format!("Set {}", &TestHarness::rand_string()[..8]);
    let (_, first) = submit_design(&harness, &session, &user, &name).await;
    let first = harness.db.fetch_community_item(&first.unwrap().id).await.unwrap();
    let query = format!("query={}", name.replace(' ', "%20"));

    // one or two designs are no set
    let mut plate = first.clone();
    plate.id = ulid::Ulid::new().to_string();
    plate.kind = revolt_database::CommunityItemKind::Nameplate;
    plate.file.metadata = Metadata::Image {
        width: 1024,
        height: 192,
        // a strong blue
        thumbhash: Some(vec![29, 130, 1, 0, 0, 0]),
        animated: None,
    };
    harness.db.insert_community_item(&plate).await.unwrap();
    assert!(sets_page(&harness, None, &query).await.1.unwrap().sets.is_empty());

    // the third kind closes it, whoever looks
    let mut frame = first.clone();
    frame.id = ulid::Ulid::new().to_string();
    frame.kind = revolt_database::CommunityItemKind::Frame;
    harness.db.insert_community_item(&frame).await.unwrap();
    let page = sets_page(&harness, None, &query).await.1.unwrap();
    assert_eq!(page.sets.len(), 1);
    assert!(!page.more);
    let set = &page.sets[0];
    assert_eq!(set.name, name);
    let ids: Vec<&str> = set.designs.iter().map(|d| d.id.as_str()).collect();
    assert_eq!(ids, [first.id.as_str(), plate.id.as_str(), frame.id.as_str()]);
    // visitors do not learn who made it
    assert!(set.creator_id.is_empty() && page.creators.is_empty());
    assert!(set.designs.iter().all(|d| d.creator_id.is_empty()));
    let page = sets_page(&harness, Some(&session), &query).await.1.unwrap();
    assert_eq!(page.sets[0].creator_id, user.id);
    assert_eq!(page.creators.len(), 1);

    // found by its colour, and not by another
    let tone = page.sets[0].tone.clone().expect("tone");
    assert_eq!(page.tones, [tone.clone()]);
    let with = sets_page(&harness, None, &format!("{query}&tone={tone}")).await.1.unwrap();
    assert_eq!(with.sets.len(), 1);
    let other = if tone == "gold" { "green" } else { "gold" };
    let without = sets_page(&harness, None, &format!("{query}&tone={other}")).await.1.unwrap();
    assert!(without.sets.is_empty());
    assert_eq!(without.tones, [tone]);
    assert_ne!(sets_page(&harness, None, "tone=plaid").await.0, Status::Ok);

    // a creator who is suspended disappears with their sets
    set_role(&harness, &user, vec![], Some(CreatorStanding::Suspended)).await;
    assert!(sets_page(&harness, None, &query).await.1.unwrap().sets.is_empty());
}
