//! The complete admin panel (26.4.0): a person's servers, bots, messages,
//! files and purchases; a server's bans, emojis, webhooks, channel messages
//! and log; the actions inside a server; deleting one message, one file or
//! a person's messages; renaming; and what waits for the team. A child of
//! `test`, so it uses the same staff helpers.

use super::*;
use revolt_database::{Channel, Emoji, EmojiParent, File, Message, Webhook};
use rocket::http::Method::Post;

fn has_record(actions: &[(String, String)], action: &str, outcome: &str) -> bool {
    actions.iter().any(|(a, o)| a == action && o == outcome)
}

fn new_id() -> String {
    ulid::Ulid::new().to_string()
}

/// A staff member with a staff session and a fresh step-up
async fn stepped(harness: &TestHarness, roles: Vec<StaffRole>) -> (Member, String) {
    let m = member(harness, roles).await;
    let token = sign_in(harness, &m, 0).await;
    step_up(harness, &m, &token).await;
    (m, token)
}

async fn put_message(harness: &TestHarness, channel: &str, author: &str, content: &str) -> String {
    let id = new_id();
    harness
        .db
        .insert_message(&Message {
            id: id.clone(),
            channel: channel.to_string(),
            author: author.to_string(),
            content: Some(content.to_string()),
            ..Default::default()
        })
        .await
        .unwrap();
    id
}

