//! Activities of bots: review, stop and lift, by the platform's team.
use super::*;
use revolt_database::{voice::reviewing, PartialBot};
use revolt_models::v0::{RoomApp, RoomAppMapping, RoomAppPlace, RoomAppPlatform, RoomAppProof, RoomAppState, RoomAppVerifiedHost};
use rocket::http::Method::Post;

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
    let (_, _, owner) = h.new_user().await;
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
    assert_eq!(send(&h, &support, &st, Post, &one, json!({ "approve": true, "revision": 3 })).await.0, Status::Forbidden);
    assert_eq!(send(&h, &support, &st, Post, &format!("{one}/stop"), json!({ "reason": "no reason" })).await.0, Status::Forbidden);
    assert_eq!(send(&h, &ts, &tt, Post, &one, json!({ "approve": false, "revision": 3 })).await.0, Status::BadRequest, "without a note");
    let (status, _) = send(&h, &ts, &tt, Post, &one, json!({ "approve": true, "revision": 2 })).await;
    assert_ne!(status, Status::Ok, "it was changed after the reviewer looked");

    // back, then published
    let (status, body) = send(&h, &ts, &tt, Post, &one, json!({ "approve": false, "revision": 3, "note": "There is no sound" })).await;
    assert_eq!(status, Status::Ok, "{body}");
    assert_eq!((&body["activity"]["state"], &body["activity"]["note"]), (&json!("testing"), &json!("There is no sound")));
    let (status, _) = send(&h, &ts, &tt, Post, &one, json!({ "approve": true, "revision": 4 })).await;
    assert_ne!(status, Status::Ok, "it was not sent in again");
    assert!(h.db.save_room_app(&bot.id, Some(4), Some(&RoomApp { revision: 5, ..sent_in() })).await.unwrap());
    // its rules and a contact are looked at again
    let (status, body) = send(&h, &ts, &tt, Post, &one, json!({ "approve": true, "revision": 5 })).await;
    assert_eq!((status, &body["error"]), (Status::BadRequest, &json!("terms_of_service_url")), "{body}");
    let link = |field: &str| Some(format!("https://birds.org/{field}"));
    let links = PartialBot { terms_of_service_url: link("terms"), privacy_policy_url: link("privacy"), support_url: link("help"), ..Default::default() };
    h.db.update_bot(&bot.id, &links, vec![]).await.unwrap();
    let (status, body) = send(&h, &ts, &tt, Post, &one, json!({ "approve": true, "revision": 5 })).await;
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
    assert_eq!(send(&h, &ts, &token, Post, &one, json!({ "approve": true, "revision": 3 })).await.0, Status::Forbidden);
    assert_eq!(send(&h, &ts, &token, Post, &format!("{one}/take-up"), json!({ "revision": 3 })).await.0, Status::Forbidden);
    // stopping one's own is no favour, lifting it would be
    assert_eq!(send(&h, &ts, &token, Post, &format!("{one}/stop"), json!({ "reason": "Broken for now" })).await.0, Status::Ok);
    assert_eq!(send(&h, &ts, &token, Post, &format!("{one}/resume"), json!({ "reason": "Works again" })).await.0, Status::Forbidden);
}
