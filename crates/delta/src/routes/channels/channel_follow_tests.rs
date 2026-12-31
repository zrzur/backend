//! Following announcement channels: who may, what is copied, and that nothing
//! leaves a channel that is not (or no longer) public.

use crate::{rocket, util::test::TestHarness};
use revolt_database::{
    now_ms, run_follow_job, Channel, Database, MemberCompositeKey, Message, Server, ServerBan, User,
};
use rocket::http::{
    ContentType, Header,
    Method::{Delete, Get, Patch, Post, Put},
    Status,
};
use serde_json::{json, Value};

struct Setup {
    harness: TestHarness,
    /// Owner of the origin server, a stranger to the other one
    publisher: (String, User),
    /// Owner of the other server, a member of the origin server
    follower: (String, User),
    origin_server: Server,
    origin: String,
    server: Server,
    channel: String,
}

/// Work everything off, also what waits a moment first
async fn drain(db: &Database) {
    for _ in 0..200 {
        if !run_follow_job(db, now_ms() + 60 * 60 * 1000).await.unwrap() {
            return;
        }
    }
    panic!("the jobs never end");
}

async fn setup() -> Setup {
    let harness = TestHarness::new().await;
    let (_, session, publisher) = harness.new_user().await;
    let publisher = (session.token, publisher);
    let (_, session, follower) = harness.new_user().await;
    let follower = (session.token, follower);
    let (origin_server, _) = harness.new_server(&publisher.1).await;
    let (server, _) = harness.new_server(&follower.1).await;
    revolt_database::Member::create(&harness.db, &origin_server, &follower.1, None)
        .await
        .unwrap();
    let mut s = Setup {
        harness,
        publisher,
        follower,
        origin_server,
        origin: String::new(),
        server,
        channel: String::new(),
    };
    s.origin = s.new_channel(&s.publisher.0, &s.origin_server.id).await;
    s.channel = s.new_channel(&s.follower.0, &s.server.id).await;
    let (status, body) = s
        .call(
            &s.publisher.0,
            Patch,
            format!("/channels/{}", s.origin),
            Some(json!({ "announcement": true })),
        )
        .await;
    assert_eq!(status, Status::Ok, "{body}");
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

    async fn new_channel(&self, token: &str, server: &str) -> String {
        let (status, channel) = self
            .call(
                token,
                Post,
                format!("/servers/{server}/channels"),
                Some(json!({ "type": "Text", "name": "news" })),
            )
            .await;
        assert_eq!(status, Status::Ok, "{channel}");
        channel["_id"].as_str().unwrap().to_string()
    }

    async fn follow(&self, token: &str, origin: &str, channel: &str) -> (Status, Value) {
        self.call(
            token,
            Post,
            format!("/channels/{origin}/followers"),
            Some(json!({ "channel": channel })),
        )
        .await
    }

    async fn followed(&self) -> Value {
        let (status, follow) = self.follow(&self.follower.0, &self.origin, &self.channel).await;
        assert_eq!(status, Status::Ok, "{follow}");
        follow
    }

    async fn send(&self, body: Value) -> String {
        let (status, message) = self
            .call(
                &self.publisher.0,
                Post,
                format!("/channels/{}/messages", self.origin),
                Some(body),
            )
            .await;
        assert_eq!(status, Status::Ok, "{message}");
        message["_id"].as_str().unwrap().to_string()
    }

    async fn publish(&self, token: &str, message: &str) -> Status {
        self.call(
            token,
            Post,
            format!("/channels/{}/messages/{message}/publish", self.origin),
            None,
        )
        .await
        .0
    }

    /// Edit a message and let the change reach the copies
    async fn edit(&self, message: &str, text: &str) {
        let path = format!("/channels/{}/messages/{message}", self.origin);
        let (status, body) = self
            .call(&self.publisher.0, Patch, path, Some(json!({ "content": text })))
            .await;
        assert_eq!(status, Status::Ok, "{body}");
        drain(&self.harness.db).await;
    }

    async fn copies(&self, message: &str) -> Vec<Message> {
        self.harness.db.fetch_followed_copies(message, None, 100).await.unwrap()
    }

    async fn followers(&self) -> u64 {
        self.harness.db.count_channel_followers(&self.origin).await.unwrap()
    }
}

