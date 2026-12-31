//! The activity of a bot, from its owner's side: who may see and change it,
//! the proof of a host, and that everything goes with the bot or the person.
//! Runs on REFERENCE and MONGODB (TEST_DB). No network: what a host answers
//! is set (`set_test_answer`).
use revolt_database::{Bot, Metadata, RoomAppConsent, Session, User};
use revolt_models::v0::RoomAppPermission;
use rocket::http::{ContentType, Header, Method, Status};
use serde_json::{json, Value};

use crate::util::{ownership_probe::set_test_answer, test::TestHarness};

struct Setup {
    h: TestHarness,
    owner: User,
    session: Session,
    bot: Bot,
}

async fn setup() -> Setup {
    let h = TestHarness::new().await;
    let (_, session, owner) = h.new_user().await;
    let (bot, _) = h.new_bot(&owner).await;
    Setup { h, owner, session, bot }
}

async fn call(h: &TestHarness, token: &str, method: Method, path: &str, body: Option<Value>) -> (Status, Value) {
    let mut r = h.client.req(method, path.to_string()).header(Header::new("x-session-token", token.to_string()));
    if let Some(body) = body {
        r = r.header(ContentType::JSON).body(body.to_string());
    }
    let r = r.dispatch().await;
    let status = r.status();
    (status, serde_json::from_str(&r.into_string().await.unwrap_or_default()).unwrap_or(Value::Null))
}

/// A host of its own per test: the answers are shared in one process
fn activity(host: &str) -> Value {
    json!({
        "developer": "Bird Games",
        "description": "Draw together",
        "kind": "drawing",
        "max_people": 8,
        "mappings": [{ "prefix": "/", "target": format!("https://{host}") }],
        "platforms": ["desktop"],
        "places": ["voice"],
        "permissions": [{ "id": "voice.read", "reason": "Shows who is talking" }],
        "age": "16",
    })
}

#[rocket::async_test]
async fn only_the_owner_sees_and_changes_it() {
    let s = setup().await;
    let (_, stranger, _) = s.h.new_user().await;
    let path = format!("/bots/{}/room_app", s.bot.id);
    assert_eq!(call(&s.h, &s.session.token, Method::Get, &path, None).await.0, Status::NotFound);
    let (status, body) = call(&s.h, &s.session.token, Method::Put, &path, Some(activity("a.birds.org"))).await;
    assert_eq!(status, Status::Ok, "{body}");
    assert_eq!(body["app"]["state"], "draft");
    assert_eq!(body["app"]["age"], "16");
    assert_eq!(body["unproved_hosts"], json!(["a.birds.org"]));
    // stored as it was sent
    let (_, read) = call(&s.h, &s.session.token, Method::Get, &path, None).await;
    assert_eq!(read, body);
    for method in [Method::Get, Method::Delete] {
        assert_eq!(call(&s.h, &stranger.token, method, &path, None).await.0, Status::NotFound);
    }
    assert_eq!(call(&s.h, &stranger.token, Method::Put, &path, Some(activity("a.birds.org"))).await.0, Status::NotFound);
    // the ordinary answers about the bot do not carry it
    let (_, bot) = call(&s.h, &s.session.token, Method::Get, &format!("/bots/{}", s.bot.id), None).await;
    assert!(!bot.to_string().contains("birds.org"), "{bot}");

    assert_eq!(call(&s.h, &s.session.token, Method::Delete, &path, None).await.0, Status::NoContent);
    assert_eq!(call(&s.h, &s.session.token, Method::Get, &path, None).await.0, Status::NotFound);
    // and again from nothing
    assert_eq!(call(&s.h, &s.session.token, Method::Put, &path, Some(activity("a.birds.org"))).await.0, Status::Ok);
}

