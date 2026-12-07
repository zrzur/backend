//! The detail pages of the admin console: a server's invites, bots, role
//! member counts and reports, and an account's servers and bots. A child of
//! `test`, so it uses the same staff helpers.

use super::*;
use revolt_database::{Invite, Member};

/// Every route here: who may read it
#[rocket::async_test]
async fn detail_routes_follow_staff_permissions_and_hide_secrets() {
    let harness = TestHarness::new().await;
    let (_, _, owner_user) = harness.new_user().await;
    let (server, channels) = harness.new_server(&owner_user).await;
    let (bot, bot_user) = harness.new_bot(&owner_user).await;
    Member::create(&harness.db, &server, &bot_user, None).await.unwrap();
    harness
        .db
        .insert_invite(&Invite::Server {
            code: "detail-code".to_string(),
            server: server.id.clone(),
            creator: owner_user.id.clone(),
            channel: channels[0].id().to_string(),
            max_uses: Some(5),
            uses: 3,
            expires: None,
            vanity: false,
        })
        .await
        .unwrap();

    let paths = [
        format!("/staff/servers/{}/invites", server.id),
        format!("/staff/servers/{}/census", server.id),
        format!("/staff/servers/{}/reports", server.id),
        format!("/staff/users/{}/overview", owner_user.id),
    ];

    // a stranger without a staff session: refused
    let (_, _, outsider) = harness.new_user().await;
    let _ = outsider;
    for path in &paths {
        let res = harness.client.get(path.clone()).dispatch().await;
        let status = res.status();
        assert!(
            status == Status::Unauthorized || status == Status::Forbidden,
            "{path}: {status}"
        );
    }

    // staff without the permission: refused (an analyst reads neither)
    let analyst = member(&harness, vec![StaffRole::Analyst]).await;
    let analyst_token = sign_in(&harness, &analyst, 0).await;
    for path in &paths {
        let (status, body) = get(&harness, &analyst, &analyst_token, path).await;
        assert_eq!(status, Status::Forbidden, "{path}: {body}");
    }

    // a reviewer reads servers and users but not reports
    let reviewer = member(&harness, vec![StaffRole::Reviewer]).await;
    let r_token = sign_in(&harness, &reviewer, 0).await;
    let (status, _) = get(&harness, &reviewer, &r_token, &paths[2]).await;
    assert_eq!(status, Status::Forbidden);

    // a moderator reads all four
    let moderator = member(&harness, vec![StaffRole::Moderator]).await;
    let token = sign_in(&harness, &moderator, 0).await;

    let (status, invites) = get(&harness, &moderator, &token, &paths[0]).await;
    assert_eq!(status, Status::Ok, "{invites}");
    assert_eq!(invites["items"][0]["code"], "detail-code");
    assert_eq!(invites["items"][0]["uses"], 3);
    assert_eq!(invites["items"][0]["creator_id"], json!(owner_user.id));
    assert_eq!(invites["next"], Value::Null);

    let (status, census) = get(&harness, &moderator, &token, &paths[1]).await;
    assert_eq!(status, Status::Ok, "{census}");
    assert_eq!(census["complete"], true);
    assert_eq!(census["bots"][0]["id"], json!(bot.id));
    assert!(census["bots"][0].get("token").is_none());

    let (status, reports) = get(&harness, &moderator, &token, &paths[2]).await;
    assert_eq!(status, Status::Ok, "{reports}");
    assert_eq!(reports, json!([]));

    let (status, overview) = get(&harness, &moderator, &token, &paths[3]).await;
    assert_eq!(status, Status::Ok, "{overview}");
    assert_eq!(overview["owned"][0]["id"], json!(server.id));
    assert_eq!(overview["bots"][0]["id"], json!(bot.id));
    assert_eq!(overview["owned_total"], 1);
    assert_eq!(overview["bots_total"], 1);
    let text = overview.to_string();
    assert!(!text.contains("token"), "{text}");
    assert!(!text.contains("email"), "{text}");
    assert!(!text.contains("password"), "{text}");

    // the server page itself now lists its categories and private flags
    let (status, page) = get(&harness, &moderator, &token, &format!("/staff/servers/{}", server.id)).await;
    assert_eq!(status, Status::Ok, "{page}");
    assert!(page["categories"].is_array(), "{page}");
    assert!(page["channel_list"][0]["private"].is_boolean(), "{page}");

    // unknown ids are not found, not a crash
    let (status, _) = get(&harness, &moderator, &token, "/staff/servers/01AAAAAAAAAAAAAAAAAAAAAAAA/invites").await;
    assert_eq!(status, Status::NotFound);
}
