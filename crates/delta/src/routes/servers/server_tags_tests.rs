//! Server tags and server perks (proposal 0025) through the API: turning a
//! perk on with Wings, the level counting only the Wings left, editing the
//! tag, wearing it, what takes it off, badge packs, the server's card and
//! joining from it, and the order of the perks. The store is open in test
//! mode unless a test says otherwise; Wings are given by staff (grants).

use iso8601_timestamp::{Duration, Timestamp};
use revolt_database::{Member, PartialServer, Session, User};
use revolt_models::v0;
use rocket::http::{ContentType, Header, Method, Status};
use serde_json::{json, Value};

use crate::util::test::TestHarness;

// ----- helpers ---------------------------------------------------------------

/// The store open in test mode, so Wings decide the perks
async fn store_open() -> TestHarness {
    revolt_config::overwrite_config(|config| {
        let billing = &mut config.features.billing;
        billing.enabled = true;
        billing.test_mode = true;
        billing.provider.name = String::new();
    })
    .await;
    TestHarness::new().await
}

async fn call(
    harness: &TestHarness,
    session: &Session,
    method: Method,
    path: &str,
    body: Option<Value>,
) -> (Status, Value) {
    let mut request = harness
        .client
        .req(method, path.to_string())
        .header(Header::new("x-session-token", session.token.clone()));
    if let Some(body) = body {
        request = request.header(ContentType::JSON).body(body.to_string());
    }
    let response = request.dispatch().await;
    let status = response.status();
    let text = response.into_string().await.unwrap_or_default();
    (status, serde_json::from_str(&text).unwrap_or(Value::Null))
}

async fn get(harness: &TestHarness, session: &Session, path: &str) -> (Status, Value) {
    call(harness, session, Method::Get, path, None).await
}

async fn patch(
    harness: &TestHarness,
    session: &Session,
    path: &str,
    body: Value,
) -> (Status, Value) {
    call(harness, session, Method::Patch, path, Some(body)).await
}

async fn put(
    harness: &TestHarness,
    session: &Session,
    path: &str,
    body: Option<Value>,
) -> (Status, Value) {
    call(harness, session, Method::Put, path, body).await
}

async fn delete(harness: &TestHarness, session: &Session, path: &str) -> (Status, Value) {
    call(harness, session, Method::Delete, path, None).await
}

fn error_type(body: &Value) -> &str {
    body["type"].as_str().unwrap_or("")
}

/// A server the person owns and is a member of
async fn own_server(harness: &TestHarness, owner: &User) -> String {
    let (server, _) = harness.new_server(owner).await;
    Member::create(&harness.db, &server, owner, None)
        .await
        .unwrap();
    server.id
}

/// A new person who is a member of the server
async fn member_of(harness: &TestHarness, server: &str) -> (Session, User) {
    let (_, session, user) = harness.new_user().await;
    let server = harness.db.fetch_server(server).await.unwrap();
    Member::create(&harness.db, &server, &user, None)
        .await
        .unwrap();
    (session, user)
}

/// `n` staff-given Wings placed on the server by `user` through the API;
/// their ids
async fn give_wings(
    harness: &TestHarness,
    session: &Session,
    user: &User,
    server: &str,
    n: usize,
) -> Vec<String> {
    let now = Timestamp::now_utc();
    let mut ids = vec![];
    for _ in 0..n {
        let id = format!("grant-{}", TestHarness::rand_string());
        harness
            .db
            .ensure_supercharge(&revolt_database::Supercharge {
                id: id.clone(),
                user_id: user.id.clone(),
                server_id: None,
                team_id: None,
                source: v0::SuperchargeSource::Grant,
                created_at: now,
                current_period_end: Some(now + Duration::days(30)),
                cancel_at_period_end: false,
                test: false,
                order_id: None,
                provider_subscription_id: None,
            })
            .await
            .unwrap();
        let (status, body) = call(
            harness,
            session,
            Method::Post,
            "/billing/supercharges",
            Some(json!({ "server": server, "supercharge": id })),
        )
        .await;
        assert_eq!(status, Status::Ok, "{body}");
        ids.push(id);
    }
    ids
}