#[rocket::async_test]
async fn a_host_has_to_be_proved_before_anybody_opens_it() {
    let s = setup().await;
    let path = format!("/bots/{}/room_app", s.bot.id);
    let verify = format!("{path}/verify_host");
    let mut data = activity("b.birds.org");
    data["mappings"].as_array_mut().unwrap().push(json!({ "prefix": "/api", "target": "https://api.b.birds.org/v1" }));
    let (_, body) = call(&s.h, &s.session.token, Method::Put, &path, Some(data.clone())).await;
    let proof = body["proof"].as_str().unwrap().to_string();

    data["state"] = json!("testing");
    let (status, body) = call(&s.h, &s.session.token, Method::Put, &path, Some(data.clone())).await;
    assert_eq!((status, body["error"].as_str()), (Status::BadRequest, Some("unproved_hosts")), "{body}");

    let ask = |host: &str, method: &str| Some(json!({ "host": host, "method": method }));
    // a host it does not use is not looked at
    let (_, body) = call(&s.h, &s.session.token, Method::Post, &verify, ask("other.org", "dns")).await;
    assert_eq!(body["error"], "host");
    let (_, body) = call(&s.h, &s.session.token, Method::Post, &verify, ask("b.birds.org", "dns")).await;
    assert_eq!(body["error"], "proof_not_found");
    // somebody else's proof is none
    set_test_answer("dns:_zrzur-verification.b.birds.org", vec!["zrzur-verification=0123".into()]);
    let (_, body) = call(&s.h, &s.session.token, Method::Post, &verify, ask("b.birds.org", "dns")).await;
    assert_eq!(body["error"], "proof_not_found");

    set_test_answer("dns:_zrzur-verification.b.birds.org", vec!["v=spf1 -all".into(), proof.clone()]);
    let (status, body) = call(&s.h, &s.session.token, Method::Post, &verify, ask("b.birds.org", "dns")).await;
    assert_eq!(status, Status::Ok, "{body}");
    assert_eq!(body["unproved_hosts"], json!(["api.b.birds.org"]));
    set_test_answer("web:api.b.birds.org", vec![proof]);
    let (status, body) = call(&s.h, &s.session.token, Method::Post, &verify, ask("api.b.birds.org", "website")).await;
    assert_eq!((status, &body["unproved_hosts"]), (Status::Ok, &json!([])), "{body}");

    let (status, body) = call(&s.h, &s.session.token, Method::Put, &path, Some(data.clone())).await;
    assert_eq!((status, body["app"]["state"].as_str()), (Status::Ok, Some("testing")), "{body}");
    // the owner cannot publish alone
    data["state"] = json!("published");
    let (status, body) = call(&s.h, &s.session.token, Method::Put, &path, Some(data)).await;
    assert_eq!((status, body["error"].as_str()), (Status::BadRequest, Some("state")));
}

/// A domain that ran out: seven days, then a pause, and back with a new proof
#[rocket::async_test]
async fn the_proof_is_looked_for_every_day() {
    use crate::util::{activity_upkeep::look_at_proofs, ownership_probe::set_test_answer};
    use revolt_models::v0::{RoomAppProof, RoomAppState, RoomAppVerifiedHost};
    const DAY: i64 = 24 * 60 * 60 * 1000;
    const OWN: &str = "http://own.proofs.test:14702";
    let s = setup().await;
    let path = format!("/bots/{}/room_app", s.bot.id);
    let host = format!("{}.birds.org", s.bot.id.to_lowercase());
    let (status, body) = call(&s.h, &s.session.token, Method::Put, &path, Some(activity(&host))).await;
    assert_eq!(status, Status::Ok, "{body}");
    let proof = body["proof"].as_str().unwrap().to_owned();
    let mut app = s.h.db.fetch_bot(&s.bot.id).await.unwrap().room_app.unwrap();
    app.state = RoomAppState::Published;
    app.verified_hosts.push(RoomAppVerifiedHost { host: host.clone(), method: RoomAppProof::Website, at: 1, lost_at: None });
    let before = app.revision;
    app.revision += 1;
    assert!(s.h.db.save_room_app(&s.bot.id, Some(before), Some(&app)).await.unwrap());
    let now = async || s.h.db.fetch_bot(&s.bot.id).await.unwrap().room_app.unwrap();
    // one round is this for every published one; here only for ours
    let key = revolt_config::config().await.features.room_activities.key;
    let look = async |at: i64| {
        let bot = s.h.db.fetch_bot(&s.bot.id).await.unwrap();
        look_at_proofs(&s.h.db, &key, OWN, &[bot], at).await
    };
    let dns = format!("dns:_zrzur-verification.{host}");
    // there, the other way round than it was proved: nothing changes
    set_test_answer(&dns, vec![proof.clone()]);
    look(DAY).await;
    assert_eq!(now().await.revision, app.revision);
    // away: it goes on for seven days
    set_test_answer(&dns, vec!["somebody else".into()]);
    look(2 * DAY).await;
    look(9 * DAY - 1).await;
    let away = now().await;
    assert_eq!((away.state, away.verified_hosts[0].lost_at, away.revision), (RoomAppState::Published, Some(2 * DAY), app.revision + 1));
    // back in time: forgotten
    set_test_answer(&dns, vec![proof.clone()]);
    look(8 * DAY).await;
    assert_eq!(now().await.verified_hosts[0].lost_at, None);
    // seven days over: paused, and it says why
    set_test_answer(&dns, vec![]);
    look(20 * DAY).await;
    look(27 * DAY).await;
    let over = now().await;
    assert_eq!((over.state, over.verified_hosts.len(), over.stopped), (RoomAppState::Paused, 0, false));
    assert!(over.note.unwrap().contains(&host));
    // a new proof, and on again without a review
    set_test_answer(&dns, vec![proof]);
    assert_eq!(call(&s.h, &s.session.token, Method::Post, &format!("{path}/verify_host"), Some(json!({ "host": host, "method": "dns" }))).await.0, Status::Ok);
    let (status, body) = call(&s.h, &s.session.token, Method::Post, &format!("{path}/pause"), Some(json!({ "paused": false }))).await;
    assert_eq!((status, &body["app"]["state"]), (Status::Ok, &json!("published")), "{body}");
}

