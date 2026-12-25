//! Ads in the shelf, by the platform's team.
use super::*;
use super::super::{room_app_ads::*, routes};
use revolt_database::{Metadata, ROOM_APP_AD_CHECKS, ROOM_APP_AD_LANGUAGES};
use rocket::http::Method::{Get, Post, Put};

async fn picture(h: &TestHarness, by: &str, tag: &str, width: isize, height: isize) -> String {
    let mut file = TestHarness::listing_picture(tag);
    file.id = ulid::Ulid::new().to_string();
    file.hash = Some(format!("hash-{}", file.id));
    file.uploader_id = Some(by.to_string());
    file.metadata = Metadata::Image { width, height, thumbhash: None, animated: None };
    h.db.insert_attachment(&file).await.unwrap();
    file.id
}

async fn full(h: &TestHarness, by: &str) -> Value {
    let words: serde_json::Map<String, Value> =
        ROOM_APP_AD_LANGUAGES.iter().map(|l| (l.to_string(), json!({ "line": format!("line {l}"), "text": format!("text {l}") }))).collect();
    json!({
        "kind": "outside", "advertiser": "Example Studio", "payer": "Example Media", "name": "Night Owls", "words": words,
        "icon": picture(h, by, "icons", 256, 256).await, "cover": picture(h, by, "banners", 1280, 720).await,
        "colour": "#3b2a6f", "tags": ["strategy"], "age": "all", "shop": "steam", "url": "https://store.example.com/app/1",
    })
}

fn dates() -> (i64, i64) {
    let now = revolt_database::voice::room_clock() as i64;
    (now - 1000, now + 24 * 60 * 60 * 1000)
}

#[rocket::async_test]
async fn an_ad_from_draft_to_stop() {
    let h = TestHarness::new().await;
    let owner = member(&h, vec![StaffRole::Owner]).await;
    let token = sign_in(&h, &owner, 0).await;
    let all = "/staff/room-app-ads";
    let data = full(&h, &owner.user.id).await;
    let (status, ad) = send(&h, &owner, &token, Post, all, data.clone()).await;
    assert_eq!((status, &ad["state"], &ad["revision"]), (Status::Ok, &json!("draft"), &json!(1)), "{ad}");
    let one = format!("{all}/{}", ad["_id"].as_str().unwrap());

    // exactly as in the shelf
    let (_, seen) = get(&h, &owner, &token, &format!("{one}?lang=zh-Hans")).await;
    assert_eq!((&seen["shown_as"]["line"], &seen["shown_as"]["host"]), (&json!("line zh-Hans"), &json!("store.example.com")), "{seen}");
    assert_eq!((&seen["_id"], &seen["words"]["ru"]["text"]), (&ad["_id"], &json!("text ru")));

    // every point is ticked, for this revision
    let (from, until) = dates();
    let plan = format!("{one}/plan");
    for checks in [json!([]), json!(ROOM_APP_AD_CHECKS[1..]), json!(["sign_in"])] {
        let (status, body) = send(&h, &owner, &token, Post, &plan, json!({ "revision": 1, "from": from, "until": until, "checks": checks })).await;
        assert_eq!((status, &body["fields"][0]["field"]), (Status::BadRequest, &json!("checks")), "{body}");
    }
    let ticks = |revision: i64| json!({ "revision": revision, "from": from, "until": until, "checks": ROOM_APP_AD_CHECKS });
    assert_ne!(send(&h, &owner, &token, Post, &plan, ticks(0)).await.0, Status::Ok);
    let (status, body) = send(&h, &owner, &token, Post, &plan, ticks(1)).await;
    assert_eq!((status, &body["state"]), (Status::Ok, &json!("running")), "{body}");
    for (state, there) in [("running", true), ("planned", false), ("draft", false), ("over", false), ("all", true)] {
        let (_, list) = get(&h, &owner, &token, &format!("{all}?state={state}")).await;
        assert_eq!(list.as_array().unwrap().len(), there as usize, "{state} {list}");
    }
    assert_eq!(get(&h, &owner, &token, &format!("{all}?state=loud")).await.0, Status::BadRequest);

    // a change takes it out; the picture that is replaced goes, the other stays
    let mut other = data.clone();
    other["icon"] = json!(picture(&h, &owner.user.id, "icons", 128, 128).await);
    other["revision"] = json!(1);
    assert_ne!(send(&h, &owner, &token, Put, &one, other.clone()).await.0, Status::Ok, "an old revision");
    other["revision"] = json!(2);
    other["icon"] = json!(picture(&h, &owner.user.id, "icons", 128, 128).await);
    let (status, body) = send(&h, &owner, &token, Put, &one, other.clone()).await;
    assert_eq!((status, &body["state"], &body["revision"], &body["icon"]["_id"]), (Status::Ok, &json!("draft"), &json!(3), &other["icon"]), "{body}");
    let gone = async |id: &Value| h.db.fetch_attachment("icons", id.as_str().unwrap()).await.map_or(true, |f| f.deleted == Some(true));
    assert!(gone(&data["icon"]).await && !gone(&other["icon"]).await);
    let cover = h.db.fetch_attachment("banners", data["cover"].as_str().unwrap()).await.unwrap();
    assert_ne!(cover.deleted, Some(true));

    // stopped for everybody, and written down
    let stop = format!("{one}/stop");
    assert_ne!(send(&h, &owner, &token, Post, &stop, json!({ "reason": "no draft" })).await.0, Status::Ok);
    send(&h, &owner, &token, Post, &plan, ticks(3)).await;
    assert_eq!(send(&h, &owner, &token, Post, &stop, json!({ "reason": "" })).await.0, Status::BadRequest);
    let (status, body) = send(&h, &owner, &token, Post, &stop, json!({ "reason": "It says what is not true" })).await;
    assert_eq!((status, &body["state"], &body["note"]), (Status::Ok, &json!("stopped"), &json!("It says what is not true")));
    let log: Vec<String> = audit_entries(&h).await.into_iter().filter(|e| e.target_kind.as_deref() == Some("room_app_ad")).map(|e| e.action).collect();
    for action in ["create", "plan", "change", "stop"] {
        assert!(log.contains(&format!("staff.room_app_ad.{action}")), "{action} {log:?}");
    }

    // numbers
    let id = ad["_id"].as_str().unwrap();
    let day = revolt_database::room_app_ad_day_before(until, 2);
    for _ in 0..3 {
        h.db.count_room_app_ad(id, &day, revolt_models::v0::RoomAppAdSeen::Shown).await.unwrap();
    }
    h.db.count_room_app_ad(id, "2020-01-01", revolt_models::v0::RoomAppAdSeen::Shown).await.unwrap();
    let (_, numbers) = get(&h, &owner, &token, &format!("{one}/numbers?days=30")).await;
    assert_eq!(numbers, json!([{ "day": day, "shown": 3, "opened": 0, "pressed": 0 }]));
}