/// Take `ids` off their server through the API
async fn unplace(harness: &TestHarness, session: &Session, ids: &[String]) {
    for id in ids {
        let (status, body) = patch(
            harness,
            session,
            &format!("/billing/supercharges/{id}"),
            json!({ "unplace": true }),
        )
        .await;
        assert_eq!(status, Status::Ok, "{body}");
    }
}

async fn perk_on(
    harness: &TestHarness,
    session: &Session,
    server: &str,
    perk: &str,
) -> (Status, Value) {
    put(
        harness,
        session,
        &format!("/servers/{server}/perks/{perk}"),
        None,
    )
    .await
}

async fn set_tag(
    harness: &TestHarness,
    session: &Session,
    server: &str,
    tag: &str,
    badge: &str,
    colour: &str,
) -> (Status, Value) {
    patch(
        harness,
        session,
        &format!("/servers/{server}"),
        json!({ "tag": { "tag": tag, "badge": badge, "colour": colour } }),
    )
    .await
}

/// Move the last change of the tag an hour and a bit back, past the cooldown
async fn age_tag(harness: &TestHarness, server: &str) {
    let stored = harness.db.fetch_server(server).await.unwrap();
    let mut tag = stored.tag.clone().unwrap();
    tag.changed_at = Some(Timestamp::now_utc() - Duration::seconds(3700));
    harness
        .db
        .update_server(
            server,
            &PartialServer {
                tag: Some(tag),
                ..Default::default()
            },
            vec![],
        )
        .await
        .unwrap();
}

async fn worn(harness: &TestHarness, user: &User) -> Option<v0::WornServerTag> {
    harness.db.fetch_user(&user.id).await.unwrap().server_tag
}

async fn wear(harness: &TestHarness, session: &Session, server: &str) -> (Status, Value) {
    patch(
        harness,
        session,
        "/users/@me",
        json!({ "server_tag": server }),
    )
    .await
}

/// A server with 2 Wings, the tag perk on and the tag `ZZ` set; its id, the
/// owner and the owner's Wings
async fn tagged_server(harness: &TestHarness) -> (String, Session, User, Vec<String>) {
    let (_, owner_s, owner) = harness.new_user().await;
    let server = own_server(harness, &owner).await;
    let wings = give_wings(harness, &owner_s, &owner, &server, 2).await;
    let (status, body) = perk_on(harness, &owner_s, &server, "server_tag").await;
    assert_eq!(status, Status::Ok, "{body}");
    let (status, body) = set_tag(harness, &owner_s, &server, "zz", "shield", "#112233").await;
    assert_eq!(status, Status::Ok, "{body}");
    (server, owner_s, owner, wings)
}

// ----- turning perks on ---------------------------------------------------------

#[rocket::async_test]
async fn the_tag_perk_needs_two_free_wings() {
    let harness = store_open().await;
    let (_, owner_s, owner) = harness.new_user().await;
    let server = own_server(&harness, &owner).await;

    let (status, body) = perk_on(&harness, &owner_s, &server, "server_tag").await;
    assert_eq!(
        (status, error_type(&body)),
        (Status::Forbidden, "NotEnoughWings"),
        "{body}"
    );
    assert_eq!(
        (body["needed"].as_u64(), body["free"].as_u64()),
        (Some(2), Some(0))
    );

    // an unknown perk does not exist; a member cannot turn one on
    let (status, _) = perk_on(&harness, &owner_s, &server, "nope").await;
    assert_eq!(status, Status::NotFound);
    let (member_s, _) = member_of(&harness, &server).await;
    let (status, body) = perk_on(&harness, &member_s, &server, "server_tag").await;
    assert_eq!(
        (status, error_type(&body)),
        (Status::Forbidden, "MissingPermission"),
        "{body}"
    );

    give_wings(&harness, &owner_s, &owner, &server, 1).await;
    let (status, body) = perk_on(&harness, &owner_s, &server, "server_tag").await;
    assert_eq!(status, Status::Forbidden, "{body}");
    assert_eq!(
        (body["needed"].as_u64(), body["free"].as_u64()),
        (Some(2), Some(1)),
        "{body}"
    );

    give_wings(&harness, &owner_s, &owner, &server, 1).await;
    let (status, body) = perk_on(&harness, &owner_s, &server, "server_tag").await;
    assert_eq!(status, Status::Ok, "{body}");
    assert_eq!(body["chosen"], json!(["server_tag"]));
    assert_eq!(body["active"], json!(["server_tag"]));
    assert_eq!(body["wings"], json!({ "count": 2, "used": 2, "free": 0 }));
    assert_eq!(body["level"], 0, "{body}");
    let catalog = body["catalog"].as_array().unwrap();
    assert_eq!(catalog.len(), 5);
    assert_eq!(
        (catalog[0]["id"].as_str(), catalog[0]["wings"].as_u64()),
        (Some("server_tag"), Some(2))
    );
    assert_eq!(
        catalog[0]["badges"].as_array().unwrap().len(),
        v0::TEAM_BADGES.len()
    );
    assert_eq!(catalog[2]["id"], "badges_pets");
    assert!(catalog[2]["badges"]
        .as_array()
        .unwrap()
        .contains(&json!("cat")));

    // the server object carries the choice and the active perks
    let stored = harness.db.fetch_server(&server).await.unwrap();
    assert_eq!(stored.perks, vec!["server_tag".to_string()]);
    assert_eq!(
        stored.supercharge.unwrap().perks,
        vec!["server_tag".to_string()]
    );

    // turning it on again changes nothing
    let (status, again) = perk_on(&harness, &owner_s, &server, "server_tag").await;
    assert_eq!(status, Status::Ok);
    assert_eq!(again["chosen"], json!(["server_tag"]));
}

