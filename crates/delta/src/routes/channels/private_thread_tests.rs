//! Private threads: an outsider and somebody taken out see nothing, on any
//! path; and threads that archive themselves.

use crate::{rocket, util::test::TestHarness};
use revolt_database::{
    util::{bulk_permissions::BulkDatabasePermissionQuery, reference::Reference, threads},
    AuditLogEntryAction, AuditLogQuery, Channel, Member, PartialChannel, Server, ThreadInformation,
    User,
};
use revolt_permissions::{ChannelPermission, OverrideField};
use rocket::http::{
    ContentType, Header,
    Method::{Delete, Get, Patch, Post, Put},
    Status,
};
use serde_json::{json, Value};

struct Setup {
    harness: TestHarness,
    server: Server,
    general: String,
    owner: String,
    starter: (String, User),
    member: (String, User),
    outsider: (String, User),
    moderator: String,
}

async fn setup() -> Setup {
    let harness = TestHarness::new().await;
    let (_, owner_session, owner) = harness.new_user().await;
    let (mut server, _) = harness.new_server(&owner).await;
    let role = harness
        .new_role(
            &server,
            1,
            Some(OverrideField { a: ChannelPermission::ManageMessages as i64, d: 0 }),
        )
        .await;
    server = harness.db.fetch_server(&server.id).await.unwrap();
    let mut people = vec![];
    for moderates in [false, false, false, true] {
        let (_, session, user) = harness.new_user().await;
        let (mut member, _) = Member::create(&harness.db, &server, &user, None).await.unwrap();
        if moderates {
            member
                .update(
                    &harness.db,
                    revolt_database::PartialMember {
                        roles: Some(vec![role.id.clone()]),
                        ..Default::default()
                    },
                    vec![],
                )
                .await
                .unwrap();
        }
        people.push((session.token, user));
    }
    let moderator = people.pop().unwrap().0;
    let outsider = people.pop().unwrap();
    let member = people.pop().unwrap();
    let starter = people.pop().unwrap();
    let mut s = Setup {
        harness,
        server,
        general: String::new(),
        owner: owner_session.token,
        starter,
        member,
        outsider,
        moderator,
    };
    let (status, channel) = s
        .call(
            &s.owner,
            Post,
            format!("/servers/{}/channels", s.server.id),
            Some(json!({ "type": "Text", "name": "general" })),
        )
        .await;
    assert_eq!(status, Status::Ok, "{channel}");
    s.general = channel["_id"].as_str().unwrap().to_string();
    s
}

impl Setup {
    async fn call(
        &self,
        token: &str,
        method: rocket::http::Method,
        path: String,
        body: Option<Value>,
    ) -> (Status, Value) {
        let mut req = self
            .harness
            .client
            .req(method, path)
            .header(Header::new("x-session-token", token.to_string()));
        if let Some(body) = body {
            req = req.header(ContentType::JSON).body(body.to_string());
        }
        let res = req.dispatch().await;
        let status = res.status();
        (status, res.into_json().await.unwrap_or(Value::Null))
    }

    async fn send(&self, token: &str, channel: &str, content: &str) -> (Status, Value) {
        self.call(
            token,
            Post,
            format!("/channels/{channel}/messages"),
            Some(json!({ "content": content })),
        )
        .await
    }

    /// A private thread of `starter` with `member` in it, and a message there
    async fn private(&self) -> (String, String) {
        let (status, thread) = self
            .call(
                &self.starter.0,
                Post,
                format!("/channels/{}/threads", self.general),
                Some(json!({ "name": "surprise", "private": true, "members": [self.member.1.id] })),
            )
            .await;
        assert_eq!(status, Status::Ok, "{thread}");
        assert_eq!(thread["thread"]["private"], true);
        let thread = thread["_id"].as_str().unwrap().to_string();
        let (status, message) = self.send(&self.starter.0, &thread, "cake at eight").await;
        assert_eq!(status, Status::Ok, "{message}");
        (thread, message["_id"].as_str().unwrap().to_string())
    }

    async fn stored(&self, id: &str) -> Channel {
        Reference::from_unchecked(id).as_channel(&self.harness.db).await.unwrap()
    }