/// Whose fault a missing proof is: only if our resolver answers nothing at
/// all it is ours, however few developers there are
#[rocket::async_test]
async fn a_missing_proof_is_theirs_while_our_resolver_answers() {
    use crate::util::{activity_upkeep::look_at_proofs, ownership_probe::set_test_answer};
    use revolt_models::v0::{RoomAppProof, RoomAppState, RoomAppVerifiedHost};
    const DAY: i64 = 24 * 60 * 60 * 1000;
    let s = setup().await;
    let name = s.bot.id.to_lowercase();
    // two hosts of one developer are all there is on this platform
    let hosts = [format!("one.{name}.birds.org"), format!("two.{name}.birds.org")];
    let mut data = activity(&hosts[0]);
    data["mappings"] = json!([{ "prefix": "/", "target": format!("https://{}", hosts[0]) }, { "prefix": "/two", "target": format!("https://{}", hosts[1]) }]);
    let (status, body) = call(&s.h, &s.session.token, Method::Put, &format!("/bots/{}/room_app", s.bot.id), Some(data)).await;
    assert_eq!(status, Status::Ok, "{body}");
    let proof = body["proof"].as_str().unwrap().to_owned();
    let mut app = s.h.db.fetch_bot(&s.bot.id).await.unwrap().room_app.unwrap();
    app.state = RoomAppState::Published;
    app.verified_hosts = hosts.iter().map(|host| RoomAppVerifiedHost { host: host.clone(), method: RoomAppProof::Dns, at: 1, lost_at: None }).collect();
    app.revision += 1;
    assert!(s.h.db.save_room_app(&s.bot.id, Some(app.revision - 1), Some(&app)).await.unwrap());
    let key = revolt_config::config().await.features.room_activities.key;
    let own = format!("own.{name}.test");
    let look = async |at: i64| {
        let bot = s.h.db.fetch_bot(&s.bot.id).await.unwrap();
        look_at_proofs(&s.h.db, &key, &format!("https://{own}/api"), &[bot], at).await;
        let app = s.h.db.fetch_bot(&s.bot.id).await.unwrap().room_app.unwrap();
        (app.state, app.verified_hosts.iter().map(|host| host.lost_at).collect::<Vec<_>>())
    };
    // no name server says anything, not even about ourselves: ours, for as
    // long as it lasts
    assert_eq!(look(DAY).await, (RoomAppState::Published, vec![None, None]));
    assert_eq!(look(30 * DAY).await, (RoomAppState::Published, vec![None, None]));
    // it answers about us, so the silence about them is their own
    set_test_answer(&format!("dns:{own}"), vec![]);
    assert_eq!(look(31 * DAY).await, (RoomAppState::Published, vec![Some(31 * DAY); 2]));
    // one of them is back; a clear answer without the proof about the other
    set_test_answer(&format!("dns:_zrzur-verification.{}", hosts[0]), vec![proof]);
    set_test_answer(&format!("dns:_zrzur-verification.{}", hosts[1]), vec!["v=spf1 -all".into()]);
    assert_eq!(look(32 * DAY).await, (RoomAppState::Published, vec![None, Some(31 * DAY)]));
    assert_eq!(look(38 * DAY).await, (RoomAppState::Paused, vec![None]));
}