#[rocket::async_test]
async fn the_level_counts_only_the_wings_the_perks_leave() {
    let harness = store_open().await;
    let (_, owner_s, owner) = harness.new_user().await;
    let server = own_server(&harness, &owner).await;
    give_wings(&harness, &owner_s, &owner, &server, 3).await;
    let level = |server: String| {
        let db = harness.db.clone();
        async move {
            db.fetch_server(&server)
                .await
                .unwrap()
                .supercharge
                .unwrap()
                .level
        }
    };
    assert_eq!(level(server.clone()).await, 1, "3 Wings: level 1");

    let (status, body) = perk_on(&harness, &owner_s, &server, "server_tag").await;
    assert_eq!(status, Status::Ok, "{body}");
    // 1 Wing left: no level
    assert_eq!(level(server.clone()).await, 0);
    assert_eq!(body["wings"], json!({ "count": 3, "used": 2, "free": 1 }));
    assert_eq!(body["level"], 0);
    let (_, info) = get(&harness, &owner_s, &format!("/billing/servers/{server}")).await;
    assert_eq!(
        (info["count"].as_u64(), info["level"].as_u64()),
        (Some(3), Some(0)),
        "{info}"
    );

    // one more: level 1 again from the 2 left
    give_wings(&harness, &owner_s, &owner, &server, 1).await;
    assert_eq!(level(server.clone()).await, 1);

    // turned off, the Wings count for the level again
    let (status, body) = delete(
        &harness,
        &owner_s,
        &format!("/servers/{server}/perks/server_tag"),
    )
    .await;
    assert_eq!(status, Status::Ok, "{body}");
    assert_eq!(body["chosen"], json!([]));
    assert_eq!(body["wings"], json!({ "count": 4, "used": 0, "free": 4 }));
    assert_eq!(level(server.clone()).await, 1);
}

/// The store closed (self-hosted or billing off): every perk is active and
/// free once the tag is chosen, and every badge is allowed
#[rocket::async_test]
async fn with_the_store_closed_every_perk_is_free() {
    let harness = TestHarness::new().await;
    let (_, owner_s, owner) = harness.new_user().await;
    let server = own_server(&harness, &owner).await;
    let (status, body) = perk_on(&harness, &owner_s, &server, "badges_pets").await;
    assert_eq!(
        (status, error_type(&body)),
        (Status::Forbidden, "PerkRequired"),
        "{body}"
    );
    let (status, body) = perk_on(&harness, &owner_s, &server, "server_tag").await;
    assert_eq!(status, Status::Ok, "{body}");
    assert_eq!(body["active"].as_array().unwrap().len(), 5, "{body}");
    let (status, body) = set_tag(&harness, &owner_s, &server, "Z", "laurel", "#abcdef").await;
    assert_eq!(status, Status::Ok, "{body}");
    assert_eq!(body["tag"]["badge"], "laurel");
}

// ----- editing the tag ----------------------------------------------------------

