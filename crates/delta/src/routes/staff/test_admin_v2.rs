//! Admin panel v2: ticket priorities, history, counts and search; saved
//! replies; a bot's full page and an Owner's edit of it; one Discover
//! request; the e-mail page; Owners' edits of accounts and servers. A
//! child of `test`, so it uses the same staff helpers.

use super::*;
use revolt_database::{
    DiscoverRequestType, SupportTicket, SupportTicketMessage, SupportTicketPriority,
    SupportTicketStatus,
};
use rocket::http::Method::{Delete, Post};

/// A ticket from `user_id`: one message from the person, then (with
/// `answered`) one from the team
async fn ticket(harness: &TestHarness, user_id: &str, subject: &str, answered: bool) -> SupportTicket {
    let now = staff_now();
    let mut messages = vec![SupportTicketMessage {
        attachments: vec![],
        id: ulid::Ulid::new().to_string(),
        author_id: user_id.to_string(),
        staff: false,
        internal: false,
        body: "It does not work".to_string(),
        created_at: now - 1000,
    }];
    if answered {
        messages.push(SupportTicketMessage {
            attachments: vec![],
            id: ulid::Ulid::new().to_string(),
            author_id: "staff".to_string(),
            staff: true,
            internal: false,
            body: "Try again".to_string(),
            created_at: now - 500,
        });
    }
    let ticket = SupportTicket {
        id: ulid::Ulid::new().to_string(),
        user_id: user_id.to_string(),
        category: "account".to_string(),
        subject: subject.to_string(),
        status: if answered {
            SupportTicketStatus::Answered
        } else {
            SupportTicketStatus::Open
        },
        assigned_to: None,
        related: None,
        messages,
        created_at: now - 1000,
        updated_at: now - 500,
        closed_at: None,
        priority: SupportTicketPriority::Normal,
        events: vec![],
    };
    harness.db.insert_support_ticket(&ticket).await.unwrap();
    ticket
}

fn has_record(actions: &[(String, String)], action: &str, outcome: &str) -> bool {
    actions.iter().any(|(a, o)| a == action && o == outcome)
}