#[rocket::async_test]
async fn published_messages_are_copied_edited_and_deleted() {
    let s = setup().await;
    let follow = s.followed().await;
    assert_eq!(follow["origin_server_name"], json!(s.origin_server.name));

    let quiet = s.send(json!({ "content": "not for outside" })).await;
    let id = s
        .send(json!({ "content": format!("hello @everyone <@{}>", s.follower.1.id) }))
        .await;
    drain(&s.harness.db).await;
    assert!(s.copies(&id).await.is_empty(), "only publishing copies");

    // the other server's owner is a plain member here
    assert_eq!(s.publish(&s.follower.0, &id).await, Status::Forbidden);
    assert_eq!(s.publish(&s.publisher.0, &id).await, Status::NoContent);
    // twice changes nothing
    assert_eq!(s.publish(&s.publisher.0, &id).await, Status::NoContent);
    drain(&s.harness.db).await;

    let copies = s.copies(&id).await;
    assert_eq!(copies.len(), 1);
    let copy = &copies[0];
    assert_eq!(copy.channel, s.channel);
    assert_eq!(copy.author, follow["_id"].as_str().unwrap());
    assert_eq!(copy.webhook.as_ref().unwrap().name, s.origin_server.name);
    let link = copy.forwarded.as_ref().unwrap();
    assert_eq!(link.message, id);
    assert_eq!(link.channel.as_deref(), Some(s.origin.as_str()));
    assert_eq!(link.server.as_deref(), Some(s.origin_server.id.as_str()));
    // nobody is mentioned from outside
    assert!(copy.mentions.is_none() && copy.role_mentions.is_none());
    assert_eq!(copy.flags.unwrap_or_default(), 0);
    assert!(s.copies(&quiet).await.is_empty());
    // it is an ordinary message there, and what it came from is not told twice
    let (status, shown) = s
        .call(&s.follower.0, Get, format!("/channels/{}/messages/{}", s.channel, copy.id), None)
        .await;
    assert_eq!(status, Status::Ok);
    assert!(shown.get("followed_from").is_none());
    // a copy is not published on
    let mut again = copy.clone();
    assert!(!again.can_be_published());
    again.followed_from = None;
    assert!(!again.can_be_published());

    let (status, _) = s
        .call(
            &s.publisher.0,
            Patch,
            format!("/channels/{}/messages/{id}", s.origin),
            Some(json!({ "content": "hello again" })),
        )
        .await;
    assert_eq!(status, Status::Ok);
    drain(&s.harness.db).await;
    let edited = s.copies(&id).await;
    assert_eq!(edited[0].content.as_deref(), Some("hello again"));
    assert!(edited[0].edited.is_some());

    let (status, _) = s
        .call(&s.publisher.0, Delete, format!("/channels/{}/messages/{id}", s.origin), None)
        .await;
    assert_eq!(status, Status::NoContent);
    drain(&s.harness.db).await;
    assert!(s.copies(&id).await.is_empty());
}

#[rocket::async_test]
async fn many_followers_each_get_one_copy() {
    let s = setup().await;
    let Channel::TextChannel { .. } = s.harness.db.fetch_channel(&s.channel).await.unwrap() else {
        unreachable!()
    };
    for _ in 0..119 {
        let channel = s.harness.new_channel(&s.server).await;
        let follow = revolt_database::ChannelFollow {
            id: ulid::Ulid::new().to_string(),
            origin: s.origin.clone(),
            origin_server: s.origin_server.id.clone(),
            channel: channel.id().to_string(),
            server: s.server.id.clone(),
            creator_id: s.follower.1.id.clone(),
        };
        assert!(s.harness.db.insert_channel_follow(&follow).await.unwrap());
        assert!(!s.harness.db.insert_channel_follow(&follow).await.unwrap());
    }
    s.followed().await;
    let id = s.send(json!({ "content": "to all" })).await;
    assert_eq!(s.publish(&s.publisher.0, &id).await, Status::NoContent);

    // a worker takes it and dies: nothing for the others until its time is up
    let now = now_ms() + 10;
    let taken = s.harness.db.claim_follow_job(now, now + 1000, "dead").await.unwrap();
    assert!(taken.is_some());
    assert!(!run_follow_job(&s.harness.db, now).await.unwrap());
    // one batch, then the same job from the start again
    assert!(run_follow_job(&s.harness.db, now + 1000).await.unwrap());
    let partly = s.copies(&id).await.len();
    assert_eq!(partly, 50);
    let mut job = taken.unwrap();
    job.due_at = 0;
    job.token = None;
    s.harness.db.queue_follow_job(&job).await.unwrap();
    drain(&s.harness.db).await;

    let copies = s.harness.db.fetch_followed_copies(&id, None, 1000).await.unwrap();
    let channels: std::collections::HashSet<_> = copies.iter().map(|c| &c.channel).collect();
    assert_eq!((copies.len(), channels.len()), (120, 120));

    s.harness.db.fetch_message(&id).await.unwrap().delete(&s.harness.db).await.unwrap();
    drain(&s.harness.db).await;
    assert!(s.copies(&id).await.is_empty());
}

