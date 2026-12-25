//! The shelf of activities: what is in it for whom, ads that are the same for
//! everybody but the young, and numbers without people.
//! Runs on REFERENCE and MONGODB (TEST_DB).
use revolt_database::{iso8601_timestamp::Timestamp, room_app_ad_day_before, voice::room_clock, PartialServer, PartialUser, Session};
use revolt_models::v0::{
    RoomApp, RoomAppAd, RoomAppAdKind, RoomAppAdState, RoomAppAdWords, RoomAppAge, RoomAppKind, RoomAppState, RoomAppTag,
};
use rocket::http::{Header, Method, Status};
use serde_json::{json, Value};

use super::room_apps_tests::Setup;
use crate::util::test::TestHarness;

const HOUR: i64 = 60 * 60 * 1000;

fn now() -> i64 {
    room_clock() as i64
}

impl Setup {
    async fn shelf(&self, who: &Session, channel: &str, more: &str) -> (Status, Value) {
        self.call(who, Method::Get, &format!("/room_apps/shelf?channel={channel}{more}"), None).await
    }

    async fn ad(&self, change: impl FnOnce(&mut RoomAppAd)) -> String {
        let mut ad = RoomAppAd {
            id: ulid::Ulid::new().to_string(),
            state: RoomAppAdState::Planned,
            kind: RoomAppAdKind::Outside,
            advertiser: "Example Studio".into(),
            name: "Night Owls".into(),
            words: ["en", "ar"].map(|l| (l.to_string(), RoomAppAdWords { line: format!("line {l}"), text: format!("text {l}") })).into(),
            url: Some("https://store.example.com/app/1".into()),
            from: Some(now() - HOUR),
            until: Some(now() + HOUR),
            revision: 1,
            ..Default::default()
        };
        change(&mut ad);
        assert!(self.h.db.save_room_app_ad(None, &ad).await.unwrap());
        ad.id
    }

    async fn ads(&self, who: &Session) -> Vec<Value> {
        let (status, body) = self.shelf(who, self.room.id(), "&lang=ar").await;
        assert_eq!(status, Status::Ok, "{body}");
        body["ads"].as_array().cloned().unwrap_or_default()
    }

    async fn seen(&self, who: &Session, ad: &str, what: &str) {
        let (status, _) = self.call(who, Method::Post, &format!("/room_apps/ads/{ad}/seen"), Some(json!({ "what": what }))).await;
        assert_eq!(status, Status::NoContent);
    }

    async fn numbers(&self, ad: &str) -> Vec<(i64, i64, i64)> {
        let days = self.h.db.fetch_room_app_ad_days(ad, &room_app_ad_day_before(now(), 2)).await.unwrap();
        days.iter().map(|d| (d.shown, d.opened, d.pressed)).collect()
    }
}

fn ids(list: &Value, key: &str) -> Vec<String> {
    list.as_array().into_iter().flatten().map(|e| e[key].as_str().unwrap().to_string()).collect()
}

#[rocket::async_test]
async fn the_shelf_of_a_room() {
    let mut s = Setup::new(RoomAppState::Published).await;
    s.set(|app: &mut RoomApp| {
        app.colour = Some("#dc6b07".into());
        app.kind = Some(RoomAppKind::Drawing);
        app.tags = vec![RoomAppTag::Party, RoomAppTag::CoOp];
    })
    .await;
    let mut icon = TestHarness::listing_picture("avatars");
    icon.id = ulid::Ulid::new().to_string();
    s.h.db.update_user(&s.bot.id, &PartialUser { avatar: Some(icon.clone()), ..Default::default() }, vec![]).await.unwrap();
    let room = s.room.id().to_string();

    // nothing switched on in the server yet
    let (status, body) = s.shelf(&s.b.1, &room, "").await;
    assert_eq!(status, Status::Ok, "{body}");
    assert_eq!(body, json!({ "place": "voice", "can_start": false, "ours": [], "apps": [] }));

    s.switch(json!({ "enabled": true })).await;
    s.server.update(&s.h.db, PartialServer { activities_enabled: Some(true), ..Default::default() }, vec![]).await.unwrap();
    s.sit(&s.b.0).await;
    let (_, body) = s.shelf(&s.b.1, &room, "&platform=desktop&lang=ar").await;
    assert_eq!((&body["can_start"], &body["ours"]), (&json!(true), &json!(["watch", "draw"])));
    let card = &body["apps"][0];
    assert_eq!(card["app_id"], s.bot.id.as_str());
    assert_eq!(card["icon"]["_id"], icon.id.as_str());
    assert_eq!((&card["colour"], &card["kind"], &card["tags"]), (&json!("#dc6b07"), &json!("drawing"), &json!(["party", "co_op"])));
    assert_eq!((&card["min_people"], &card["max_people"], &card["places"]), (&json!(1), &json!(8), &json!(["voice"])));
    assert!(card.get("test").is_none_or(|t| t == false) && body.get("testing").is_none() && body.get("ads").is_none());

    // not for this kind of device; one that nobody knows
    assert_eq!(s.shelf(&s.b.1, &room, "&platform=phone").await.1["apps"], json!([]));
    assert_eq!(s.shelf(&s.b.1, &room, "&platform=fridge").await.0, Status::BadRequest);
    // the old list and the open session know it too
    assert_eq!(s.list(&s.b.1).await["apps"][0]["colour"], "#dc6b07");
    let (_, opened) = s.open(&s.b.1, json!({ "consents": [] })).await;
    assert_eq!((&opened["session"]["app"]["colour"], &opened["session"]["app"]["icon"]["_id"]), (&json!("#dc6b07"), &json!(icon.id)), "{opened}");
    let (_, body) = s.shelf(&s.a.1, &room, "").await;
    assert_eq!((&body["activity"]["app"]["app_id"], &body["can_start"]), (&json!(s.bot.id), &json!(false)));
    s.call(&s.b.1, Method::Delete, &format!("/channels/{room}/activity"), None).await;

    // too young: gone without a word
    s.set(|app| app.age = RoomAppAge::Sixteen).await;
    s.born(&s.b.0, Timestamp::now_utc().year() - 14).await;
    assert_eq!(s.shelf(&s.b.1, &room, "").await.1["apps"], json!([]));
    let link = format!("/room_apps/{}", s.bot.id);
    assert_eq!(s.call(&s.b.1, Method::Get, &link, None).await.0, Status::NotFound);
    s.born(&s.b.0, Timestamp::now_utc().year() - 20).await;
    let (status, body) = s.call(&s.b.1, Method::Get, &link, None).await;
    assert_eq!((status, &body["kind"]), (Status::Ok, &json!("drawing")), "{body}");

    // while it is tried it is in a row of its own, for its people only
    s.set(|app| app.state = RoomAppState::Testing).await;
    let (_, own) = s.shelf(&s.a.1, &room, "").await;
    assert_eq!((ids(&own["testing"], "app_id"), &own["apps"]), (vec![s.bot.id.clone()], &json!([])));
    let (_, other) = s.shelf(&s.b.1, &room, "").await;
    assert_eq!((other.get("testing"), &other["apps"]), (None, &json!([])));
    assert_eq!(s.call(&s.b.1, Method::Get, &link, None).await.0, Status::NotFound);
}

