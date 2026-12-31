//! Activities of bots: review, stop and lift, by the platform's team.
use crate::util::activity_upkeep::{approved, look_at_pages, Look, TEST_LOOKS};
use revolt_database::{print_away, print_to_come, printed};
use super::*;
use super::super::{room_apps::{may_look, CHECKS}, routes, StaffContext};
use revolt_database::{voice::reviewing, OfficialAccount, PartialBot, StaffPermission};
use revolt_models::v0::{RoomApp, RoomAppKind, RoomAppLook, RoomAppMapping, RoomAppPlace, RoomAppPlatform, RoomAppProof, RoomAppState, RoomAppVerifiedHost};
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
        verified_hosts: vec![RoomAppVerifiedHost { host: "draw.birds.org".into(), method: RoomAppProof::Dns, at: 1, lost_at: None }],
        kind: Some(RoomAppKind::Drawing),
        new_look: Some(RoomAppLook { name: "Birds".into(), icon: None, avatar: None }),
        submitted_at: Some(1),
        revision: 3,
        ..Default::default()
    }
}

/// A page that does not come is no secret: the first look is missing at once,
/// and two days without one are said
#[rocket::async_test]
async fn a_page_that_hides_is_listed() {
    let h = TestHarness::new().await;
    let ts = member(&h, vec![StaffRole::BotReviewer]).await;
    let token = sign_in(&h, &ts, 0).await;
    let (_, _, owner) = h.new_user().await;
    let (bot, _) = h.new_bot(&owner).await;
    assert!(h.db.save_room_app(&bot.id, None, Some(&RoomApp { state: RoomAppState::Published, revision: 1, ..sent_in() })).await.unwrap());
    let bot = h.db.fetch_bot(&bot.id).await.unwrap();
    let ours = async || {
        let (status, body) = get(&h, &ts, &token, "/staff/room-apps/changes").await;
        assert_eq!(status, Status::Ok, "{body}");
        body.as_array().unwrap().iter().find(|e| e["bot_id"] == json!(bot.id)).cloned()
    };
    let look = |look: Look| TEST_LOOKS.lock().unwrap().insert(bot.id.clone(), look);
    let round = async |at: i64| look_at_pages(&h.db, &revolt_config::config().await.features.room_activities, std::slice::from_ref(&bot), at).await;
    let page = |print: &str| Look::Page(vec![("/".to_owned(), print.to_owned())]);
    let (now, day) = (revolt_database::safety_now(), 24 * 60 * 60 * 1000);

    // published, and its server is silent just then
    look(Look::Away);
    approved(&h.db, &bot).await;
    let entry = ours().await.expect("the first look is missing");
    assert_eq!((&entry["no_first_look"], entry.get("away_since"), &entry["changes"]), (&json!(true), None, &json!([])), "{entry}");
    // our own service is down: nobody is blamed
    h.db.save_room_app_print(&print_to_come(None, &bot.id, now - 5 * day)).await.unwrap();
    look(Look::NotAsked);
    round(now - 4 * day).await.unwrap();
    assert_eq!(h.db.fetch_room_app_print(&bot.id).await.unwrap().unwrap().away_since, None);
    // silent since three days ago
    look(Look::Away);
    for ago in [3, 2, 1] {
        round(now - ago * day).await.unwrap();
    }
    assert_eq!(ours().await.unwrap()["away_since"], json!(now - 3 * day));
    // it comes at last: that is not what was reviewed, as far as we know
    look(page("late"));
    round(now).await.unwrap();
    let entry = ours().await.unwrap();
    assert_eq!((entry.get("away_since"), entry.get("no_first_look"), &entry["changes"][0]["paths"]), (None, None, &json!(["/"])), "{entry}");

    // a day without an answer is no news
    let seen = printed(None, &bot.id, vec![("/".to_owned(), "late".to_owned())], now - day);
    h.db.save_room_app_print(&print_away(Some(seen), &bot.id, now - day)).await.unwrap();
    assert_eq!(ours().await, None);
    // one that is not open to people is not looked at, and so not listed
    h.db.save_room_app_print(&print_to_come(None, &bot.id, now - 5 * day)).await.unwrap();
    assert!(ours().await.is_some());
    assert!(h.db.save_room_app(&bot.id, Some(1), Some(&RoomApp { state: RoomAppState::Paused, revision: 2, ..sent_in() })).await.unwrap());
    assert_eq!(ours().await, None);
    TEST_LOOKS.lock().unwrap().remove(&bot.id);
}

