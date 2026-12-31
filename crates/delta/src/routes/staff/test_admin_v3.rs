//! Admin panel v3: monthly numbers, service health, account recovery by
//! support, pictures on the Owners' edits, a server's members, roles and
//! channels, official accounts, ticket files, the ranks' sections and the
//! data browser. A child of `test`, so it uses the same staff helpers.

use super::*;
use revolt_database::{File, SupportTicket, SupportTicketMessage, SupportTicketPriority, SupportTicketStatus};
use rocket::http::Method::Post;

fn has_record(actions: &[(String, String)], action: &str, outcome: &str) -> bool {
    actions.iter().any(|(a, o)| a == action && o == outcome)
}

/// An upload by `uploader` with `tag`, used by nothing yet
async fn upload(harness: &TestHarness, uploader: &str, tag: &str) -> String {
    let id = ulid::Ulid::new().to_string();
    harness
        .db
        .insert_attachment(&File {
            id: id.clone(),
            tag: tag.to_string(),
            filename: "picture.png".into(),
            hash: None,
            uploaded_at: None,
            uploader_id: Some(uploader.to_string()),
            used_for: None,
            deleted: None,
            reported: None,
            purged: None,
            metadata: Default::default(),
            content_type: "image/png".into(),
            size: 3,
            message_id: None,
            user_id: None,
            server_id: None,
            object_id: None,
            forwarded_from: None,
        })
        .await
        .unwrap();
    id
}

#[rocket::async_test]
async fn monthly_numbers_and_the_overview() {
    let harness = TestHarness::new().await;
    let analyst = member(&harness, vec![StaffRole::Analyst]).await;
    let token = sign_in(&harness, &analyst, 0).await;
    let support = member(&harness, vec![StaffRole::Support]).await;
    let support_token = sign_in(&harness, &support, 0).await;

    let (status, body) = get(&harness, &support, &support_token, "/staff/stats/monthly").await;
    assert_eq!(status, Status::Forbidden, "{body}");
    assert_eq!(body["type"], "MissingPlatformPermission");

    let (status, months) = get(&harness, &analyst, &token, "/staff/stats/monthly?months=3").await;
    assert_eq!(status, Status::Ok, "{months}");
    let months = months.as_array().unwrap();
    assert_eq!(months.len(), 3);
    // oldest first; this month holds the accounts just made
    assert!(months[0]["start"].as_i64() < months[2]["start"].as_i64());
    assert!(months[2]["users"].as_u64().unwrap() >= 2, "{months:?}");
    for key in ["month", "servers", "messages", "bots"] {
        assert!(months[2].get(key).is_some(), "{key}");
    }
    let (_, months) = get(&harness, &analyst, &token, "/staff/stats/monthly?months=99").await;
    assert_eq!(months.as_array().unwrap().len(), 24);

    let (status, stats) = get(&harness, &analyst, &token, "/staff/stats").await;
    assert_eq!(status, Status::Ok, "{stats}");
    assert!(stats["bots_total"].is_u64(), "{stats}");
    assert!(stats.get("voice_rooms").is_some(), "{stats}");
}

#[rocket::async_test]
async fn service_health_names_services_and_never_an_address() {
    let harness = TestHarness::new().await;
    let operations = member(&harness, vec![StaffRole::Operations]).await;
    let token = sign_in(&harness, &operations, 0).await;
    let support = member(&harness, vec![StaffRole::Support]).await;
    let support_token = sign_in(&harness, &support, 0).await;

    let (status, _) = get(&harness, &support, &support_token, "/staff/health/services").await;
    assert_eq!(status, Status::Forbidden);

    let (status, health) = get(&harness, &operations, &token, "/staff/health/services").await;
    assert_eq!(status, Status::Ok, "{health}");
    let ids: Vec<&str> = health["services"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["id"].as_str().unwrap())
        .collect();
    for id in ["database", "redis", "events", "files", "proxy"] {
        assert!(ids.contains(&id), "{id}: {health}");
    }
    assert!(health["api"]["version"].is_string());
    // the host's temperatures: a number or null, and a list of at most 16
    if health["host"].is_object() {
        let host = &health["host"];
        assert!(host["temperature_c"].is_null() || host["temperature_c"].is_number(), "{host}");
        let sensors = host["temperatures"].as_array().unwrap();
        assert!(sensors.len() <= 16);
        for sensor in sensors {
            assert!(sensor["label"].is_string() && sensor["celsius"].is_number(), "{sensor}");
        }
    }
    let text = health.to_string();
    assert!(!text.contains("://"), "no address: {text}");
    assert!(!text.contains("localhost"), "no host: {text}");
    for service in health["services"].as_array().unwrap() {
        if service["kind"] == "voice" {
            assert!(service["id"].as_str().unwrap().starts_with("livekit:"));
        }
    }
}