#[rocket::async_test]
async fn the_tag_is_edited_by_managers_with_the_perk_and_checked() {
    let harness = store_open().await;
    let (_, owner_s, owner) = harness.new_user().await;
    let server = own_server(&harness, &owner).await;
    let (member_s, _) = member_of(&harness, &server).await;

    // without the perk
    let (status, body) = set_tag(&harness, &owner_s, &server, "ZZ", "shield", "#112233").await;
    assert_eq!(
        (status, error_type(&body)),
        (Status::Forbidden, "PerkRequired"),
        "{body}"
    );
    assert_eq!(body["perk"], "server_tag");

    give_wings(&harness, &owner_s, &owner, &server, 2).await;
    perk_on(&harness, &owner_s, &server, "server_tag").await;

    // members without Manage Server
    let (status, body) = set_tag(&harness, &member_s, &server, "ZZ", "shield", "#112233").await;
    assert_eq!(
        (status, error_type(&body)),
        (Status::Forbidden, "MissingPermission"),
        "{body}"
    );

    // the checks: length, characters, reserved words, badge, colour
    for (tag, badge, colour, field, reason) in [
        ("", "shield", "#112233", "tag", "length"),
        ("ABCDE", "shield", "#112233", "tag", "length"),
        ("A B", "shield", "#112233", "tag", "characters"),
        ("😀", "shield", "#112233", "tag", "characters"),
        ("adm", "shield", "#112233", "tag", "reserved"),
        ("ZZ", "cat", "#112233", "badge", "locked"),
        ("ZZ", "unicorn", "#112233", "badge", "unknown"),
        ("ZZ", "shield", "red", "colour", "characters"),
    ] {
        let (status, body) = set_tag(&harness, &owner_s, &server, tag, badge, colour).await;
        assert_eq!(status, Status::BadRequest, "{tag} {badge} {colour}: {body}");
        assert_eq!(error_type(&body), "ServerTagInvalid", "{body}");
        assert_eq!(
            (body["field"].as_str(), body["reason"].as_str()),
            (Some(field), Some(reason)),
            "{body}"
        );
    }

    // trimmed and upper-cased; the colour in lower case; symbols allowed
    let (status, body) = set_tag(&harness, &owner_s, &server, " z!# ", "crown", "#AABBCC").await;
    assert_eq!(status, Status::Ok, "{body}");
    assert_eq!(body["tag"]["tag"], "Z!#");
    assert_eq!(body["tag"]["badge"], "crown");
    assert_eq!(body["tag"]["colour"], "#aabbcc");
    assert!(body["tag"]["changed_at"].is_string(), "{body}");

    // the same tag again is no change; another one waits for the cooldown
    let (status, _) = set_tag(&harness, &owner_s, &server, "Z!#", "crown", "#aabbcc").await;
    assert_eq!(status, Status::Ok);
    let (status, body) = set_tag(&harness, &owner_s, &server, "NEW", "crown", "#aabbcc").await;
    assert_eq!(
        (status, error_type(&body)),
        (Status::Conflict, "ServerTagCooldown"),
        "{body}"
    );
    let wait = body["retry_after_secs"].as_u64().unwrap();
    assert!(wait > 3500 && wait <= 3600, "{body}");

    age_tag(&harness, &server).await;
    let (status, body) = set_tag(&harness, &owner_s, &server, "NEW", "crown", "#aabbcc").await;
    assert_eq!(status, Status::Ok, "{body}");
    assert_eq!(body["tag"]["tag"], "NEW");

    // removing needs Manage Server, not the perk, and never waits
    let path = format!("/servers/{server}");
    let (status, _) = patch(&harness, &member_s, &path, json!({ "remove": ["Tag"] })).await;
    assert_eq!(status, Status::Forbidden);
    let (status, body) = patch(&harness, &owner_s, &path, json!({ "remove": ["Tag"] })).await;
    assert_eq!(status, Status::Ok, "{body}");
    assert!(body.get("tag").is_none(), "{body}");
    assert!(harness
        .db
        .fetch_server(&server)
        .await
        .unwrap()
        .tag
        .is_none());
}

// ----- wearing it -----------------------------------------------------------------