    /// Everything somebody who is not in the thread can try, refused, and no
    /// answer says a word of it
    async fn sees_nothing(&self, token: &str, user: &User, thread: &str, message: &str) {
        let general = &self.general;
        for (method, path, body) in [
            (Get, format!("/channels/{thread}"), None),
            (Get, format!("/channels/{thread}/messages"), None),
            (Get, format!("/channels/{thread}/messages/{message}"), None),
            (Get, format!("/channels/{thread}/members"), None),
            (Get, format!("/channels/{thread}/activities"), None),
            (Get, format!("/channels/{thread}/webhooks"), None),
            (Post, format!("/channels/{thread}/search"), Some(json!({ "query": "cake" }))),
            (Post, format!("/channels/{thread}/messages"), Some(json!({ "content": "hi" }))),
            (Post, format!("/channels/{thread}/typing"), None),
            (Post, format!("/channels/{thread}/invites"), Some(json!({}))),
            (Post, format!("/channels/{thread}/messages/{message}/pin"), None),
            (Post, format!("/channels/{general}/messages/{message}/pin"), None),
            (Get, format!("/channels/{general}/messages/{message}"), None),
            (Put, format!("/channels/{thread}/ack/{message}"), None),
            (Put, format!("/channels/{thread}/messages/{message}/reactions/%F0%9F%91%8D"), None),
            (Patch, format!("/channels/{thread}"), Some(json!({ "name": "mine" }))),
            (Patch, format!("/channels/{thread}/thread"), Some(json!({ "name": "mine" }))),
            (Put, format!("/channels/{thread}/thread/members/{}", user.id), None),
            (Delete, format!("/channels/{thread}/thread/members/{}", user.id), None),
            (Delete, format!("/channels/{thread}/thread/members/{}", self.starter.1.id), None),
            (
                Post,
                format!("/channels/{general}/messages/forward"),
                Some(json!({ "channel": thread, "message": message })),
            ),
            (
                Post,
                format!("/channels/{general}/messages"),
                Some(json!({ "content": "re", "replies": [{ "id": message, "mention": false, "fail_if_not_exists": true }] })),
            ),
            (Put, format!("/users/@me/saved/{message}"), None),
        ] {
            let (status, answer) = self.call(token, method, path.clone(), body).await;
            assert!(status.code >= 400, "{method} {path}: {status} {answer}");
            let answer = answer.to_string();
            assert!(!answer.contains("cake") && !answer.contains("surprise"), "{path}: {answer}");
        }
        for archived in ["", "?archived=true"] {
            let (status, list) = self
                .call(token, Get, format!("/channels/{general}/threads{archived}"), None)
                .await;
            assert_eq!(status, Status::Ok);
            assert_eq!(list, json!([]), "the list of threads names it");
        }
        // mentions and push go through this one
        let channel = self.stored(thread).await;
        let member = self.harness.db.fetch_member(&self.server.id, &user.id).await.unwrap();
        let members = [member];
        let mut query = BulkDatabasePermissionQuery::new(&self.harness.db, self.server.clone())
            .channel(&channel)
            .members(&members);
        assert_eq!(query.members_can_see_channel().await.get(&user.id), Some(&false));
        // a mention from inside does not reach them
        let (status, sent) = self
            .send(&self.member.0, thread, &format!("<@{}> must not know", user.id))
            .await;
        if status == Status::Ok {
            assert!(!sent["mentions"].to_string().contains(&user.id), "{sent}");
        }
    }
}

#[rocket::async_test]
async fn an_outsider_sees_nothing_of_a_private_thread() {
    let s = setup().await;
    let (thread, message) = s.private().await;
    let (token, user) = &s.outsider;
    s.sees_nothing(token, user, &thread, &message).await;

    // archived, it is not in that list either
    let (status, _) = s
        .call(&s.starter.0, Patch, format!("/channels/{thread}/thread"), Some(json!({ "archived": true })))
        .await;
    assert_eq!(status, Status::Ok);
    let (_, list) = s
        .call(token, Get, format!("/channels/{}/threads?archived=true", s.general), None)
        .await;
    assert_eq!(list, json!([]));

    // the people in it and those who manage messages see it
    for token in [&s.starter.0, &s.member.0, &s.moderator, &s.owner] {
        let (status, _) = s.call(token, Get, format!("/channels/{thread}/messages"), None).await;
        assert_eq!(status, Status::Ok);
        let (_, list) = s
            .call(token, Get, format!("/channels/{}/threads?archived=true", s.general), None)
            .await;
        assert_eq!(list.as_array().unwrap().len(), 1);
    }
}

#[rocket::async_test]
async fn somebody_taken_out_sees_nothing_any_more() {
    let s = setup().await;
    let (thread, message) = s.private().await;
    let path = format!("/channels/{thread}/thread/members/{}", s.member.1.id);

    // who is only in it adds and removes nobody but themselves
    let (status, _) = s
        .call(&s.member.0, Put, format!("/channels/{thread}/thread/members/{}", s.outsider.1.id), None)
        .await;
    assert_eq!(status, Status::Forbidden);
    let (status, _) = s
        .call(&s.member.0, Delete, format!("/channels/{thread}/thread/members/{}", s.starter.1.id), None)
        .await;
    assert_eq!(status, Status::Forbidden);

    let (status, _) = s.call(&s.starter.0, Delete, path.clone(), None).await;
    assert_eq!(status, Status::NoContent);
    s.sees_nothing(&s.member.0, &s.member.1, &thread, &message).await;

    // back in, then gone by themselves
    let (status, _) = s.call(&s.moderator, Put, path.clone(), None).await;
    assert_eq!(status, Status::NoContent);
    let (status, people) = s.call(&s.member.0, Get, format!("/channels/{thread}/members"), None).await;
    assert_eq!(status, Status::Ok);
    assert_eq!(people.as_array().unwrap().len(), 2);
    let (status, _) = s.call(&s.member.0, Delete, path, None).await;
    assert_eq!(status, Status::NoContent);
    s.sees_nothing(&s.member.0, &s.member.1, &thread, &message).await;
}