#[rocket::async_test]
async fn support_removes_two_step_sign_in_after_an_identity_check() {
    let harness = TestHarness::new().await;
    let (_, _, person) = harness.new_user().await;
    harness.enable_totp(&person.id).await;
    let security = member(&harness, vec![StaffRole::Security]).await;
    let token = sign_in(&harness, &security, 0).await;
    let support = member(&harness, vec![StaffRole::Support]).await;
    let support_token = sign_in(&harness, &support, 0).await;
    let owner = member(&harness, vec![StaffRole::Owner]).await;
    let path = format!("/staff/users/{}/remove-2fa", person.id);
    let good = json!({ "reason": "Lost their phone", "identity_note": "Video call, showed the ID card" });

    // platform.users.recover (or an Owner) only
    let (status, body) = send(&harness, &support, &support_token, Post, &path, good.clone()).await;
    assert_eq!(status, Status::Forbidden, "{body}");
    assert_eq!(body["type"], "MissingPlatformPermission");
    assert_eq!(body["permission"], "platform.users.recover");

    // a fresh step-up
    let (status, body) = send(&harness, &security, &token, Post, &path, good.clone()).await;
    assert_eq!(status, Status::Forbidden, "{body}");
    assert_eq!(body["type"], "NotElevated");
    step_up(&harness, &security, &token).await;

    // checked
    for bad in [
        json!({ "reason": "x", "identity_note": "Video call, showed the ID card" }),
        json!({ "reason": "Lost their phone", "identity_note": "short" }),
    ] {
        let (status, body) = send(&harness, &security, &token, Post, &path, bad.clone()).await;
        assert_eq!(status, Status::BadRequest, "{bad} {body}");
    }

    let (status, done) = send(&harness, &security, &token, Post, &path, good.clone()).await;
    assert_eq!(status, Status::Ok, "{done}");
    let account = harness.db.fetch_account(&person.id).await.unwrap();
    assert!(!account.mfa.is_active());
    assert!(!account.mfa.has_recovery());
    assert!(harness.db.fetch_sessions(&person.id).await.unwrap().is_empty());

    // nothing left to remove
    let (status, _) = send(&harness, &security, &token, Post, &path, good.clone()).await;
    assert_eq!(status, Status::BadRequest);

    // an Owner's account is theirs alone
    let (status, _) = send(&harness, &security, &token, Post, &format!("/staff/users/{}/remove-2fa", owner.user.id), good).await;
    assert_eq!(status, Status::Forbidden);

    let entries = harness
        .db
        .fetch_platform_audit(revolt_database::PlatformAuditQuery { limit: 500, ..Default::default() })
        .await
        .unwrap();
    let done = entries
        .iter()
        .find(|e| e.action == "staff.user.remove_2fa" && format!("{:?}", e.outcome) == "Success")
        .unwrap();
    assert!(done.summary.as_deref().unwrap().contains("Video call"), "the identity note is kept");
    assert!(has_record(&audit_actions(&harness).await, "staff.user.remove_2fa", "Denied"));
}

#[rocket::async_test]
async fn recovery_never_reaches_staff_with_more_access_than_the_caller() {
    let harness = TestHarness::new().await;
    let security = member(&harness, vec![StaffRole::Security]).await;
    let token = sign_in(&harness, &security, 0).await;
    step_up(&harness, &security, &token).await;
    let owner = member(&harness, vec![StaffRole::Owner]).await;
    let owner_token = sign_in(&harness, &owner, 0).await;
    step_up(&harness, &owner, &owner_token).await;
    let billing = member(&harness, vec![StaffRole::Billing]).await;
    let analyst = member(&harness, vec![StaffRole::Analyst]).await;
    let good = json!({ "reason": "Lost their phone", "identity_note": "Video call, showed the ID card" });

    // Billing holds permissions Security lacks: both recovery routes refuse
    let path = format!("/staff/users/{}/remove-2fa", billing.user.id);
    let (status, body) = send(&harness, &security, &token, Post, &path, good.clone()).await;
    assert_eq!(status, Status::Forbidden, "{body}");
    let mut with_email = good.clone();
    with_email["email"] = json!("takeover@valid.com");
    let path = format!("/staff/users/{}/set-email", billing.user.id);
    let (status, body) = send(&harness, &security, &token, Post, &path, with_email.clone()).await;
    assert_eq!(status, Status::Forbidden, "{body}");
    let account = harness.db.fetch_account(&billing.user.id).await.unwrap();
    assert!(account.mfa.is_active(), "two-step sign-in is still on");
    assert_ne!(account.email, "takeover@valid.com");

    // staff whose permissions the caller holds are still recoverable
    let path = format!("/staff/users/{}/remove-2fa", analyst.user.id);
    let (status, body) = send(&harness, &security, &token, Post, &path, good.clone()).await;
    assert_eq!(status, Status::Ok, "{body}");

    // an Owner may recover any staff account that is not an Owner's
    let path = format!("/staff/users/{}/remove-2fa", billing.user.id);
    let (status, body) = send(&harness, &owner, &owner_token, Post, &path, good).await;
    assert_eq!(status, Status::Ok, "{body}");
}