#[rocket::async_test]
async fn the_shelf_of_other_chats() {
    let s = Setup::new(RoomAppState::Published).await;
    s.switch(json!({ "enabled": true })).await;
    let text = s.server.channels.iter().find(|id| *id != s.room.id()).cloned().expect("a text channel");
    let (status, body) = s.shelf(&s.b.1, &text, "").await;
    assert_eq!((status, body), (Status::Ok, json!({ "place": "chat", "can_start": false, "ours": [], "apps": [] })));
    let (_, dm) = s.call(&s.b.1, Method::Get, &format!("/users/{}/dm", s.b.0.id), None).await;
    let notes = dm["_id"].as_str().expect("saved notes").to_string();
    assert_eq!(s.shelf(&s.b.1, &notes, "").await.1["place"], "private");
    // of others, and for others
    assert_ne!(s.shelf(&s.a.1, &notes, "").await.0, Status::Ok);
    let (_, stranger, _) = s.h.new_user().await;
    for channel in [text.as_str(), s.room.id(), "01JAAAAAAAAAAAAAAAAAAAAAAA"] {
        assert_ne!(s.shelf(&stranger, channel, "").await.0, Status::Ok, "{channel}");
    }
}

#[rocket::async_test]
async fn ads_are_the_same_for_everybody() {
    let s = Setup::new(RoomAppState::Published).await;
    s.switch(json!({ "enabled": true })).await;
    let outside = s.ad(|_| {}).await;
    let own = s.ad(|ad| (ad.kind, ad.app_id, ad.url) = (RoomAppAdKind::Activity, Some(s.bot.id.clone()), None)).await;
    let sixteen = s.ad(|ad| ad.age = RoomAppAge::Sixteen).await;
    s.ad(|ad| ad.state = RoomAppAdState::Draft).await;
    s.ad(|ad| ad.state = RoomAppAdState::Stopped).await;
    s.ad(|ad| ad.from = Some(now() + HOUR)).await;
    s.ad(|ad| ad.until = Some(now() - 1)).await;
    s.ad(|ad| (ad.kind, ad.app_id) = (RoomAppAdKind::Activity, Some("01JAAAAAAAAAAAAAAAAAAAAAAA".into()))).await;
    let these = |ids: &[&String]| {
        let mut ids: Vec<String> = ids.iter().map(|id| id.to_string()).collect();
        ids.sort();
        ids
    };
    let sorted = |ads: &[Value]| {
        let mut ids: Vec<String> = ads.iter().map(|ad| ad["_id"].as_str().unwrap().to_string()).collect();
        ids.sort();
        ids
    };
    let year = Timestamp::now_utc().year();
    s.born(&s.a.0, year - 30).await;
    s.born(&s.b.0, year - 14).await;
    assert_eq!(sorted(&s.ads(&s.a.1).await), these(&[&outside, &own, &sixteen]));
    let young = s.ads(&s.b.1).await;
    assert_eq!(sorted(&young), these(&[&outside, &own]));

    let card = young.iter().find(|ad| ad["_id"] == outside.as_str()).unwrap();
    assert_eq!((&card["line"], &card["text"], &card["host"]), (&json!("line ar"), &json!("text ar"), &json!("store.example.com")));
    assert_eq!((&card["kind"], &card["advertiser"], &card["shop"]), (&json!("outside"), &json!("Example Studio"), &json!("website")));
    // the dates and who made it are the team's own
    assert!(["from", "until", "state", "revision", "words", "note"].iter().all(|key| card.get(key).is_none()), "{card}");
    let card = young.iter().find(|ad| ad["_id"] == own.as_str()).unwrap();
    assert_eq!(card["app"]["app_id"], s.bot.id.as_str());
    assert!(card.get("url").is_none() && card.get("shop").is_none());

    // where the activity cannot be started, its ad is not shown either
    s.switch(json!({ "blocked": [s.bot.id] })).await;
    assert_eq!(sorted(&s.ads(&s.b.1).await), vec![outside]);

    // a chance order, eight at most
    for _ in 0..9 {
        s.ad(|_| {}).await;
    }
    let mut firsts = std::collections::HashSet::new();
    for _ in 0..12 {
        let ads = s.ads(&s.b.1).await;
        assert_eq!(ads.len(), 8);
        firsts.insert(ads[0]["_id"].to_string());
    }
    assert!(firsts.len() > 1, "{firsts:?}");
}