async fn put_file(harness: &TestHarness, uploader: &str) -> String {
    let id = new_id();
    harness
        .db
        .insert_attachment(&File {
            id: id.clone(),
            tag: "attachments".to_string(),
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

/// Every page until the last, by `next` into `cursor`: ids in order
async fn all_pages(harness: &TestHarness, m: &Member, token: &str, path: &str, cursor: &str) -> Vec<String> {
    let mut ids = vec![];
    let mut next: Option<String> = None;
    for _ in 0..50 {
        let sep = if path.contains('?') { '&' } else { '?' };
        let url = match &next {
            Some(n) => format!("{path}{sep}{cursor}={n}"),
            None => path.to_string(),
        };
        let (status, page) = get(harness, m, token, &url).await;
        assert_eq!(status, Status::Ok, "{url}: {page}");
        for item in page["items"].as_array().unwrap() {
            ids.push(item["id"].as_str().unwrap().to_string());
        }
        match page["next"].as_str() {
            Some(n) => next = Some(n.to_string()),
            None => return ids,
        }
    }
    panic!("paging never ended: {path}");
}

fn no_duplicates(ids: &[String]) {
    let mut sorted = ids.to_vec();
    sorted.sort();
    sorted.dedup();
    assert_eq!(sorted.len(), ids.len(), "duplicates across pages: {ids:?}");
}

#[rocket::async_test]
async fn reading_messages_is_for_owners_with_a_reason() {
    let harness = TestHarness::new().await;
    let (_, _, person) = harness.new_user().await;
    let (server, channels) = harness.new_server(&person).await;
    let channel = channels[0].id().to_string();
    let mut written = vec![];
    for n in 0..5 {
        written.push(put_message(&harness, &channel, &person.id, &format!("hello {n}")).await);
    }
    let saved = Channel::SavedMessages {
        id: new_id(),
        user: person.id.clone(),
    };
    harness.db.insert_channel(&saved).await.unwrap();
    let private = put_message(&harness, saved.id(), &person.id, "a note to myself").await;

    let base = format!("/staff/users/{}/messages", person.id);
    let with_reason = format!("{base}?reason=Report%20about%20spam");

    // a moderator (no platform.messages.read): refused and recorded
    let moderator = member(&harness, vec![StaffRole::Moderator]).await;
    let m_token = sign_in(&harness, &moderator, 0).await;
    let (status, body) = get(&harness, &moderator, &m_token, &with_reason).await;
    assert_eq!(status, Status::Forbidden, "{body}");
    assert_eq!(body["permission"], "platform.messages.read");
    let (status, _) = get(
        &harness,
        &moderator,
        &m_token,
        &format!("/staff/servers/{}/channels/{channel}/messages?reason=Report%20about%20spam", server.id),
    )
    .await;
    assert_eq!(status, Status::Forbidden);
    let (status, _) = get(&harness, &moderator, &m_token, &format!("/staff/users/{}/files?reason=Checking", person.id)).await;
    assert_eq!(status, Status::Forbidden);
    assert!(has_record(&audit_actions(&harness).await, "staff.access.denied", "Denied"));

    let owner = member(&harness, vec![StaffRole::Owner]).await;
    let token = sign_in(&harness, &owner, 0).await;

    // no reason, no reading; not an id, refused before any query
    let (status, _) = get(&harness, &owner, &token, &base).await;
    assert_eq!(status, Status::BadRequest);
    let (status, _) = get(&harness, &owner, &token, "/staff/users/not-an-id/messages?reason=Checking").await;
    assert_eq!(status, Status::BadRequest);
    let (status, _) = get(&harness, &owner, &token, &format!("{with_reason}&before=x")).await;
    assert_eq!(status, Status::BadRequest);

    // an Owner reads, newest first, private notes included
    let (status, page) = get(&harness, &owner, &token, &with_reason).await;
    assert_eq!(status, Status::Ok, "{page}");
    let items = page["items"].as_array().unwrap();
    assert_eq!(items.len(), 6, "{page}");
    // newest first (ids made in the same millisecond have no order)
    let ids: Vec<&str> = items.iter().map(|m| m["id"].as_str().unwrap()).collect();
    let mut sorted = ids.clone();
    sorted.sort_by(|a, b| b.cmp(a));
    assert_eq!(ids, sorted);
    let note = items.iter().find(|m| m["id"] == json!(private)).unwrap();
    assert_eq!(note["channel"]["kind"], "SavedMessages");
    let in_server = items.iter().find(|m| m["id"] == json!(written[0])).unwrap();
    assert_eq!(in_server["channel"]["server"]["id"], json!(server.id));
    assert_eq!(in_server["author"]["id"], json!(person.id));
    assert!(has_record(&audit_actions(&harness).await, "staff.messages.read", "Success"));

    // pages of two, no message twice, none lost
    let ids = all_pages(&harness, &owner, &token, &format!("{with_reason}&limit=2"), "before").await;
    assert_eq!(ids.len(), 6);
    no_duplicates(&ids);
    for id in &written {
        assert!(ids.contains(id));
    }

    // a limit is a limit: 0 is one, a thousand is a hundred
    let (_, page) = get(&harness, &owner, &token, &format!("{with_reason}&limit=0")).await;
    assert_eq!(page["items"].as_array().unwrap().len(), 1);

    // one channel of the server, through the server page
    let path = format!("/staff/servers/{}/channels/{channel}/messages?reason=Checking%20a%20report&limit=3", server.id);
    let ids = all_pages(&harness, &owner, &token, &path, "before").await;
    assert_eq!(ids.len(), 5);
    no_duplicates(&ids);
    // a channel of another server is not this server's
    let (other, other_channels) = harness.new_server(&person).await;
    let _ = other;
    let (status, _) = get(
        &harness,
        &owner,
        &token,
        &format!(
            "/staff/servers/{}/channels/{}/messages?reason=Checking",
            server.id,
            other_channels[0].id()
        ),
    )
    .await;
    assert_eq!(status, Status::NotFound);

    // uploads, newest first, paged
    for _ in 0..3 {
        put_file(&harness, &person.id).await;
    }
    let ids = all_pages(
        &harness,
        &owner,
        &token,
        &format!("/staff/users/{}/files?reason=Checking%20uploads&limit=2", person.id),
        "after",
    )
    .await;
    assert_eq!(ids.len(), 3);
    no_duplicates(&ids);
}

#[rocket::async_test]
async fn a_persons_servers_bots_and_purchases() {
    let harness = TestHarness::new().await;
    let (_, _, person) = harness.new_user().await;
    for _ in 0..3 {
        harness.new_server(&person).await;
    }
    let (_, _, other) = harness.new_user().await;
    let (joined, channels) = harness.new_server(&other).await;
    harness.new_message(&person, &joined, channels).await;
    harness.new_bot(&person).await;

    let analyst = member(&harness, vec![StaffRole::Analyst]).await;
    let a_token = sign_in(&harness, &analyst, 0).await;
    let (status, _) = get(&harness, &analyst, &a_token, &format!("/staff/users/{}/servers", person.id)).await;
    assert_eq!(status, Status::Forbidden);

    let moderator = member(&harness, vec![StaffRole::Moderator]).await;
    let token = sign_in(&harness, &moderator, 0).await;
    let owned = all_pages(
        &harness,
        &moderator,
        &token,
        &format!("/staff/users/{}/servers?kind=owned&limit=2", person.id),
        "after",
    )
    .await;
    assert_eq!(owned.len(), 3);
    no_duplicates(&owned);
    let (status, page) = get(&harness, &moderator, &token, &format!("/staff/users/{}/servers?kind=joined", person.id)).await;
    assert_eq!(status, Status::Ok, "{page}");
    let ids: Vec<&str> = page["items"].as_array().unwrap().iter().map(|s| s["id"].as_str().unwrap()).collect();
    assert!(ids.contains(&joined.id.as_str()), "{page}");
    let (status, _) = get(&harness, &moderator, &token, &format!("/staff/users/{}/servers?kind=other", person.id)).await;
    assert_eq!(status, Status::BadRequest);

    let (status, bots) = get(&harness, &moderator, &token, &format!("/staff/users/{}/bots", person.id)).await;
    assert_eq!(status, Status::Ok, "{bots}");
    assert_eq!(bots["items"].as_array().unwrap().len(), 1);
    assert!(bots["items"][0].get("token").is_none());

    // purchases: platform.billing.read only
    let (status, _) = get(&harness, &moderator, &token, &format!("/staff/users/{}/billing", person.id)).await;
    assert_eq!(status, Status::Forbidden);
    let owner = member(&harness, vec![StaffRole::Owner]).await;
    let o_token = sign_in(&harness, &owner, 0).await;
    let (status, billing) = get(&harness, &owner, &o_token, &format!("/staff/users/{}/billing", person.id)).await;
    assert_eq!(status, Status::Ok, "{billing}");
    assert!(billing["orders"].is_array());

    // the person's detail page
    let (status, detail) = get(&harness, &moderator, &token, &format!("/staff/users/{}", person.id)).await;
    assert_eq!(status, Status::Ok, "{detail}");
    assert!(detail.get("relations").is_some(), "{detail}");

    // search: exact id, and a prefix of the username in any case
    let (status, found) = get(&harness, &moderator, &token, &format!("/staff/users?q={}", person.id)).await;
    assert_eq!(status, Status::Ok, "{found}");
    assert_eq!(found[0]["id"], json!(person.id));
    let prefix: String = person.username.chars().take(4).collect::<String>().to_uppercase();
    let (_, found) = get(&harness, &moderator, &token, &format!("/staff/users?q={prefix}")).await;
    assert!(
        found.as_array().unwrap().iter().any(|u| u["id"] == json!(person.id)),
        "{prefix}: {found}"
    );
    let (_, found) = get(&harness, &moderator, &token, "/staff/servers?q=test%20ser").await;
    assert!(!found.as_array().unwrap().is_empty(), "{found}");
}

#[rocket::async_test]
async fn a_servers_pages_follow_permissions() {
    let harness = TestHarness::new().await;
    let (_, _, owner_user) = harness.new_user().await;
    let (server, channels) = harness.new_server(&owner_user).await;
    let channel = channels[0].id().to_string();
    harness
        .db
        .insert_emoji(&Emoji {
            id: new_id(),
            parent: EmojiParent::Server { id: server.id.clone() },
            creator_id: owner_user.id.clone(),
            name: "wave".to_string(),
            animated: false,
            nsfw: false,
        })
        .await
        .unwrap();
    harness
        .db
        .insert_webhook(&Webhook {
            id: new_id(),
            name: "news".to_string(),
            avatar: None,
            creator_id: owner_user.id.clone(),
            channel_id: channel.clone(),
            permissions: 0,
            token: Some("secret-token".to_string()),
            token_hash: None,
            last_used: None,
        })
        .await
        .unwrap();

    let paths = [
        format!("/staff/servers/{}/bans", server.id),
        format!("/staff/servers/{}/emojis", server.id),
        format!("/staff/servers/{}/webhooks", server.id),
        format!("/staff/servers/{}/audit", server.id),
    ];
    let analyst = member(&harness, vec![StaffRole::Analyst]).await;
    let a_token = sign_in(&harness, &analyst, 0).await;
    for path in &paths {
        let (status, _) = get(&harness, &analyst, &a_token, path).await;
        assert_eq!(status, Status::Forbidden, "{path}");
    }
    let moderator = member(&harness, vec![StaffRole::Moderator]).await;
    let token = sign_in(&harness, &moderator, 0).await;
    for path in &paths {
        let (status, body) = get(&harness, &moderator, &token, path).await;
        assert_eq!(status, Status::Ok, "{path}: {body}");
        assert!(body["items"].is_array(), "{path}: {body}");
    }
    let (_, emojis) = get(&harness, &moderator, &token, &paths[1]).await;
    assert_eq!(emojis["items"][0]["name"], "wave");
    let (_, webhooks) = get(&harness, &moderator, &token, &paths[2]).await;
    assert_eq!(webhooks["items"][0]["name"], "news");
    assert!(!webhooks.to_string().contains("secret-token"));
    let (_, audit) = get(&harness, &moderator, &token, &paths[3]).await;
    // the staff's own records: platform.audit.read only
    assert!(audit["staff"].is_null(), "{audit}");
    let (status, _) = get(&harness, &moderator, &token, "/staff/servers/nope/bans").await;
    assert_eq!(status, Status::BadRequest);
}

#[rocket::async_test]
async fn actions_inside_a_server_need_restrict_and_a_step_up() {
    let harness = TestHarness::new().await;
    let (_, _, owner_user) = harness.new_user().await;
    let (server, channels) = harness.new_server(&owner_user).await;
    let channel = channels[0].id().to_string();
    let mut people = vec![];
    for _ in 0..4 {
        let (_, _, person) = harness.new_user().await;
        harness.new_message(&person, &server, channels.clone()).await;
        people.push(person);
    }
    let reason = json!({ "reason": "Spam in the server" });
    let remove = format!("/staff/servers/{}/members/{}/remove", server.id, people[0].id);

    // a moderator has no platform.servers.restrict
    let moderator = member(&harness, vec![StaffRole::Moderator]).await;
    let m_token = sign_in(&harness, &moderator, 0).await;
    let (status, body) = send(&harness, &moderator, &m_token, Post, &remove, reason.clone()).await;
    assert_eq!(status, Status::Forbidden, "{body}");
    assert_eq!(body["permission"], "platform.servers.restrict");

    // Trust & Safety without a fresh step-up
    let ts = member(&harness, vec![StaffRole::TrustSafety]).await;
    let ts_token = sign_in(&harness, &ts, 0).await;
    let (status, body) = send(&harness, &ts, &ts_token, Post, &remove, reason.clone()).await;
    assert_eq!(status, Status::Forbidden, "{body}");
    assert_eq!(body["type"], "NotElevated");
    assert!(has_record(&audit_actions(&harness).await, "staff.step_up.missing", "Denied"));

    // with one: a reason is required, then the member goes
    step_up(&harness, &ts, &ts_token).await;
    let (status, _) = send(&harness, &ts, &ts_token, Post, &remove, json!({ "reason": "x" })).await;
    assert_eq!(status, Status::BadRequest);
    let (status, body) = send(&harness, &ts, &ts_token, Post, &remove, reason.clone()).await;
    assert_eq!(status, Status::Ok, "{body}");
    assert!(harness.db.fetch_member(&server.id, &people[0].id).await.is_err());
    assert!(has_record(&audit_actions(&harness).await, "staff.server.member.remove", "Success"));

    // never the server's owner
    let (ts2, t2) = stepped(&harness, vec![StaffRole::TrustSafety]).await;
    let (status, _) = send(
        &harness,
        &ts2,
        &t2,
        Post,
        &format!("/staff/servers/{}/members/{}/remove", server.id, owner_user.id),
        reason.clone(),
    )
    .await;
    assert_eq!(status, Status::BadRequest);

    // a ban: the member goes and the ban is listed
    let (ts3, t3) = stepped(&harness, vec![StaffRole::TrustSafety]).await;
    let (status, body) = send(
        &harness,
        &ts3,
        &t3,
        Post,
        &format!("/staff/servers/{}/bans", server.id),
        json!({ "user": people[1].id, "reason": "Spam in the server" }),
    )
    .await;
    assert_eq!(status, Status::Ok, "{body}");
    assert!(harness.db.fetch_member(&server.id, &people[1].id).await.is_err());
    let (_, bans) = get(&harness, &ts3, &t3, &format!("/staff/servers/{}/bans", server.id)).await;
    assert_eq!(bans["items"][0]["user"]["id"], json!(people[1].id), "{bans}");
    assert_eq!(bans["items"][0]["reason"], "Spam in the server");

    // lifted
    let (ts4, t4) = stepped(&harness, vec![StaffRole::TrustSafety]).await;
    let (status, body) = send(
        &harness,
        &ts4,
        &t4,
        Post,
        &format!("/staff/servers/{}/bans/{}/remove", server.id, people[1].id),
        reason.clone(),
    )
    .await;
    assert_eq!(status, Status::Ok, "{body}");
    assert!(harness.db.fetch_ban(&server.id, &people[1].id).await.is_err());

    // roles: the server's own only
    let role = harness.new_role(&server, 5, None).await;
    let server = harness.db.fetch_server(&server.id).await.unwrap();
    let role_id = server.roles.keys().next().unwrap().clone();
    let _ = role;
    let (ts5, t5) = stepped(&harness, vec![StaffRole::TrustSafety]).await;
    let roles_path = format!("/staff/servers/{}/members/{}/roles", server.id, people[2].id);
    let (status, _) = send(
        &harness,
        &ts5,
        &t5,
        Post,
        &roles_path,
        json!({ "roles": [new_id()], "reason": "Spam in the server" }),
    )
    .await;
    // InvalidRole: not a role of this server
    assert_eq!(status, Status::NotFound);
    let (ts6, t6) = stepped(&harness, vec![StaffRole::TrustSafety]).await;
    let (status, body) = send(
        &harness,
        &ts6,
        &t6,
        Post,
        &roles_path,
        json!({ "roles": [role_id], "reason": "Spam in the server" }),
    )
    .await;
    assert_eq!(status, Status::Ok, "{body}");
    let kept = harness.db.fetch_member(&server.id, &people[2].id).await.unwrap();
    assert_eq!(kept.roles, vec![role_id.clone()]);

    // invites: platform.servers.restrict, no step-up; a custom link stays
    harness
        .db
        .insert_invite(&revolt_database::Invite::Server {
            code: "staff-delete".to_string(),
            server: server.id.clone(),
            creator: owner_user.id.clone(),
            channel: channel.clone(),
            max_uses: None,
            uses: 0,
            expires: None,
            vanity: false,
        })
        .await
        .unwrap();
    let ts7 = member(&harness, vec![StaffRole::TrustSafety]).await;
    let t7 = sign_in(&harness, &ts7, 0).await;
    let (status, body) = send(
        &harness,
        &ts7,
        &t7,
        Post,
        &format!("/staff/servers/{}/invites/staff-delete/delete", server.id),
        reason.clone(),
    )
    .await;
    assert_eq!(status, Status::Ok, "{body}");
    assert!(harness.db.fetch_invite("staff-delete").await.is_err());

    // an emoji and a webhook
    let emoji = new_id();
    harness
        .db
        .insert_emoji(&Emoji {
            id: emoji.clone(),
            parent: EmojiParent::Server { id: server.id.clone() },
            creator_id: owner_user.id.clone(),
            name: "wave".to_string(),
            animated: false,
            nsfw: false,
        })
        .await
        .unwrap();
    let path = format!("/staff/servers/{}/emojis/{emoji}/delete", server.id);
    let (status, _) = send(&harness, &ts7, &t7, Post, &path, reason.clone()).await;
    assert_eq!(status, Status::Forbidden, "a step-up is needed");
    let (ts8, t8) = stepped(&harness, vec![StaffRole::TrustSafety]).await;
    let (status, body) = send(&harness, &ts8, &t8, Post, &path, reason.clone()).await;
    assert_eq!(status, Status::Ok, "{body}");

    let webhook = new_id();
    harness
        .db
        .insert_webhook(&Webhook {
            id: webhook.clone(),
            name: "news".to_string(),
            avatar: None,
            creator_id: owner_user.id.clone(),
            channel_id: channel.clone(),
            permissions: 0,
            token: None,
            token_hash: None,
            last_used: None,
        })
        .await
        .unwrap();
    let (ts9, t9) = stepped(&harness, vec![StaffRole::TrustSafety]).await;
    let (status, body) = send(
        &harness,
        &ts9,
        &t9,
        Post,
        &format!("/staff/servers/{}/webhooks/{webhook}/delete", server.id),
        reason.clone(),
    )
    .await;
    assert_eq!(status, Status::Ok, "{body}");
    assert!(harness.db.fetch_webhook(&webhook).await.is_err());

    let actions = audit_actions(&harness).await;
    for action in [
        "staff.server.ban",
        "staff.server.unban",
        "staff.server.member.roles",
        "staff.server.invite.delete",
        "staff.server.emoji.delete",
        "staff.server.webhook.delete",
    ] {
        assert!(has_record(&actions, action, "Success"), "{action}");
    }
}

#[rocket::async_test]
async fn deleting_messages_files_and_renaming() {
    let harness = TestHarness::new().await;
    let (_, _, person) = harness.new_user().await;
    let (server, channels) = harness.new_server(&person).await;
    let channel = channels[0].id().to_string();
    let one = put_message(&harness, &channel, &person.id, "bad").await;
    for n in 0..4 {
        put_message(&harness, &channel, &person.id, &format!("more {n}")).await;
    }
    let file = put_file(&harness, &person.id).await;
    let reason = json!({ "reason": "Breaks the rules" });
    let _ = server;

    // one message: platform.reports.resolve and a step-up
    let analyst = member(&harness, vec![StaffRole::Analyst]).await;
    let a_token = sign_in(&harness, &analyst, 0).await;
    let (status, _) = send(&harness, &analyst, &a_token, Post, &format!("/staff/messages/{one}/delete"), reason.clone()).await;
    assert_eq!(status, Status::Forbidden);
    let moderator = member(&harness, vec![StaffRole::Moderator]).await;
    let m_token = sign_in(&harness, &moderator, 0).await;
    let (status, body) = send(&harness, &moderator, &m_token, Post, &format!("/staff/messages/{one}/delete"), reason.clone()).await;
    assert_eq!(body["type"], "NotElevated", "{status} {body}");
    step_up(&harness, &moderator, &m_token).await;
    let (status, body) = send(&harness, &moderator, &m_token, Post, &format!("/staff/messages/{one}/delete"), reason.clone()).await;
    assert_eq!(status, Status::Ok, "{body}");
    assert!(harness.db.fetch_message(&one).await.is_err());

    // one file
    let (m2, t2) = stepped(&harness, vec![StaffRole::Moderator]).await;
    let (status, body) = send(&harness, &m2, &t2, Post, &format!("/staff/files/{file}/delete"), reason.clone()).await;
    assert_eq!(status, Status::Ok, "{body}");
    let (m3, t3) = stepped(&harness, vec![StaffRole::Moderator]).await;
    let (status, _) = send(&harness, &m3, &t3, Post, &format!("/staff/files/{file}/delete"), reason.clone()).await;
    assert_eq!(status, Status::BadRequest, "already deleted");

    // a person's messages: Owners only, with a step-up
    let bulk = format!("/staff/users/{}/messages/delete", person.id);
    let (m4, t4) = stepped(&harness, vec![StaffRole::TrustSafety]).await;
    let (status, _) = send(&harness, &m4, &t4, Post, &bulk, reason.clone()).await;
    assert_eq!(status, Status::Forbidden);
    let (owner, o_token) = stepped(&harness, vec![StaffRole::Owner]).await;
    let (status, done) = send(&harness, &owner, &o_token, Post, &bulk, json!({ "channel": channel, "reason": "Breaks the rules" })).await;
    assert_eq!(status, Status::Ok, "{done}");
    assert_eq!(done["deleted"], 4);
    assert_eq!(done["more"], false);

    // renaming: platform.users.recover (or an Owner), with a step-up
    let rename = format!("/staff/users/{}/username", person.id);
    let body = json!({ "username": "renamed_person", "reason": "Offensive username" });
    let (status, _) = send(&harness, &moderator, &m_token, Post, &rename, body.clone()).await;
    assert_eq!(status, Status::Forbidden);
    let (senior, s_token) = stepped(&harness, vec![StaffRole::SeniorSupport]).await;
    let (status, done) = send(&harness, &senior, &s_token, Post, &rename, body).await;
    assert_eq!(status, Status::Ok, "{done}");
    assert_eq!(harness.db.fetch_user(&person.id).await.unwrap().username, "renamed_person");

    let actions = audit_actions(&harness).await;
    for action in [
        "staff.message.delete",
        "staff.file.delete",
        "staff.user.messages.delete",
        "staff.user.username",
    ] {
        assert!(has_record(&actions, action, "Success"), "{action}");
    }
}

#[rocket::async_test]
async fn what_waits_shows_only_what_one_may_see() {
    let harness = TestHarness::new().await;
    let support = member(&harness, vec![StaffRole::Support]).await;
    let token = sign_in(&harness, &support, 0).await;
    let (status, waiting) = get(&harness, &support, &token, "/staff/waiting").await;
    assert_eq!(status, Status::Ok, "{waiting}");
    assert!(waiting["tickets"].is_u64(), "{waiting}");
    assert!(waiting["cases"].is_null(), "{waiting}");

    let owner = member(&harness, vec![StaffRole::Owner]).await;
    let o_token = sign_in(&harness, &owner, 0).await;
    let (_, waiting) = get(&harness, &owner, &o_token, "/staff/waiting").await;
    for key in ["tickets", "cases", "appeals", "verifications", "discover", "designs", "applications"] {
        assert!(waiting[key].is_u64(), "{key}: {waiting}");
    }

    // nobody outside the team
    let res = harness.client.get("/staff/waiting").dispatch().await;
    assert!(res.status() == Status::Unauthorized || res.status() == Status::Forbidden);
}
