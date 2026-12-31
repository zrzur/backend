//! Links with words and a picture of their own: who makes them, who sees them,
//! and that they run out. Runs on REFERENCE and MONGODB (TEST_DB).
use revolt_database::{voice::room_clock, Metadata, ROOM_APP_LINK_LASTS};
use revolt_models::v0::{RoomAppPlace, RoomAppState};
use rocket::http::{ContentType, Header, Method, Status};
use serde_json::{json, Value};

use crate::routes::channels::room_apps_tests::Setup;

async fn as_bot(s: &Setup, method: Method, path: &str, body: Option<Value>) -> (Status, Value) {
    let mut r = s.h.client.req(method, path.to_string()).header(Header::new("x-bot-token", s.bot.token.clone()));
    if let Some(body) = body {
        r = r.header(ContentType::JSON).body(body.to_string());
    }
    let r = r.dispatch().await;
    (r.status(), r.into_json().await.unwrap_or(Value::Null))
}

async fn picture(s: &Setup, by: &str, width: isize) -> String {
    let mut file = crate::util::test::TestHarness::listing_picture("banners");
    file.metadata = Metadata::Image { width, height: 360, thumbhash: None, animated: None };
    file.uploader_id = Some(by.to_owned());
    file.hash = Some(format!("hash-{}", file.id));
    s.h.db.insert_attachment(&file).await.unwrap();
    file.id
}

#[rocket::async_test]
async fn a_link_has_words_and_a_picture_of_its_own() {
    let s = Setup::new(RoomAppState::Published).await;
    s.set(|app| app.places = vec![RoomAppPlace::Voice]).await;
    let (owner, player) = (&s.a.1, &s.b.1);
    let path = format!("/bots/{}/room_app_links", s.bot.id);
    let seen = |id: &str| format!("/room_apps/{}/links/{id}", s.bot.id);

    // the owner's: it stays
    let small = picture(&s, &s.a.0.id, 639).await;
    let (status, body) = s.call(owner, Method::Post, &path, Some(json!({ "title": "Win", "picture": small }))).await;
    assert_eq!((status, body["error"].as_str()), (Status::BadRequest, Some("link_picture")), "{body}");
    let stranger = picture(&s, &s.b.0.id, 640).await;
    let (status, body) = s.call(owner, Method::Post, &path, Some(json!({ "title": "Win", "picture": stranger }))).await;
    assert_eq!((status, body["error"].as_str()), (Status::BadRequest, Some("cover_gone")), "{body}");
    let good = picture(&s, &s.a.0.id, 640).await;
    let data = json!({ "title": "Winter cup", "description": "Until Sunday", "picture": good, "custom_id": "winter-1" });
    let (status, made) = s.call(owner, Method::Post, &path, Some(data)).await;
    assert_eq!(status, Status::Ok, "{made}");
    assert!(made.get("until").is_none() && made["picture"]["_id"] == json!(good), "{made}");
    let id = made["_id"].as_str().unwrap();

    // whoever may open the activity sees it, beside its approved name
    let (status, body) = s.call(player, Method::Get, &seen(id), None).await;
    assert_eq!((status, &body["link"], &body["app"]["app_id"]), (Status::Ok, &made, &json!(s.bot.id)), "{body}");
    assert_eq!(s.call(player, Method::Get, &format!("/room_apps/{}/links/{id}", s.a.0.id), None).await.0, Status::NotFound);

    // the bot's own: thirty days, and not in the owner's list
    let (status, short) = as_bot(&s, Method::Post, &path, Some(json!({ "title": "Your turn", "custom_id": "game-7" }))).await;
    assert_eq!(status, Status::Ok, "{short}");
    let until = short["until"].as_i64().unwrap();
    assert!((until - room_clock() as i64 - ROOM_APP_LINK_LASTS).abs() < 60_000, "{short}");
    let list = s.call(owner, Method::Get, &path, None).await.1;
    assert_eq!(list, json!([made]));

    // nobody else, and nothing but plain words
    for (method, to) in [(Method::Post, path.clone()), (Method::Get, path.clone()), (Method::Delete, format!("{path}/{id}"))] {
        let body = (method == Method::Post).then(|| json!({ "title": "x" }));
        assert_eq!(s.call(player, method, &to, body).await.0, Status::NotFound, "{method}");
    }
    let (status, body) = as_bot(&s, Method::Post, &path, Some(json!({ "title": "x", "custom_id": "a&t=1" }))).await;
    assert_eq!((status, body["error"].as_str()), (Status::BadRequest, Some("custom_id")), "{body}");

    // it runs out, and the daily round takes it away; the other one stays
    let short = short["_id"].as_str().unwrap();
    assert!(s.h.db.fetch_room_app_link(&s.bot.id, short, until - 1).await.unwrap().is_some());
    assert!(s.h.db.fetch_room_app_link(&s.bot.id, short, until).await.unwrap().is_none());
    super::room_app_links::forget(&s.h.db, None, until).await.unwrap();
    assert_eq!(s.call(player, Method::Get, &seen(short), None).await.0, Status::NotFound);
    assert_eq!(s.call(player, Method::Get, &seen(id), None).await.0, Status::Ok);

    // a paused activity has no cards, and a removed one leaves nothing
    s.set(|app| app.state = RoomAppState::Paused).await;
    assert_eq!(s.call(player, Method::Get, &seen(id), None).await.0, Status::NotFound);
    assert_eq!(s.call(owner, Method::Delete, &format!("/bots/{}/room_app", s.bot.id), None).await.0, Status::NoContent);
    assert!(s.h.db.fetch_room_app_links(&s.bot.id).await.unwrap().is_empty());
    assert!(s.h.db.fetch_attachment("banners", &good).await.map_or(true, |file| file.deleted == Some(true)));
}

#[rocket::async_test]
async fn there_are_only_so_many_that_stay() {
    let s = Setup::new(RoomAppState::Published).await;
    let path = format!("/bots/{}/room_app_links", s.bot.id);
    let mut first = String::new();
    for n in 0..revolt_database::ROOM_APP_LINKS_STAY {
        let data = revolt_models::v0::DataCreateRoomAppLink { title: format!("{n}"), description: String::new(), picture: None, custom_id: None };
        let link = revolt_database::new_room_app_link(&s.bot.id, &data, true, 1).unwrap();
        s.h.db.insert_room_app_link(&link).await.unwrap();
        first = link.id;
    }
    let more = || Some(json!({ "title": "one more" }));
    let (status, body) = s.call(&s.a.1, Method::Post, &path, more()).await;
    assert_eq!((status, body["error"].as_str()), (Status::BadRequest, Some("too_many_links")), "{body}");
    // the bot's own are counted apart
    assert_eq!(as_bot(&s, Method::Post, &path, more()).await.0, Status::Ok);
    assert_eq!(s.call(&s.a.1, Method::Delete, &format!("{path}/{first}"), None).await.0, Status::NoContent);
    assert_eq!(s.call(&s.a.1, Method::Post, &path, more()).await.0, Status::Ok);
}