#[rocket::async_test]
async fn support_sets_the_sign_in_address_and_lists_sessions() {
    let harness = TestHarness::new().await;
    let (_, session, person) = harness.new_user().await;
    let (other, _, _) = harness.new_user().await;
    let security = member(&harness, vec![StaffRole::Security]).await;
    let token = sign_in(&harness, &security, 0).await;
    let senior = member(&harness, vec![StaffRole::SeniorSupport]).await;
    let senior_token = sign_in(&harness, &senior, 0).await;
    let analyst = member(&harness, vec![StaffRole::Analyst]).await;
    let analyst_token = sign_in(&harness, &analyst, 0).await;

    // the sessions, never their tokens
    let sessions_path = format!("/staff/users/{}/sessions", person.id);
    let (status, _) = get(&harness, &analyst, &analyst_token, &sessions_path).await;
    assert_eq!(status, Status::Forbidden);
    let (status, list) = get(&harness, &senior, &senior_token, &sessions_path).await;
    assert_eq!(status, Status::Ok, "{list}");
    assert_eq!(list.as_array().unwrap().len(), 1, "{list}");
    assert_eq!(list[0]["id"], json!(session.id));
    assert!(list[0]["last_seen"].is_i64());
    assert!(!list.to_string().contains(&session.token), "no token");
    assert!(list[0].get("token").is_none() && list[0].get("token_hash").is_none());

    // one session ends with a step-up
    let revoke = format!("/staff/users/{}/sessions/{}/revoke", person.id, session.id);
    let (status, body) = send(&harness, &security, &token, Post, &revoke, json!({ "reason": "Stolen laptop" })).await;
    assert_eq!(status, Status::Forbidden, "{body}");
    step_up(&harness, &security, &token).await;
    let (status, body) = send(&harness, &security, &token, Post, &revoke, json!({ "reason": "Stolen laptop" })).await;
    assert_eq!(status, Status::Ok, "{body}");
    assert!(harness.db.fetch_sessions(&person.id).await.unwrap().is_empty());

    // a new address: checked, free, verified at once
    let path = format!("/staff/users/{}/set-email", person.id);
    let base = |email: &str| json!({ "reason": "Lost the old mailbox", "identity_note": "Answered the security questions", "email": email });
    let (status, _) = send(&harness, &security, &token, Post, &path, base("not an address")).await;
    assert_eq!(status, Status::BadRequest);
    let (status, body) = send(&harness, &security, &token, Post, &path, base(&other.email)).await;
    assert_eq!(status, Status::BadRequest, "another account has it: {body}");
    let (status, body) = send(&harness, &security, &token, Post, &path, base("moved@valid.com")).await;
    assert_eq!(status, Status::Ok, "{body}");
    let account = harness.db.fetch_account(&person.id).await.unwrap();
    assert_eq!(account.email, "moved@valid.com");
    assert!(matches!(account.verification, revolt_database::EmailVerification::Verified));

    // the record never holds the address
    let entries = harness
        .db
        .fetch_platform_audit(revolt_database::PlatformAuditQuery { limit: 500, ..Default::default() })
        .await
        .unwrap();
    let set = entries.iter().find(|e| e.action == "staff.user.set_email").unwrap();
    assert!(!set.summary.as_deref().unwrap_or_default().contains("moved@"));
    assert!(set.summary.as_deref().unwrap().contains("security questions"));
}

#[rocket::async_test]
async fn owners_set_pictures_from_their_own_uploads() {
    let harness = TestHarness::new().await;
    let (_, _, person) = harness.new_user().await;
    let (server, _) = harness.new_server(&person).await;
    let owner = member(&harness, vec![StaffRole::Owner]).await;
    let token = sign_in(&harness, &owner, 0).await;
    step_up(&harness, &owner, &token).await;
    let user_path = format!("/staff/users/{}/edit", person.id);

    let avatar = upload(&harness, &owner.user.id, "avatars").await;
    let foreign = upload(&harness, &person.id, "avatars").await;
    let wrong_tag = upload(&harness, &owner.user.id, "banners").await;

    for bad in [&foreign, &wrong_tag] {
        let (status, body) = send(&harness, &owner, &token, Post, &user_path, json!({ "reason": "Clean picture", "avatar": bad })).await;
        assert_eq!(status, Status::BadRequest, "{body}");
    }
    let (status, body) = send(&harness, &owner, &token, Post, &user_path, json!({ "reason": "Clean picture", "avatar": avatar, "clear_avatar": true })).await;
    assert_eq!(status, Status::BadRequest, "{body}");

    let (status, body) = send(&harness, &owner, &token, Post, &user_path, json!({ "reason": "Clean picture", "avatar": avatar })).await;
    assert_eq!(status, Status::Ok, "{body}");
    let stored = harness.db.fetch_user(&person.id).await.unwrap();
    assert_eq!(stored.avatar.map(|f| f.id), Some(avatar.clone()));
    // a file is used once
    let (status, _) = send(&harness, &owner, &token, Post, &user_path, json!({ "reason": "Clean picture", "avatar": avatar })).await;
    assert_eq!(status, Status::BadRequest);

    let background = upload(&harness, &owner.user.id, "backgrounds").await;
    let (status, body) = send(&harness, &owner, &token, Post, &user_path, json!({ "reason": "Clean banner", "banner": background })).await;
    assert_eq!(status, Status::Ok, "{body}");
    let stored = harness.db.fetch_user(&person.id).await.unwrap();
    assert_eq!(stored.profile.and_then(|p| p.background).map(|f| f.id), Some(background));

    // profile text: set, checked, removed with an empty text
    let (status, _) = send(&harness, &owner, &token, Post, &user_path, json!({ "reason": "Official bio", "profile_text": "x".repeat(2001) })).await;
    assert_eq!(status, Status::BadRequest);
    let (status, body) = send(&harness, &owner, &token, Post, &user_path, json!({ "reason": "Official bio", "profile_text": "The voice of Zrzur" })).await;
    assert_eq!(status, Status::Ok, "{body}");
    let stored = harness.db.fetch_user(&person.id).await.unwrap();
    let kept = stored.profile.unwrap();
    assert_eq!(kept.content.as_deref(), Some("The voice of Zrzur"));
    assert!(kept.background.is_some(), "the banner stays");
    let (status, body) = send(&harness, &owner, &token, Post, &user_path, json!({ "reason": "Official bio", "profile_text": "" })).await;
    assert_eq!(status, Status::Ok, "{body}");
    assert_eq!(harness.db.fetch_user(&person.id).await.unwrap().profile.and_then(|p| p.content), None);

    let icon = upload(&harness, &owner.user.id, "icons").await;
    let (status, detail) = send(&harness, &owner, &token, Post, &format!("/staff/servers/{}/edit", server.id), json!({ "reason": "Clean icon", "icon": icon })).await;
    assert_eq!(status, Status::Ok, "{detail}");
    assert_eq!(detail["icon"]["_id"], json!(icon));

    let entries = harness
        .db
        .fetch_platform_audit(revolt_database::PlatformAuditQuery { limit: 500, ..Default::default() })
        .await
        .unwrap();
    assert!(entries.iter().any(|e| e.action == "staff.user.edit" && e.summary.as_deref() == Some("avatar replaced")));
}

