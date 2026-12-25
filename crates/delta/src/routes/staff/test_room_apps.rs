//! Activities of bots: review, stop and lift, by the platform's team.
use super::*;
use super::super::{room_apps::{may_look, CHECKS}, routes, StaffContext};
use revolt_database::{voice::reviewing, OfficialAccount, PartialBot, StaffPermission};
use revolt_models::v0::{RoomApp, RoomAppMapping, RoomAppPlace, RoomAppPlatform, RoomAppProof, RoomAppState, RoomAppVerifiedHost};
use rocket::http::Method::{Get, Post};

fn sent_in() -> RoomApp {
    RoomApp {
        state: RoomAppState::Review,
        developer: "Bird Games".into(),
        description: "Draw together".into(),
        max_people: 8,
        mappings: vec![RoomAppMapping { prefix: "/".into(), target: "https://draw.birds.org".into() }],
        platforms: vec![RoomAppPlatform::Desktop],
        places: vec![RoomAppPlace::Voice],
        verified_hosts: vec![RoomAppVerifiedHost { host: "draw.birds.org".into(), method: RoomAppProof::Dns, at: 1 }],
        submitted_at: Some(1),
        revision: 3,
        ..Default::default()
    }
}

#[rocket::async_test]
async fn an_activity_is_published_by_somebody_else_only() {
    let h = TestHarness::new().await;
    let (_, owner_session, owner) = h.new_user().await;
    let (bot, _) = h.new_bot(&owner).await;
    assert!(h.db.save_room_app(&bot.id, None, Some(&sent_in())).await.unwrap());
    let support = member(&h, vec![StaffRole::Support]).await;
    let ts = member(&h, vec![StaffRole::TrustSafety]).await;
    let (st, tt) = (sign_in(&h, &support, 0).await, sign_in(&h, &ts, 0).await);
    let one = format!("/staff/room-apps/{}", bot.id);

    // the queue
    let (status, queue) = get(&h, &support, &st, "/staff/room-apps").await;
    assert_eq!(status, Status::Ok, "{queue}");
    let row = queue.as_array().unwrap().iter().find(|e| e["bot_id"] == bot.id.as_str()).unwrap();
    assert_eq!((&row["activity"]["revision"], &row["owner_id"]), (&json!(3), &json!(owner.id)));
    let (_, live) = get(&h, &support, &st, "/staff/room-apps?state=published").await;
    assert!(!live.to_string().contains(&bot.id));
    let (_, stranger) = {
        let (_, session, user) = h.new_user().await;
        get(&h, &Member { user, session }, "made-up", "/staff/room-apps").await
    };
    assert!(!stranger.to_string().contains(&bot.id));

    // opened by a reviewer first: this revision, and it is written down
    let up = format!("{one}/take-up");
    assert_eq!(send(&h, &support, &st, Post, &up, json!({ "revision": 3 })).await.0, Status::Forbidden);
    assert_ne!(send(&h, &ts, &tt, Post, &up, json!({ "revision": 2 })).await.0, Status::Ok);
    assert!(reviewing(&ts.user.id).await.unwrap().is_empty());
    assert_eq!(send(&h, &ts, &tt, Post, &up, json!({ "revision": 3 })).await.0, Status::Ok);
    assert_eq!(reviewing(&ts.user.id).await.unwrap().get(&bot.id), Some(&3));

    // who may not, and what may not
    assert_eq!(send(&h, &support, &st, Post, &one, json!({ "approve": true, "checks": CHECKS, "revision": 3 })).await.0, Status::Forbidden);
    assert_eq!(send(&h, &support, &st, Post, &format!("{one}/stop"), json!({ "reason": "no reason" })).await.0, Status::Forbidden);
    assert_eq!(send(&h, &ts, &tt, Post, &one, json!({ "approve": false, "revision": 3 })).await.0, Status::BadRequest, "without a note");
    let (status, _) = send(&h, &ts, &tt, Post, &one, json!({ "approve": true, "checks": CHECKS, "revision": 2 })).await;
    assert_ne!(status, Status::Ok, "it was changed after the reviewer looked");

    // back, then published
    let (status, body) = send(&h, &ts, &tt, Post, &one, json!({ "approve": false, "revision": 3, "note": "There is *no* sound", "checks": ["age"] })).await;
    assert_eq!(status, Status::Ok, "{body}");
    assert_eq!((&body["activity"]["state"], &body["activity"]["note"]), (&json!("testing"), &json!("There is *no* sound")));
    // the owner reads the words as they are, and not whose they are
    let told = told(&h, &owner.id).await;
    assert!(told.contains("There is \\*no\\* sound"), "{told}");
    let seen = as_user(&h, &owner_session, Get, &format!("/bots/{}/room_app", bot.id), Value::Null).await.1.to_string();
    assert!(seen.contains("There is *no* sound"), "{seen}");
    for who in [&ts.user.id, &ts.user.username] {
        assert!(!told.contains(who.as_str()) && !seen.contains(who.as_str()), "{who}");
    }
    let (status, _) = send(&h, &ts, &tt, Post, &one, json!({ "approve": true, "checks": CHECKS, "revision": 4 })).await;
    assert_ne!(status, Status::Ok, "it was not sent in again");
    assert!(h.db.save_room_app(&bot.id, Some(4), Some(&RoomApp { revision: 5, ..sent_in() })).await.unwrap());
    // its rules and a contact are looked at again
    let (status, body) = send(&h, &ts, &tt, Post, &one, json!({ "approve": true, "checks": CHECKS, "revision": 5 })).await;
    assert_eq!((status, &body["error"]), (Status::BadRequest, &json!("terms_of_service_url")), "{body}");
    let link = |field: &str| Some(format!("https://birds.org/{field}"));
    let links = PartialBot { terms_of_service_url: link("terms"), privacy_policy_url: link("privacy"), support_url: link("help"), ..Default::default() };
    h.db.update_bot(&bot.id, &links, vec![]).await.unwrap();
    let (status, body) = send(&h, &ts, &tt, Post, &one, json!({ "approve": true, "checks": CHECKS, "revision": 5 })).await;
    assert_eq!((status, &body["activity"]["state"]), (Status::Ok, &json!("published")), "{body}");

    // stopped, and only the team lifts it
    assert_eq!(send(&h, &ts, &tt, Post, &format!("{one}/resume"), json!({ "reason": "nothing to lift" })).await.0, Status::BadRequest);
    let (status, body) = send(&h, &ts, &tt, Post, &format!("{one}/stop"), json!({ "reason": "Asks for passwords" })).await;
    assert_eq!((status, &body["activity"]["stopped"], &body["activity"]["state"]), (Status::Ok, &json!(true), &json!("paused")), "{body}");
    let (status, body) = send(&h, &ts, &tt, Post, &format!("{one}/resume"), json!({ "reason": "It was a mistake" })).await;
    assert_eq!((status, &body["activity"]["state"]), (Status::Ok, &json!("published")), "{body}");

    let actions = audit_actions(&h).await;
    for expected in ["staff.room_app.take_up", "staff.room_app.review", "staff.room_app.stop", "staff.room_app.resume"] {
        assert!(actions.iter().any(|(a, o)| a == expected && o == "Success"), "{expected}");
    }
}