#[rocket::async_test]
async fn testers_are_friends() {
    let mut s = setup().await;
    let (_, _, mut friend) = s.h.new_user().await;
    let (_, _, stranger) = s.h.new_user().await;
    let path = format!("/bots/{}/room_app", s.bot.id);
    let mut data = activity("c.birds.org");
    for id in [&friend.id, &stranger.id] {
        data["testers"] = json!([id]);
        assert_eq!(call(&s.h, &s.session.token, Method::Put, &path, Some(data.clone())).await.0, Status::Forbidden);
    }
    friend.add_friend(&s.h.db, &s.h.amqp, &mut s.owner).await.unwrap();
    let mut friend = s.h.db.fetch_user(&friend.id).await.unwrap();
    s.owner = s.h.db.fetch_user(&s.owner.id).await.unwrap();
    s.owner.add_friend(&s.h.db, &s.h.amqp, &mut friend).await.unwrap();
    data["testers"] = json!([friend.id]);
    let (status, body) = call(&s.h, &s.session.token, Method::Put, &path, Some(data)).await;
    assert_eq!(status, Status::Ok, "{body}");
    // a deleted account is no tester any more
    s.h.db.forget_room_app_person(&friend.id).await.unwrap();
    assert!(s.h.db.fetch_bot(&s.bot.id).await.unwrap().room_app.unwrap().testers.is_empty());
}

#[rocket::async_test]
async fn an_older_copy_never_overwrites_a_newer_one() {
    let s = setup().await;
    let path = format!("/bots/{}/room_app", s.bot.id);
    call(&s.h, &s.session.token, Method::Put, &path, Some(activity("d.birds.org"))).await;
    let old = s.h.db.fetch_bot(&s.bot.id).await.unwrap().room_app.unwrap();
    let mut stopped = old.clone();
    stopped.stopped = true;
    stopped.revision += 1;
    assert!(s.h.db.save_room_app(&s.bot.id, Some(old.revision), Some(&stopped)).await.unwrap());
    assert!(!s.h.db.save_room_app(&s.bot.id, Some(old.revision), Some(&old)).await.unwrap());
    assert!(!s.h.db.save_room_app(&s.bot.id, None, Some(&old)).await.unwrap());
    assert!(s.h.db.fetch_bot(&s.bot.id).await.unwrap().room_app.unwrap().stopped);
    // stopped by the platform: removing it is no way out
    assert_eq!(call(&s.h, &s.session.token, Method::Delete, &path, None).await.0, Status::Forbidden);
}

#[rocket::async_test]
async fn what_people_allowed_goes_with_the_person_and_with_the_bot() {
    let s = setup().await;
    let (mut account, _, person) = s.h.new_user().await;
    let (_, _, other) = s.h.new_user().await;
    let (second, _) = s.h.new_bot(&s.owner).await;
    for (user, app) in [(&person.id, &s.bot.id), (&person.id, &second.id), (&other.id, &s.bot.id), (&other.id, &second.id)] {
        let consent = RoomAppConsent {
            signed_in: vec![],
            id: RoomAppConsent::key(user, app, false),
            test: false,
            user: user.clone(),
            app: app.clone(),
            allowed: vec![RoomAppPermission::VoiceRead],
            asked: vec![RoomAppPermission::VoiceRead],
            developer: "Bird Games".into(),
            at: 1,
        };
        s.h.db.save_room_app_consent(&consent).await.unwrap();
        assert_eq!(s.h.db.fetch_room_app_consent(user, app, false).await.unwrap(), Some(consent));
    }
    // stored without compression, so the text is there to be found
    let zip = revolt_database::build_export_zip(&s.h.db, &account, &person).await.unwrap();
    let text = String::from_utf8_lossy(&zip);
    assert!(text.contains("activities.json") && text.contains(&second.id) && text.contains("voice.read"));
    account.mark_deleted(&s.h.db).await.unwrap();
    assert!(s.h.db.fetch_room_app_consents(&person.id).await.unwrap().is_empty());
    s.h.db.fetch_bot(&s.bot.id).await.unwrap().delete(&s.h.db).await.unwrap();
    let left = s.h.db.fetch_room_app_consents(&other.id).await.unwrap();
    assert_eq!(left.iter().map(|c| c.app.as_str()).collect::<Vec<_>>(), [second.id.as_str()]);
}