#[rocket::async_test]
async fn tickets_have_a_priority_a_history_counts_and_a_search() {
    let harness = TestHarness::new().await;
    let (_, _, person) = harness.new_user().await;
    let support = member(&harness, vec![StaffRole::Support]).await;
    let token = sign_in(&harness, &support, 0).await;
    let analyst = member(&harness, vec![StaffRole::Analyst]).await;
    let analyst_token = sign_in(&harness, &analyst, 0).await;

    let waiting = ticket(&harness, &person.id, "Cannot sign in", false).await;
    let answered = ticket(&harness, &person.id, "Billing question", true).await;

    // reading needs platform.support.read
    let (status, body) = get(&harness, &analyst, &analyst_token, "/staff/support/counts").await;
    assert_eq!(status, Status::Forbidden, "{body}");
    assert_eq!(body["type"], "MissingPlatformPermission");

    let (status, counts) = get(&harness, &support, &token, "/staff/support/counts").await;
    assert_eq!(status, Status::Ok, "{counts}");
    assert_eq!(counts["waiting"], 1);
    assert_eq!(counts["open"], 1);
    assert_eq!(counts["answered"], 1);
    assert_eq!(counts["closed"], 0);
    assert_eq!(counts["unassigned"], 2);
    assert_eq!(counts["mine"], 0);

    // the list carries the priority and how long a ticket has waited
    let (status, list) = get(&harness, &support, &token, "/staff/support/tickets").await;
    assert_eq!(status, Status::Ok, "{list}");
    let row = list.as_array().unwrap().iter().find(|t| t["id"] == json!(waiting.id)).unwrap();
    assert_eq!(row["priority"], "Normal");
    assert_eq!(row["waiting_since"], json!(waiting.messages[0].created_at));
    let row = list.as_array().unwrap().iter().find(|t| t["id"] == json!(answered.id)).unwrap();
    assert_eq!(row["waiting_since"], Value::Null);

    // search: part of the subject in any capitals, or an id exactly
    let (_, found) = get(&harness, &support, &token, "/staff/support/tickets?q=cannot%20SIGN").await;
    assert_eq!(found.as_array().unwrap().len(), 1, "{found}");
    assert_eq!(found[0]["id"], json!(waiting.id));
    let (_, found) = get(&harness, &support, &token, &format!("/staff/support/tickets?q={}", answered.id)).await;
    assert_eq!(found.as_array().unwrap().len(), 1, "{found}");
    let (_, found) = get(&harness, &support, &token, &format!("/staff/support/tickets?q={}", person.id)).await;
    assert_eq!(found.as_array().unwrap().len(), 2, "{found}");
    let (_, found) = get(&harness, &support, &token, "/staff/support/tickets?q=.*").await;
    assert_eq!(found.as_array().unwrap().len(), 0, "a search is no pattern: {found}");
    let (status, _) = get(&harness, &support, &token, &format!("/staff/support/tickets?q={}", "x".repeat(101))).await;
    assert_eq!(status, Status::BadRequest);
    let (status, _) = get(&harness, &support, &token, "/staff/support/tickets?priority=Soon").await;
    assert_eq!(status, Status::BadRequest);

    // priority and category changes are checked, recorded and kept in the history
    let path = format!("/staff/support/tickets/{}", waiting.id);
    let (status, _) = send(&harness, &support, &token, Post, &path, json!({ "action": "priority", "to": "Soon" })).await;
    assert_eq!(status, Status::BadRequest);
    let (status, _) = send(&harness, &support, &token, Post, &path, json!({ "action": "category", "to": "nothing" })).await;
    assert_eq!(status, Status::BadRequest);
    let (status, view) = send(&harness, &support, &token, Post, &path, json!({ "action": "priority", "to": "Urgent" })).await;
    assert_eq!(status, Status::Ok, "{view}");
    assert_eq!(view["priority"], "Urgent");
    let (status, _) = send(&harness, &support, &token, Post, &path, json!({ "action": "category", "to": "billing" })).await;
    assert_eq!(status, Status::Ok);
    let (status, _) = send(&harness, &support, &token, Post, &path, json!({ "action": "assign" })).await;
    assert_eq!(status, Status::Ok);
    let (status, view) = get(&harness, &support, &token, &path).await;
    assert_eq!(status, Status::Ok, "{view}");
    assert_eq!(view["category"], "billing");
    let events = view["events"].as_array().unwrap();
    let kinds: Vec<&str> = events.iter().map(|e| e["kind"].as_str().unwrap()).collect();
    assert_eq!(kinds, ["priority", "category", "assigned"]);
    assert_eq!(events[0]["value"], "Urgent");
    assert_eq!(events[0]["by"], json!(support.user.id));
    assert!(events[0]["by_name"].is_string(), "{view}");
    assert_eq!(events[2]["value"], json!(support.user.id));
    assert!(has_record(&audit_actions(&harness).await, "staff.support.change", "Success"));

    let (_, found) = get(&harness, &support, &token, "/staff/support/tickets?priority=Urgent").await;
    assert_eq!(found.as_array().unwrap().len(), 1, "{found}");
    let (_, found) = get(&harness, &support, &token, "/staff/support/tickets?priority=Normal").await;
    assert_eq!(found.as_array().unwrap().len(), 1, "{found}");
    let (_, counts) = get(&harness, &support, &token, "/staff/support/counts").await;
    assert_eq!(counts["mine"], 1);
    assert_eq!(counts["unassigned"], 1);

    // nobody without platform.support.manage changes a ticket
    let billing = member(&harness, vec![StaffRole::Billing]).await;
    let billing_token = sign_in(&harness, &billing, 0).await;
    let (status, _) = send(&harness, &billing, &billing_token, Post, &path, json!({ "action": "priority", "to": "Low" })).await;
    assert_eq!(status, Status::Forbidden);
}