#[rocket::async_test]
async fn nobody_publishes_their_own() {
    let h = TestHarness::new().await;
    let ts = member(&h, vec![StaffRole::TrustSafety]).await;
    let (bot, _) = h.new_bot(&ts.user).await;
    assert!(h.db.save_room_app(&bot.id, None, Some(&sent_in())).await.unwrap());
    let token = sign_in(&h, &ts, 0).await;
    let one = format!("/staff/room-apps/{}", bot.id);
    assert_eq!(send(&h, &ts, &token, Post, &one, json!({ "approve": true, "checks": CHECKS, "revision": 3 })).await.0, Status::Forbidden);
    assert_eq!(send(&h, &ts, &token, Post, &format!("{one}/take-up"), json!({ "revision": 3 })).await.0, Status::Forbidden);
    // stopping one's own is no favour, lifting it would be
    assert_eq!(send(&h, &ts, &token, Post, &format!("{one}/stop"), json!({ "reason": "Broken for now" })).await.0, Status::Ok);
    assert_eq!(send(&h, &ts, &token, Post, &format!("{one}/resume"), json!({ "reason": "Works again" })).await.0, Status::Forbidden);
}

async fn told(h: &TestHarness, user: &str) -> String {
    let channel = h.db.find_direct_message_channel(OfficialAccount::Zrzur.id(), user).await.expect("a message");
    let query = revolt_database::MessageQuery {
        limit: Some(10),
        filter: revolt_database::MessageFilter { channel: Some(channel.id().to_string()), ..Default::default() },
        time_period: revolt_database::MessageTimePeriod::Absolute { before: None, after: None, sort: None },
    };
    h.db.fetch_messages(query).await.unwrap().into_iter().filter_map(|m| m.content).collect()
}