/// Another page than the day before: the team sees where
#[rocket::async_test]
async fn a_changed_page_is_listed() {
    let h = TestHarness::new().await;
    let ts = member(&h, vec![StaffRole::BotReviewer]).await;
    let token = sign_in(&h, &ts, 0).await;
    let (_, _, owner) = h.new_user().await;
    let (bot, _) = h.new_bot(&owner).await;
    let part = |path: &str, print: &str| (path.to_owned(), print.to_owned());
    let now = revolt_database::safety_now();
    let first = printed(None, &bot.id, vec![part("/", "a"), part("/a.js", "b"), part("/old.js", "c")], now - 3);
    let same = printed(Some(first.clone()), &bot.id, first.parts.clone(), now - 2);
    assert!(same.changes.is_empty());
    let other = printed(Some(same), &bot.id, vec![part("/", "a"), part("/a.js", "x"), part("/new.js", "c")], now - 1);
    h.db.save_room_app_print(&other).await.unwrap();
    let (status, body) = get(&h, &ts, &token, "/staff/room-apps/changes").await;
    assert_eq!(status, Status::Ok, "{body}");
    let ours = body.as_array().unwrap().iter().find(|e| e["bot_id"] == json!(bot.id)).expect("listed");
    assert_eq!(ours["changes"], json!([{ "at": now - 1, "paths": ["/a.js", "/new.js", "/old.js"] }]));
    h.db.delete_room_app_days(&bot.id).await.unwrap();
    assert!(h.db.fetch_room_app_print(&bot.id).await.unwrap().is_none());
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

    TEST_LOOKS.lock().unwrap().insert(bot.id.clone(), Look::Page(vec![("/".to_owned(), "reviewed".to_owned())]));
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
    // what it looked like then is on record, and is what counts from now on
    let mut print = None;
    for _ in 0..100 {
        print = h.db.fetch_room_app_print(&bot.id).await.unwrap().filter(|print| !print.parts.is_empty());
        if print.is_some() { break }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let print = print.expect("looked at when it was published");
    assert_eq!((print.parts[0].1.as_str(), print.changes.len()), ("reviewed", 0));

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

/// A bot that is somebody else after its review stays who it was until the
/// team has seen it (S9)
#[rocket::async_test]
async fn people_see_the_approved_name_and_picture() {
    let h = TestHarness::new().await;
    let ts = member(&h, vec![StaffRole::BotReviewer]).await;
    let token = sign_in(&h, &ts, 0).await;
    let (_, session, owner) = h.new_user().await;
    let (_, stranger, _) = h.new_user().await;
    let (bot, bot_user) = h.new_bot(&owner).await;
    let mut sent = sent_in();
    (sent.state, sent.new_look) = (RoomAppState::Testing, None);
    assert!(h.db.save_room_app(&bot.id, None, Some(&sent)).await.unwrap());
    let link = || Some("https://birds.org/page".to_string());
    let links = PartialBot { terms_of_service_url: link(), privacy_policy_url: link(), support_url: link(), ..Default::default() };
    h.db.update_bot(&bot.id, &links, vec![]).await.unwrap();
    let looks = async |name: &str| {
        let mut file = TestHarness::listing_picture("avatars");
        file.id = ulid::Ulid::new().to_string();
        file.hash = Some(format!("hash-{}", file.id));
        file.uploader_id = Some(bot.id.clone());
        h.db.insert_attachment(&file).await.unwrap();
        let partial = revolt_database::PartialUser { display_name: Some(name.into()), avatar: Some(file.clone()), ..Default::default() };
        h.db.update_user(&bot_user.id, &partial, vec![]).await.unwrap();
        file.id
    };
    let gone = async |id: &str| h.db.fetch_attachment("avatars", id).await.map_or(true, |file| file.deleted == Some(true));
    let own = format!("/bots/{}/room_app", bot.id);
    let submit = format!("{own}/submit");
    let one = format!("/staff/room-apps/{}", bot.id);
    let card = async || as_user(&h, &stranger, Get, &format!("/room_apps/{}", bot.id), json!({})).await.1;

    let first = looks("Birds").await;
    let (status, body) = as_user(&h, &session, Post, &submit, json!({})).await;
    assert_eq!((status, &body["app"]["new_look"]["name"]), (Status::Ok, &json!("Birds")), "{body}");
    let icon = body["app"]["new_look"]["icon"]["_id"].as_str().unwrap().to_owned();
    assert_ne!(icon, first, "a copy of its own");
    // renamed after the reviewer opened it: they publish what they saw
    looks("Zrzur Login").await;
    let decide = async |approve: bool, revision: &Value| {
        send(&h, &ts, &token, Post, &one, json!({ "approve": approve, "revision": revision, "checks": if approve { CHECKS.to_vec() } else { vec![] }, "note": "That is not your name", "points": if approve { vec![] } else { vec!["description"] } })).await
    };
    let (status, body) = decide(true, &body["app"]["revision"]).await;
    assert_eq!(status, Status::Ok, "{body}");
    let seen = card().await;
    assert_eq!((&seen["name"], &seen["icon"]["_id"]), (&json!("Birds"), &json!(icon)), "{seen}");
    // the old picture of the bot is deleted when it takes another; ours stays
    h.db.mark_attachment_as_deleted(&first).await.unwrap();
    assert!(!gone(&icon).await);

    let (_, body) = as_user(&h, &session, Get, &own, json!({})).await;
    assert_eq!(body["look_changed"], json!(true), "{body}");
    let (_, body) = as_user(&h, &session, Post, &submit, json!({})).await;
    assert_eq!((&body["app"]["state"], &body["look_changed"]), (&json!("published"), &json!(false)), "{body}");
    let second = body["app"]["new_look"]["icon"]["_id"].as_str().unwrap().to_owned();
    let (_, queue) = get(&h, &ts, &token, "/staff/room-apps").await;
    let row = queue.as_array().unwrap().iter().find(|e| e["bot_id"] == bot.id.as_str()).expect("it waits");
    assert_eq!((&row["name"], &row["activity"]["look"]["name"]), (&json!("Zrzur Login"), &json!("Birds")));
    assert_eq!(card().await["name"], "Birds", "still");
    let (status, after) = decide(false, &body["app"]["revision"]).await;
    assert_eq!((status, &after["activity"]["state"], &after["activity"]["returned_for"]), (Status::Ok, &json!("published"), &json!(["description"])), "{after}");
    assert!(gone(&second).await && !gone(&icon).await);
    assert!(told(&h, &owner.id).await.contains("That is not your name"));
    assert_eq!(card().await["name"], "Birds");

    // a good one
    looks("Birds 2").await;
    let (_, body) = as_user(&h, &session, Post, &submit, json!({})).await;
    assert_eq!(decide(true, &body["app"]["revision"]).await.0, Status::Ok);
    assert_eq!(card().await["name"], "Birds 2");
    assert!(gone(&icon).await, "nothing uses the first one any more");
    let (status, body) = as_user(&h, &session, Post, &submit, json!({})).await;
    assert_eq!((status, &body["error"]), (Status::BadRequest, &json!("nothing_new")), "{body}");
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
            // these two want to be asked about something
            let about = match path { "/stats/daily" => "?metric=users", "/official/name-conflicts" => "?list=users", _ => "" };
            get(&h, &reviewer, &token, &format!("/staff{asked}{about}")).await
        } else {
            send(&h, &reviewer, &token, route.method, &format!("/staff{asked}"), any.clone()).await
        };
        if status != Status::Forbidden {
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
        "GET /room-apps", "GET /room-apps/changes", "GET /room-apps/<id>", "POST /room-apps/<id>", "POST /room-apps/<id>/take-up", "POST /room-apps/<id>/stop",
    ];
    open.retain(|name| !known.contains(&name.as_str()));
    assert!(open.is_empty(), "a reviewer of bots reaches more than before: {open:?}");
}

/// Switched off by its owner while it waits: it still waits, a reviewer may
/// look at it, and their word counts without switching it on
#[rocket::async_test]
async fn a_pause_takes_nothing_out_of_the_queue() {
    let h = TestHarness::new().await;
    let ts = member(&h, vec![StaffRole::BotReviewer]).await;
    let token = sign_in(&h, &ts, 0).await;
    let (_, session, owner) = h.new_user().await;
    let link = || Some("https://birds.org/page".to_string());
    let links = PartialBot { terms_of_service_url: link(), privacy_policy_url: link(), support_url: link(), ..Default::default() };
    for (approve, then, said) in [(true, "published", "passed the review"), (false, "testing", "There is no sound")] {
        let (bot, _) = h.new_bot(&owner).await;
        h.db.update_bot(&bot.id, &links, vec![]).await.unwrap();
        assert!(h.db.save_room_app(&bot.id, None, Some(&sent_in())).await.unwrap());
        TEST_LOOKS.lock().unwrap().insert(bot.id.clone(), Look::NotAsked);
        let (one, own) = (format!("/staff/room-apps/{}", bot.id), format!("/bots/{}/room_app/pause", bot.id));
        let waits = async || get(&h, &ts, &token, "/staff/room-apps").await.1.to_string().contains(&bot.id);

        let (status, body) = as_user(&h, &session, Post, &own, json!({ "paused": true })).await;
        assert_eq!((status, &body["app"]["state"]), (Status::Ok, &json!("paused")), "{body}");
        let revision = body["app"]["revision"].clone();
        assert!(waits().await, "it still waits");
        assert_eq!(send(&h, &ts, &token, Post, &format!("{one}/take-up"), json!({ "revision": revision })).await.0, Status::Ok);

        let checks = if approve { CHECKS.to_vec() } else { vec![] };
        let word = json!({ "approve": approve, "checks": checks, "revision": revision, "note": "There is no sound" });
        let (status, body) = send(&h, &ts, &token, Post, &one, word).await;
        assert_eq!((status, &body["activity"]["state"]), (Status::Ok, &json!("paused")), "its owner has it off: {body}");
        assert!(!waits().await);
        assert!(told(&h, &owner.id).await.contains(said));
        let (status, body) = as_user(&h, &session, Post, &own, json!({ "paused": false })).await;
        assert_eq!((status, &body["app"]["state"]), (Status::Ok, &json!(then)), "{body}");
    }

    // one the platform stopped waits for nobody's review
    let (bot, _) = h.new_bot(&owner).await;
    let stopped = RoomApp { state: RoomAppState::Paused, paused_from: Some(RoomAppState::Review), stopped: true, ..sent_in() };
    assert!(h.db.save_room_app(&bot.id, None, Some(&stopped)).await.unwrap());
    assert!(!get(&h, &ts, &token, "/staff/room-apps").await.1.to_string().contains(&bot.id));
    let word = json!({ "approve": true, "checks": CHECKS, "revision": stopped.revision });
    assert_ne!(send(&h, &ts, &token, Post, &format!("/staff/room-apps/{}", bot.id), word).await.0, Status::Ok);
}

/// Who sees that something is wrong may stop it, and that is all: nothing else
/// that goes with closing reports, and not lifting it again
#[rocket::async_test]
async fn a_reviewer_stops_a_bad_one() {
    let h = TestHarness::new().await;
    let reviewer = member(&h, vec![StaffRole::BotReviewer]).await;
    let moderator = member(&h, vec![StaffRole::Moderator]).await;
    let designs = member(&h, vec![StaffRole::DesignReviewer]).await;
    let (rt, mt, dt) = (sign_in(&h, &reviewer, 0).await, sign_in(&h, &moderator, 0).await, sign_in(&h, &designs, 0).await);
    let id = waiting(&h).await;
    let (stop, resume) = (format!("/staff/room-apps/{id}/stop"), format!("/staff/room-apps/{id}/resume"));
    let why = json!({ "reason": "Asks for passwords" });

    assert_eq!(send(&h, &designs, &dt, Post, &stop, why.clone()).await.0, Status::Forbidden);
    let (status, body) = send(&h, &reviewer, &rt, Post, &stop, why.clone()).await;
    assert_eq!((status, &body["activity"]["stopped"]), (Status::Ok, &json!(true)), "{body}");
    let log = h.db.fetch_platform_audit(revolt_database::PlatformAuditQuery { actor_id: Some(reviewer.user.id.clone()), limit: 50, ..Default::default() }).await.unwrap();
    let entry = log.iter().find(|entry| entry.action == "staff.room_app.stop").expect("written down");
    assert_eq!(entry.permission.as_deref(), Some(StaffPermission::ReviewsBots.name()));

    assert_eq!(send(&h, &reviewer, &rt, Post, &resume, why.clone()).await.0, Status::Forbidden);
    let (_, body) = get(&h, &reviewer, &rt, &format!("/staff/room-apps/{id}")).await;
    assert_eq!(body["activity"]["stopped"], json!(true), "{body}");
    // the ones who close reports stop and lift as before
    assert_eq!(send(&h, &moderator, &mt, Post, &resume, why.clone()).await.0, Status::Ok);
    assert_eq!(send(&h, &moderator, &mt, Post, &stop, why).await.0, Status::Ok);
}

/// Shipped switched off: the team has no pages of activities either
#[rocket::async_test]
async fn no_staff_page_while_activities_are_off() {
    let h = TestHarness::new().await;
    let owner = member(&h, vec![StaffRole::Owner]).await;
    let analyst = member(&h, vec![StaffRole::Analyst]).await;
    let (ot, at) = (sign_in(&h, &owner, 0).await, sign_in(&h, &analyst, 0).await);
    let id = waiting(&h).await;
    revolt_config::overwrite_config(|config| config.features.room_activities.enabled = false).await;
    let any = json!({ "approve": false, "revision": 3, "reason": "no reason", "note": "no reason", "checks": [] });
    let mut seen = 0;
    for route in routes() {
        let path = route.uri.path();
        if !path.starts_with("/room-app") {
            continue;
        }
        let asked = format!("/staff{}", path.replace("<id>", &id));
        let ask = async |who: &Member, token: &str| match route.method {
            Get => get(&h, who, token, &asked).await,
            method => send(&h, who, token, method, &asked, any.clone()).await,
        };
        let (status, body) = ask(&owner, &ot).await;
        // the form of an ad is a long one: it is not even read
        assert!(body["type"] == "FeatureDisabled" || status == Status::UnprocessableEntity && path.contains("ads"), "{} {path}: {status} {body}", route.method);
        assert_eq!(ask(&analyst, &at).await.1["type"], "MissingPlatformPermission", "{path}");
        seen += 1;
    }
    assert_eq!(seen, 14);
}