#[rocket::async_test]
async fn saved_replies_need_a_step_up_and_are_recorded() {
    let harness = TestHarness::new().await;
    let support = member(&harness, vec![StaffRole::Support]).await;
    let token = sign_in(&harness, &support, 0).await;
    let billing = member(&harness, vec![StaffRole::Billing]).await;
    let billing_token = sign_in(&harness, &billing, 0).await;
    let analyst = member(&harness, vec![StaffRole::Analyst]).await;
    let analyst_token = sign_in(&harness, &analyst, 0).await;
    let reply = json!({ "title": "Password reset", "body": "Open the link we sent you." });

    // reading needs platform.support.read; writing platform.support.manage
    let (status, _) = get(&harness, &analyst, &analyst_token, "/staff/support/replies").await;
    assert_eq!(status, Status::Forbidden);
    let (status, list) = get(&harness, &billing, &billing_token, "/staff/support/replies").await;
    assert_eq!(status, Status::Ok, "{list}");
    let (status, body) = send(&harness, &billing, &billing_token, Post, "/staff/support/replies", reply.clone()).await;
    assert_eq!(status, Status::Forbidden, "{body}");
    assert_eq!(body["type"], "MissingPlatformPermission");

    // a change needs a fresh step-up
    let (status, body) = send(&harness, &support, &token, Post, "/staff/support/replies", reply.clone()).await;
    assert_eq!(status, Status::Forbidden, "{body}");
    assert_eq!(body["type"], "NotElevated");
    step_up(&harness, &support, &token).await;

    // checked: a title of 80 characters at most, a body of 4000
    let (status, _) = send(&harness, &support, &token, Post, "/staff/support/replies", json!({ "title": "x".repeat(81), "body": "b" })).await;
    assert_eq!(status, Status::BadRequest);
    let (status, _) = send(&harness, &support, &token, Post, "/staff/support/replies", json!({ "title": "t", "body": "" })).await;
    assert_eq!(status, Status::BadRequest);

    let (status, created) = send(&harness, &support, &token, Post, "/staff/support/replies", reply).await;
    assert_eq!(status, Status::Ok, "{created}");
    assert_eq!(created["created_by"], json!(support.user.id));
    let id = created["id"].as_str().unwrap().to_string();
    let (status, _) = send(&harness, &support, &token, Post, "/staff/support/replies", json!({ "title": "Account locked", "body": "We unlocked it." })).await;
    assert_eq!(status, Status::Ok);
    let (_, list) = get(&harness, &support, &token, "/staff/support/replies").await;
    let titles: Vec<&str> = list.as_array().unwrap().iter().map(|r| r["title"].as_str().unwrap()).collect();
    assert_eq!(titles, ["Account locked", "Password reset"], "sorted by title");

    let path = format!("/staff/support/replies/{id}");
    let (status, updated) = send(&harness, &support, &token, Post, &path, json!({ "title": "Reset", "body": "New text" })).await;
    assert_eq!(status, Status::Ok, "{updated}");
    assert_eq!(updated["title"], "Reset");
    let (status, _) = send(&harness, &support, &token, Delete, &path, Value::Null).await;
    assert_eq!(status, Status::Ok);
    let (status, _) = send(&harness, &support, &token, Delete, &path, Value::Null).await;
    assert_eq!(status, Status::NotFound);

    let actions = audit_actions(&harness).await;
    for action in [
        "staff.support.saved_reply.create",
        "staff.support.saved_reply.update",
        "staff.support.saved_reply.delete",
    ] {
        assert!(has_record(&actions, action, "Success"), "{action}");
    }
    assert!(has_record(&actions, "staff.step_up.missing", "Denied"));
}

