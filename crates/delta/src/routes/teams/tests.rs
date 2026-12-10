//! Teams (proposal 0008) through the API: creating, joining, roles, the
//! captaincy, Wings and the caps of each level, blocks, the team chat, the
//! tag beside names, Discover and the check tournaments call. Staff actions
//! are in `staff/test_player_teams.rs`. The test config keeps the store
//! closed with `level_3_when_store_closed = false`, so a team's level comes
//! from the Wings given to it (staff-given Wings count with the store
//! closed).

use iso8601_timestamp::{Duration, Timestamp};
use revolt_database::{
    Channel, Database, Member, RelationshipStatus, Session, TeamMembership, User,
};
use revolt_models::v0::{self, TeamRole};
use rocket::http::{ContentType, Header, Method, Status};
use serde_json::{json, Value};

use crate::util::test::TestHarness;

// ----- helpers ---------------------------------------------------------------

async fn call(
    harness: &TestHarness,
    session: Option<&Session>,
    method: Method,
    path: &str,
    body: Option<Value>,
) -> (Status, Value) {
    let mut request = harness.client.req(method, path.to_string());
    if let Some(session) = session {
        request = request.header(Header::new("x-session-token", session.token.clone()));
    }
    if let Some(body) = body {
        request = request.header(ContentType::JSON).body(body.to_string());
    }
    let response = request.dispatch().await;
    let status = response.status();
    let text = response.into_string().await.unwrap_or_default();
    (status, serde_json::from_str(&text).unwrap_or(Value::Null))
}

async fn get(harness: &TestHarness, session: &Session, path: &str) -> (Status, Value) {
    call(harness, Some(session), Method::Get, path, None).await
}

async fn post(harness: &TestHarness, session: &Session, path: &str, body: Value) -> (Status, Value) {
    call(harness, Some(session), Method::Post, path, Some(body)).await
}

async fn patch(harness: &TestHarness, session: &Session, path: &str, body: Value) -> (Status, Value) {
    call(harness, Some(session), Method::Patch, path, Some(body)).await
}

async fn delete(
    harness: &TestHarness,
    session: &Session,
    path: &str,
    body: Option<Value>,
) -> (Status, Value) {
    call(harness, Some(session), Method::Delete, path, body).await
}

fn error_type(body: &Value) -> &str {
    body["type"].as_str().unwrap_or("")
}

/// A server the person owns and is a member of; its id
async fn home(harness: &TestHarness, session: &Session) -> String {
    let user = harness.db.fetch_user(&session.user_id).await.unwrap();
    let (server, _) = harness.new_server(&user).await;
    Member::create(&harness.db, &server, &user, None).await.unwrap();
    server.id
}

/// A new team's body with a home server the person is in
async fn homed(harness: &TestHarness, session: &Session, mut body: Value) -> Value {
    body["server"] = json!(home(harness, session).await);
    body
}

/// Hand a server to `to` the way its owner does (with an MFA ticket)
async fn transfer_server(harness: &TestHarness, owner: &Session, server: &str, to: &str) -> (Status, Value) {
    let ticket = revolt_database::MFATicket::new(owner.user_id.clone(), true);
    ticket.save(&harness.db).await.unwrap();
    let response = harness
        .client
        .patch(format!("/servers/{server}"))
        .header(ContentType::JSON)
        .header(Header::new("x-session-token", owner.token.clone()))
        .header(Header::new("x-mfa-ticket", ticket.token.clone()))
        .body(json!({ "owner": to }).to_string())
        .dispatch()
        .await;
    let status = response.status();
    (status, response.into_json::<Value>().await.unwrap_or(Value::Null))
}

/// Put a team on another server straight in the database, as teams made
/// before one team per server (26.4 and earlier) may be
async fn rehome(db: &Database, team: &str, server: &str) {
    let mut stored = db.fetch_team(team).await.unwrap();
    stored.server = Some(server.to_string());
    db.save_team(&stored).await.unwrap();
}

/// A team made through the API; its id
async fn new_team(harness: &TestHarness, session: &Session, name: &str, tag: &str) -> String {
    let body = homed(harness, session, json!({ "name": name, "tag": tag })).await;
    let (status, body) = post(harness, session, "/teams", body).await;
    assert_eq!(status, Status::Ok, "{body}");
    body["_id"].as_str().unwrap().to_string()
}

/// A team made through the API on `server`; its id
async fn new_team_at(harness: &TestHarness, session: &Session, name: &str, tag: &str, server: &str) -> String {
    let (status, body) =
        post(harness, session, "/teams", json!({ "name": name, "tag": tag, "server": server })).await;
    assert_eq!(status, Status::Ok, "{body}");
    body["_id"].as_str().unwrap().to_string()
}

/// Invite and accept through the API
async fn bring_in(
    harness: &TestHarness,
    leader: &Session,
    team: &str,
    session: &Session,
    user: &User,
) {
    let (status, body) =
        post(harness, leader, &format!("/teams/{team}/invites"), json!({ "user": user.id })).await;
    assert_eq!(status, Status::Ok, "{body}");
    let id = body["_id"].as_str().unwrap().to_string();
    let (status, body) = post(harness, session, &format!("/team-requests/{id}/accept"), json!({})).await;
    assert_eq!(status, Status::Ok, "{body}");
}

/// `n` people put straight into a team (no chat, no requests): for caps
async fn fill(harness: &TestHarness, team: &str, n: usize) {
    for _ in 0..n {
        let (_, _, user) = harness.new_user().await;
        harness
            .db
            .save_team_membership(&TeamMembership::new(team, &user.id, TeamRole::Member))
            .await
            .unwrap();
    }
    harness.db.refresh_team_member_count(team).await.unwrap();
}