#[rocket::async_test]
async fn numbers_without_people() {
    let s = Setup::new(RoomAppState::Published).await;
    let ad = s.ad(|_| {}).await;
    for _ in 0..3 {
        s.seen(&s.a.1, &ad, "shown").await;
    }
    s.seen(&s.b.1, &ad, "shown").await;
    s.seen(&s.b.1, &ad, "opened").await;
    s.seen(&s.b.1, &ad, "pressed").await;
    assert_eq!(s.numbers(&ad).await, vec![(2, 1, 1)]);
    // what does not run, or never did, counts nothing and says nothing
    let over = s.ad(|ad| ad.until = Some(now() - 1)).await;
    s.seen(&s.a.1, &over, "shown").await;
    s.seen(&s.a.1, "01JAAAAAAAAAAAAAAAAAAAAAAA", "shown").await;
    assert!(s.numbers(&over).await.is_empty() && s.numbers("01JAAAAAAAAAAAAAAAAAAAAAAA").await.is_empty());
    let (status, _) = s.call(&s.a.1, Method::Post, &format!("/room_apps/ads/{ad}/seen"), Some(json!({ "what": "liked" }))).await;
    assert_eq!(status, Status::UnprocessableEntity);
    // a bot sees no shelf and counts nothing
    let token = Header::new("x-bot-token", s.bot.token.clone());
    let r = s.h.client.post(format!("/room_apps/ads/{ad}/seen")).header(token.clone()).body(r#"{"what":"shown"}"#).dispatch().await;
    assert_ne!(r.status(), Status::InternalServerError);
    assert_eq!(s.numbers(&ad).await, vec![(2, 1, 1)]);
    let r = s.h.client.get(format!("/room_apps/shelf?channel={}", s.room.id())).header(token).dispatch().await;
    assert_ne!(r.status(), Status::Ok);
}

/// Everybody who sees an ad or an activity can report it, also one whose bot
/// is in no list
#[rocket::async_test]
async fn ads_and_activities_can_be_reported() {
    let s = Setup::new(RoomAppState::Published).await;
    let report = async |kind: &str, id: &str, category: &str| {
        let body = json!({ "target": { "kind": kind, "id": id }, "category": category });
        s.call(&s.b.1, Method::Post, "/safety/reports", Some(body)).await
    };
    let ad = s.ad(|_| {}).await;
    let (status, body) = report("RoomAppAd", &ad, "ScamFraud").await;
    assert_eq!(status, Status::Ok, "{body}");
    let kept = s.h.db.fetch_safety_evidence(body["id"].as_str().unwrap_or_else(|| body["_id"].as_str().unwrap())).await.unwrap();
    assert_eq!((kept[0].title.as_deref(), kept[0].content.as_deref()), (Some("Night Owls"), Some("line en\ntext en")));
    assert_eq!((kept[0].metadata["url"].as_str(), kept[0].metadata["advertiser"].as_str()), ("https://store.example.com/app/1", "Example Studio"));
    // the team's own drafts are no thing to be known
    let draft = s.ad(|ad| ad.state = RoomAppAdState::Draft).await;
    assert_eq!(report("RoomAppAd", &draft, "ScamFraud").await.0, Status::NotFound);
    assert_eq!(report("RoomAppAd", "01JAAAAAAAAAAAAAAAAAAAAAAA", "ScamFraud").await.0, Status::NotFound);

    assert!(!s.bot.public && !s.bot.discoverable);
    assert_eq!(report("Application", &s.bot.id, "MisleadingApplication").await.0, Status::Ok);
    s.set(|app| app.state = RoomAppState::Testing).await;
    assert_eq!(report("Application", &s.bot.id, "BotAbuse").await.0, Status::NotFound);
}