#[rocket::async_test]
async fn who_may_follow_what() {
    let s = setup().await;
    let db = &s.harness.db;
    // needs Manage Webhooks where the copies arrive, and to see the origin
    let (status, _) = s.follow(&s.publisher.0, &s.origin, &s.channel).await;
    assert_eq!(status, Status::Forbidden);
    let (_, session, stranger) = s.harness.new_user().await;
    let (own, _) = s.harness.new_server(&stranger).await;
    let place = s.new_channel(&session.token, &own.id).await;
    let (status, body) = s.follow(&session.token, &s.origin, &place).await;
    assert_eq!(status, Status::Forbidden, "{body}");
    assert!(!body.to_string().contains(&s.origin_server.name));

    // not an announcement channel; not inside one server; not a missing one
    let plain = s.new_channel(&s.publisher.0, &s.origin_server.id).await;
    assert_eq!(s.follow(&s.follower.0, &plain, &s.channel).await.0, Status::BadRequest);
    let second = s.new_channel(&s.follower.0, &s.server.id).await;
    s.call(&s.follower.0, Patch, format!("/channels/{second}"), Some(json!({ "announcement": true })))
        .await;
    assert_eq!(s.follow(&s.follower.0, &second, &s.channel).await.0, Status::BadRequest);

    // mature announcements only into a mature channel
    s.call(&s.publisher.0, Patch, format!("/channels/{}", s.origin), Some(json!({ "nsfw": true })))
        .await;
    assert!(db.fetch_channel(&s.origin).await.unwrap().is_nsfw());
    assert_ne!(s.follow(&s.follower.0, &s.origin, &s.channel).await.0, Status::Ok);
    s.call(&s.publisher.0, Patch, format!("/channels/{}", s.origin), Some(json!({ "nsfw": false })))
        .await;

    // twice is once
    let first = s.followed().await;
    assert_eq!(first["_id"], s.followed().await["_id"]);
    assert_eq!(s.followers().await, 1);

    // the list and unfollowing belong to the receiving side
    let list = format!("/channels/{}/follows", s.channel);
    assert_eq!(s.call(&s.publisher.0, Get, list.clone(), None).await.0, Status::Forbidden);
    let (_, shown) = s.call(&s.follower.0, Get, list.clone(), None).await;
    assert_eq!(shown.as_array().unwrap().len(), 1);
    let count = format!("/channels/{}/followers", s.origin);
    assert_eq!(s.call(&s.follower.0, Get, count.clone(), None).await.0, Status::Forbidden);
    assert_eq!(s.call(&s.publisher.0, Get, count, None).await.1["count"], json!(1));
    let one = format!("{list}/{}", first["_id"].as_str().unwrap());
    assert_eq!(s.call(&s.publisher.0, Delete, one.clone(), None).await.0, Status::Forbidden);
    assert_eq!(s.call(&s.follower.0, Delete, one.clone(), None).await.0, Status::NoContent);
    assert_eq!(s.call(&s.follower.0, Delete, one, None).await.0, Status::NotFound);
    assert_eq!(s.followers().await, 0);
}