#[rocket::async_test]
async fn members_wear_an_active_tag_beside_their_name() {
    let harness = store_open().await;
    let (_, owner_s, owner) = harness.new_user().await;
    let server = own_server(&harness, &owner).await;
    let (member_s, member) = member_of(&harness, &server).await;
    let (_, outsider_s, _) = harness.new_user().await;

    // no tag yet
    let (status, body) = wear(&harness, &member_s, &server).await;
    assert_eq!(
        (status, error_type(&body)),
        (Status::BadRequest, "ServerTagInvalid"),
        "{body}"
    );
    assert_eq!(
        (body["field"].as_str(), body["reason"].as_str()),
        (Some("server_tag"), Some("no_tag"))
    );

    give_wings(&harness, &owner_s, &owner, &server, 2).await;
    perk_on(&harness, &owner_s, &server, "server_tag").await;
    let (status, body) = set_tag(&harness, &owner_s, &server, "ZZ", "flame", "#112233").await;
    assert_eq!(status, Status::Ok, "{body}");

    // only members
    let (status, body) = wear(&harness, &outsider_s, &server).await;
    assert_eq!(
        (status, body["reason"].as_str()),
        (Status::BadRequest, Some("not_member")),
        "{body}"
    );

    let (status, me) = wear(&harness, &member_s, &server).await;
    assert_eq!(status, Status::Ok, "{me}");
    let expected = json!({ "server": server, "tag": "ZZ", "badge": "flame", "colour": "#112233" });
    assert_eq!(me["server_tag"], expected);
    // others see it on the user object
    let (_, seen) = get(&harness, &owner_s, &format!("/users/{}", member.id)).await;
    assert_eq!(seen["server_tag"], expected, "{seen}");

    // taken off
    let (status, me) = patch(
        &harness,
        &member_s,
        "/users/@me",
        json!({ "remove": ["ServerTag"] }),
    )
    .await;
    assert_eq!(status, Status::Ok, "{me}");
    assert!(me.get("server_tag").is_none(), "{me}");
    assert!(worn(&harness, &member).await.is_none());
}

#[rocket::async_test]
async fn a_change_or_removal_takes_the_tag_off_every_wearer() {
    let harness = store_open().await;
    let (server, owner_s, _, _) = tagged_server(&harness).await;
    let (member_s, member) = member_of(&harness, &server).await;
    wear(&harness, &member_s, &server).await;
    assert!(worn(&harness, &member).await.is_some());

    age_tag(&harness, &server).await;
    let (status, body) = set_tag(&harness, &owner_s, &server, "ZZ", "shield", "#445566").await;
    assert_eq!(status, Status::Ok, "{body}");
    assert!(
        worn(&harness, &member).await.is_none(),
        "a new colour: chosen again"
    );

    // wearing the new look; the removal takes it off too
    let (_, me) = wear(&harness, &member_s, &server).await;
    assert_eq!(me["server_tag"]["colour"], "#445566");
    patch(
        &harness,
        &owner_s,
        &format!("/servers/{server}"),
        json!({ "remove": ["Tag"] }),
    )
    .await;
    assert!(worn(&harness, &member).await.is_none());
}

#[rocket::async_test]
async fn leaving_or_being_kicked_takes_the_tag_off() {
    let harness = store_open().await;
    let (server, owner_s, _, _) = tagged_server(&harness).await;
    let (member_s, member) = member_of(&harness, &server).await;
    let (other_s, other) = member_of(&harness, &server).await;
    wear(&harness, &member_s, &server).await;
    wear(&harness, &other_s, &server).await;
    assert!(worn(&harness, &other).await.is_some());

    let (status, _) = delete(&harness, &member_s, &format!("/servers/{server}")).await;
    assert_eq!(status, Status::NoContent);
    assert!(worn(&harness, &member).await.is_none());

    let (status, body) = delete(
        &harness,
        &owner_s,
        &format!("/servers/{server}/members/{}", other.id),
    )
    .await;
    assert_eq!(status, Status::NoContent, "{body}");
    assert!(worn(&harness, &other).await.is_none());
}

#[rocket::async_test]
async fn deleting_the_server_takes_the_tag_off_everyone() {
    let harness = store_open().await;
    let (server, owner_s, _, _) = tagged_server(&harness).await;
    let (member_s, member) = member_of(&harness, &server).await;
    wear(&harness, &member_s, &server).await;
    assert!(worn(&harness, &member).await.is_some());
    // the owner deletes it with an MFA ticket
    let ticket = revolt_database::MFATicket::new(owner_s.user_id.clone(), true);
    ticket.save(&harness.db).await.unwrap();
    let response = harness
        .client
        .delete(format!("/servers/{server}"))
        .header(Header::new("x-session-token", owner_s.token.clone()))
        .header(Header::new("x-mfa-ticket", ticket.token.clone()))
        .dispatch()
        .await;
    assert_eq!(response.status(), Status::NoContent);
    assert!(worn(&harness, &member).await.is_none());
}