/// An activity that waits, with its addresses, of somebody else
async fn waiting(h: &TestHarness) -> String {
    let (_, _, owner) = h.new_user().await;
    let (bot, _) = h.new_bot(&owner).await;
    assert!(h.db.save_room_app(&bot.id, None, Some(&sent_in())).await.unwrap());
    let link = || Some("https://birds.org/page".to_string());
    let links = PartialBot { terms_of_service_url: link(), privacy_policy_url: link(), support_url: link(), ..Default::default() };
    h.db.update_bot(&bot.id, &links, vec![]).await.unwrap();
    bot.id
}

#[rocket::async_test]
async fn publishing_takes_every_point() {
    let h = TestHarness::new().await;
    let ts = member(&h, vec![StaffRole::BotReviewer]).await;
    let token = sign_in(&h, &ts, 0).await;
    let id = waiting(&h).await;
    let one = format!("/staff/room-apps/{id}");
    let mut lists: Vec<Value> = (0..CHECKS.len()).map(|i| CHECKS.iter().enumerate().filter(|(j, _)| *j != i).map(|(_, c)| *c).collect()).collect();
    lists.push(json!([]));
    lists.push(json!(["sign_in", "sign_in", "sign_in", "sign_in", "sign_in"]));
    lists.push(CHECKS.iter().copied().chain(["looks_nice"]).collect());
    for checks in lists {
        let (status, body) = send(&h, &ts, &token, Post, &one, json!({ "approve": true, "revision": 3, "checks": checks })).await;
        assert_eq!((status, &body["fields"][0]["field"]), (Status::BadRequest, &json!("checks")), "{checks} {body}");
    }
    let (status, _) = send(&h, &ts, &token, Post, &one, json!({ "approve": true, "revision": 3 })).await;
    assert_eq!(status, Status::BadRequest, "without a list");
    let (status, _) = send(&h, &ts, &token, Post, &one, json!({ "approve": false, "revision": 3, "note": "Not yet", "checks": ["looks_nice"] })).await;
    assert_eq!(status, Status::BadRequest, "a point nobody knows");
    let (_, body) = get(&h, &ts, &token, &one).await;
    assert_eq!((&body["activity"]["state"], &body["activity"]["revision"]), (&json!("review"), &json!(3)));
    assert!(!audit_actions(&h).await.iter().any(|(a, _)| a == "staff.room_app.review"));

    let (status, body) = send(&h, &ts, &token, Post, &one, json!({ "approve": true, "revision": 3, "checks": CHECKS })).await;
    assert_eq!((status, &body["activity"]["state"]), (Status::Ok, &json!("published")), "{body}");
    let log = audit_entries(&h).await;
    let row = log.iter().find(|e| e.action == "staff.room_app.review" && e.target_id.as_deref() == Some(id.as_str())).unwrap();
    assert_eq!(row.summary.as_deref(), Some("approve revision=3 checks=sign_in,description,age,links,permissions"));
}