#[rocket::async_test]
async fn a_channel_made_private_tells_nothing_more() {
    let s = setup().await;
    s.followed().await;
    let id = s.send(json!({ "content": "public" })).await;
    assert_eq!(s.publish(&s.publisher.0, &id).await, Status::NoContent);
    drain(&s.harness.db).await;
    assert_eq!(s.copies(&id).await.len(), 1);
    let waiting = s.send(json!({ "content": "published, not yet copied" })).await;
    assert_eq!(s.publish(&s.publisher.0, &waiting).await, Status::NoContent);

    let (status, body) = s
        .call(
            &s.publisher.0,
            Put,
            format!("/channels/{}/permissions/default", s.origin),
            Some(json!({ "permissions": { "allow": 0, "deny": 1048576 } })),
        )
        .await;
    assert_eq!(status, Status::Ok, "{body}");
    let (_, shown) = s
        .call(&s.follower.0, Get, format!("/channels/{}/follows", s.channel), None)
        .await;
    assert_eq!(shown, json!([]), "its name is not shown any more");
    s.call(
        &s.publisher.0,
        Patch,
        format!("/channels/{}/messages/{id}", s.origin),
        Some(json!({ "content": "secret now" })),
    )
    .await;
    drain(&s.harness.db).await;
    assert!(s.copies(&waiting).await.is_empty());
    assert_eq!(s.copies(&id).await[0].content.as_deref(), Some("public"));
    assert_eq!(s.followers().await, 0);
    let next = s.send(json!({ "content": "inside" })).await;
    assert_eq!(s.publish(&s.publisher.0, &next).await, Status::BadRequest);

    // a deletion still reaches the copy
    s.call(&s.publisher.0, Delete, format!("/channels/{}/messages/{id}", s.origin), None).await;
    drain(&s.harness.db).await;
    assert!(s.copies(&id).await.is_empty());
}

#[rocket::async_test]
async fn follows_end_with_what_they_hang_on() {
    let s = setup().await;
    let edit = |on: bool| Some(json!({ "announcement": on }));
    let path = format!("/channels/{}", s.origin);

    s.followed().await;
    s.call(&s.publisher.0, Patch, path.clone(), edit(false)).await;
    assert_eq!(s.followers().await, 0);
    s.call(&s.publisher.0, Patch, path.clone(), edit(true)).await;

    // banned from the origin server: what they set up goes
    s.followed().await;
    let (status, body) = s
        .call(
            &s.publisher.0,
            Put,
            format!("/servers/{}/bans/{}", s.origin_server.id, s.follower.1.id),
            Some(json!({})),
        )
        .await;
    assert_eq!(status, Status::Ok, "{body}");
    assert_eq!(s.followers().await, 0);
    assert_eq!(s.follow(&s.follower.0, &s.origin, &s.channel).await.0, Status::Forbidden);

    let s = setup().await;
    s.followed().await;
    s.call(&s.follower.0, Delete, format!("/channels/{}", s.channel), None).await;
    assert_eq!(s.followers().await, 0);

    let s = setup().await;
    s.followed().await;
    s.call(&s.publisher.0, Delete, format!("/channels/{}", s.origin), None).await;
    assert!(s.harness.db.fetch_channel_follows(&s.channel).await.unwrap().is_empty());

    let s = setup().await;
    s.followed().await;
    // as the route does it once the owner has confirmed (a ticket)
    s.harness.db.delete_server(&s.origin_server.id).await.unwrap();
    assert!(s.harness.db.fetch_channel_follows(&s.channel).await.unwrap().is_empty());
}

#[rocket::async_test]
async fn publishing_is_paced_and_only_for_what_can_be_copied() {
    let s = setup().await;
    let empty = Message {
        id: ulid::Ulid::new().to_string(),
        channel: s.origin.clone(),
        author: s.publisher.1.id.clone(),
        ..Default::default()
    };
    s.harness.db.insert_message(&empty).await.unwrap();
    assert_eq!(s.publish(&s.publisher.0, &empty.id).await, Status::BadRequest);

    let max = revolt_config::config().await.features.channel_follows.publishes_per_hour;
    for n in 0..max {
        let id = Message {
            id: ulid::Ulid::new().to_string(),
            channel: s.origin.clone(),
            author: s.publisher.1.id.clone(),
            content: Some(format!("news {n}")),
            ..Default::default()
        };
        s.harness.db.insert_message(&id).await.unwrap();
        assert_eq!(s.publish(&s.publisher.0, &id.id).await, Status::NoContent);
    }
    let one_more = Message {
        id: ulid::Ulid::new().to_string(),
        channel: s.origin.clone(),
        author: s.publisher.1.id.clone(),
        content: Some("too much".to_string()),
        ..Default::default()
    };
    s.harness.db.insert_message(&one_more).await.unwrap();
    assert_eq!(s.publish(&s.publisher.0, &one_more.id).await, Status::TooManyRequests);
}