/// Wings given by staff to a person (they count while the store is closed),
/// not placed yet; their ids
async fn grant_wings(db: &Database, user: &str, n: usize) -> Vec<String> {
    let now = Timestamp::now_utc();
    let mut ids = vec![];
    for _ in 0..n {
        let id = format!("grant-{}", TestHarness::rand_string());
        db.ensure_supercharge(&revolt_database::Supercharge {
            id: id.clone(),
            user_id: user.to_string(),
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
        ids.push(id);
    }
    ids
}

/// A member gives `n` Wings to the team through the API
async fn give_wings(harness: &TestHarness, session: &Session, user: &User, team: &str, n: usize) {
    for id in grant_wings(&harness.db, &user.id, n).await {
        let (status, body) = post(
            harness,
            session,
            "/billing/supercharges",
            json!({ "team": team, "supercharge": id }),
        )
        .await;
        assert_eq!(status, Status::Ok, "{body}");
    }
}

/// Put a team straight at a level (its Wings state), for tests about what a
/// level allows rather than about giving Wings
async fn set_level(db: &Database, team: &str, level: u32) {
    // one team level (2 Wings): anything above it is the same level
    let level = level.min(1);
    let count = [0, 2][level as usize];
    db.set_team_wings(team, &v0::ServerSupercharge { count, level })
        .await
        .unwrap();
}

async fn block(db: &Database, blocker: &User, blocked: &User) {
    let mut blocker = db.fetch_user(&blocker.id).await.unwrap();
    let mut blocked = db.fetch_user(&blocked.id).await.unwrap();
    #[allow(clippy::disallowed_methods)]
    blocker
        .apply_relationship(
            db,
            &mut blocked,
            RelationshipStatus::Blocked,
            RelationshipStatus::BlockedOther,
        )
        .await
        .unwrap();
}

async fn chat_people(db: &Database, team: &str) -> Vec<String> {
    let team = db.fetch_team(team).await.unwrap();
    match db.fetch_channel(team.chat.as_deref().unwrap()).await.unwrap() {
        Channel::Group { recipients, .. } => recipients,
        other => panic!("not a group: {other:?}"),
    }
}

async fn role_of(db: &Database, team: &str, user: &str) -> Option<TeamRole> {
    db.fetch_team_membership(team, user).await.ok().map(|m| m.role)
}

/// Make this person the platform's owner (an active Owner grant)
async fn make_owner(db: &Database, user: &User) {
    let grant = revolt_database::StaffGrant {
        id: user.id.clone(),
        roles: vec![revolt_database::StaffRole::Owner],
        disabled: false,
        expires_at: None,
        last_totp_step: 0,
        version: 1,
        updated_at: revolt_database::staff_now(),
        updated_by: "test".to_string(),
        active_since: None,
        activated_by: None,
    };
    assert!(db.save_staff_grant(&grant, None).await.unwrap());
}
// ----- creating ---------------------------------------------------------------

#[rocket::async_test]
async fn a_team_has_a_unique_name_and_no_reserved_words() {
    let harness = TestHarness::new().await;
    let (_, alice_s, alice) = harness.new_user().await;
    let (_, bob_s, _) = harness.new_user().await;

    let body = homed(
        &harness,
        &alice_s,
        json!({
            "name": "  Desert   Falcons ",
            "tag": "fal",
            "description": "We play every evening",
            "games": ["Valorant", "valorant", "EA FC"],
            "languages": ["ar", "en"],
            "region": "Levant"
        }),
    )
    .await;
    let (status, team) = post(&harness, &alice_s, "/teams", body).await;
    assert_eq!(status, Status::Ok, "{team}");
    assert_eq!(team["name"], "Desert Falcons");
    assert_eq!(team["tag"], "FAL");
    assert_eq!(team["captain"], alice.id.as_str());
    assert_eq!(team["games"], json!(["Valorant", "EA FC"]));
    assert_eq!(team["member_count"], 1);
    assert_eq!(team["perks"]["level"], 0);
    assert_eq!(team["perks"]["wings"], 0);
    assert_eq!(team["perks"]["limits"]["team_members"], 10);
    assert_eq!(team["perks"]["limits"]["team_cocaptains"], 1);
    let id = team["_id"].as_str().unwrap();
    assert!(team["chat"].is_string(), "the captain sees the chat");
    assert_eq!(role_of(&harness.db, id, &alice.id).await, Some(TeamRole::Captain));
    assert_eq!(chat_people(&harness.db, id).await, vec![alice.id.clone()]);

    // the same name in other capitals and spacing is taken
    let bob_home = home(&harness, &bob_s).await;
    let (status, body) = post(
        &harness,
        &bob_s,
        "/teams",
        json!({ "name": "DESERT falcons", "tag": "FAL", "server": bob_home }),
    )
    .await;
    assert_eq!(status, Status::Conflict, "{body}");
    assert_eq!(error_type(&body), "TeamNameTaken");

    // tags may repeat
    let (status, body) = post(
        &harness,
        &bob_s,
        "/teams",
        json!({ "name": "Night Owls", "tag": "FAL", "server": bob_home }),
    )
    .await;
    assert_eq!(status, Status::Ok, "{body}");

    // names and tags kept for Zrzur, and broken ones (on a server of bob's
    // without a team: one team per server)
    let spare = home(&harness, &bob_s).await;
    for (name, tag, field, reason) in [
        ("Zrzur Esports", "ZE", "name", "reserved"),
        ("Official Squad", "OS", "name", "reserved"),
        ("زرزور", "ZZ", "name", "reserved"),
        ("Good Name", "ZRZ", "tag", "reserved"),
        ("Good Name", "A", "tag", "length"),
        ("Good Name", "A-B", "tag", "characters"),
        ("<b>Bold</b>", "BB", "name", "characters"),
    ] {
        let (status, body) = post(
            &harness,
            &bob_s,
            "/teams",
            json!({ "name": name, "tag": tag, "server": spare }),
        )
        .await;
        assert_eq!(status, Status::BadRequest, "{name} / {tag}: {body}");
        assert_eq!(error_type(&body), "TeamInvalid", "{body}");
        assert_eq!(body["field"], field, "{body}");
        assert_eq!(body["reason"], reason, "{body}");
    }

    // others see the page, but not the chat
    let (status, seen) = get(&harness, &bob_s, &format!("/teams/{id}")).await;
    assert_eq!(status, Status::Ok);
    assert!(seen.get("chat").is_none(), "{seen}");
    assert_eq!(seen["name"], "Desert Falcons");

    // bots read teams but never make one
    let (bot, _) = harness.new_bot(&alice).await;
    let response = harness
        .client
        .get(format!("/teams/{id}"))
        .header(Header::new("x-bot-token", bot.token.clone()))
        .dispatch()
        .await;
    assert_eq!(response.status(), Status::Ok);
    let response = harness
        .client
        .post("/teams")
        .header(ContentType::JSON)
        .header(Header::new("x-bot-token", bot.token.clone()))
        // a full body, so the refusal is for being a bot
        .body(
            json!({ "name": "Bot Team", "tag": "BOT1", "server": "01HZZZZZZZZZZZZZZZZZZZZZZZ" })
                .to_string(),
        )
        .dispatch()
        .await;
    assert_eq!(response.status(), Status::BadRequest);
}

// ----- joining ------------------------------------------------------------------

#[rocket::async_test]
async fn invites_and_applications_with_a_week_after_a_refusal() {
    let harness = TestHarness::new().await;
    let (_, cap_s, _) = harness.new_user().await;
    let (_, bob_s, bob) = harness.new_user().await;
    let (_, cleo_s, cleo) = harness.new_user().await;
    let team = new_team(&harness, &cap_s, "Sand Storm", "SND").await;

    // an invite shows in the person's list and they decline it
    let (status, invite) =
        post(&harness, &cap_s, &format!("/teams/{team}/invites"), json!({ "user": bob.id, "message": "Join us" })).await;
    assert_eq!(status, Status::Ok, "{invite}");
    assert_eq!(invite["kind"], "Invite");
    assert_eq!(invite["status"], "Pending");
    let invite_id = invite["_id"].as_str().unwrap().to_string();
    let (status, body) = post(&harness, &cap_s, &format!("/teams/{team}/invites"), json!({ "user": bob.id })).await;
    assert_eq!((status, body["reason"].as_str()), (Status::Conflict, Some("pending")), "{body}");
    // ...and waits in their messages, from the Zrzur account, with the way to it
    let zrzur = revolt_database::official_account(&harness.db, revolt_database::OfficialAccount::Zrzur)
        .await
        .unwrap();
    let dm = harness.db.find_direct_message_channel(&zrzur.id, &bob.id).await.unwrap();
    let last = harness.db.fetch_last_message(dm.id()).await.unwrap().expect("a message");
    let note = harness.db.fetch_message(&last).await.unwrap();
    let text = note.content.unwrap_or_default();
    assert!(text.contains("Sand Storm [SND]"), "{text}");
    assert!(text.contains(&format!("/team/{team}")), "{text}");
    let (_, mine) = get(&harness, &bob_s, "/users/@me/team-requests").await;
    assert_eq!(mine["requests"][0]["_id"], invite_id.as_str(), "{mine}");
    assert_eq!(mine["teams"][0]["_id"], team.as_str());
    let (status, body) = post(&harness, &bob_s, &format!("/team-requests/{invite_id}/decline"), json!({})).await;
    assert_eq!(status, Status::Ok, "{body}");
    assert_eq!(body["status"], "Refused");

    // the team cannot invite them again for 7 days
    let (status, body) = post(&harness, &cap_s, &format!("/teams/{team}/invites"), json!({ "user": bob.id })).await;
    assert_eq!(status, Status::Conflict, "{body}");
    assert_eq!(body["reason"], "refused_recently");
    let mut declined = harness.db.fetch_team_request(&invite_id).await.unwrap();
    declined.decided_at = Some(Timestamp::now_utc() - Duration::days(8));
    harness.db.save_team_request(&declined).await.unwrap();
    bring_in(&harness, &cap_s, &team, &bob_s, &bob).await;
    assert_eq!(role_of(&harness.db, &team, &bob.id).await, Some(TeamRole::Member));
    // a used invite cannot be answered again
    let (status, _) = post(&harness, &bob_s, &format!("/team-requests/{invite_id}/accept"), json!({})).await;
    assert_eq!(status, Status::Conflict);

    // applications only while recruiting, with one answer per question
    let (status, body) = post(&harness, &cleo_s, &format!("/teams/{team}/apply"), json!({ "message": "Hi" })).await;
    assert_eq!((status, body["reason"].as_str()), (Status::Conflict, Some("not_recruiting")), "{body}");
    let (status, body) = patch(
        &harness,
        &cap_s,
        &format!("/teams/{team}"),
        json!({ "recruiting": { "open": true, "games": ["Valorant"], "questions": ["Your rank?"] } }),
    )
    .await;
    assert_eq!(status, Status::Ok, "{body}");
    let (status, body) = post(&harness, &cleo_s, &format!("/teams/{team}/apply"), json!({ "answers": [] })).await;
    assert_eq!((status, body["reason"].as_str()), (Status::BadRequest, Some("count")), "{body}");
    let (status, application) = post(
        &harness,
        &cleo_s,
        &format!("/teams/{team}/apply"),
        json!({ "message": "I main Jett", "answers": ["Diamond"] }),
    )
    .await;
    assert_eq!(status, Status::Ok, "{application}");
    let application_id = application["_id"].as_str().unwrap().to_string();

    // a member cannot see or decide applications; the captain can
    let (status, _) = get(&harness, &bob_s, &format!("/teams/{team}/requests")).await;
    assert_eq!(status, Status::Forbidden);
    let (status, list) = get(&harness, &cap_s, &format!("/teams/{team}/requests")).await;
    assert_eq!(status, Status::Ok, "{list}");
    assert_eq!(list["requests"].as_array().unwrap().len(), 1, "{list}");
    assert_eq!(list["requests"][0]["answers"], json!(["Diamond"]));
    assert!(list["users"].as_array().unwrap().iter().any(|u| u["_id"] == cleo.id.as_str()));

    let (status, body) = post(
        &harness,
        &cap_s,
        &format!("/teams/{team}/requests/{application_id}/refuse"),
        json!({ "reason": "We need a support player" }),
    )
    .await;
    assert_eq!(status, Status::Ok, "{body}");
    assert_eq!(body["reason"], "We need a support player");
    let (status, body) = post(&harness, &cleo_s, &format!("/teams/{team}/apply"), json!({ "answers": ["Diamond"] })).await;
    assert_eq!((status, body["reason"].as_str()), (Status::Conflict, Some("refused_recently")), "{body}");

    // after the week they apply again and are accepted
    let mut refused = harness.db.fetch_team_request(&application_id).await.unwrap();
    refused.decided_at = Some(Timestamp::now_utc() - Duration::days(8));
    harness.db.save_team_request(&refused).await.unwrap();
    let (status, again) = post(&harness, &cleo_s, &format!("/teams/{team}/apply"), json!({ "answers": ["Immortal"] })).await;
    assert_eq!(status, Status::Ok, "{again}");
    let again_id = again["_id"].as_str().unwrap();
    let (status, body) = post(&harness, &cap_s, &format!("/teams/{team}/requests/{again_id}/accept"), json!({})).await;
    assert_eq!(status, Status::Ok, "{body}");
    assert_eq!(body["role"], "Member");
    assert_eq!(harness.db.fetch_team(&team).await.unwrap().member_count, 3);

    // a request that ran out (14 days) cannot be accepted
    let (_, _, dan) = harness.new_user().await;
    let (status, late) = post(&harness, &cap_s, &format!("/teams/{team}/invites"), json!({ "user": dan.id })).await;
    assert_eq!(status, Status::Ok, "{late}");
    let late_id = late["_id"].as_str().unwrap().to_string();
    let mut stored = harness.db.fetch_team_request(&late_id).await.unwrap();
    stored.created_at = Timestamp::now_utc() - Duration::days(15);
    harness.db.save_team_request(&stored).await.unwrap();
    let (_, dan_s) = harness.account_from_user(dan.id.clone()).await;
    let (status, body) = post(&harness, &dan_s, &format!("/team-requests/{late_id}/accept"), json!({})).await;
    assert_eq!((status, body["reason"].as_str()), (Status::Conflict, Some("expired")), "{body}");
    // and someone else's invite is not yours to answer
    let (status, _) = post(&harness, &bob_s, &format!("/team-requests/{late_id}/decline"), json!({})).await;
    assert_eq!(status, Status::NotFound);
}

// ----- roles ----------------------------------------------------------------------

#[rocket::async_test]
async fn what_the_captain_co_captains_and_members_may_do() {
    let harness = TestHarness::new().await;
    let (_, cap_s, cap) = harness.new_user().await;
    let (_, co_s, co) = harness.new_user().await;
    let (_, mem_s, mem) = harness.new_user().await;
    let (_, other_s, other) = harness.new_user().await;
    let (_, _, outsider) = harness.new_user().await;
    let team = new_team(&harness, &cap_s, "Red Lions", "RDL").await;
    bring_in(&harness, &cap_s, &team, &co_s, &co).await;
    bring_in(&harness, &cap_s, &team, &mem_s, &mem).await;
    bring_in(&harness, &cap_s, &team, &other_s, &other).await;

    // only the captain changes roles
    let (status, body) = patch(&harness, &mem_s, &format!("/teams/{team}/members/{}", co.id), json!({ "role": "CoCaptain" })).await;
    assert_eq!((status, error_type(&body)), (Status::Forbidden, "TeamRoleRequired"), "{body}");
    let (status, body) = patch(&harness, &cap_s, &format!("/teams/{team}/members/{}", co.id), json!({ "role": "CoCaptain" })).await;
    assert_eq!(status, Status::Ok, "{body}");
    assert_eq!(body["role"], "CoCaptain");
    let (status, body) = patch(&harness, &cap_s, &format!("/teams/{team}/members/{}", co.id), json!({ "role": "Captain" })).await;
    assert_eq!((status, body["reason"].as_str()), (Status::Conflict, Some("use_captain_route")), "{body}");

    // a free team has one co-captain; a second needs the team level (2 Wings)
    let (status, body) = patch(&harness, &cap_s, &format!("/teams/{team}/members/{}", other.id), json!({ "role": "CoCaptain" })).await;
    assert_eq!(status, Status::Forbidden, "{body}");
    assert_eq!(error_type(&body), "LevelRequired");
    assert_eq!(body["feature"], "team_cocaptains");
    assert_eq!(body["level"], 1);

    // a member does not invite or edit
    let (status, body) = post(&harness, &mem_s, &format!("/teams/{team}/invites"), json!({ "user": outsider.id })).await;
    assert_eq!((status, error_type(&body)), (Status::Forbidden, "TeamRoleRequired"), "{body}");
    let (status, _) = patch(&harness, &mem_s, &format!("/teams/{team}"), json!({ "description": "hi" })).await;
    assert_eq!(status, Status::Forbidden);

    // a co-captain invites, but edits nothing
    let (status, body) = post(&harness, &co_s, &format!("/teams/{team}/invites"), json!({ "user": outsider.id })).await;
    assert_eq!(status, Status::Ok, "{body}");
    let (status, _) = patch(&harness, &co_s, &format!("/teams/{team}"), json!({ "description": "hi" })).await;
    assert_eq!(status, Status::Forbidden);

    // a co-captain removes plain members, never the captain
    let (status, _) = delete(&harness, &co_s, &format!("/teams/{team}/members/{}", cap.id), None).await;
    assert_eq!(status, Status::Forbidden);
    let (status, body) = delete(&harness, &co_s, &format!("/teams/{team}/members/{}", mem.id), None).await;
    assert_eq!(status, Status::NoContent, "{body}");
    assert_eq!(role_of(&harness.db, &team, &mem.id).await, None);

    // a member cannot remove anyone, but leaves
    let (status, _) = delete(&harness, &other_s, &format!("/teams/{team}/members/{}", co.id), None).await;
    assert_eq!(status, Status::Forbidden);
    let (status, _) = delete(&harness, &other_s, &format!("/teams/{team}/members/@me"), None).await;
    assert_eq!(status, Status::NoContent);
    assert_eq!(role_of(&harness.db, &team, &other.id).await, None);

    // at the team level, a second co-captain; a co-captain cannot remove another
    set_level(&harness.db, &team, 1).await;
    bring_in(&harness, &cap_s, &team, &other_s, &other).await;
    let (status, body) = patch(&harness, &cap_s, &format!("/teams/{team}/members/{}", other.id), json!({ "role": "CoCaptain" })).await;
    assert_eq!(status, Status::Ok, "{body}");
    let (status, _) = delete(&harness, &co_s, &format!("/teams/{team}/members/{}", other.id), None).await;
    assert_eq!(status, Status::Forbidden);
    // the captain may
    let (status, _) = delete(&harness, &cap_s, &format!("/teams/{team}/members/{}", other.id), None).await;
    assert_eq!(status, Status::NoContent);

    // members list, for anyone signed in
    let (status, list) = get(&harness, &mem_s, &format!("/teams/{team}/members")).await;
    assert_eq!(status, Status::Ok, "{list}");
    assert_eq!(list["members"].as_array().unwrap().len(), 2);
    assert_eq!(list["users"].as_array().unwrap().len(), 2);

    // leaving with your own id works as `@me` does
    let (status, body) = delete(&harness, &co_s, &format!("/teams/{team}/members/{}", co.id), None).await;
    assert_eq!(status, Status::NoContent, "{body}");
    assert_eq!(role_of(&harness.db, &team, &co.id).await, None);
    assert!(!chat_people(&harness.db, &team).await.contains(&co.id));
    // and someone not in the team cannot "leave" it
    let (status, body) = delete(&harness, &co_s, &format!("/teams/{team}/members/@me"), None).await;
    assert_eq!((status, body["reason"].as_str()), (Status::Conflict, Some("not_member")), "{body}");
}

#[rocket::async_test]
async fn the_captain_hands_over_and_disbands() {
    let harness = TestHarness::new().await;
    let (_, cap_s, cap) = harness.new_user().await;
    let (_, bob_s, bob) = harness.new_user().await;
    let team = new_team(&harness, &cap_s, "Blue Wave", "BLU").await;
    bring_in(&harness, &cap_s, &team, &bob_s, &bob).await;

    // the captain cannot just leave
    let (status, body) = delete(&harness, &cap_s, &format!("/teams/{team}/members/@me"), None).await;
    assert_eq!((status, body["reason"].as_str()), (Status::Conflict, Some("captain_must_hand_over")), "{body}");
    // only the captain hands over, and only to the server's owner (the
    // captain of a server's team is its owner)
    let (status, _) = post(&harness, &bob_s, &format!("/teams/{team}/captain"), json!({ "user": bob.id })).await;
    assert_eq!(status, Status::Forbidden);
    let (status, body) = post(&harness, &cap_s, &format!("/teams/{team}/captain"), json!({ "user": bob.id })).await;
    assert_eq!((status, body["reason"].as_str()), (Status::Conflict, Some("captain_is_server_owner")), "{body}");

    // the server changes hands: its new owner is the captain at once
    let server = harness.db.fetch_team(&team).await.unwrap().server.unwrap();
    let stored_server = harness.db.fetch_server(&server).await.unwrap();
    Member::create(&harness.db, &stored_server, &bob, None).await.unwrap();
    let (status, body) = transfer_server(&harness, &cap_s, &server, &bob.id).await;
    assert_eq!(status, Status::Ok, "{body}");
    let (_, body) = get(&harness, &bob_s, &format!("/teams/{team}")).await;
    assert_eq!(body["captain"], bob.id.as_str(), "{body}");
    assert_eq!(role_of(&harness.db, &team, &bob.id).await, Some(TeamRole::Captain));
    assert_eq!(role_of(&harness.db, &team, &cap.id).await, Some(TeamRole::CoCaptain));
    let stored = harness.db.fetch_team(&team).await.unwrap();
    match harness.db.fetch_channel(stored.chat.as_deref().unwrap()).await.unwrap() {
        Channel::Group { owner, .. } => assert_eq!(owner, bob.id, "the chat follows the captaincy"),
        other => panic!("{other:?}"),
    }

    // the old captain may leave now
    let (status, _) = delete(&harness, &cap_s, &format!("/teams/{team}/members/@me"), None).await;
    assert_eq!(status, Status::NoContent);
    assert!(!chat_people(&harness.db, &team).await.contains(&cap.id));

    // disbanding asks for the name
    let (status, body) = delete(&harness, &bob_s, &format!("/teams/{team}"), Some(json!({ "name": "Blue" }))).await;
    assert_eq!((status, body["reason"].as_str()), (Status::Conflict, Some("confirm_name")), "{body}");
    let (status, body) = delete(&harness, &bob_s, &format!("/teams/{team}"), Some(json!({ "name": "blue wave" }))).await;
    assert_eq!(status, Status::NoContent, "{body}");
    let (status, _) = get(&harness, &bob_s, &format!("/teams/{team}")).await;
    assert_eq!(status, Status::NotFound);
    assert!(harness.db.fetch_channel(stored.chat.as_deref().unwrap()).await.is_err(), "the chat went too");
    assert!(harness.db.fetch_user_team_memberships(&bob.id).await.unwrap().is_empty());
}

// ----- limits ------------------------------------------------------------------------

#[rocket::async_test]
async fn a_person_is_in_at_most_three_teams() {
    let harness = TestHarness::new().await;
    let (_, ana_s, ana) = harness.new_user().await;
    let (_, cap_s, _) = harness.new_user().await;
    for (name, tag) in [("One Team", "ONE"), ("Two Team", "TWO"), ("Three Team", "THR")] {
        new_team(&harness, &ana_s, name, tag).await;
    }
    let body = homed(&harness, &ana_s, json!({ "name": "Four Team", "tag": "FOR" })).await;
    let (status, body) = post(&harness, &ana_s, "/teams", body).await;
    assert_eq!(status, Status::BadRequest, "{body}");
    assert_eq!(error_type(&body), "TooManyTeams");
    assert_eq!(body["max"], 3);

    // nor by an invite or an application
    let other = new_team(&harness, &cap_s, "Other Team", "OTH").await;
    let (status, invite) = post(&harness, &cap_s, &format!("/teams/{other}/invites"), json!({ "user": ana.id })).await;
    assert_eq!(status, Status::Ok, "{invite}");
    let id = invite["_id"].as_str().unwrap();
    let (status, body) = post(&harness, &ana_s, &format!("/team-requests/{id}/accept"), json!({})).await;
    assert_eq!((status, error_type(&body)), (Status::BadRequest, "TooManyTeams"), "{body}");
    patch(&harness, &cap_s, &format!("/teams/{other}"), json!({ "recruiting": { "open": true } })).await;
    let (status, body) = post(&harness, &ana_s, &format!("/teams/{other}/apply"), json!({})).await;
    assert_eq!((status, error_type(&body)), (Status::BadRequest, "TooManyTeams"), "{body}");
}

#[rocket::async_test]
async fn two_wings_unlock_everything_and_losing_them_keeps_everything() {
    let harness = TestHarness::new().await;
    let (_, cap_s, _) = harness.new_user().await;
    let team = new_team(&harness, &cap_s, "Cap Test", "CAP").await;
    fill(&harness, &team, 9).await; // 10 with the captain: the free cap

    // free: every paid look and the larger roster name the one team level
    let (_, eve_s, eve) = harness.new_user().await;
    let (status, body) = post(&harness, &cap_s, &format!("/teams/{team}/invites"), json!({ "user": eve.id })).await;
    assert_eq!(status, Status::Forbidden, "{body}");
    assert_eq!(error_type(&body), "LevelRequired");
    assert_eq!((body["feature"].as_str(), body["level"].as_u64()), (Some("team_members"), Some(1)));
    let (status, body) = patch(&harness, &cap_s, &format!("/teams/{team}"), json!({ "tag_badge": "crown" })).await;
    assert_eq!((status, error_type(&body)), (Status::Forbidden, "LevelRequired"), "{body}");
    assert_eq!((body["feature"].as_str(), body["level"].as_u64()), (Some("team_tag"), Some(1)));
    let (status, body) = patch(&harness, &cap_s, &format!("/teams/{team}"), json!({ "tag_colour": "#ff8800" })).await;
    assert_eq!((status, error_type(&body)), (Status::Forbidden, "LevelRequired"), "{body}");
    assert_eq!((body["feature"].as_str(), body["level"].as_u64()), (Some("team_tag_colour"), Some(1)));
    let two_questions = json!({ "recruiting": { "questions": ["One?", "Two?"] } });
    let (status, body) = patch(&harness, &cap_s, &format!("/teams/{team}"), two_questions.clone()).await;
    assert_eq!((status, body["feature"].as_str()), (Status::Forbidden, Some("team_questions")), "{body}");
    assert_eq!(body["level"], 1);

    // 2 Wings: the badge (only ids from the list), the colour, three
    // questions, 50 members, 5 co-captains and the highlight, all at once
    set_level(&harness.db, &team, 1).await;
    let (status, body) = patch(&harness, &cap_s, &format!("/teams/{team}"), json!({ "tag_badge": "nope" })).await;
    assert_eq!((status, body["field"].as_str(), body["reason"].as_str()), (Status::BadRequest, Some("tag_badge"), Some("unknown")), "{body}");
    let (status, body) = patch(&harness, &cap_s, &format!("/teams/{team}"), json!({ "tag_badge": "crown" })).await;
    assert_eq!(status, Status::Ok, "{body}");
    assert_eq!(body["tag_badge"], "crown");
    let (status, body) = patch(&harness, &cap_s, &format!("/teams/{team}"), two_questions).await;
    assert_eq!(status, Status::Ok, "{body}");
    assert_eq!(body["perks"]["level"], 1);
    assert_eq!(body["perks"]["limits"]["team_questions"], 3);
    bring_in(&harness, &cap_s, &team, &eve_s, &eve).await;
    assert_eq!(harness.db.fetch_team(&team).await.unwrap().member_count, 11);
    let (status, body) = patch(
        &harness,
        &cap_s,
        &format!("/teams/{team}"),
        json!({ "tag_colour": "#FF8800", "recruiting": { "open": true } }),
    )
    .await;
    assert_eq!(status, Status::Ok, "{body}");
    assert_eq!(body["tag_colour"], "#ff8800");
    assert_eq!(body["perks"]["limits"]["team_members"], 50);
    assert_eq!(body["perks"]["limits"]["team_cocaptains"], 5);
    assert_eq!(body["perks"]["limits"]["team_banner"], true);
    assert_eq!(body["perks"]["limits"]["team_animated_logo"], true);
    assert_eq!(body["featured"], true, "the highlight comes with the same 2 Wings: {body}");

    // the level table: one level at 2 Wings, so clients hard-code nothing
    let (_, body) = get(&harness, &cap_s, &format!("/teams/{team}/perks")).await;
    assert_eq!((body["level"].as_u64(), body["wings"].as_u64()), (Some(1), Some(2)), "{body}");
    let table: Vec<(u64, u64)> = body["levels"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| (l["level"].as_u64().unwrap(), l["wings"].as_u64().unwrap()))
        .collect();
    assert_eq!(table, vec![(0, 0), (1, 2)], "{body}");
    assert_eq!(body["levels"][1]["limits"]["team_tag"], true);
    assert_eq!(body["levels"][1]["limits"]["team_members"], 50);
    assert_eq!(body["levels"][1]["limits"]["team_featured"], true);
    let (_, body) = get(&harness, &eve_s, &format!("/teams/{team}")).await;
    assert_eq!(body["featured"], true, "{body}");
    assert!(body["perks"].get("levels").is_none(), "the table is only in /perks: {body}");

    // a count stored under the old thresholds (14 Wings at "level 3") is
    // read as the one level
    harness
        .db
        .set_team_wings(&team, &v0::ServerSupercharge { count: 14, level: 3 })
        .await
        .unwrap();
    let (_, body) = get(&harness, &cap_s, &format!("/teams/{team}/perks")).await;
    assert_eq!((body["level"].as_u64(), body["wings"].as_u64()), (Some(1), Some(14)), "{body}");

    // the level is lost: nobody is removed, nothing is deleted, the looks pause
    set_level(&harness.db, &team, 0).await;
    let (status, seen) = get(&harness, &eve_s, &format!("/teams/{team}")).await;
    assert_eq!(status, Status::Ok);
    assert_eq!(seen["member_count"], 11);
    assert!(seen.get("tag_colour").is_none(), "{seen}");
    assert!(seen.get("tag_badge").is_none(), "{seen}");
    assert!(seen.get("featured").is_none(), "{seen}");
    assert_eq!(seen["perks"]["level"], 0);
    assert_eq!(seen["recruiting"]["questions"].as_array().map(Vec::len), Some(2), "{seen}");
    let stored = harness.db.fetch_team(&team).await.unwrap();
    assert_eq!(stored.tag_colour.as_deref(), Some("#ff8800"), "kept for when the level is back");
    assert_eq!(stored.tag_badge.as_deref(), Some("crown"));
    let (_, _, fay) = harness.new_user().await;
    let (status, body) = post(&harness, &cap_s, &format!("/teams/{team}/invites"), json!({ "user": fay.id })).await;
    assert_eq!((status, error_type(&body)), (Status::Forbidden, "LevelRequired"), "{body}");

    // and with the level the cap is 50, then full whatever the level
    set_level(&harness.db, &team, 1).await;
    fill(&harness, &team, 39).await;
    assert_eq!(harness.db.fetch_team(&team).await.unwrap().member_count, 50);
    let (status, body) = post(&harness, &cap_s, &format!("/teams/{team}/invites"), json!({ "user": fay.id })).await;
    assert_eq!(status, Status::Forbidden, "{body}");
    assert_eq!(error_type(&body), "TeamFull");
    assert_eq!(body["max"], 50);
}

// ----- Wings ---------------------------------------------------------------------------

#[rocket::async_test]
async fn members_give_wings_and_the_level_rises_and_falls() {
    let harness = TestHarness::new().await;
    let (_, cap_s, cap) = harness.new_user().await;
    let (_, bob_s, bob) = harness.new_user().await;
    let (_, out_s, out) = harness.new_user().await;
    let team = new_team(&harness, &cap_s, "Wings Test", "WNG").await;
    bring_in(&harness, &cap_s, &team, &bob_s, &bob).await;

    // only members give Wings, and to one place at a time
    let ids = grant_wings(&harness.db, &out.id, 1).await;
    let (status, _) = post(&harness, &out_s, "/billing/supercharges", json!({ "team": team, "supercharge": ids[0] })).await;
    assert_eq!(status, Status::NotFound);
    let (status, _) = post(&harness, &cap_s, "/billing/supercharges", json!({})).await;
    assert_eq!(status, Status::BadRequest);

    // one Wing: still level 0; two: level 1 (the server threshold)
    give_wings(&harness, &cap_s, &cap, &team, 1).await;
    let (_, perks) = get(&harness, &bob_s, &format!("/teams/{team}/perks")).await;
    assert_eq!((perks["level"].as_u64(), perks["wings"].as_u64()), (Some(0), Some(1)), "{perks}");
    give_wings(&harness, &bob_s, &bob, &team, 1).await;
    let (_, perks) = get(&harness, &bob_s, &format!("/teams/{team}/perks")).await;
    assert_eq!((perks["level"].as_u64(), perks["wings"].as_u64()), (Some(1), Some(2)), "{perks}");
    assert_eq!(perks["limits"]["team_tag"], true);
    let stored = harness.db.fetch_team(&team).await.unwrap();
    assert_eq!(stored.wings.map(|w| (w.count, w.level)), Some((2, 1)));
    // who gives them
    let (status, info) = get(&harness, &bob_s, &format!("/billing/teams/{team}")).await;
    assert_eq!(status, Status::Ok, "{info}");
    assert_eq!((info["count"].as_u64(), info["level"].as_u64()), (Some(2), Some(1)));
    assert_eq!(info["superchargers"].as_array().map(Vec::len), Some(2));
    let (status, _) = get(&harness, &out_s, &format!("/billing/teams/{team}")).await;
    assert_eq!(status, Status::NotFound);

    // two Wings already unlock everything: five more change no level
    give_wings(&harness, &cap_s, &cap, &team, 5).await;
    let (_, body) = get(&harness, &cap_s, &format!("/teams/{team}")).await;
    assert_eq!((body["perks"]["level"].as_u64(), body["perks"]["wings"].as_u64()), (Some(1), Some(7)));

    // taking Wings back keeps the level while 2 are left; leaving takes yours with you
    let mine: Vec<String> = harness
        .db
        .fetch_supercharges_by_user(&cap.id)
        .await
        .unwrap()
        .into_iter()
        .map(|item| item.id)
        .collect();
    let (status, body) = patch(&harness, &cap_s, &format!("/billing/supercharges/{}", mine[0]), json!({ "unplace": true })).await;
    assert_eq!(status, Status::Ok, "{body}");
    assert_eq!(harness.db.fetch_team(&team).await.unwrap().wings.map(|w| (w.count, w.level)), Some((6, 1)));
    delete(&harness, &bob_s, &format!("/teams/{team}/members/@me"), None).await;
    assert_eq!(harness.db.fetch_team(&team).await.unwrap().wings.map(|w| (w.count, w.level)), Some((5, 1)));
    let bobs = harness.db.fetch_supercharges_by_user(&bob.id).await.unwrap();
    assert!(bobs.iter().all(|item| item.team_id.is_none()), "back to unplaced: {bobs:?}");

    // a Wing moves from the team to a server and back
    let (server, _) = harness.new_server(&cap).await;
    revolt_database::Member::create(&harness.db, &server, &cap, None).await.unwrap();
    let (status, body) = post(&harness, &cap_s, "/billing/supercharges", json!({ "server": server.id, "supercharge": mine[1] })).await;
    assert_eq!(status, Status::Ok, "{body}");
    assert_eq!(harness.db.fetch_team(&team).await.unwrap().wings.map(|w| w.count), Some(4));
    let moved = harness.db.fetch_supercharge(&mine[1]).await.unwrap();
    assert_eq!((moved.server_id.as_deref(), moved.team_id.as_deref()), (Some(server.id.as_str()), None));
    let (status, _) = post(&harness, &cap_s, "/billing/supercharges", json!({ "team": team, "supercharge": mine[1] })).await;
    assert_eq!(status, Status::Ok);
    assert_eq!(harness.db.fetch_team(&team).await.unwrap().wings.map(|w| w.count), Some(5));

    // disbanding hands every Wing back, unplaced
    let (status, _) = delete(&harness, &cap_s, &format!("/teams/{team}"), Some(json!({ "name": "Wings Test" }))).await;
    assert_eq!(status, Status::NoContent);
    let left = harness.db.fetch_supercharges_by_user(&cap.id).await.unwrap();
    assert!(left.iter().all(|item| item.team_id.is_none()), "{left:?}");
}

/// An edit writes only what it changed: made from a copy of the team read
/// before Wings arrived, it never puts back the old Wings count or level
#[rocket::async_test]
async fn an_edit_from_a_stale_copy_keeps_the_wings_and_level() {
    let harness = TestHarness::new().await;
    let (_, cap_s, cap) = harness.new_user().await;
    let team = new_team(&harness, &cap_s, "Stale Copy", "STL").await;
    // the copy an edit started from, before any Wings
    let stale = harness.db.fetch_team(&team).await.unwrap();
    assert!(stale.wings.is_none());

    give_wings(&harness, &cap_s, &cap, &team, 2).await;
    let wings = |t: &revolt_database::Team| t.wings.as_ref().map(|w| (w.count, w.level));
    assert_eq!(wings(&harness.db.fetch_team(&team).await.unwrap()), Some((2, 1)));

    // the edit lands after the Wings, from the old copy
    let mut edited = stale.clone();
    edited.description = Some("Written from an old copy".to_string());
    edited.updated_at = Timestamp::now_utc();
    revolt_database::save_team_changes(&harness.db, &stale, &edited).await.unwrap();
    let stored = harness.db.fetch_team(&team).await.unwrap();
    assert_eq!(stored.description.as_deref(), Some("Written from an old copy"));
    assert_eq!(wings(&stored), Some((2, 1)), "the Wings stay");
    assert_eq!(stored.member_count, 1);

    // the same through the API; removing a field clears only that field
    let (status, body) = patch(&harness, &cap_s, &format!("/teams/{team}"), json!({ "description": "Through the API" })).await;
    assert_eq!(status, Status::Ok, "{body}");
    assert_eq!((body["perks"]["level"].as_u64(), body["perks"]["wings"].as_u64()), (Some(1), Some(2)), "{body}");
    let (status, _) = patch(&harness, &cap_s, &format!("/teams/{team}"), json!({ "remove": ["Description"] })).await;
    assert_eq!(status, Status::Ok);
    let stored = harness.db.fetch_team(&team).await.unwrap();
    assert!(stored.description.is_none());
    assert_eq!(wings(&stored), Some((2, 1)));
    assert_eq!(stored.tag, "STL");
}

// ----- blocks --------------------------------------------------------------------------

#[rocket::async_test]
async fn blocked_people_cannot_invite_or_apply() {
    let harness = TestHarness::new().await;
    let (_, cap_s, cap) = harness.new_user().await;
    let (_, bob_s, bob) = harness.new_user().await;
    let (_, cleo_s, cleo) = harness.new_user().await;
    let team = new_team(&harness, &cap_s, "Block Test", "BLK").await;
    patch(&harness, &cap_s, &format!("/teams/{team}"), json!({ "recruiting": { "open": true } })).await;

    // bob blocked the captain: no invite to him, no application from him
    block(&harness.db, &bob, &cap).await;
    let (status, body) = post(&harness, &cap_s, &format!("/teams/{team}/invites"), json!({ "user": bob.id })).await;
    assert_eq!((status, error_type(&body)), (Status::Forbidden, "BlockedByOther"), "{body}");
    let (status, body) = post(&harness, &bob_s, &format!("/teams/{team}/apply"), json!({})).await;
    assert_eq!((status, error_type(&body)), (Status::Conflict, "Blocked"), "{body}");

    // the captain blocked cleo: she cannot apply, and is not invited
    block(&harness.db, &cap, &cleo).await;
    let (status, body) = post(&harness, &cleo_s, &format!("/teams/{team}/apply"), json!({})).await;
    assert_eq!((status, error_type(&body)), (Status::Forbidden, "BlockedByOther"), "{body}");
    let (status, body) = post(&harness, &cap_s, &format!("/teams/{team}/invites"), json!({ "user": cleo.id })).await;
    assert_eq!((status, error_type(&body)), (Status::Conflict, "Blocked"), "{body}");
}

// ----- the team chat --------------------------------------------------------------------

#[rocket::async_test]
async fn the_team_chat_follows_the_roster() {
    let harness = TestHarness::new().await;
    let (_, cap_s, cap) = harness.new_user().await;
    let (_, bob_s, bob) = harness.new_user().await;
    let (_, cleo_s, cleo) = harness.new_user().await;
    let (_, _, outsider) = harness.new_user().await;
    let team = new_team(&harness, &cap_s, "Chat Test", "CHT").await;
    let chat = harness.db.fetch_team(&team).await.unwrap().chat.unwrap();

    bring_in(&harness, &cap_s, &team, &bob_s, &bob).await;
    bring_in(&harness, &cap_s, &team, &cleo_s, &cleo).await;
    let people = chat_people(&harness.db, &team).await;
    assert!(people.contains(&bob.id) && people.contains(&cleo.id), "{people:?}");

    // the group routes do not change a team chat
    let (status, body) = call(&harness, Some(&cap_s), Method::Put, &format!("/channels/{chat}/recipients/{}", outsider.id), None).await;
    assert_eq!((status, body["reason"].as_str()), (Status::Conflict, Some("team_chat")), "{body}");
    let (status, body) = delete(&harness, &cap_s, &format!("/channels/{chat}/recipients/{}", bob.id), None).await;
    assert_eq!((status, body["reason"].as_str()), (Status::Conflict, Some("team_chat")), "{body}");
    let (status, body) = delete(&harness, &bob_s, &format!("/channels/{chat}"), None).await;
    assert_eq!((status, body["reason"].as_str()), (Status::Conflict, Some("team_chat")), "{body}");
    let (status, body) = post(&harness, &cap_s, &format!("/channels/{chat}/invites"), json!({})).await;
    assert_eq!((status, body["reason"].as_str()), (Status::Conflict, Some("team_chat")), "{body}");
    let (status, body) = patch(&harness, &cap_s, &format!("/channels/{chat}"), json!({ "owner": bob.id })).await;
    assert_eq!((status, body["reason"].as_str()), (Status::Conflict, Some("team_chat")), "{body}");

    // leaving and removal take people out of it
    delete(&harness, &bob_s, &format!("/teams/{team}/members/@me"), None).await;
    delete(&harness, &cap_s, &format!("/teams/{team}/members/{}", cleo.id), None).await;
    assert_eq!(chat_people(&harness.db, &team).await, vec![cap.id.clone()]);

    // the chat is renamed with the team
    patch(&harness, &cap_s, &format!("/teams/{team}"), json!({ "name": "Chat Renamed" })).await;
    match harness.db.fetch_channel(&chat).await.unwrap() {
        Channel::Group { name, .. } => assert_eq!(name, "Chat Renamed"),
        other => panic!("{other:?}"),
    }

    // a team chat holds the team's whole cap (it is not limited by
    // `limits.global.group_size`, 10 in production; the test config has 100)
    set_level(&harness.db, &team, 1).await;
    let stored = harness.db.fetch_team(&team).await.unwrap();
    for _ in 0..49 {
        let (_, _, user) = harness.new_user().await;
        revolt_database::join_team(&harness.db, &stored, &user, &cap.id).await.unwrap();
    }
    assert_eq!(chat_people(&harness.db, &team).await.len(), 50);
    let (_, _, late) = harness.new_user().await;
    let full = revolt_database::join_team(&harness.db, &stored, &late, &cap.id).await.unwrap_err();
    assert!(format!("{:?}", full.error_type).contains("TeamFull"));
}

// ----- the tag beside names --------------------------------------------------------------

#[rocket::async_test]
async fn only_a_team_you_are_in_shows_beside_your_name() {
    let harness = TestHarness::new().await;
    let (_, cap_s, _) = harness.new_user().await;
    let (_, bob_s, bob) = harness.new_user().await;
    let team = new_team(&harness, &cap_s, "Tag Test", "TAG").await;

    let (status, body) = patch(&harness, &bob_s, "/users/@me", json!({ "shown_team": team })).await;
    assert_eq!((status, body["reason"].as_str()), (Status::Conflict, Some("not_member")), "{body}");

    // below level 1 the tag is worn (kept) but no pill shows
    bring_in(&harness, &cap_s, &team, &bob_s, &bob).await;
    let (status, me) = patch(&harness, &bob_s, "/users/@me", json!({ "shown_team": team })).await;
    assert_eq!(status, Status::Ok, "{me}");
    assert_eq!(me["shown_team"], json!({ "id": team, "tag": "TAG" }));
    assert!(me.get("team_tag").is_none(), "hidden below its level: {me}");

    // two Wings from a member: level 1, the pill appears for the wearer
    let (_, giver_s, giver) = harness.new_user().await;
    bring_in(&harness, &cap_s, &team, &giver_s, &giver).await;
    give_wings(&harness, &giver_s, &giver, &team, 2).await;
    let stored = harness.db.fetch_user(&bob.id).await.unwrap();
    assert_eq!(
        stored.team_tag,
        Some(v0::TeamTag { team: team.clone(), tag: "TAG".into(), badge: None, colour: None })
    );
    // with a badge
    let (status, body) = patch(&harness, &cap_s, &format!("/teams/{team}"), json!({ "tag_badge": "flame" })).await;
    assert_eq!(status, Status::Ok, "{body}");
    // others see it on the user object, and in the team's member list
    let (_, seen) = get(&harness, &cap_s, &format!("/users/{}", bob.id)).await;
    assert_eq!(seen["team_tag"], json!({ "team": team, "tag": "TAG", "badge": "flame" }), "{seen}");
    let (_, list) = get(&harness, &cap_s, &format!("/teams/{team}/members")).await;
    let listed = list["users"].as_array().unwrap().iter().find(|u| u["_id"] == bob.id.as_str()).unwrap();
    assert_eq!(listed["team_tag"]["badge"], "flame", "{listed}");

    // the same level gives the colour; a new tag reaches everyone wearing it
    give_wings(&harness, &giver_s, &giver, &team, 5).await;
    let (status, body) = patch(&harness, &cap_s, &format!("/teams/{team}"), json!({ "tag": "TG2", "tag_colour": "#00aa55" })).await;
    assert_eq!(status, Status::Ok, "{body}");
    let stored = harness.db.fetch_user(&bob.id).await.unwrap();
    assert_eq!(stored.shown_team.unwrap().tag, "TG2");
    let pill = stored.team_tag.unwrap();
    assert_eq!((pill.tag.as_str(), pill.colour.as_deref()), ("TG2", Some("#00aa55")));

    // the Wings are taken back: the pill goes, the choice stays
    for item in harness.db.fetch_supercharges_by_user(&giver.id).await.unwrap() {
        let (status, body) = patch(&harness, &giver_s, &format!("/billing/supercharges/{}", item.id), json!({ "unplace": true })).await;
        assert_eq!(status, Status::Ok, "{body}");
    }
    let stored = harness.db.fetch_user(&bob.id).await.unwrap();
    assert!(stored.team_tag.is_none(), "{:?}", stored.team_tag);
    assert!(stored.shown_team.is_some(), "the choice is kept");
    // and comes back, colour and all, with 2 Wings
    give_wings(&harness, &giver_s, &giver, &team, 2).await;
    let stored = harness.db.fetch_user(&bob.id).await.unwrap();
    let pill = stored.team_tag.unwrap();
    assert_eq!((pill.badge.as_deref(), pill.colour.as_deref()), (Some("flame"), Some("#00aa55")));

    // taking it off clears both, wearing again brings both, leaving clears it
    let (status, me) = patch(&harness, &bob_s, "/users/@me", json!({ "remove": ["ShownTeam"] })).await;
    assert_eq!(status, Status::Ok, "{me}");
    assert!(me.get("shown_team").is_none() && me.get("team_tag").is_none(), "{me}");
    let (_, me) = patch(&harness, &bob_s, "/users/@me", json!({ "shown_team": team })).await;
    assert_eq!(me["team_tag"]["tag"], "TG2", "{me}");
    delete(&harness, &bob_s, &format!("/teams/{team}/members/@me"), None).await;
    let stored = harness.db.fetch_user(&bob.id).await.unwrap();
    assert!(stored.shown_team.is_none() && stored.team_tag.is_none());

    // disbanding clears it for everyone still wearing it
    let (_, me) = patch(&harness, &giver_s, "/users/@me", json!({ "shown_team": team })).await;
    assert!(me["team_tag"].is_object(), "{me}");
    let (status, _) = delete(&harness, &cap_s, &format!("/teams/{team}"), Some(json!({ "name": "Tag Test" }))).await;
    assert_eq!(status, Status::NoContent);
    let stored = harness.db.fetch_user(&giver.id).await.unwrap();
    assert!(stored.shown_team.is_none() && stored.team_tag.is_none());
}

/// The store closed with `level_3_when_store_closed` on (the shipped
/// default): every team has the top level (every feature) without any
/// Wings, as every server has level 3
#[rocket::async_test]
async fn with_the_store_closed_every_team_has_every_feature() {
    revolt_config::overwrite_config(|config| {
        config.features.teams.level_3_when_store_closed = true;
    })
    .await;
    let harness = TestHarness::new().await;
    let (_, cap_s, _) = harness.new_user().await;
    let (_, bob_s, bob) = harness.new_user().await;
    let team = new_team(&harness, &cap_s, "Closed Store", "CST").await;
    let (status, body) = get(&harness, &cap_s, &format!("/teams/{team}/perks")).await;
    assert_eq!(status, Status::Ok, "{body}");
    assert_eq!((body["level"].as_u64(), body["wings"].as_u64()), (Some(1), Some(0)));
    assert_eq!(body["limits"]["team_members"], 50);
    assert_eq!(body["limits"]["team_featured"], true);
    let (status, body) = patch(
        &harness,
        &cap_s,
        &format!("/teams/{team}"),
        json!({ "tag_badge": "crown", "tag_colour": "#123456", "recruiting": { "open": true } }),
    )
    .await;
    assert_eq!(status, Status::Ok, "{body}");
    assert_eq!(body["featured"], true);
    bring_in(&harness, &cap_s, &team, &bob_s, &bob).await;
    let (_, me) = patch(&harness, &bob_s, "/users/@me", json!({ "shown_team": team })).await;
    assert_eq!(me["team_tag"], json!({ "team": team, "tag": "CST", "badge": "crown", "colour": "#123456" }), "{me}");
    // the billing worker notes the level the tags were written for
    revolt_database::reconcile_supercharge_levels(&harness.db).await.unwrap();
    assert_eq!(harness.db.fetch_team(&team).await.unwrap().tag_level, Some(1));
}

// ----- Discover and profiles ---------------------------------------------------------------

#[rocket::async_test]
async fn discover_lists_recruiting_teams_page_by_page() {
    let harness = TestHarness::new().await;
    let mut recruiting = vec![];
    for i in 0..5 {
        let (_, session, _) = harness.new_user().await;
        let team = new_team(&harness, &session, &format!("Recruit {i}"), &format!("RC{i}")).await;
        let region = if i == 0 { "Gulf" } else { "Levant" };
        let (status, body) = patch(
            &harness,
            &session,
            &format!("/teams/{team}"),
            json!({ "region": region, "recruiting": { "open": true, "games": ["Valorant"] } }),
        )
        .await;
        assert_eq!(status, Status::Ok, "{body}");
        if i == 1 {
            set_level(&harness.db, &team, 3).await;
        }
        recruiting.push(team);
    }
    let (_, session, _) = harness.new_user().await;
    let closed = new_team(&harness, &session, "Not Recruiting", "NRC").await;

    // public, newest first, two at a time
    let mut seen: Vec<String> = vec![];
    let mut after: Option<String> = None;
    let mut pages = 0;
    loop {
        let path = match &after {
            Some(after) => format!("/discover/teams?game=Valorant&limit=2&after={after}"),
            None => "/discover/teams?game=Valorant&limit=2".to_string(),
        };
        let (status, page) = call(&harness, None, Method::Get, &path, None).await;
        assert_eq!(status, Status::Ok, "{page}");
        pages += 1;
        for team in page["teams"].as_array().unwrap() {
            seen.push(team["_id"].as_str().unwrap().to_string());
            assert!(team.get("chat").is_none());
            let featured = team["featured"].as_bool().unwrap_or(false);
            assert_eq!(featured, team["_id"] == recruiting[1].as_str(), "{team}");
        }
        match page["next"].as_str() {
            Some(next) => after = Some(next.to_string()),
            None => break,
        }
        assert!(pages < 5, "paging must end");
    }
    assert_eq!(pages, 3);
    let mut expected = recruiting.clone();
    expected.reverse();
    assert_eq!(seen, expected, "newest first, each once");
    assert!(!seen.contains(&closed));

    let (_, page) = call(&harness, None, Method::Get, "/discover/teams?region=Gulf", None).await;
    assert_eq!(page["teams"].as_array().unwrap().len(), 1);
    assert_eq!(page["teams"][0]["_id"], recruiting[0].as_str());
    // the Middle East and North Africa takes in the older Gulf and Levant
    let (_, page) = call(&harness, None, Method::Get, "/discover/teams?region=Mena", None).await;
    let found: Vec<&str> = page["teams"].as_array().unwrap().iter().map(|t| t["_id"].as_str().unwrap()).collect();
    assert!(found.len() >= 2, "{page}");
    assert!(found.contains(&recruiting[0].as_str()), "the Gulf team is in it");
    let (_, page) = call(&harness, None, Method::Get, "/discover/teams?region=Europe", None).await;
    assert!(page["teams"].as_array().unwrap().is_empty());
    let (_, page) = call(&harness, None, Method::Get, "/discover/teams?game=Chess", None).await;
    assert!(page["teams"].as_array().unwrap().is_empty());
}

#[rocket::async_test]
async fn a_persons_teams_follow_their_profile_privacy() {
    let harness = TestHarness::new().await;
    let (_, cap_s, cap) = harness.new_user().await;
    let (_, friend_s, friend) = harness.new_user().await;
    let (_, stranger_s, _) = harness.new_user().await;
    let team = new_team(&harness, &cap_s, "Profile Test", "PRF").await;
    {
        let mut a = harness.db.fetch_user(&cap.id).await.unwrap();
        let mut b = harness.db.fetch_user(&friend.id).await.unwrap();
        #[allow(clippy::disallowed_methods)]
        a.apply_relationship(
            &harness.db,
            &mut b,
            RelationshipStatus::Friend,
            RelationshipStatus::Friend,
        )
        .await
        .unwrap();
    }

    // a friend sees the profile, so the teams, without the chat
    let (status, body) = get(&harness, &friend_s, &format!("/users/{}/teams", cap.id)).await;
    assert_eq!(status, Status::Ok, "{body}");
    assert_eq!(body["teams"][0]["_id"], team.as_str(), "{body}");
    assert_eq!(body["memberships"][0]["role"], "Captain");
    assert!(body["teams"][0].get("chat").is_none(), "not a member: no chat");
    let (_, mine) = get(&harness, &cap_s, "/users/@me/teams").await;
    assert!(mine["teams"][0]["chat"].is_string(), "{mine}");

    // nothing in common: no profile, no teams
    let (status, body) = get(&harness, &stranger_s, &format!("/users/{}/teams", cap.id)).await;
    assert_eq!(status, Status::Ok, "{body}");
    assert!(body["teams"].as_array().unwrap().is_empty(), "{body}");

    // a profile kept from everyone hides them from friends too
    let (status, body) = patch(&harness, &cap_s, "/users/@me/privacy", json!({ "profile": "Nobody" })).await;
    assert_eq!(status, Status::Ok, "{body}");
    let (_, body) = get(&harness, &friend_s, &format!("/users/{}/teams", cap.id)).await;
    assert!(body["teams"].as_array().unwrap().is_empty(), "{body}");
}

// ----- tournaments and closed accounts ------------------------------------------------------

#[rocket::async_test]
async fn the_roster_check_for_tournaments() {
    let harness = TestHarness::new().await;
    let (_, cap_s, cap) = harness.new_user().await;
    let (_, bob_s, bob) = harness.new_user().await;
    let (_, _, outsider) = harness.new_user().await;
    let team = new_team(&harness, &cap_s, "Roster Test", "RST").await;
    bring_in(&harness, &cap_s, &team, &bob_s, &bob).await;
    let db = &harness.db;

    let ok = revolt_database::check_team_roster(db, &team, &cap.id, &[cap.id.clone(), bob.id.clone()], &[])
        .await
        .unwrap();
    assert_eq!(ok.id, team);
    let not_member = revolt_database::check_team_roster(db, &team, &cap.id, &[cap.id.clone(), outsider.id.clone()], &[])
        .await
        .unwrap_err();
    assert!(format!("{:?}", not_member.error_type).contains("not_member"));
    let twice = revolt_database::check_team_roster(db, &team, &cap.id, &[bob.id.clone()], &[bob.id.clone()])
        .await
        .unwrap_err();
    assert!(format!("{:?}", twice.error_type).contains("duplicate"));
    let by_member = revolt_database::check_team_roster(db, &team, &bob.id, &[bob.id.clone()], &[])
        .await
        .unwrap_err();
    assert!(format!("{:?}", by_member.error_type).contains("TeamRoleRequired"));

    // the result tournaments write, with the names kept on the trophy
    revolt_database::record_team_result(
        db,
        &team,
        4,
        1,
        Some(v0::TeamTrophy {
            tournament: "T1".to_string(),
            tournament_name: "Ramadan Cup".to_string(),
            server: "S1".to_string(),
            server_name: "Levant Gamers".to_string(),
            placed: 1,
            at: Timestamp::now_utc(),
        }),
    )
    .await
    .unwrap();
    let (_, seen) = get(&harness, &bob_s, &format!("/teams/{team}")).await;
    assert_eq!(seen["record"]["tournaments"], 1, "{seen}");
    assert_eq!(seen["record"]["wins"], 1);
    assert_eq!(seen["record"]["matches_won"], 4);
    assert_eq!(seen["trophies"][0]["tournament_name"], "Ramadan Cup");
    assert_eq!(seen["trophies"][0]["server_name"], "Levant Gamers");
}

#[rocket::async_test]
async fn a_closed_account_leaves_its_teams() {
    let harness = TestHarness::new().await;
    let (_, cap_s, cap) = harness.new_user().await;
    let (_, bob_s, bob) = harness.new_user().await;
    let (_, solo_s, solo) = harness.new_user().await;
    let team = new_team(&harness, &cap_s, "Closing Test", "CLS").await;
    bring_in(&harness, &cap_s, &team, &bob_s, &bob).await;
    let alone = new_team(&harness, &solo_s, "Alone Test", "ALN").await;

    revolt_database::leave_all_teams(&harness.db, &cap).await.unwrap();
    assert_eq!(role_of(&harness.db, &team, &bob.id).await, Some(TeamRole::Captain));
    assert_eq!(role_of(&harness.db, &team, &cap.id).await, None);
    assert_eq!(harness.db.fetch_team(&team).await.unwrap().captain, bob.id);

    revolt_database::leave_all_teams(&harness.db, &solo).await.unwrap();
    assert!(harness.db.fetch_team(&alone).await.is_err(), "nobody left: the team ends");
}

/// The numbers of each level come from the config (proposal 0008 defaults)
#[rocket::async_test]
async fn the_limits_come_from_the_config() {
    let teams = revolt_config::config().await.features.teams;
    let (free, two) = (teams.limits_at(0), teams.limits_at(1));
    assert_eq!((free.count("team_members"), two.count("team_members")), (10, 50));
    assert_eq!(free.count("teams_per_user"), 3);
    assert_eq!((free.count("team_logo_size"), two.count("team_logo_size")), (1_048_576, 2_500_000));
    let plan = revolt_database::TeamPlan { level: 1, wings: 2, server_level: 0, limits: two };
    let value = serde_json::to_value(plan.perks()).unwrap();
    assert_eq!(value["level"], 1);
    assert_eq!(value["wings"], 2);
    assert_eq!(value["limits"]["team_members"], 50);
    assert_eq!(value["limits"]["team_banner"], true);
    let _: v0::TeamPerks = serde_json::from_value(value).unwrap();
}

// ----- the logo ------------------------------------------------------------------------

/// An uploaded team logo (`icons`) of this size and type
async fn logo(harness: &TestHarness, user: &User, size: isize, content_type: &str) -> String {
    let id = TestHarness::rand_string();
    harness
        .db
        .insert_attachment(&revolt_database::File {
            id: id.clone(),
            tag: "icons".to_string(),
            filename: "logo".to_string(),
            hash: None,
            uploaded_at: None,
            uploader_id: Some(user.id.clone()),
            used_for: None,
            deleted: None,
            reported: None,
            purged: None,
            metadata: revolt_database::Metadata::Image {
                width: 256,
                height: 256,
                thumbhash: None,
                animated: None,
            },
            content_type: content_type.to_string(),
            size,
            message_id: None,
            user_id: None,
            server_id: None,
            object_id: None,
            forwarded_from: None,
        })
        .await
        .unwrap();
    id
}

#[rocket::async_test]
async fn a_logo_is_1_mib_free_and_larger_and_animated_with_two_wings() {
    let harness = TestHarness::new().await;
    let (_, cap_s, cap) = harness.new_user().await;
    const MIB: isize = 1_048_576;

    // free: over 1 MiB is refused with the level that takes it, and the file is let go
    let big = logo(&harness, &cap, MIB + 1, "image/png").await;
    let cap_home = home(&harness, &cap_s).await;
    let (status, body) = post(
        &harness,
        &cap_s,
        "/teams",
        json!({ "name": "Logo Test", "tag": "LGO", "logo": big, "server": cap_home }),
    )
    .await;
    assert_eq!(status, Status::BadRequest, "{body}");
    assert_eq!(error_type(&body), "TeamLogoTooLarge");
    assert_eq!(body["max"], MIB);
    assert_eq!(body["level"], 1);
    assert_eq!(body["level_max"], 2_500_000);

    // exactly 1 MiB is fine, and the limit is on the team
    let fits = logo(&harness, &cap, MIB, "image/png").await;
    let (status, team) = post(
        &harness,
        &cap_s,
        "/teams",
        json!({ "name": "Logo Test", "tag": "LGO", "logo": fits, "server": cap_home }),
    )
    .await;
    assert_eq!(status, Status::Ok, "{team}");
    assert_eq!(team["perks"]["limits"]["team_logo_size"], MIB);
    assert_eq!(team["logo"]["_id"], fits.as_str());
    let id = team["_id"].as_str().unwrap().to_string();

    // a larger or animated logo on edit: refused while free
    let two = logo(&harness, &cap, 2_000_000, "image/png").await;
    let (status, body) = patch(&harness, &cap_s, &format!("/teams/{id}"), json!({ "logo": two })).await;
    assert_eq!((status, error_type(&body)), (Status::BadRequest, "TeamLogoTooLarge"), "{body}");
    let gif = logo(&harness, &cap, 500_000, "image/gif").await;
    let (status, body) = patch(&harness, &cap_s, &format!("/teams/{id}"), json!({ "logo": gif })).await;
    assert_eq!((status, error_type(&body)), (Status::Forbidden, "LevelRequired"), "{body}");
    assert_eq!((body["feature"].as_str(), body["level"].as_u64()), (Some("team_animated_logo"), Some(1)));
    assert_eq!(
        harness.db.fetch_team(&id).await.unwrap().logo.map(|f| f.id),
        Some(fits.clone()),
        "the old logo stays"
    );

    // the team level: up to the icon upload limit, animated too
    set_level(&harness.db, &id, 1).await;
    let two = logo(&harness, &cap, 2_000_000, "image/png").await;
    let (status, body) = patch(&harness, &cap_s, &format!("/teams/{id}"), json!({ "logo": two })).await;
    assert_eq!(status, Status::Ok, "{body}");
    assert_eq!(body["perks"]["limits"]["team_logo_size"], 2_500_000);
    let gif = logo(&harness, &cap, 2_000_000, "image/gif").await;
    let (status, body) = patch(&harness, &cap_s, &format!("/teams/{id}"), json!({ "logo": gif })).await;
    assert_eq!(status, Status::Ok, "{body}");
    assert_eq!(body["logo"]["_id"], gif.as_str());
    let huge = logo(&harness, &cap, 2_500_001, "image/png").await;
    let (status, body) = patch(&harness, &cap_s, &format!("/teams/{id}"), json!({ "logo": huge })).await;
    assert_eq!(status, Status::BadRequest, "{body}");
    assert_eq!(body["max"], 2_500_000);
    assert!(body["level"].is_null() && body["level_max"].is_null(), "no level takes it: {body}");
}

// ----- the home server and the crest -------------------------------------------

#[rocket::async_test]
async fn a_team_lives_in_a_server_its_captain_is_in() {
    let harness = TestHarness::new().await;
    let (_, cap_s, _) = harness.new_user().await;
    let (_, member_s, member) = harness.new_user().await;
    let (_, _, stranger) = harness.new_user().await;
    let cap_home = home(&harness, &cap_s).await;
    let (elsewhere, _) = harness.new_server(&stranger).await;
    Member::create(&harness.db, &elsewhere, &stranger, None).await.unwrap();

    // no server: the body is refused
    let (status, body) =
        post(&harness, &cap_s, "/teams", json!({ "name": "No Home", "tag": "NOH" })).await;
    assert_eq!(status, Status::UnprocessableEntity, "{body}");
    // a server the captain is not in: as if it did not exist
    let (status, body) = post(
        &harness,
        &cap_s,
        "/teams",
        json!({ "name": "No Home", "tag": "NOH", "server": elsewhere.id }),
    )
    .await;
    assert_eq!((status, error_type(&body)), (Status::NotFound, "NotFound"), "{body}");
    let (status, body) = post(
        &harness,
        &cap_s,
        "/teams",
        json!({ "name": "No Home", "tag": "NOH", "server": "01ABCDEFGHJKMNPQRSTVWXYZ00" }),
    )
    .await;
    assert_eq!((status, error_type(&body)), (Status::NotFound, "NotFound"), "{body}");

    // its own server: `server` and the preview in `home`
    let (status, team) = post(
        &harness,
        &cap_s,
        "/teams",
        json!({ "name": "Home Team", "tag": "HOM", "server": cap_home }),
    )
    .await;
    assert_eq!(status, Status::Ok, "{team}");
    assert_eq!(team["server"], cap_home.as_str());
    assert_eq!(team["home"], json!({ "_id": cap_home, "name": "Test Server" }));
    let id = team["_id"].as_str().unwrap().to_string();

    // only the captain moves it, and only to a server they are in
    let (status, invite) =
        post(&harness, &cap_s, &format!("/teams/{id}/invites"), json!({ "user": member.id })).await;
    assert_eq!(status, Status::Ok, "{invite}");
    let request = invite["_id"].as_str().unwrap();
    let (status, body) =
        post(&harness, &member_s, &format!("/team-requests/{request}/accept"), json!({})).await;
    assert_eq!(status, Status::Ok, "{body}");
    let member_home = home(&harness, &member_s).await;
    let (status, body) =
        patch(&harness, &member_s, &format!("/teams/{id}"), json!({ "server": member_home })).await;
    assert_eq!((status, error_type(&body)), (Status::Forbidden, "TeamRoleRequired"), "{body}");
    // a team belongs to its server: it never moves
    let next_home = home(&harness, &cap_s).await;
    for server in [elsewhere.id.clone(), next_home.clone()] {
        let (status, body) =
            patch(&harness, &cap_s, &format!("/teams/{id}"), json!({ "server": server })).await;
        assert_eq!((status, body["reason"].as_str()), (Status::Conflict, Some("team_server_fixed")), "{body}");
    }
    assert_eq!(
        harness.db.fetch_team(&id).await.unwrap().server.as_deref(),
        Some(cap_home.as_str()),
        "the home stays"
    );
    // naming its own server again changes nothing
    let (status, body) = patch(
        &harness,
        &cap_s,
        &format!("/teams/{id}"),
        json!({ "server": cap_home, "description": "Same home" }),
    )
    .await;
    assert_eq!(status, Status::Ok, "{body}");
    let (status, body) = patch(&harness, &cap_s, &format!("/teams/{id}"), json!({ "remove": ["Server"] })).await;
    assert_eq!(status, Status::UnprocessableEntity, "the home cannot be cleared: {body}");

    // a server removed without its team (as before deletions ended their
    // teams): the id stays, the preview goes
    harness.db.delete_server(&cap_home).await.unwrap();
    let (status, seen) = get(&harness, &member_s, &format!("/teams/{id}")).await;
    assert_eq!(status, Status::Ok, "{seen}");
    assert_eq!(seen["server"], cap_home.as_str());
    assert!(seen.get("home").is_none(), "{seen}");
    let (status, mine) = get(&harness, &member_s, "/users/@me/teams").await;
    assert_eq!(status, Status::Ok, "{mine}");
    assert!(mine["teams"][0].get("home").is_none(), "{mine}");

    // such a team picks a new home before anything else
    let (status, body) =
        patch(&harness, &cap_s, &format!("/teams/{id}"), json!({ "description": "x" })).await;
    assert_eq!((status, body["reason"].as_str()), (Status::Conflict, Some("home_required")), "{body}");

    // a team from before homes has neither, and the same rule
    let mut old = harness.db.fetch_team(&id).await.unwrap();
    old.server = None;
    harness.db.save_team(&old).await.unwrap();
    let (_, seen) = get(&harness, &member_s, &format!("/teams/{id}")).await;
    assert!(seen.get("server").is_none() && seen.get("home").is_none(), "{seen}");
    let (status, body) =
        patch(&harness, &cap_s, &format!("/teams/{id}"), json!({ "description": "x" })).await;
    assert_eq!((status, body["reason"].as_str()), (Status::Conflict, Some("home_required")), "{body}");
    // the new home: a server they own without a team
    let (status, body) =
        patch(&harness, &cap_s, &format!("/teams/{id}"), json!({ "server": elsewhere.id })).await;
    assert_eq!((status, error_type(&body)), (Status::NotFound, "NotFound"), "{body}");
    let (status, body) = patch(
        &harness,
        &cap_s,
        &format!("/teams/{id}"),
        json!({ "server": next_home, "description": "Home again" }),
    )
    .await;
    assert_eq!(status, Status::Ok, "{body}");
    assert_eq!((body["server"].as_str(), body["description"].as_str()), (Some(next_home.as_str()), Some("Home again")));
}

#[rocket::async_test]
async fn a_crest_comes_from_the_fixed_lists_and_is_free() {
    let harness = TestHarness::new().await;
    let (_, cap_s, _) = harness.new_user().await;

    for (crest, field) in [
        (json!({ "shape": "circle", "symbol": "wolf", "colour": "teal" }), "crest.shape"),
        (json!({ "shape": "shield", "symbol": "cat", "colour": "teal" }), "crest.symbol"),
        (json!({ "shape": "shield", "symbol": "wolf", "colour": "#00ff00" }), "crest.colour"),
    ] {
        let body = homed(&harness, &cap_s, json!({ "name": "Crest Team", "tag": "CRS", "crest": crest })).await;
        let (status, body) = post(&harness, &cap_s, "/teams", body).await;
        assert_eq!(status, Status::BadRequest, "{body}");
        assert_eq!((error_type(&body), body["field"].as_str(), body["reason"].as_str()), ("TeamInvalid", Some(field), Some("unknown")), "{body}");
    }

    // free: a team at level 0 sets it on create and on edit
    let crest = json!({ "shape": "shield", "symbol": "wolf", "colour": "raspberry" });
    let body = homed(&harness, &cap_s, json!({ "name": "Crest Team", "tag": "CRS", "crest": crest })).await;
    let (status, team) = post(&harness, &cap_s, "/teams", body).await;
    assert_eq!(status, Status::Ok, "{team}");
    assert_eq!(team["perks"]["level"], 0);
    assert_eq!(team["crest"], crest);
    let id = team["_id"].as_str().unwrap().to_string();

    let (status, body) = patch(
        &harness,
        &cap_s,
        &format!("/teams/{id}"),
        json!({ "crest": { "shape": "pennant", "symbol": "controller", "colour": "pink" } }),
    )
    .await;
    assert_eq!((status, body["field"].as_str()), (Status::BadRequest, Some("crest.colour")), "{body}");
    // a drawn emblem with a second colour
    let drawn = json!({ "shape": "royal", "symbol": "saker", "colour": "obsidian", "accent": "crimson" });
    let (status, team) = patch(&harness, &cap_s, &format!("/teams/{id}"), json!({ "crest": drawn })).await;
    assert_eq!(status, Status::Ok, "{team}");
    assert_eq!(team["crest"], drawn);
    let (status, body) = patch(
        &harness,
        &cap_s,
        &format!("/teams/{id}"),
        json!({ "crest": { "shape": "royal", "symbol": "saker", "colour": "night", "accent": "pink" } }),
    )
    .await;
    assert_eq!((status, body["field"].as_str()), (Status::BadRequest, Some("crest.accent")), "{body}");
    let next = json!({ "shape": "hexagon", "symbol": "controller", "colour": "night" });
    let (status, team) = patch(&harness, &cap_s, &format!("/teams/{id}"), json!({ "crest": next })).await;
    assert_eq!(status, Status::Ok, "{team}");
    assert_eq!(team["crest"], next);
    let (_, seen) = get(&harness, &cap_s, &format!("/teams/{id}")).await;
    assert_eq!(seen["crest"], next);

    let (status, team) = patch(&harness, &cap_s, &format!("/teams/{id}"), json!({ "remove": ["Crest"] })).await;
    assert_eq!(status, Status::Ok, "{team}");
    assert!(team.get("crest").is_none(), "{team}");
    assert!(harness.db.fetch_team(&id).await.unwrap().crest.is_none());
}

#[rocket::async_test]
async fn a_servers_teams_for_its_members_only() {
    let harness = TestHarness::new().await;
    let (_, owner_s, owner) = harness.new_user().await;
    let (_, outsider_s, _) = harness.new_user().await;
    let shared = home(&harness, &owner_s).await;
    let server = harness.db.fetch_server(&shared).await.unwrap();

    let mut ids = vec![];
    // several teams on one server: only teams from before one team per
    // server (put there straight in the database)
    for (name, tag, extra) in [("Small Team", "SML", 0), ("Big Team", "BIG", 3), ("Mid Team", "MID", 1)] {
        let (_, cap_s, cap) = harness.new_user().await;
        Member::create(&harness.db, &server, &cap, None).await.unwrap();
        let id = new_team(&harness, &cap_s, name, tag).await;
        rehome(&harness.db, &id, &shared).await;
        fill(&harness, &id, extra).await;
        ids.push(id);
    }
    // a team elsewhere is not listed
    new_team(&harness, &owner_s, "Away Team", "AWY").await;

    let (status, list) = get(&harness, &owner_s, &format!("/servers/{shared}/teams")).await;
    assert_eq!(status, Status::Ok, "{list}");
    let names: Vec<&str> = list.as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(names, vec!["Big Team", "Mid Team", "Small Team"], "most members first");
    assert_eq!(list[0]["member_count"], 4);
    assert_eq!(list[0]["home"], json!({ "_id": shared, "name": "Test Server" }));
    assert!(list[0].get("chat").is_none(), "the owner is in none of them: {list}");

    // not a member: as if the server did not exist
    let (status, body) = get(&harness, &outsider_s, &format!("/servers/{shared}/teams")).await;
    assert_eq!((status, error_type(&body)), (Status::NotFound, "NotFound"), "{body}");

    // a bot in the server reads it
    let (bot, bot_user) = harness.new_bot(&owner).await;
    Member::create(&harness.db, &server, &bot_user, None).await.unwrap();
    let response = harness
        .client
        .get(format!("/servers/{shared}/teams"))
        .header(Header::new("x-bot-token", bot.token.clone()))
        .dispatch()
        .await;
    assert_eq!(response.status(), Status::Ok);
    let list: Value = response.into_json().await.unwrap();
    assert_eq!(list.as_array().unwrap().len(), 3);
}

#[rocket::async_test]
async fn a_team_follows_its_home_servers_level() {
    let harness = TestHarness::new().await;
    let (_, alice_s, alice) = harness.new_user().await;

    let first = home(&harness, &alice_s).await;
    let (status, team) = post(
        &harness,
        &alice_s,
        "/teams",
        json!({ "name": "Home Birds", "tag": "HB", "server": first }),
    )
    .await;
    assert_eq!(status, Status::Ok, "{team}");
    assert_eq!(team["perks"]["level"], 0);
    let id = team["_id"].as_str().unwrap().to_string();

    // 7 Wings on the home server (server level 2): the team has its one
    // level, with none of its own
    for wing in grant_wings(&harness.db, &alice.id, 7).await {
        let (status, body) = post(
            &harness,
            &alice_s,
            "/billing/supercharges",
            json!({ "server": first, "supercharge": wing }),
        )
        .await;
        assert_eq!(status, Status::Ok, "{body}");
    }
    let (_, team) = get(&harness, &alice_s, &format!("/teams/{id}")).await;
    assert_eq!(team["perks"]["level"], 1, "{team}");
    assert_eq!(team["perks"]["server_level"], 1, "{team}");
    assert_eq!(team["perks"]["wings"], 0, "{team}");
    assert_eq!(team["perks"]["limits"]["team_banner"], true, "{team}");
    assert_eq!(team["perks"]["limits"]["team_featured"], true, "{team}");

    // the worn tags follow on the worker's round, once (the server's level
    // 2 is never "higher" than the team's top level)
    revolt_database::reconcile_team_tags(&harness.db).await.unwrap();
    assert_eq!(harness.db.fetch_team(&id).await.unwrap().tag_level, Some(1));
    assert!(harness.db.fetch_teams_to_retag(None, 1).await.unwrap().iter().all(|t| t.id != id));

    // its own Wings count too
    give_wings(&harness, &alice_s, &alice, &id, 2).await;
    let (_, perks) = get(&harness, &alice_s, &format!("/teams/{id}/perks")).await;
    assert_eq!(perks["level"], 1, "{perks}");

    // a new team at a home without Wings has its own level only
    let second = home(&harness, &alice_s).await;
    let (status, other) = post(
        &harness,
        &alice_s,
        "/teams",
        json!({ "name": "Far Birds", "tag": "FB", "server": second }),
    )
    .await;
    assert_eq!(status, Status::Ok, "{other}");
    assert_eq!(other["perks"]["level"], 0, "{other}");
    assert!(other["perks"].get("server_level").is_none(), "{other}");

    // a team never moves to another server, raised or not
    let other_id = other["_id"].as_str().unwrap();
    let (status, body) = call(
        &harness,
        Some(&alice_s),
        Method::Patch,
        &format!("/teams/{other_id}"),
        Some(json!({ "server": first })),
    )
    .await;
    assert_eq!((status, body["reason"].as_str()), (Status::Conflict, Some("team_server_fixed")), "{body}");
}

/// A team belongs to its server (owner, 2026-12-10): deleting the server
/// ends the team (tags, chat, Wings back unplaced). A team whose server was
/// removed before that (26.4 and earlier) is not ended after the fact: the
/// worker's sweep only takes the dead home and its level.
#[rocket::async_test]
async fn deleting_a_server_ends_its_team() {
    let harness = TestHarness::new().await;
    let (_, alice_s, alice) = harness.new_user().await;
    let (_, bob_s, bob) = harness.new_user().await;
    let first = home(&harness, &alice_s).await;
    let (status, team) = post(
        &harness,
        &alice_s,
        "/teams",
        json!({ "name": "Lost Home", "tag": "LH", "server": first }),
    )
    .await;
    assert_eq!(status, Status::Ok, "{team}");
    let id = team["_id"].as_str().unwrap().to_string();
    bring_in(&harness, &alice_s, &id, &bob_s, &bob).await;
    give_wings(&harness, &alice_s, &alice, &id, 2).await;
    let chat = harness.db.fetch_team(&id).await.unwrap().chat.unwrap();

    let server = harness.db.fetch_server(&first).await.unwrap();
    server.delete(&harness.db).await.unwrap();
    assert!(harness.db.fetch_team(&id).await.is_err(), "the team ends with its server");
    let (status, _) = get(&harness, &bob_s, &format!("/teams/{id}")).await;
    assert_eq!(status, Status::NotFound);
    assert!(harness.db.fetch_user_team_memberships(&bob.id).await.unwrap().is_empty());
    assert!(harness.db.fetch_channel(&chat).await.is_err(), "the chat went too");
    let wings = harness.db.fetch_supercharges_by_user(&alice.id).await.unwrap();
    assert!(!wings.is_empty() && wings.iter().all(|item| item.team_id.is_none()), "back to unplaced: {wings:?}");

    // removed before deletions ended teams: the sweep keeps the team, takes the home
    let old_home = home(&harness, &alice_s).await;
    let old_id = new_team_at(&harness, &alice_s, "Old Home", "OH", &old_home).await;
    harness.db.set_team_home_level(&old_id, 2).await.unwrap();
    harness.db.delete_server(&old_home).await.unwrap();
    assert_eq!(harness.db.fetch_team(&old_id).await.unwrap().server.as_deref(), Some(old_home.as_str()));
    let living = new_team(&harness, &alice_s, "Living Home", "LIV").await;
    revolt_database::forget_gone_homes(&harness.db).await.unwrap();
    let stored = harness.db.fetch_team(&old_id).await.unwrap();
    assert_eq!((stored.server.as_deref(), stored.home_level), (None, Some(0)), "{stored:?}");
    assert!(harness.db.fetch_team(&living).await.unwrap().server.is_some(), "a living home is untouched");
}

/// Only a server's owner makes its team, one per server; a transfer makes
/// the new owner the captain (joined if they were not in it)
#[rocket::async_test]
async fn the_server_owner_makes_the_team_and_is_always_its_captain() {
    let harness = TestHarness::new().await;
    let (_, alice_s, alice) = harness.new_user().await;
    let (_, carol_s, carol) = harness.new_user().await;
    let (_, mod_s, moderator) = harness.new_user().await;
    let server_id = home(&harness, &alice_s).await;
    let server = harness.db.fetch_server(&server_id).await.unwrap();
    for user in [&carol, &moderator] {
        Member::create(&harness.db, &server, user, None).await.unwrap();
    }

    // a member who is not the owner cannot, whatever they may do there
    let (status, body) = post(
        &harness,
        &mod_s,
        "/teams",
        json!({ "name": "Not Mine", "tag": "NMN", "server": server_id }),
    )
    .await;
    assert_eq!((status, error_type(&body)), (Status::Forbidden, "NotOwner"), "{body}");

    // the owner can, once
    let id = new_team_at(&harness, &alice_s, "Owners Team", "OWN", &server_id).await;
    let (status, body) = post(
        &harness,
        &alice_s,
        "/teams",
        json!({ "name": "Second Team", "tag": "SEC", "server": server_id }),
    )
    .await;
    assert_eq!((status, body["reason"].as_str()), (Status::Conflict, Some("server_has_team")), "{body}");

    // carol is not in the team; the server goes to her: she is its captain
    let (status, body) = transfer_server(&harness, &alice_s, &server_id, &carol.id).await;
    assert_eq!(status, Status::Ok, "{body}");
    let stored = harness.db.fetch_team(&id).await.unwrap();
    assert_eq!((stored.captain.as_str(), stored.member_count), (carol.id.as_str(), 2));
    assert_eq!(role_of(&harness.db, &id, &carol.id).await, Some(TeamRole::Captain));
    assert_eq!(role_of(&harness.db, &id, &alice.id).await, Some(TeamRole::CoCaptain));
    assert!(chat_people(&harness.db, &id).await.contains(&carol.id), "the new captain is in the chat");
    let (status, seen) = get(&harness, &carol_s, &format!("/teams/{id}")).await;
    assert_eq!(status, Status::Ok);
    assert!(seen["chat"].is_string(), "{seen}");
}

/// Joining one way closes the other: an invite waiting while the
/// application was accepted is withdrawn, and an accept that cannot join
/// is never left "accepted"
#[rocket::async_test]
async fn joining_closes_the_other_requests_and_a_failed_accept_is_not_accepted() {
    let harness = TestHarness::new().await;
    let (_, cap_s, _) = harness.new_user().await;
    let (_, bob_s, bob) = harness.new_user().await;
    let team = new_team(&harness, &cap_s, "Two Ways", "TWW").await;
    patch(&harness, &cap_s, &format!("/teams/{team}"), json!({ "recruiting": { "open": true } })).await;

    let (status, invite) = post(&harness, &cap_s, &format!("/teams/{team}/invites"), json!({ "user": bob.id })).await;
    assert_eq!(status, Status::Ok, "{invite}");
    let (status, application) = post(&harness, &bob_s, &format!("/teams/{team}/apply"), json!({})).await;
    assert_eq!(status, Status::Ok, "{application}");
    let (status, body) = post(
        &harness,
        &cap_s,
        &format!("/teams/{team}/requests/{}/accept", application["_id"].as_str().unwrap()),
        json!({}),
    )
    .await;
    assert_eq!(status, Status::Ok, "{body}");
    let invite_id = invite["_id"].as_str().unwrap();
    assert_eq!(
        harness.db.fetch_team_request(invite_id).await.unwrap().status,
        v0::TeamRequestStatus::Withdrawn,
        "the invite closed when he joined"
    );
    let (_, mine) = get(&harness, &bob_s, "/users/@me/team-requests").await;
    assert!(mine["requests"].as_array().unwrap().is_empty(), "{mine}");
    let (status, body) = post(&harness, &bob_s, &format!("/team-requests/{invite_id}/accept"), json!({})).await;
    assert_eq!((status, body["reason"].as_str()), (Status::Conflict, Some("not_pending")), "{body}");

    // an invite still open for someone already in (written before this
    // rule): accepting fails and the invite is withdrawn, never "accepted"
    let (_, cleo_s, cleo) = harness.new_user().await;
    let (_, invite) = post(&harness, &cap_s, &format!("/teams/{team}/invites"), json!({ "user": cleo.id })).await;
    harness
        .db
        .save_team_membership(&revolt_database::TeamMembership::new(&team, &cleo.id, TeamRole::Member))
        .await
        .unwrap();
    let id = invite["_id"].as_str().unwrap();
    let (status, body) = post(&harness, &cleo_s, &format!("/team-requests/{id}/accept"), json!({})).await;
    assert_eq!((status, body["reason"].as_str()), (Status::Conflict, Some("already_member")), "{body}");
    assert_eq!(
        harness.db.fetch_team_request(id).await.unwrap().status,
        v0::TeamRequestStatus::Withdrawn
    );
}