#[rocket::async_test]
async fn leaving_the_server_leaves_its_private_threads() {
    let s = setup().await;
    let (thread, message) = s.private().await;
    let (status, _) = s
        .call(&s.member.0, Delete, format!("/servers/{}", s.server.id), None)
        .await;
    assert_eq!(status, Status::NoContent);
    assert!(s.stored(&thread).await.private_thread_excludes(&s.member.1.id));
    Member::create(&s.harness.db, &s.server, &s.member.1, None).await.unwrap();
    s.sees_nothing(&s.member.0, &s.member.1, &thread, &message).await;
}

#[rocket::async_test]
async fn who_loses_the_channel_loses_the_thread() {
    let s = setup().await;
    let (thread, _) = s.private().await;
    let mut general = s.stored(&s.general).await;
    let hidden = OverrideField { a: 0, d: ChannelPermission::ViewChannel as i64 };
    general
        .update(
            &s.harness.db,
            PartialChannel { default_permissions: Some(hidden), ..Default::default() },
            vec![],
        )
        .await
        .unwrap();
    let (status, _) = s.call(&s.member.0, Get, format!("/channels/{thread}/messages"), None).await;
    assert_ne!(status, Status::Ok);
    // and nobody is added who cannot see the channel
    let (status, _) = s
        .call(&s.owner, Put, format!("/channels/{thread}/thread/members/{}", s.outsider.1.id), None)
        .await;
    assert_eq!(status, Status::NotFound);
}

#[rocket::async_test]
async fn a_thread_without_its_channel_is_closed() {
    let s = setup().await;
    let (thread, _) = s.private().await;
    let mut orphan = s.stored(&thread).await;
    if let Channel::TextChannel { id, parent, .. } = &mut orphan {
        *id = "orphan".to_string();
        *parent = Some("gone".to_string());
    }
    s.harness.db.insert_channel(&orphan).await.unwrap();
    let (status, _) = s.call(&s.member.0, Get, "/channels/orphan".to_string(), None).await;
    assert_ne!(status, Status::Ok);
}

#[rocket::async_test]
async fn private_threads_only_where_they_can_stay_private() {
    let s = setup().await;
    let (_, message) = s.send(&s.member.0, &s.general, "hello").await;
    let threads = format!("/channels/{}/threads", s.general);
    for body in [
        // "one thread per message" would give it away
        json!({ "name": "x", "private": true, "message": message["_id"] }),
        // people belong to private threads only
        json!({ "name": "x", "members": [s.member.1.id] }),
        json!({ "name": "x", "private": true, "auto_archive_minutes": 5 }),
    ] {
        let (status, _) = s.call(&s.starter.0, Post, threads.clone(), Some(body.clone())).await;
        assert_eq!(status, Status::BadRequest, "{body}");
    }
    let (_, _, stranger) = s.harness.new_user().await;
    let (status, _) = s
        .call(&s.starter.0, Post, threads, Some(json!({ "name": "x", "private": true, "members": [stranger.id] })))
        .await;
    assert_eq!(status, Status::NotFound);

    // the people are changed in the thread, not through permissions
    let (thread, _) = s.private().await;
    let (status, _) = s
        .call(
            &s.owner,
            Put,
            format!("/channels/{thread}/permissions/members/{}", s.outsider.1.id),
            Some(json!({ "permissions": { "allow": ChannelPermission::ViewChannel as i64, "deny": 0 } })),
        )
        .await;
    assert_eq!(status, Status::BadRequest);
    let (status, _) = s.call(&s.owner, Post, format!("/channels/{thread}/invites"), Some(json!({}))).await;
    assert_eq!(status, Status::BadRequest);
}