#[rocket::async_test]
async fn an_edit_never_brings_mature_words_where_they_may_not_be() {
    // the origin becomes mature after it was copied
    let s = setup().await;
    s.followed().await;
    let mature = |channel: &str, on: bool| (format!("/channels/{channel}"), Some(json!({ "nsfw": on })));
    let id = s.send(json!({ "content": "for everyone" })).await;
    assert_eq!(s.publish(&s.publisher.0, &id).await, Status::NoContent);
    drain(&s.harness.db).await;
    assert_eq!(s.copies(&id).await.len(), 1);
    let (path, body) = mature(&s.origin, true);
    assert_eq!(s.call(&s.publisher.0, Patch, path, body).await.0, Status::Ok);
    s.edit(&id, "for adults").await;
    assert!(s.copies(&id).await.is_empty(), "the copy goes");

    // the channel it arrives in stops being mature
    let (path, body) = mature(&s.channel, true);
    assert_eq!(s.call(&s.follower.0, Patch, path, body).await.0, Status::Ok);
    let id = s.send(json!({ "content": "for adults" })).await;
    assert_eq!(s.publish(&s.publisher.0, &id).await, Status::NoContent);
    drain(&s.harness.db).await;
    s.edit(&id, "still for adults").await;
    assert_eq!(s.copies(&id).await[0].content.as_deref(), Some("still for adults"));
    let (path, body) = mature(&s.channel, false);
    assert_eq!(s.call(&s.follower.0, Patch, path, body).await.0, Status::Ok);
    s.edit(&id, "more for adults").await;
    assert!(s.copies(&id).await.is_empty());
}

#[rocket::async_test]
async fn who_is_put_out_of_the_server_loses_their_follows() {
    // kicked
    let s = setup().await;
    s.followed().await;
    let member = format!("/servers/{}/members/{}", s.origin_server.id, s.follower.1.id);
    assert_eq!(s.call(&s.publisher.0, Delete, member, None).await.0, Status::NoContent);
    assert_eq!(s.followers().await, 0);

    // who leaves keeps them; a ban after that, whoever makes it, ends them
    let s = setup().await;
    s.followed().await;
    let server = format!("/servers/{}", s.origin_server.id);
    assert_eq!(s.call(&s.follower.0, Delete, server, None).await.0, Status::NoContent);
    assert_eq!(s.followers().await, 1);
    ServerBan::create(&s.harness.db, &s.origin_server, &s.follower.1.id, None).await.unwrap();
    assert_eq!(s.followers().await, 0);
}

#[rocket::async_test]
async fn a_suspended_account_loses_its_follows() {
    let s = setup().await;
    s.followed().await;
    s.follower.1.clone().suspend(&s.harness.db, Some(3)).await.unwrap();
    assert_eq!(s.followers().await, 0);
}

#[rocket::async_test]
async fn a_deleted_account_loses_its_follows() {
    let s = setup().await;
    s.followed().await;
    s.follower.1.clone().mark_deleted(&s.harness.db).await.unwrap();
    assert_eq!(s.followers().await, 0);
}

/// A follow that slipped by a ban: nothing goes there all the same
#[rocket::async_test]
async fn nothing_is_copied_for_somebody_banned() {
    for edit in [false, true] {
        let s = setup().await;
        s.followed().await;
        let id = s.send(json!({ "content": "before" })).await;
        if edit {
            assert_eq!(s.publish(&s.publisher.0, &id).await, Status::NoContent);
            drain(&s.harness.db).await;
        }
        let ban = ServerBan {
            id: MemberCompositeKey {
                server: s.origin_server.id.clone(),
                user: s.follower.1.id.clone(),
            },
            reason: None,
        };
        s.harness.db.insert_ban(&ban).await.unwrap();
        assert_eq!(s.followers().await, 1);
        if edit {
            s.edit(&id, "after").await;
            assert_eq!(s.copies(&id).await[0].content.as_deref(), Some("before"));
        } else {
            assert_eq!(s.publish(&s.publisher.0, &id).await, Status::NoContent);
            drain(&s.harness.db).await;
            assert!(s.copies(&id).await.is_empty());
        }
        assert_eq!(s.followers().await, 0);
    }
}