#[rocket::async_test]
async fn a_bot_page_shows_everything_and_only_owners_edit_it() {
    let harness = TestHarness::new().await;
    let (_, _, developer) = harness.new_user().await;
    let (bot, _) = harness.new_bot(&developer).await;
    let owner = member(&harness, vec![StaffRole::Owner]).await;
    let token = sign_in(&harness, &owner, 0).await;
    let ts = member(&harness, vec![StaffRole::TrustSafety]).await;
    let ts_token = sign_in(&harness, &ts, 0).await;
    let path = format!("/staff/bots/{}", bot.id);
    let edit = format!("/staff/bots/{}/edit", bot.id);

    let (status, detail) = get(&harness, &ts, &ts_token, &path).await;
    assert_eq!(status, Status::Ok, "{detail}");
    for field in ["display_name", "avatar", "banner", "description", "website_url", "support_url", "interactions_endpoint", "default_permissions"] {
        assert!(detail.get(field).is_some(), "{field}: {detail}");
    }
    assert!(detail["description"].is_string(), "{detail}");
    assert_eq!(detail["privileged_intents"], json!(bot.privileged_intents));
    assert_eq!(detail["approved_intents"], 0);
    assert!(detail["created_at"].is_i64());
    assert_eq!(detail["commands"], json!([]));
    assert_eq!(detail["reports_about"], 0);

    // Owners only
    let change = json!({ "reason": "Clean up the profile", "display_name": "Helper", "website_url": "https://example.com", "public": true });
    let (status, body) = send(&harness, &ts, &ts_token, Post, &edit, change.clone()).await;
    assert_eq!(status, Status::Forbidden, "{body}");
    assert_eq!(body["type"], "MissingPlatformPermission");
    assert!(has_record(&audit_actions(&harness).await, "staff.access.denied", "Denied"));

    // with a fresh step-up
    let (status, body) = send(&harness, &owner, &token, Post, &edit, change.clone()).await;
    assert_eq!(status, Status::Forbidden, "{body}");
    assert_eq!(body["type"], "NotElevated");
    step_up(&harness, &owner, &token).await;

    // checked
    for bad in [
        json!({ "reason": "Clean up", "website_url": "http://example.com" }),
        json!({ "reason": "Clean up", "support_url": format!("https://{}.com", "a".repeat(260)) }),
        json!({ "reason": "Clean up", "display_name": "x".repeat(33) }),
        json!({ "reason": "Clean up", "description": "x".repeat(2001) }),
        json!({ "reason": "Clean up", "approved_intents": 1 }),
        json!({ "reason": "x", "public": true }),
    ] {
        let (status, body) = send(&harness, &owner, &token, Post, &edit, bad.clone()).await;
        assert_eq!(status, Status::BadRequest, "{bad} {body}");
    }

    let (status, detail) = send(&harness, &owner, &token, Post, &edit, change).await;
    assert_eq!(status, Status::Ok, "{detail}");
    assert_eq!(detail["display_name"], "Helper");
    assert_eq!(detail["website_url"], "https://example.com");
    assert_eq!(detail["public"], true);
    let actions = audit_actions(&harness).await;
    assert!(has_record(&actions, "staff.bot.edit", "Success"));

    // an empty text clears; approved intents are privileged bits
    let (status, detail) = send(&harness, &owner, &token, Post, &edit, json!({ "reason": "Clean up", "website_url": "", "description": "", "approved_intents": 1 << 10 })).await;
    assert_eq!(status, Status::Ok, "{detail}");
    assert_eq!(detail["website_url"], Value::Null);
    assert_eq!(detail["description"], Value::Null);
    assert_eq!(detail["approved_intents"], 1 << 10);
    let stored = harness.db.fetch_bot(&bot.id).await.unwrap();
    assert!(stored.website_url.is_empty());

    // nothing to change is refused
    let (status, _) = send(&harness, &owner, &token, Post, &edit, json!({ "reason": "Clean up", "public": true })).await;
    assert_eq!(status, Status::BadRequest);

    // the rest of its settings, and a new token for a leaked one
    let (status, _) = send(&harness, &owner, &token, Post, &edit, json!({ "reason": "Clean up", "default_permissions": -1 })).await;
    assert_eq!(status, Status::BadRequest);
    let old_hash = harness.db.fetch_bot(&bot.id).await.unwrap().token_hash;
    let (status, detail) = send(&harness, &owner, &token, Post, &edit, json!({ "reason": "Its token leaked", "default_permissions": 0, "analytics": true, "show_creator": true, "reset_token": true })).await;
    assert_eq!(status, Status::Ok, "{detail}");
    assert_eq!(detail["analytics"], true);
    assert_eq!(detail["show_creator"], true);
    assert_eq!(detail["default_permissions"], 0);
    assert!(detail.get("token").is_none(), "{detail}");
    let stored = harness.db.fetch_bot(&bot.id).await.unwrap();
    assert_ne!(stored.token_hash, old_hash);
}

#[rocket::async_test]
async fn one_discover_request_comes_with_its_server() {
    let harness = TestHarness::new().await;
    let (_, _, server_owner) = harness.new_user().await;
    let (server, _) = harness.new_server(&server_owner).await;
    harness
        .db
        .insert_discover_request(DiscoverRequestType::Server, &server.id)
        .await
        .unwrap();
    let support = member(&harness, vec![StaffRole::Support]).await;
    let token = sign_in(&harness, &support, 0).await;
    let analyst = member(&harness, vec![StaffRole::Analyst]).await;
    let analyst_token = sign_in(&harness, &analyst, 0).await;
    let path = format!("/staff/discover/requests/server/{}", server.id);

    let (status, _) = get(&harness, &analyst, &analyst_token, &path).await;
    assert_eq!(status, Status::Forbidden);
    let (status, detail) = get(&harness, &support, &token, &path).await;
    assert_eq!(status, Status::Ok, "{detail}");
    assert_eq!(detail["request"]["id"], json!(server.id));
    assert_eq!(detail["server"]["id"], json!(server.id));
    assert_eq!(detail["server"]["owner_id"], json!(server_owner.id));
    assert!(detail["server"]["owner_name"].is_string());
    assert!(!detail["server"]["channels"].as_array().unwrap().is_empty(), "{detail}");
    let channels = detail["server"]["channels"].as_array().unwrap();
    assert!(channels.iter().any(|c| c["kind"] == "Text"), "{detail}");
    assert!(detail["server"]["categories"].is_array());
    assert_eq!(detail["reports_about"], 0);
    assert!(detail.get("bot").is_none());

    let (status, _) = get(&harness, &support, &token, &format!("/staff/discover/requests/server/{}", ulid::Ulid::new())).await;
    assert_eq!(status, Status::NotFound);
    let (status, _) = get(&harness, &support, &token, &format!("/staff/discover/requests/user/{}", server.id)).await;
    assert_eq!(status, Status::BadRequest);
}