#[rocket::async_test]
async fn what_an_ad_needs() {
    let h = TestHarness::new().await;
    let owner = member(&h, vec![StaffRole::Owner]).await;
    let token = sign_in(&h, &owner, 0).await;
    let all = "/staff/room-app-ads";
    let make = async |change: &dyn Fn(&mut Value)| {
        let mut data = full(&h, &owner.user.id).await;
        change(&mut data);
        send(&h, &owner, &token, Post, all, data).await
    };
    let small = picture(&h, &owner.user.id, "banners", 1279, 720).await;
    let refused: [(&str, &dyn Fn(&mut Value)); 5] = [
        ("advertiser", &|d| d["advertiser"] = json!("")),
        ("url", &|d| d["url"] = json!("http://store.example.com")),
        ("words", &|d| d["words"]["it"] = json!({ "line": "x" })),
        ("cover", &|d| d["cover"] = json!(small)),
        ("app_id", &|d| (d["kind"], d["app_id"]) = (json!("activity"), json!("01JAAAAAAAAAAAAAAAAAAAAAAA"))),
    ];
    for (what, change) in refused {
        let (status, body) = make(change).await;
        assert_eq!((status, &body["error"]), (Status::BadRequest, &json!(what)), "{body}");
    }
    // the picture of somebody else
    let (_, _, other) = h.new_user().await;
    let theirs = picture(&h, &other.id, "icons", 64, 64).await;
    assert_ne!(make(&|d| d["icon"] = json!(theirs)).await.0, Status::Ok);
    assert!(get(&h, &owner, &token, all).await.1.as_array().unwrap().is_empty());

    // a draft may be half done, but does not run
    let (status, ad) = make(&|d| drop(d["words"].as_object_mut().unwrap().remove("ru"))).await;
    assert_eq!(status, Status::Ok, "{ad}");
    let (from, until) = dates();
    let plan = format!("{all}/{}/plan", ad["_id"].as_str().unwrap());
    let ticks = json!({ "revision": 1, "from": from, "until": until, "checks": ROOM_APP_AD_CHECKS });
    let (status, body) = send(&h, &owner, &token, Post, &plan, ticks).await;
    assert_eq!((status, &body["error"]), (Status::BadRequest, &json!("words")));
}

/// Only the owner of the platform holds this, and nothing else opens it
#[rocket::async_test]
async fn nobody_else_makes_ads() {
    let h = TestHarness::new().await;
    for role in StaffRole::ALL {
        let may = role == StaffRole::Owner;
        assert_eq!(role.permissions().contains(&revolt_database::StaffPermission::AdsManage), may, "{role:?}");
    }
    let reviewer = member(&h, vec![StaffRole::TrustSafety, StaffRole::BotReviewer]).await;
    let token = sign_in(&h, &reviewer, 0).await;
    let ours: Vec<_> = routes().into_iter().filter(|route| route.uri.path().starts_with("/room-app-ads")).collect();
    assert_eq!(ours.len(), 7);
    let body = json!({ "kind": "outside", "advertiser": "x", "revision": 1, "from": 1, "until": 2, "reason": "no reason" });
    for route in ours {
        let path = format!("/staff{}", route.uri.path().replace("<id>", "01JAAAAAAAAAAAAAAAAAAAAAAA"));
        let (status, _) = if route.method == Get {
            get(&h, &reviewer, &token, &path).await
        } else {
            send(&h, &reviewer, &token, route.method, &path, body.clone()).await
        };
        assert_eq!(status, Status::Forbidden, "{} {path}", route.method);
    }
}