#[rocket::async_test]
async fn a_servers_members_roles_and_channels() {
    let harness = TestHarness::new().await;
    let (_, _, server_owner) = harness.new_user().await;
    let (_, _, newcomer) = harness.new_user().await;
    let (server, channels) = harness.new_server(&server_owner).await;
    // the test server is made without its owner as a member
    revolt_database::Member::create(&harness.db, &server, &server_owner, None).await.unwrap();
    let role = harness.new_role(&server, 1, None).await;
    let support = member(&harness, vec![StaffRole::Support]).await;
    let support_token = sign_in(&harness, &support, 0).await;
    let senior = member(&harness, vec![StaffRole::SeniorModerator]).await;
    let senior_token = sign_in(&harness, &senior, 0).await;
    let owner = member(&harness, vec![StaffRole::Owner]).await;
    let owner_token = sign_in(&harness, &owner, 0).await;
    let analyst = member(&harness, vec![StaffRole::Analyst]).await;
    let analyst_token = sign_in(&harness, &analyst, 0).await;

    // members: read with platform.servers.read
    let members = format!("/staff/servers/{}/members", server.id);
    let (status, _) = get(&harness, &analyst, &analyst_token, &members).await;
    assert_eq!(status, Status::Forbidden);
    let (status, list) = get(&harness, &support, &support_token, &members).await;
    assert_eq!(status, Status::Ok, "{list}");
    assert_eq!(list.as_array().unwrap().len(), 1, "{list}");
    assert_eq!(list[0]["user_id"], json!(server_owner.id));
    assert!(list[0]["joined_at"].is_i64());
    let prefix: String = server_owner.username.chars().take(4).collect();
    let (_, found) = get(&harness, &support, &support_token, &format!("{members}?q={}", prefix.to_uppercase())).await;
    assert!(found.as_array().unwrap().iter().any(|m| m["user_id"] == json!(server_owner.id)), "{found}");
    // the last letter and the last digit: a character "one higher" sorts before them
    for end in ["z", "Z", "9"] {
        let start = format!("n{}{end}", &ulid::Ulid::new().to_string()[16..].to_lowercase());
        let person = revolt_database::User::create(&harness.db, format!("{start}a1"), None, None).await.unwrap();
        revolt_database::Member::create(&harness.db, &server, &person, None).await.unwrap();
        for path in [format!("{members}?q={start}"), format!("/staff/users?q={start}")] {
            let (_, found) = get(&harness, &support, &support_token, &path).await;
            assert_eq!(found.as_array().unwrap().len(), 1, "{path}: {found}");
        }
    }
    let (_, found) = get(&harness, &support, &support_token, &format!("{members}?q={}", server_owner.id)).await;
    assert_eq!(found.as_array().unwrap().len(), 1);
    let (_, found) = get(&harness, &support, &support_token, &format!("{members}?q={}", newcomer.id)).await;
    assert_eq!(found, json!([]));

    // roles, by rank
    let (status, roles) = get(&harness, &support, &support_token, &format!("/staff/servers/{}/roles", server.id)).await;
    assert_eq!(status, Status::Ok, "{roles}");
    assert!(roles.as_array().unwrap().iter().any(|r| r["id"] == json!(role.id)), "{roles}");

    // a role's name and colour: platform.servers.restrict + a step-up
    let role_path = format!("/staff/servers/{}/roles/{}/edit", server.id, role.id);
    let (status, _) = send(&harness, &support, &support_token, Post, &role_path, json!({ "reason": "Offensive name", "name": "Members" })).await;
    assert_eq!(status, Status::Forbidden);
    let (status, body) = send(&harness, &senior, &senior_token, Post, &role_path, json!({ "reason": "Offensive name", "name": "Members" })).await;
    assert_eq!(status, Status::Forbidden, "{body}");
    assert_eq!(body["type"], "NotElevated");
    step_up(&harness, &senior, &senior_token).await;
    let (status, _) = send(&harness, &senior, &senior_token, Post, &role_path, json!({ "reason": "Offensive name", "name": "" })).await;
    assert_eq!(status, Status::BadRequest);
    let (status, edited) = send(&harness, &senior, &senior_token, Post, &role_path, json!({ "reason": "Offensive name", "name": "Members", "colour": "#ff0000" })).await;
    assert_eq!(status, Status::Ok, "{edited}");
    assert_eq!(edited["name"], "Members");
    assert_eq!(edited["colour"], "#ff0000");

    // a channel
    let channel_id = channels[0].id().to_string();
    let channel_path = format!("/staff/servers/{}/channels/{}/edit", server.id, channel_id);
    let (status, _) = send(&harness, &senior, &senior_token, Post, &channel_path, json!({ "reason": "Offensive name", "name": "x".repeat(33) })).await;
    assert_eq!(status, Status::BadRequest);
    let (status, row) = send(&harness, &senior, &senior_token, Post, &channel_path, json!({ "reason": "Offensive name", "name": "general", "description": "Talk here", "nsfw": true })).await;
    assert_eq!(status, Status::Ok, "{row}");
    assert_eq!(row["name"], "general");
    assert_eq!(row["description"], "Talk here");
    assert_eq!(row["nsfw"], true);
    let (status, _) = send(&harness, &senior, &senior_token, Post, &format!("/staff/servers/{}/channels/{}/edit", server.id, ulid::Ulid::new()), json!({ "reason": "Offensive name", "name": "a" })).await;
    assert_eq!(status, Status::NotFound);

    // deleting one: Owners only
    let delete_path = format!("/staff/servers/{}/channels/{}/delete", server.id, channel_id);
    let (status, body) = send(&harness, &senior, &senior_token, Post, &delete_path, json!({ "reason": "Spam channel" })).await;
    assert_eq!(status, Status::Forbidden, "{body}");
    assert_eq!(body["type"], "MissingPlatformPermission");
    step_up(&harness, &owner, &owner_token).await;
    let (status, body) = send(&harness, &owner, &owner_token, Post, &delete_path, json!({ "reason": "Spam channel" })).await;
    assert_eq!(status, Status::Ok, "{body}");
    assert!(harness.db.fetch_channel(&channel_id).await.is_err());

    // a transfer to someone outside the server: they join, the old owner stays
    let (status, body) = send(&harness, &owner, &owner_token, Post, &format!("/staff/servers/{}/actions", server.id), json!({ "action": "transfer", "to": newcomer.id, "reason": "The owner lost the account" })).await;
    assert_eq!(status, Status::Ok, "{body}");
    assert_eq!(body["owner"], json!(newcomer.id));
    assert!(harness.db.fetch_member(&server.id, &newcomer.id).await.is_ok());
    assert!(harness.db.fetch_member(&server.id, &server_owner.id).await.is_ok());

    let actions = audit_actions(&harness).await;
    for action in ["staff.server.role.edit", "staff.server.channel.edit", "staff.server.channel.delete", "staff.server.action"] {
        assert!(has_record(&actions, action, "Success"), "{action}");
    }
}