#[rocket::async_test]
async fn sent_in_when_it_is_complete() {
    use revolt_database::PartialBot;
    let s = setup().await;
    let path = format!("/bots/{}/room_app", s.bot.id);
    let send = format!("/bots/{}/room_app/submit", s.bot.id);
    let submit = || call(&s.h, &s.session.token, Method::Post, &send, None);
    async fn error(answer: impl std::future::Future<Output = (Status, Value)>) -> String {
        let (status, body) = answer.await;
        assert_ne!(status, Status::Ok);
        body["error"].as_str().unwrap_or(body["type"].as_str().unwrap_or_default()).to_string()
    }
    assert_eq!(submit().await.0, Status::NotFound);
    call(&s.h, &s.session.token, Method::Put, &path, Some(activity("in.birds.org"))).await;
    assert_eq!(error(submit()).await, "state", "a draft was tried by nobody");
    let mut app = s.h.db.fetch_bot(&s.bot.id).await.unwrap().room_app.unwrap();
    let before = app.revision;
    app.state = revolt_models::v0::RoomAppState::Testing;
    app.revision += 1;
    app.verified_hosts.push(revolt_models::v0::RoomAppVerifiedHost { host: "in.birds.org".into(), method: revolt_models::v0::RoomAppProof::Dns, at: 1, lost_at: None });
    assert!(s.h.db.save_room_app(&s.bot.id, Some(before), Some(&app)).await.unwrap());
    let link = |field: &str| Some(format!("https://birds.org/{field}"));
    // everything that is missing at once, and what to do about it
    let (_, body) = submit().await;
    let named: Vec<_> = body["fields"].as_array().unwrap().iter().map(|f| f["field"].as_str().unwrap()).collect();
    assert_eq!(named, ["terms_of_service_url", "privacy_policy_url", "support_url"]);
    assert!(body["fields"][0]["help"].as_str().unwrap().contains("terms of service"), "{body}");
    for (field, partial) in [
        ("terms_of_service_url", PartialBot { terms_of_service_url: link("terms"), ..Default::default() }),
        ("privacy_policy_url", PartialBot { privacy_policy_url: link("privacy"), ..Default::default() }),
        ("support_url", PartialBot { support_url: link("help"), ..Default::default() }),
    ] {
        assert_eq!(error(submit()).await, field);
        s.h.db.update_bot(&s.bot.id, &partial, vec![]).await.unwrap();
    }
    let (_, stranger, _) = s.h.new_user().await;
    assert_eq!(call(&s.h, &stranger.token, Method::Post, &send, None).await.0, Status::NotFound);
    let (status, body) = submit().await;
    assert_eq!((status, &body["app"]["state"]), (Status::Ok, &json!("review")), "{body}");
    assert!(body["app"]["submitted_at"].as_i64().unwrap() > 0 && body["proof"].is_string());
    assert_eq!(submit().await.1, body, "twice is once");
    // nobody publishes alone
    let mut data = activity("in.birds.org");
    data["state"] = json!("published");
    assert_eq!(call(&s.h, &s.session.token, Method::Put, &path, Some(data.clone())).await.0, Status::BadRequest);
    // taken back
    data["state"] = json!("testing");
    let (_, body) = call(&s.h, &s.session.token, Method::Put, &path, Some(data)).await;
    assert_eq!(body["app"]["state"], "testing", "{body}");
}

#[rocket::async_test]
async fn never_on_a_site_of_ours() {
    // reads the settings only, sets nothing for the other tests
    let _h = TestHarness::new().await;
    let mut settings = revolt_config::config().await;
    settings.hosts.app = "https://birds.org".into();
    settings.hosts.api = "https://api.birds.org".into();
    settings.hosts.events = "wss://ws.birds.org".into();
    settings.hosts.autumn = "https://cdn.birds.org".into();
    settings.features.room_activities.address = "https://{app}.birds-apps.com".into();
    assert!(super::room_app::apps_on(&settings).is_ok());
    for i in 0..4 {
        let mut other = settings.clone();
        let hosts = &mut other.hosts;
        let (field, scheme) = [(&mut hosts.app, "https"), (&mut hosts.api, "https"), (&mut hosts.events, "wss"), (&mut hosts.autumn, "https")].into_iter().nth(i).unwrap();
        *field = format!("{scheme}://x.birds-apps.com");
        assert!(super::room_app::apps_on(&other).is_err(), "{i}");
    }
}