#[rocket::async_test]
async fn the_email_page_is_for_owners_and_never_shows_an_address() {
    let harness = TestHarness::new().await;
    let owner = member(&harness, vec![StaffRole::Owner]).await;
    let token = sign_in(&harness, &owner, 0).await;
    let security = member(&harness, vec![StaffRole::Security]).await;
    let security_token = sign_in(&harness, &security, 0).await;

    for path in ["/staff/emails/templates", "/staff/emails/log", "/staff/emails/status"] {
        let (status, body) = get(&harness, &security, &security_token, path).await;
        assert_eq!(status, Status::Forbidden, "{path} {body}");
        assert_eq!(body["type"], "MissingPlatformPermission");
    }
    assert!(has_record(&audit_actions(&harness).await, "staff.access.denied", "Denied"));

    let (status, templates) = get(&harness, &owner, &token, "/staff/emails/templates").await;
    assert_eq!(status, Status::Ok, "{templates}");
    let keys: Vec<&str> = templates.as_array().unwrap().iter().map(|t| t["key"].as_str().unwrap()).collect();
    assert_eq!(keys, ["verify", "reset", "reset_existing", "deletion", "suspension", "account_change", "notice", "statement"]);
    // filled with sample values
    assert!(templates[0]["text"].as_str().unwrap().contains("/example"), "{templates}");

    // a mail the server sends is written down, masked
    revolt_database::record_email(&harness.db, "reset", Some(&owner.user.id), "someone@example.com", "Reset your password.", &Ok(())).await;
    revolt_database::record_email(&harness.db, "verify", None, "x@example.org", "Verify", &Err(revolt_result::create_error!(EmailFailed))).await;
    let (status, log) = get(&harness, &owner, &token, "/staff/emails/log").await;
    assert_eq!(status, Status::Ok, "{log}");
    let entries = log.as_array().unwrap();
    assert!(entries.len() >= 2, "{log}");
    assert!(!log.to_string().contains("someone@"), "no full address: {log}");
    let reset = entries.iter().find(|e| e["kind"] == "reset").unwrap();
    assert_eq!(reset["address_masked"], "so***@example.com");
    assert_eq!(reset["ok"], true);
    let (_, only) = get(&harness, &owner, &token, "/staff/emails/log?kind=verify&limit=500").await;
    assert!(only.as_array().unwrap().iter().all(|e| e["kind"] == "verify"), "{only}");
    let (status, _) = get(&harness, &owner, &token, "/staff/emails/log?kind=spam").await;
    assert_eq!(status, Status::BadRequest);

    let (status, state) = get(&harness, &owner, &token, "/staff/emails/status").await;
    assert_eq!(status, Status::Ok, "{state}");
    assert!(state["sent_day"].as_u64().unwrap() >= 1);
    assert!(state["failed_week"].as_u64().unwrap() >= 1);
    assert_eq!(state["last_failure"]["kind"], "verify");
    assert_eq!(state["last_failure"]["error"], "EmailFailed");
}