#[rocket::async_test]
async fn the_perk_lapsing_takes_the_tag_off_and_keeps_it_stored() {
    let harness = store_open().await;
    let (server, owner_s, owner, wings) = tagged_server(&harness).await;
    let (member_s, member) = member_of(&harness, &server).await;
    wear(&harness, &member_s, &server).await;
    assert!(worn(&harness, &member).await.is_some());

    // one Wing taken back: 1 left, the tag is no longer paid for
    unplace(&harness, &owner_s, &wings[..1]).await;
    assert!(worn(&harness, &member).await.is_none());
    let stored = harness.db.fetch_server(&server).await.unwrap();
    assert_eq!(stored.tag.as_ref().unwrap().tag, "ZZ", "the tag is kept");
    assert_eq!(
        stored.perks,
        vec!["server_tag".to_string()],
        "and stays chosen"
    );
    let (_, perks) = get(&harness, &owner_s, &format!("/servers/{server}/perks")).await;
    assert_eq!(perks["active"], json!([]), "{perks}");
    let (status, body) = wear(&harness, &member_s, &server).await;
    assert_eq!(
        (status, body["reason"].as_str()),
        (Status::BadRequest, Some("no_tag")),
        "{body}"
    );

    // back with a Wing; turning the perk off stops it again
    give_wings(&harness, &owner_s, &owner, &server, 1).await;
    let (status, body) = wear(&harness, &member_s, &server).await;
    assert_eq!(status, Status::Ok, "{body}");
    delete(
        &harness,
        &owner_s,
        &format!("/servers/{server}/perks/server_tag"),
    )
    .await;
    assert!(worn(&harness, &member).await.is_none());
}

// ----- badge packs -----------------------------------------------------------------

#[rocket::async_test]
async fn a_pack_needs_the_tag_and_its_badge_falls_back_when_it_lapses() {
    let harness = store_open().await;
    let (_, owner_s, owner) = harness.new_user().await;
    let server = own_server(&harness, &owner).await;
    let wings = give_wings(&harness, &owner_s, &owner, &server, 5).await;

    let (status, body) = perk_on(&harness, &owner_s, &server, "badges_pets").await;
    assert_eq!(
        (status, error_type(&body)),
        (Status::Forbidden, "PerkRequired"),
        "{body}"
    );
    assert_eq!(body["perk"], "server_tag");

    perk_on(&harness, &owner_s, &server, "server_tag").await;
    // a pack badge before its pack is on
    let (status, body) = set_tag(&harness, &owner_s, &server, "PET", "cat", "#112233").await;
    assert_eq!(
        (status, body["reason"].as_str()),
        (Status::BadRequest, Some("locked")),
        "{body}"
    );

    let (status, body) = perk_on(&harness, &owner_s, &server, "badges_pets").await;
    assert_eq!(status, Status::Ok, "{body}");
    assert_eq!(body["active"], json!(["server_tag", "badges_pets"]));
    assert_eq!(body["wings"], json!({ "count": 5, "used": 5, "free": 0 }));
    let (status, body) = set_tag(&harness, &owner_s, &server, "PET", "cat", "#112233").await;
    assert_eq!(status, Status::Ok, "{body}");

    // another pack costs more than is free
    let (status, body) = perk_on(&harness, &owner_s, &server, "badges_critters").await;
    assert_eq!(
        (status, error_type(&body)),
        (Status::Forbidden, "NotEnoughWings"),
        "{body}"
    );
    assert_eq!(
        (body["needed"].as_u64(), body["free"].as_u64()),
        (Some(2), Some(0))
    );

    let (member_s, member) = member_of(&harness, &server).await;
    let (_, me) = wear(&harness, &member_s, &server).await;
    assert_eq!(me["server_tag"]["badge"], "cat", "{me}");

    // a Wing less: the pack lapses, the wearer keeps the tag with a shield
    unplace(&harness, &owner_s, &wings[..1]).await;
    let copy = worn(&harness, &member).await.expect("still worn");
    assert_eq!((copy.tag.as_str(), copy.badge.as_str()), ("PET", "shield"));
    assert_eq!(
        harness
            .db
            .fetch_server(&server)
            .await
            .unwrap()
            .tag
            .unwrap()
            .badge,
        "cat"
    );
    // the card shows the shield too
    let (_, card) = get(&harness, &member_s, &format!("/servers/{server}/profile")).await;
    assert_eq!(card["tag"]["badge"], "shield", "{card}");

    // back with the Wing: the cat is back in place, nobody chose again
    give_wings(&harness, &owner_s, &owner, &server, 1).await;
    assert_eq!(worn(&harness, &member).await.unwrap().badge, "cat");

    // turning the tag off turns the packs off too
    let (_, body) = delete(
        &harness,
        &owner_s,
        &format!("/servers/{server}/perks/server_tag"),
    )
    .await;
    assert_eq!(body["chosen"], json!([]), "{body}");
    assert!(worn(&harness, &member).await.is_none());
}