#[rocket::async_test]
async fn owners_create_official_accounts_and_write_as_them() {
    let harness = TestHarness::new().await;
    let (_, _, person) = harness.new_user().await;
    let owner = member(&harness, vec![StaffRole::Owner]).await;
    let token = sign_in(&harness, &owner, 0).await;
    let security = member(&harness, vec![StaffRole::Security]).await;
    let security_token = sign_in(&harness, &security, 0).await;
    let name = format!("notes{}", &ulid::Ulid::new().to_string()[20..].to_lowercase());

    let create = json!({ "reason": "A voice for announcements", "username": name, "display_name": "Zrzur Notes" });
    let (status, body) = send(&harness, &security, &security_token, Post, "/staff/official/create", create.clone()).await;
    assert_eq!(status, Status::Forbidden, "{body}");
    assert_eq!(body["type"], "MissingPlatformPermission");
    let (status, body) = send(&harness, &owner, &token, Post, "/staff/official/create", create.clone()).await;
    assert_eq!(status, Status::Forbidden, "{body}");
    assert_eq!(body["type"], "NotElevated");
    step_up(&harness, &owner, &token).await;

    let (status, row) = send(&harness, &owner, &token, Post, "/staff/official/create", create).await;
    assert_eq!(status, Status::Ok, "{row}");
    let official_id = row["id"].as_str().unwrap().to_string();
    assert_eq!(row["bot"], false);
    let official = harness.db.fetch_user(&official_id).await.unwrap();
    assert!(official.official);
    // nobody can sign in to it
    assert!(harness.db.fetch_account(&official_id).await.is_err());

    // the list shows the profile fields
    let (status, overview) = get(&harness, &owner, &token, "/staff/official").await;
    assert_eq!(status, Status::Ok, "{overview}");
    let listed = overview["accounts"].as_array().unwrap().iter().find(|a| a["id"] == json!(official_id)).unwrap().clone();
    for key in ["username", "discriminator", "display_name", "avatar", "banner", "bio", "bot"] {
        assert!(listed.get(key).is_some(), "{key}: {listed}");
    }

    let send_path = format!("/staff/official/{official_id}/send");
    let (status, body) = send(&harness, &owner, &token, Post, &send_path, json!({ "reason": "Welcome note", "to": "everyone", "content": "Hello" })).await;
    assert_eq!(status, Status::BadRequest, "{body}");
    let (status, _) = send(&harness, &owner, &token, Post, &send_path, json!({ "reason": "Welcome note", "to": format!("user:{}", person.id), "content": "" })).await;
    assert_eq!(status, Status::BadRequest);
    let (status, sent) = send(&harness, &owner, &token, Post, &send_path, json!({ "reason": "Welcome note", "to": format!("user:{}", person.id), "content": "Welcome to Zrzur" })).await;
    assert_eq!(status, Status::Ok, "{sent}");
    let message = harness.db.fetch_message(sent["message_id"].as_str().unwrap()).await.unwrap();
    assert_eq!(message.author, official_id);
    assert_eq!(message.content.as_deref(), Some("Welcome to Zrzur"));

    let actions = audit_actions(&harness).await;
    assert!(has_record(&actions, "staff.official.create", "Success"));
    assert!(has_record(&actions, "staff.official.send", "Success"));
}