#[rocket::async_test]
async fn a_cover_is_big_enough() {
    let s = setup().await;
    let path = format!("/bots/{}/room_app", s.bot.id);
    let cover = async |metadata: Metadata| {
        let mut file = TestHarness::listing_picture("banners");
        file.metadata = metadata;
        file.uploader_id = Some(s.owner.id.clone());
        file.hash = Some(format!("hash-{}", file.id));
        s.h.db.insert_attachment(&file).await.unwrap();
        let mut data = activity("cover.birds.org");
        data["cover"] = json!(file.id);
        call(&s.h, &s.session.token, Method::Put, &path, Some(data)).await
    };
    let image = |width, height| Metadata::Image { width, height, thumbhash: None, animated: None };
    for small in [image(1279, 720), image(1280, 719), image(600, 2000), Metadata::File] {
        let (status, body) = cover(small).await;
        assert_eq!((status, body["error"].as_str()), (Status::BadRequest, Some("cover_size")), "{body}");
    }
    // nothing was saved by the refused ones
    assert_eq!(call(&s.h, &s.session.token, Method::Get, &path, None).await.0, Status::NotFound);
    let (status, body) = cover(image(1280, 720)).await;
    assert_eq!(status, Status::Ok, "{body}");
    assert!(body["app"]["cover"]["_id"].is_string(), "{body}");
}

/// Its preview: a picture or a video, replaced and removed like the cover,
/// and gone with the activity
#[rocket::async_test]
async fn a_preview_comes_and_goes() {
    let s = setup().await;
    let path = format!("/bots/{}/room_app", s.bot.id);
    let put = async |metadata: Option<Metadata>| {
        let mut data = activity("preview.birds.org");
        let mut id = String::new();
        if let Some(metadata) = metadata {
            let mut file = TestHarness::listing_picture("previews");
            file.id = ulid::Ulid::new().to_string();
            file.metadata = metadata;
            file.uploader_id = Some(s.owner.id.clone());
            file.hash = Some(format!("hash-{}", file.id));
            s.h.db.insert_attachment(&file).await.unwrap();
            data["preview"] = json!(file.id);
            id = file.id;
        }
        let (status, body) = call(&s.h, &s.session.token, Method::Put, &path, Some(data)).await;
        (id, status, body)
    };
    let gone = async |id: &str| s.h.db.fetch_attachment("previews", id).await.map_or(true, |file| file.deleted == Some(true));
    let video = Metadata::Video { width: 1280, height: 720 };
    let (_, status, body) = put(Some(Metadata::Image { width: 1279, height: 720, thumbhash: None, animated: None })).await;
    assert_eq!((status, body["error"].as_str()), (Status::BadRequest, Some("preview")), "{body}");
    let (first, status, body) = put(Some(video.clone())).await;
    assert_eq!((status, &body["app"]["preview"]["_id"]), (Status::Ok, &json!(first)), "{body}");
    let (second, _, _) = put(Some(video.clone())).await;
    assert!(gone(&first).await && !gone(&second).await);
    let (_, _, body) = put(None).await;
    assert!(body["app"].get("preview").is_none() && gone(&second).await, "{body}");
    let (third, _, _) = put(Some(video)).await;
    assert_eq!(call(&s.h, &s.session.token, Method::Delete, &path, None).await.0, Status::NoContent);
    assert!(gone(&third).await);
}