#[rocket::async_test]
async fn the_order_of_the_perks_decides_which_stays() {
    let harness = store_open().await;
    let (_, owner_s, owner) = harness.new_user().await;
    let server = own_server(&harness, &owner).await;
    let wings = give_wings(&harness, &owner_s, &owner, &server, 7).await;
    for perk in ["server_tag", "badges_pets", "badges_critters"] {
        let (status, body) = perk_on(&harness, &owner_s, &server, perk).await;
        assert_eq!(status, Status::Ok, "{perk}: {body}");
    }

    // 5 Wings: the tag (2) and the pets (3), first in the list
    unplace(&harness, &owner_s, &wings[..2]).await;
    let (_, perks) = get(&harness, &owner_s, &format!("/servers/{server}/perks")).await;
    assert_eq!(
        perks["active"],
        json!(["server_tag", "badges_pets"]),
        "{perks}"
    );
    assert_eq!(
        perks["chosen"],
        json!(["server_tag", "badges_pets", "badges_critters"])
    );

    // reordered: the critters (2) come first and the pets (3) no longer fit
    let path = format!("/servers/{server}/perks");
    let order = json!({ "order": ["server_tag", "badges_critters", "badges_pets"] });
    let (status, body) = put(&harness, &owner_s, &path, Some(order.clone())).await;
    assert_eq!(status, Status::Ok, "{body}");
    assert_eq!(
        body["active"],
        json!(["server_tag", "badges_critters"]),
        "{body}"
    );
    assert_eq!(body["wings"], json!({ "count": 5, "used": 4, "free": 1 }));
    assert_eq!(body["level"], 0);

    // only the same set
    for order in [
        json!(["server_tag", "badges_critters"]),
        json!([
            "server_tag",
            "badges_critters",
            "badges_pets",
            "badges_flex"
        ]),
        json!(["server_tag", "badges_critters", "badges_critters"]),
    ] {
        let (status, body) = put(&harness, &owner_s, &path, Some(json!({ "order": order }))).await;
        assert_eq!(
            (status, error_type(&body)),
            (Status::BadRequest, "InvalidOperation"),
            "{order}: {body}"
        );
    }
    let (member_s, _) = member_of(&harness, &server).await;
    let (status, _) = put(&harness, &member_s, &path, Some(order)).await;
    assert_eq!(status, Status::Forbidden);
}

// ----- the card and joining from it ----------------------------------------------------

#[rocket::async_test]
async fn the_card_shows_to_anyone_while_the_tag_is_active() {
    let harness = store_open().await;
    let (_, owner_s, owner) = harness.new_user().await;
    let server = own_server(&harness, &owner).await;
    let (_, outsider_s, _) = harness.new_user().await;
    let path = format!("/servers/{server}/profile");

    // no tag: members only
    let (status, _) = get(&harness, &outsider_s, &path).await;
    assert_eq!(status, Status::NotFound);
    let (status, card) = get(&harness, &owner_s, &path).await;
    assert_eq!(status, Status::Ok, "{card}");
    assert_eq!(card["member"], true);
    assert!(card.get("tag").is_none(), "{card}");

    give_wings(&harness, &owner_s, &owner, &server, 2).await;
    perk_on(&harness, &owner_s, &server, "server_tag").await;
    set_tag(&harness, &owner_s, &server, "ZZ", "shield", "#112233").await;
    let (status, card) = get(&harness, &outsider_s, &path).await;
    assert_eq!(status, Status::Ok, "{card}");
    assert_eq!(card["_id"], server.as_str());
    assert_eq!(card["name"], "Test Server");
    assert_eq!(card["member"], false);
    assert_eq!(card["access"], "Open");
    assert_eq!(
        card["tag"],
        json!({ "server": server, "tag": "ZZ", "badge": "shield", "colour": "#112233" })
    );
    assert!(card["member_count"].is_u64(), "{card}");
}