#[rocket::async_test]
async fn ticket_answers_carry_files() {
    let harness = TestHarness::new().await;
    let (_, _, person) = harness.new_user().await;
    let support = member(&harness, vec![StaffRole::Support]).await;
    let token = sign_in(&harness, &support, 0).await;
    let now = staff_now();
    let ticket = SupportTicket {
        id: ulid::Ulid::new().to_string(),
        user_id: person.id.clone(),
        category: "account".to_string(),
        subject: "Cannot upload".to_string(),
        status: SupportTicketStatus::Open,
        assigned_to: None,
        related: None,
        messages: vec![SupportTicketMessage {
            id: ulid::Ulid::new().to_string(),
            author_id: person.id.clone(),
            staff: false,
            internal: false,
            body: "It fails".to_string(),
            created_at: now - 1000,
            attachments: vec![],
        }],
        created_at: now - 1000,
        updated_at: now - 1000,
        closed_at: None,
        priority: SupportTicketPriority::Normal,
        events: vec![],
    };
    harness.db.insert_support_ticket(&ticket).await.unwrap();
    let path = format!("/staff/support/tickets/{}/messages", ticket.id);

    let file = upload(&harness, &support.user.id, "attachments").await;
    let foreign = upload(&harness, &person.id, "attachments").await;
    let (status, _) = send(&harness, &support, &token, Post, &path, json!({ "body": "See this", "attachments": [foreign] })).await;
    assert_eq!(status, Status::BadRequest);
    let six: Vec<String> = (0..6).map(|_| ulid::Ulid::new().to_string()).collect();
    let (status, _) = send(&harness, &support, &token, Post, &path, json!({ "body": "See this", "attachments": six })).await;
    assert_eq!(status, Status::BadRequest);

    // with a file the text may be empty
    let (status, view) = send(&harness, &support, &token, Post, &path, json!({ "body": "", "attachments": [file] })).await;
    assert_eq!(status, Status::Ok, "{view}");
    let last = view["messages"].as_array().unwrap().last().unwrap().clone();
    assert_eq!(last["attachments"][0]["id"], json!(file));
    assert_eq!(last["attachments"][0]["filename"], "picture.png");
    assert_eq!(last["attachments"][0]["tag"], "attachments");
    // claimed: it can't be sent twice
    let (status, _) = send(&harness, &support, &token, Post, &path, json!({ "body": "Again", "attachments": [file] })).await;
    assert_eq!(status, Status::BadRequest);

    // the person sees the file too
    let stored = harness.db.fetch_support_ticket(&ticket.id).await.unwrap();
    assert_eq!(stored.messages.last().unwrap().attachments.len(), 1);
}