#[rocket::async_test]
async fn owners_edit_accounts_and_servers() {
    let harness = TestHarness::new().await;
    let (_, _, person) = harness.new_user().await;
    let (server, _) = harness.new_server(&person).await;
    let owner = member(&harness, vec![StaffRole::Owner]).await;
    let token = sign_in(&harness, &owner, 0).await;
    let other_owner = member(&harness, vec![StaffRole::Owner]).await;
    let support = member(&harness, vec![StaffRole::Support]).await;
    let support_token = sign_in(&harness, &support, 0).await;
    let user_path = format!("/staff/users/{}/edit", person.id);
    let server_path = format!("/staff/servers/{}/edit", server.id);

    // the server page lists the channels
    let (status, detail) = get(&harness, &support, &support_token, &format!("/staff/servers/{}", server.id)).await;
    assert_eq!(status, Status::Ok, "{detail}");
    assert!(!detail["channel_list"].as_array().unwrap().is_empty(), "{detail}");
    assert_eq!(detail["discoverable"], false);
    assert!(detail.get("icon").is_some() && detail.get("banner").is_some());

    // Owners only
    let (status, body) = send(&harness, &support, &support_token, Post, &user_path, json!({ "reason": "Offensive name", "display_name": "" })).await;
    assert_eq!(status, Status::Forbidden, "{body}");
    assert_eq!(body["type"], "MissingPlatformPermission");
    let (status, body) = send(&harness, &support, &support_token, Post, &server_path, json!({ "reason": "Offensive name", "name": "Clean" })).await;
    assert_eq!(status, Status::Forbidden, "{body}");
    assert_eq!(body["type"], "MissingPlatformPermission");

    // with a fresh step-up
    let (status, body) = send(&harness, &owner, &token, Post, &user_path, json!({ "reason": "Offensive name", "display_name": "Someone" })).await;
    assert_eq!(status, Status::Forbidden, "{body}");
    assert_eq!(body["type"], "NotElevated");
    step_up(&harness, &owner, &token).await;

    // accounts: checked, then changed
    let (status, _) = send(&harness, &owner, &token, Post, &user_path, json!({ "reason": "Offensive name", "display_name": "x" })).await;
    assert_eq!(status, Status::BadRequest);
    let (status, _) = send(&harness, &owner, &token, Post, &user_path, json!({ "reason": "Offensive name", "clear_avatar": true })).await;
    assert_eq!(status, Status::BadRequest, "nothing would change");
    let (status, detail) = send(&harness, &owner, &token, Post, &user_path, json!({ "reason": "Offensive name", "display_name": "Someone" })).await;
    assert_eq!(status, Status::Ok, "{detail}");
    assert_eq!(harness.db.fetch_user(&person.id).await.unwrap().display_name.as_deref(), Some("Someone"));
    let (status, _) = send(&harness, &owner, &token, Post, &user_path, json!({ "reason": "Offensive name", "display_name": "" })).await;
    assert_eq!(status, Status::Ok);
    assert_eq!(harness.db.fetch_user(&person.id).await.unwrap().display_name, None);

    // another Owner's account is theirs alone
    let (status, _) = send(&harness, &owner, &token, Post, &format!("/staff/users/{}/edit", other_owner.user.id), json!({ "reason": "Offensive name", "display_name": "Someone" })).await;
    assert_eq!(status, Status::Forbidden);

    // servers: checked, then changed
    for bad in [
        json!({ "reason": "Offensive name", "name": "" }),
        json!({ "reason": "Offensive name", "name": "x".repeat(33) }),
        json!({ "reason": "Offensive name", "description": "x".repeat(1025) }),
        json!({ "reason": "Offensive name", "clear_icon": true }),
    ] {
        let (status, body) = send(&harness, &owner, &token, Post, &server_path, bad.clone()).await;
        assert_eq!(status, Status::BadRequest, "{bad} {body}");
    }
    let (status, detail) = send(&harness, &owner, &token, Post, &server_path, json!({ "reason": "Offensive name", "name": "Clean", "description": "A calm place" })).await;
    assert_eq!(status, Status::Ok, "{detail}");
    assert_eq!(detail["name"], "Clean");
    assert_eq!(detail["description"], "A calm place");
    let (status, detail) = send(&harness, &owner, &token, Post, &server_path, json!({ "reason": "Offensive text", "description": "" })).await;
    assert_eq!(status, Status::Ok, "{detail}");
    assert_eq!(detail["description"], Value::Null);

    let actions = audit_actions(&harness).await;
    assert!(has_record(&actions, "staff.user.edit", "Success"));
    assert!(has_record(&actions, "staff.user.edit", "Denied"));
    assert!(has_record(&actions, "staff.server.edit", "Success"));
}

#[rocket::async_test]
async fn reading_replies_and_counts_needs_no_step_up() {
    let harness = TestHarness::new().await;
    let support = member(&harness, vec![StaffRole::Support]).await;
    let token = sign_in(&harness, &support, 0).await;
    let (status, list) = get(&harness, &support, &token, "/staff/support/replies").await;
    assert_eq!(status, Status::Ok);
    assert_eq!(list, json!([]));
    let (status, counts) = get(&harness, &support, &token, "/staff/support/counts").await;
    assert_eq!(status, Status::Ok);
    assert_eq!(counts, json!({ "waiting": 0, "mine": 0, "unassigned": 0, "open": 0, "answered": 0, "closed": 0 }));
}