#[rocket::async_test]
async fn the_card_joins_by_server_id_as_the_server_allows() {
    let harness = store_open().await;
    let (_, owner_s, owner) = harness.new_user().await;
    let server = own_server(&harness, &owner).await;
    let (_, joiner_s, joiner) = harness.new_user().await;
    let join_path = format!("/invites/{server}");
    let server_path = format!("/servers/{server}");

    // neither on Discover nor with an active tag: no such invite
    let (status, _) = call(&harness, &joiner_s, Method::Post, &join_path, None).await;
    assert_eq!(status, Status::NotFound);

    give_wings(&harness, &owner_s, &owner, &server, 2).await;
    perk_on(&harness, &owner_s, &server, "server_tag").await;
    set_tag(&harness, &owner_s, &server, "ZZ", "shield", "#112233").await;

    // Approval: a join request
    let (status, body) = patch(
        &harness,
        &owner_s,
        &server_path,
        json!({ "access": "Approval" }),
    )
    .await;
    assert_eq!(status, Status::Ok, "{body}");
    let (status, body) = call(&harness, &joiner_s, Method::Post, &join_path, None).await;
    assert_eq!(status, Status::Ok, "{body}");
    assert_eq!(body["type"], "JoinRequest", "{body}");
    assert!(harness.db.fetch_member(&server, &joiner.id).await.is_err());

    // Locked: refused
    let (status, body) = patch(
        &harness,
        &owner_s,
        &server_path,
        json!({ "access": "Locked" }),
    )
    .await;
    assert_eq!(status, Status::Ok, "{body}");
    let (status, _) = call(&harness, &joiner_s, Method::Post, &join_path, None).await;
    assert_eq!(status, Status::NotFound);

    // Open: joined
    let (status, body) = patch(
        &harness,
        &owner_s,
        &server_path,
        json!({ "access": "Open" }),
    )
    .await;
    assert_eq!(status, Status::Ok, "{body}");
    let (status, body) = call(&harness, &joiner_s, Method::Post, &join_path, None).await;
    assert_eq!(status, Status::Ok, "{body}");
    assert_eq!(body["type"], "Server", "{body}");
    assert!(harness.db.fetch_member(&server, &joiner.id).await.is_ok());
}

// ----- the tags you can wear ---------------------------------------------------------------

#[rocket::async_test]
async fn you_can_wear_the_active_tags_of_your_servers() {
    let harness = store_open().await;
    let (tagged, _, _, _) = tagged_server(&harness).await;
    let (other, _, _, _) = tagged_server(&harness).await;
    let (_, _, plain_owner) = harness.new_user().await;
    let plain = own_server(&harness, &plain_owner).await;

    let (_, me_s, me) = harness.new_user().await;
    for server in [&tagged, &plain] {
        let server = harness.db.fetch_server(server).await.unwrap();
        Member::create(&harness.db, &server, &me, None)
            .await
            .unwrap();
    }
    let (status, list) = get(&harness, &me_s, "/users/@me/server_tags").await;
    assert_eq!(status, Status::Ok, "{list}");
    let list = list.as_array().unwrap();
    assert_eq!(list.len(), 1, "only the tagged server I am in: {list:?}");
    assert_eq!(list[0]["server"], tagged.as_str());
    assert_eq!(list[0]["server_name"], "Test Server");
    assert_eq!(
        (
            list[0]["tag"].as_str(),
            list[0]["badge"].as_str(),
            list[0]["colour"].as_str()
        ),
        (Some("ZZ"), Some("shield"), Some("#112233"))
    );
    assert!(list.iter().all(|item| item["server"] != other.as_str()));
}