#[rocket::async_test]
async fn ranks_carry_their_section_givers_and_powers() {
    let harness = TestHarness::new().await;
    let auditor = member(&harness, vec![StaffRole::Auditor]).await;
    let token = sign_in(&harness, &auditor, 0).await;
    let (status, feed) = get(&harness, &auditor, &token, "/staff/ranks").await;
    assert_eq!(status, Status::Ok, "{feed}");
    let ladder = feed["ladder"].as_array().unwrap();
    let rank = |key: &str| ladder.iter().find(|r| r["key"] == key).unwrap().clone();

    let leadership = rank("leadership");
    assert_eq!(leadership["section"], "leadership");
    assert_eq!(leadership["who_grants"], json!(["owner"]));

    let support = rank("support");
    assert_eq!(support["section"], "support");
    let givers: Vec<&str> = support["who_grants"].as_array().unwrap().iter().map(|g| g.as_str().unwrap()).collect();
    for giver in ["owner", "leadership", "head_support", "senior_support"] {
        assert!(givers.contains(&giver), "{giver}: {support}");
    }
    assert!(!givers.contains(&"head_trust_safety"));
    assert!(support["permissions"].as_array().unwrap().contains(&json!("platform.support.manage")));

    // an appointed rank: the Leadership only, after the owner
    assert_eq!(rank("senior_moderator")["who_grants"], json!(["owner", "leadership"]));
    assert_eq!(rank("bot_reviewer")["section"], "engineering");
    assert_eq!(rank("design_reviewer")["section"], "review");
    // nobody gives a frozen rank
    assert_eq!(rank("billing")["who_grants"], json!([]));
}

#[rocket::async_test]
async fn the_data_browser_hides_secrets_and_is_for_owners() {
    let harness = TestHarness::new().await;
    let (_, _, person) = harness.new_user().await;
    let owner = member(&harness, vec![StaffRole::Owner]).await;
    let token = sign_in(&harness, &owner, 0).await;
    let security = member(&harness, vec![StaffRole::Security]).await;
    let security_token = sign_in(&harness, &security, 0).await;

    let one = format!("/staff/data/users/{}", person.id);
    for path in ["/staff/data/collections", "/staff/data/users", one.as_str()] {
        let (status, body) = get(&harness, &security, &security_token, path).await;
        assert_eq!(status, Status::Forbidden, "{path} {body}");
        assert_eq!(body["type"], "MissingPlatformPermission");
    }

    let (status, collections) = get(&harness, &owner, &token, "/staff/data/collections").await;
    assert_eq!(status, Status::Ok, "{collections}");
    let names: Vec<&str> = collections.as_array().unwrap().iter().map(|c| c["name"].as_str().unwrap()).collect();
    for name in ["users", "accounts", "servers", "messages", "sessions"] {
        assert!(names.contains(&name), "{name}");
    }
    let (status, _) = get(&harness, &owner, &token, "/staff/data/platform_staff").await;
    assert_eq!(status, Status::NotFound, "not on the list");

    // accounts: passwords, addresses and two-factor secrets never leave
    let (status, account) = get(&harness, &owner, &token, &format!("/staff/data/accounts/{}", person.id)).await;
    assert_eq!(status, Status::Ok, "{account}");
    assert_eq!(account["password"], "•••");
    assert_eq!(account["email"], "•••");
    let text = account.to_string();
    assert!(!text.contains("$argon2"), "{text}");
    let (status, sessions) = get(&harness, &owner, &token, &format!("/staff/data/sessions?field=user_id&value={}", person.id)).await;
    assert_eq!(status, Status::Ok, "{sessions}");
    assert_eq!(sessions.as_array().unwrap().len(), 1, "{sessions}");
    assert_eq!(sessions[0]["token_hash"], "•••");

    // a list: by id, filtered only on an indexed field
    let (status, page) = get(&harness, &owner, &token, "/staff/data/users?limit=1").await;
    assert_eq!(status, Status::Ok, "{page}");
    assert_eq!(page.as_array().unwrap().len(), 1);
    let first = page[0]["_id"].as_str().unwrap().to_string();
    let (_, next) = get(&harness, &owner, &token, &format!("/staff/data/users?limit=1&after={first}")).await;
    assert!(next[0]["_id"].as_str().unwrap() > first.as_str(), "{next}");
    let (status, _) = get(&harness, &owner, &token, "/staff/data/users?field=display_name&value=x").await;
    assert_eq!(status, Status::BadRequest);
    let (_, found) = get(&harness, &owner, &token, &format!("/staff/data/users?field=username&value={}", person.username)).await;
    assert_eq!(found.as_array().unwrap().len(), 1, "{found}");

    // an edit: Owner, step-up, checked paths, before and after recorded
    let edit = format!("/staff/data/users/{}/edit", person.id);
    let (status, body) = send(&harness, &owner, &token, Post, &edit, json!({ "reason": "Fix a field", "set": { "display_name": "Fixed" } })).await;
    assert_eq!(status, Status::Forbidden, "{body}");
    assert_eq!(body["type"], "NotElevated");
    step_up(&harness, &owner, &token).await;
    let too_many: serde_json::Map<String, Value> = (0..21).map(|i| (format!("f{i}"), json!(1))).collect();
    for bad in [
        json!({ "reason": "Fix a field", "set": { "_id": "x" } }),
        json!({ "reason": "Fix a field", "set": { "password": "x" } }),
        json!({ "reason": "Fix a field", "set": { "profile.token": "x" } }),
        json!({ "reason": "Fix a field", "set": { "profile": { "secret": 1 } } }),
        json!({ "reason": "Fix a field", "set": { "$where": 1 } }),
        json!({ "reason": "Fix a field", "set": { "profile": {} }, "unset": ["profile.content"] }),
        json!({ "reason": "Fix a field", "set": too_many }),
        json!({ "reason": "Fix a field" }),
        // the account would no longer load
        json!({ "reason": "Fix a field", "set": { "username": 5 } }),
    ] {
        let (status, body) = send(&harness, &owner, &token, Post, &edit, bad.clone()).await;
        assert_eq!(status, Status::BadRequest, "{bad} {body}");
    }
    assert_eq!(harness.db.fetch_user(&person.id).await.unwrap().username, person.username);
    let (status, _) = send(&harness, &owner, &token, Post, &format!("/staff/data/accounts/{}/edit", person.id), json!({ "reason": "Fix a field", "set": { "mfa.totp_token": {} } })).await;
    assert_eq!(status, Status::BadRequest);

    let (status, doc) = send(&harness, &owner, &token, Post, &edit, json!({ "reason": "Fix a field", "set": { "display_name": "Fixed" } })).await;
    assert_eq!(status, Status::Ok, "{doc}");
    assert_eq!(doc["display_name"], "Fixed");
    assert_eq!(harness.db.fetch_user(&person.id).await.unwrap().display_name.as_deref(), Some("Fixed"));
    let (status, doc) = send(&harness, &owner, &token, Post, &edit, json!({ "reason": "Fix a field", "unset": ["display_name"] })).await;
    assert_eq!(status, Status::Ok, "{doc}");
    assert!(doc.get("display_name").is_none() || doc["display_name"].is_null(), "{doc}");

    let entries = harness
        .db
        .fetch_platform_audit(revolt_database::PlatformAuditQuery { limit: 500, ..Default::default() })
        .await
        .unwrap();
    let edit_record = entries
        .iter()
        .find(|e| e.action == "staff.data.edit" && e.summary.as_deref().is_some_and(|s| s.contains("\"Fixed\"") && s.starts_with("display_name:")))
        .expect("before and after are recorded");
    assert_eq!(edit_record.target_id.as_deref(), Some(person.id.as_str()));
}