/// Reviewing bots is enough to look at them, without a view of all servers,
/// and gives nothing else
#[rocket::async_test]
async fn a_reviewer_of_bots_reaches_these_only() {
    let h = TestHarness::new().await;
    let reviewer = member(&h, vec![StaffRole::BotReviewer]).await;
    let token = sign_in(&h, &reviewer, 0).await;
    let id = waiting(&h).await;
    let one = format!("/staff/room-apps/{id}");
    let (status, body) = get(&h, &reviewer, &token, &one).await;
    assert_eq!((status, &body["bot_id"], &body["terms_of_service_url"]), (Status::Ok, &json!(id), &json!("https://birds.org/page")), "{body}");
    assert_eq!(get(&h, &reviewer, &token, "/staff/room-apps/01JAAAAAAAAAAAAAAAAAAAAAAA").await.0, Status::NotFound);

    // with that permission alone, or with the one for servers, or neither
    let mut staff = StaffContext {
        session: h.db.fetch_staff_sessions_for_user(&reviewer.user.id, staff_now()).await.unwrap().remove(0),
        grant: h.db.fetch_staff_grant(&reviewer.user.id).await.unwrap().unwrap(),
        permissions: Default::default(),
        user: reviewer.user.clone(),
        now: staff_now(),
        path: "/staff/room-apps".into(),
    };
    for (held, may) in [
        (vec![StaffPermission::ReviewsBots], true),
        (vec![StaffPermission::ServersRead], true),
        (vec![StaffPermission::ReviewsBots, StaffPermission::ServersRead], true),
        (vec![StaffPermission::UsersRead, StaffPermission::ReviewsDesigns], false),
        (vec![], false),
    ] {
        staff.permissions = held.iter().copied().collect();
        assert_eq!(may_look(&h.db, &staff).await.is_ok(), may, "{held:?}");
    }

    // every route of the console, asked by this reviewer
    let any = json!({
        "reason": "no reason", "note": "no reason", "approve": false, "checks": [], "revision": 3, "roles": [], "version": 1, "q": "x",
        "action": "x", "public_reason": "no reason", "category": "Spam", "status": "x", "body": "no reason", "title": "x", "user_id": id, "word": "x",
        "totp_code": "000000", "id": id, "name": "x", "text": "x", "rank": "x", "give": true, "user": id, "server_id": id, "bot_id": id,
    });
    let mut open = Vec::new();
    for route in routes() {
        let path = route.uri.path();
        // the desk is for its bot; these are about one's own session
        if path.starts_with("/desk") || ["/session", "/session/step-up", "/me", "/access"].contains(&path) {
            continue;
        }
        let asked: String = path.split('/').skip(1).map(|part| format!("/{}", if part.starts_with('<') { id.as_str() } else { part })).collect();
        let (status, _) = if route.method == Get {
            get(&h, &reviewer, &token, &format!("/staff{asked}")).await
        } else {
            send(&h, &reviewer, &token, route.method, &format!("/staff{asked}"), any.clone()).await
        };
        // 422: the body was not read, so nobody was asked for a permission yet
        if ![403, 422].contains(&status.code) {
            open.push(format!("{} {path}", route.method));
        }
    }
    // what this rank could do before there were activities, and activities
    let known = [
        "GET /stats", "GET /waiting", "GET /users", "GET /users/<id>", "GET /users/<id>/overview", "GET /users/<id>/servers", "GET /users/<id>/bots",
        "GET /users/<id>/badges", "GET /users/<id>/change-requests", "GET /servers", "GET /servers/<id>", "GET /servers/<id>/invites",
        "GET /servers/<id>/census", "GET /servers/<id>/bans", "GET /servers/<id>/emojis", "GET /servers/<id>/webhooks", "GET /servers/<id>/audit",
        "GET /servers/<id>/members", "GET /servers/<id>/roles", "GET /discover/requests", "GET /discover/listed", "GET /discover/requests/<kind>/<id>",
        "GET /badges/catalogue", "GET /badges/requests", "GET /badges/community", "GET /bots", "GET /bots/<id>", "GET /bot-verifications", "GET /plugins",
        "GET /plugins/<id>", "GET /designs", "GET /creators", "GET /creators/<id>/history", "GET /teams", "GET /teams/<id>",
        // these look for the thing before they ask who it is
        "POST /badges/requests/<id>/refuse", "POST /notices/<id>/withdraw",
        "POST /bot-verifications/<id>",
        "GET /room-apps", "GET /room-apps/<id>", "POST /room-apps/<id>", "POST /room-apps/<id>/take-up",
    ];
    open.retain(|name| !known.contains(&name.as_str()));
    assert!(open.is_empty(), "a reviewer of bots reaches more than before: {open:?}");
}