#[rocket::async_test]
async fn the_audit_log_does_not_name_a_private_thread() {
    let s = setup().await;
    let (thread, _) = s.private().await;
    let (status, _) = s
        .call(&s.owner, Patch, format!("/channels/{thread}"), Some(json!({ "name": "surprise party" })))
        .await;
    assert_eq!(status, Status::Ok);
    let (status, _) = s.call(&s.owner, Delete, format!("/channels/{thread}"), None).await;
    assert_eq!(status, Status::NoContent);
    for _ in 0..40 {
        let entries = s
            .harness
            .db
            .get_server_audit_logs(&s.server.id, AuditLogQuery { user: None, target: None, r#type: None, before: None, after: None, limit: 50 })
            .await
            .unwrap();
        let gone = entries.iter().any(|entry| {
            matches!(&entry.action, AuditLogEntryAction::ChannelDelete { channel, name } if channel == &thread && name.is_empty())
        });
        assert!(!format!("{entries:?}").contains("surprise"));
        if gone {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("the deletion was not written down");
}

fn state_of(channel: &Channel) -> ThreadInformation {
    match channel {
        Channel::TextChannel { thread: Some(thread), .. } => thread.clone(),
        _ => panic!("not a thread"),
    }
}

/// The archiver, until nothing is due
async fn archive(s: &Setup, now: i64) -> usize {
    let mut total = 0;
    loop {
        let (done, more) = threads::archive_quiet_threads(&s.harness.db, now).await.unwrap();
        total += done;
        if !more {
            return total;
        }
    }
}

#[rocket::async_test]
async fn quiet_threads_archive_themselves_and_a_message_reopens_them() {
    const MINUTE: i64 = 60_000;
    let s = setup().await;
    let db = &s.harness.db;
    let edit = format!("/channels/{}", s.general);
    let (status, _) = s
        .call(&s.owner, Patch, edit.clone(), Some(json!({ "default_auto_archive_minutes": 7 })))
        .await;
    assert_eq!(status, Status::BadRequest);
    let (status, channel) = s
        .call(&s.owner, Patch, edit, Some(json!({ "default_auto_archive_minutes": 1440 })))
        .await;
    assert_eq!(status, Status::Ok);
    assert_eq!(channel["default_auto_archive_minutes"], 1440);

    let path = format!("/channels/{}/threads", s.general);
    let mut ids = vec![];
    for body in [json!({ "name": "day" }), json!({ "name": "hour", "auto_archive_minutes": 60 })] {
        let (status, thread) = s.call(&s.member.0, Post, path.clone(), Some(body)).await;
        assert_eq!(status, Status::Ok, "{thread}");
        assert!(thread["thread"].get("archive_at").is_none(), "{thread}");
        ids.push(thread["_id"].as_str().unwrap().to_string());
    }
    let start = revolt_database::now_ms();
    assert_eq!(archive(&s, start + 59 * MINUTE).await, 0);
    // twice: the second finds nothing left to do
    assert_eq!(archive(&s, start + 61 * MINUTE).await, 1);
    assert_eq!(archive(&s, start + 61 * MINUTE).await, 0);
    assert!(state_of(&s.stored(&ids[1]).await).archived);
    assert!(!state_of(&s.stored(&ids[0]).await).archived);

    // a message reopens it and the clock starts again
    let (status, _) = s.send(&s.member.0, &ids[1], "still here").await;
    assert_eq!(status, Status::Ok);
    let open = state_of(&s.stored(&ids[1]).await);
    assert!(!open.archived);
    assert_eq!(open.message_count, 1);
    assert!(open.archive_at.is_some_and(|at| at >= start + 60 * MINUTE));

    // a message between finding a thread and archiving it keeps it open
    let due = db.fetch_threads_to_archive(start + 61 * MINUTE, 10).await.unwrap();
    assert_eq!(due.len(), 1);
    db.count_thread_message(&ids[1], start + 500 * MINUTE).await.unwrap();
    assert!(db.archive_quiet_thread(&ids[1], start + 61 * MINUTE).await.unwrap().is_none());

    // archived by hand: nothing is waiting any more
    let (status, _) = s
        .call(&s.member.0, Patch, format!("/channels/{}/thread", ids[1]), Some(json!({ "archived": true })))
        .await;
    assert_eq!(status, Status::Ok);
    assert_eq!(state_of(&s.stored(&ids[1]).await).archive_at, None);
}

#[rocket::async_test]
async fn a_thread_from_before_waits_for_its_next_message() {
    let s = setup().await;
    let db = &s.harness.db;
    let (_, thread) = s
        .call(&s.member.0, Post, format!("/channels/{}/threads", s.general), Some(json!({ "name": "old" })))
        .await;
    let id = thread["_id"].as_str().unwrap();
    let old = ThreadInformation { archive_at: None, ..state_of(&s.stored(id).await) };
    db.update_channel(id, &PartialChannel { thread: Some(old), ..Default::default() }, vec![])
        .await
        .unwrap();
    let far = revolt_database::now_ms() + 400 * 86_400_000;
    assert_eq!(archive(&s, far).await, 0);
    s.send(&s.member.0, id, "hello again").await;
    assert_eq!(archive(&s, far).await, 1);
}