#[rocket::async_test]
async fn owners_create_a_server_for_an_account() {
    let harness = TestHarness::new().await;
    let (_, _, person) = harness.new_user().await;
    let owner = member(&harness, vec![StaffRole::Owner]).await;
    let token = sign_in(&harness, &owner, 0).await;
    let senior = member(&harness, vec![StaffRole::SeniorModerator]).await;
    let senior_token = sign_in(&harness, &senior, 0).await;
    let body = |name: &str, to: &str| json!({ "name": name, "owner": to, "reason": "A community asked for it", "description": "Hello" });

    // Owners only, and a fresh step-up
    step_up(&harness, &senior, &senior_token).await;
    let (status, refused) = send(&harness, &senior, &senior_token, Post, "/staff/servers/create", body("Made", person.id.as_str())).await;
    assert_eq!(status, Status::Forbidden, "{refused}");
    assert_eq!(refused["type"], "MissingPlatformPermission");
    let (status, refused) = send(&harness, &owner, &token, Post, "/staff/servers/create", body("Made", person.id.as_str())).await;
    assert_eq!(status, Status::Forbidden, "{refused}");
    assert_eq!(refused["type"], "NotElevated");
    step_up(&harness, &owner, &token).await;

    // bad fields and an unknown owner
    let (status, _) = send(&harness, &owner, &token, Post, "/staff/servers/create", body("", person.id.as_str())).await;
    assert_eq!(status, Status::BadRequest);
    let (status, _) = send(&harness, &owner, &token, Post, "/staff/servers/create", body("x".repeat(33).as_str(), person.id.as_str())).await;
    assert_eq!(status, Status::BadRequest);
    let (status, _) = send(&harness, &owner, &token, Post, "/staff/servers/create", json!({ "name": "Made", "owner": person.id, "reason": "no" })).await;
    assert_eq!(status, Status::BadRequest);
    let (status, _) = send(&harness, &owner, &token, Post, "/staff/servers/create", json!({ "name": "Made", "owner": person.id, "reason": "Asked", "description": "d".repeat(1025) })).await;
    assert_eq!(status, Status::BadRequest);
    let (status, _) = send(&harness, &owner, &token, Post, "/staff/servers/create", body("Made", ulid::Ulid::new().to_string().as_str())).await;
    assert_eq!(status, Status::NotFound);

    // made like any server: the owner is its first member, with the default channel
    let (status, made) = send(&harness, &owner, &token, Post, "/staff/servers/create", body("Made", person.id.as_str())).await;
    assert_eq!(status, Status::Ok, "{made}");
    assert_eq!(made["name"], "Made");
    assert_eq!(made["owner"], json!(person.id));
    let id = made["id"].as_str().unwrap();
    let server = harness.db.fetch_server(id).await.unwrap();
    assert_eq!(server.owner, person.id);
    assert_eq!(server.description.as_deref(), Some("Hello"));
    assert!(!server.channels.is_empty());
    assert!(harness.db.fetch_member(id, &person.id).await.is_ok());

    let actions = audit_actions(&harness).await;
    assert!(has_record(&actions, "staff.server.create", "Success"));
}