/// One command per activity: it comes with it, keeps its new name, is in no
/// list an old app reads, and goes with it
#[rocket::async_test]
async fn the_entry_command_comes_and_goes_with_it() {
    let s = setup().await;
    let token = &s.session.token;
    let path = format!("/bots/{}/room_app", s.bot.id);
    let commands = format!("/applications/{}/commands", s.bot.id);
    let with = format!("{commands}?room_apps=true");
    let list = async |path: &str| call(&s.h, token, Method::Get, path, None).await.1.as_array().unwrap().clone();
    let hello = json!({ "name": "hello", "description": "Says hello" });
    let entry = json!({ "type": "EntryPoint", "name": "play" });

    // none by hand
    assert_eq!(call(&s.h, token, Method::Post, &commands, Some(entry.clone())).await.0, Status::BadRequest);
    assert_eq!(call(&s.h, token, Method::Put, &commands, Some(json!([entry]))).await.0, Status::BadRequest);
    assert!(list(&with).await.is_empty());

    for _ in 0..2 {
        assert_eq!(call(&s.h, token, Method::Put, &path, Some(activity("entry.birds.org"))).await.0, Status::Ok);
    }
    let all = list(&with).await;
    assert_eq!(all.len(), 1, "one, also after the second time: {all:?}");
    assert_eq!((&all[0]["type"], &all[0]["name"]), (&json!("EntryPoint"), &json!("launch")));
    assert_eq!(all[0]["name_localizations"].as_object().unwrap().len(), 6);
    assert!(list(&commands).await.is_empty(), "only for those who ask");
    let own = format!("{commands}/{}", all[0]["_id"].as_str().unwrap());

    // it gets another name and stays when the bot sends its list at the start
    let (status, body) = call(&s.h, token, Method::Patch, &own, Some(json!({ "name": "Play birds" }))).await;
    assert_eq!((status, &body["name"]), (Status::Ok, &json!("Play birds")), "{body}");
    let option = json!({ "options": [{ "type": "String", "name": "x", "description": "x" }] });
    assert_eq!(call(&s.h, token, Method::Patch, &own, Some(option)).await.0, Status::BadRequest);
    let (_, answer) = call(&s.h, token, Method::Put, &commands, Some(json!([hello]))).await;
    assert_eq!(answer.as_array().unwrap().len(), 1, "{answer}");
    assert_eq!(list(&with).await.len(), 2);
    assert_eq!(call(&s.h, token, Method::Put, &commands, Some(json!([]))).await.0, Status::Ok);
    assert_eq!(list(&with).await[0]["name"], "Play birds");
    // named in the list, it is changed and keeps its id
    let (status, answer) = call(&s.h, token, Method::Put, &commands, Some(json!([hello, entry]))).await;
    assert_eq!(status, Status::Ok, "{answer}");
    let changed = answer.as_array().unwrap().iter().find(|c| c["type"] == "EntryPoint").unwrap();
    assert_eq!((&changed["name"], &changed["_id"]), (&json!("play"), &all[0]["_id"]));
    assert_eq!(call(&s.h, token, Method::Put, &commands, Some(json!([entry, { "type": "EntryPoint", "name": "two" }]))).await.0, Status::BadRequest);

    assert_eq!(call(&s.h, token, Method::Delete, &own, None).await.0, Status::BadRequest);
    assert_eq!(list(&with).await.len(), 2);
    assert_eq!(call(&s.h, token, Method::Delete, &path, None).await.0, Status::NoContent);
    let left = list(&with).await;
    assert_eq!((left.len(), &left[0]["name"]), (1, &json!("hello")));
}

/// A fault in the middle leaves nothing behind for good: the owner tries again
#[rocket::async_test]
async fn removing_it_can_be_tried_again() {
    use redis_kiss::{get_connection, AsyncCommands};
    let s = setup().await;
    let path = format!("/bots/{}/room_app", s.bot.id);
    assert_eq!(call(&s.h, &s.session.token, Method::Put, &path, Some(activity("gone.birds.org"))).await.0, Status::Ok);
    let consent = RoomAppConsent {
        signed_in: vec![],
        id: RoomAppConsent::key(&s.owner.id, &s.bot.id, false),
        test: false,
        user: s.owner.id.clone(),
        app: s.bot.id.clone(),
        allowed: vec![],
        asked: vec![],
        developer: "Bird Games".into(),
        at: 1,
    };
    s.h.db.save_room_app_consent(&consent).await.unwrap();
    // the list of its sessions cannot be read
    let key = format!("room_app:sessions:{}", s.bot.id);
    let mut redis = get_connection().await.unwrap().into_inner();
    let _: () = redis.set(&key, "odd").await.unwrap();
    assert_eq!(call(&s.h, &s.session.token, Method::Delete, &path, None).await.0, Status::InternalServerError);
    let left = s.h.db.fetch_bot(&s.bot.id).await.unwrap().room_app.unwrap();
    assert_eq!(left.state, revolt_models::v0::RoomAppState::Draft, "nobody opens it meanwhile");
    assert!(s.h.db.fetch_room_app_consents(&s.owner.id).await.unwrap().is_empty());
    assert!(s.h.db.fetch_entry_commands(&[s.bot.id.clone()]).await.unwrap().is_empty());
    let _: () = redis.del(&key).await.unwrap();
    assert_eq!(call(&s.h, &s.session.token, Method::Delete, &path, None).await.0, Status::NoContent);
    assert!(s.h.db.fetch_bot(&s.bot.id).await.unwrap().room_app.is_none());
}
