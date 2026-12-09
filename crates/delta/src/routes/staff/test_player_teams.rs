//! Staff actions on teams of players (proposal 0008): who may look, who may
//! act, that each action needs a reason and lands in the audit log.

use revolt_models::v0::TeamRole;
use rocket::http::{ContentType, Header, Method, Status};
use serde_json::{json, Value};

use super::{audit_actions, get, member, send, sign_in};
use crate::util::test::TestHarness;
use revolt_database::StaffRole;

async fn team_with_member(harness: &TestHarness) -> (String, String) {
    let (_, session, user) = harness.new_user().await;
    let (server, _) = harness.new_server(&user).await;
    revolt_database::Member::create(&harness.db, &server, &user, None)
        .await
        .unwrap();
    let res = harness
        .client
        .post("/teams")
        .header(Header::new("x-session-token", session.token.clone()))
        .header(ContentType::JSON)
        .body(json!({ "name": "Case Study", "tag": "CSE", "server": server.id }).to_string())
        .dispatch()
        .await;
    assert_eq!(res.status(), Status::Ok);
    let body: Value = res.into_json().await.unwrap();
    let team = body["_id"].as_str().unwrap().to_string();
    let (_, _, other) = harness.new_user().await;
    harness
        .db
        .save_team_membership(&revolt_database::TeamMembership::new(&team, &other.id, TeamRole::Member))
        .await
        .unwrap();
    harness.db.refresh_team_member_count(&team).await.unwrap();
    (team, other.id)
}

#[rocket::async_test]
async fn staff_look_at_and_act_on_teams_by_role() {
    let harness = TestHarness::new().await;
    let (team, other) = team_with_member(&harness).await;

    let (_, plain, _) = harness.new_user().await;
    let res = harness
        .client
        .get("/staff/teams")
        .header(Header::new("x-session-token", plain.token.clone()))
        .dispatch()
        .await;
    assert!(res.status() == Status::Forbidden || res.status() == Status::Unauthorized);
    drop(res);

    let support = member(&harness, vec![StaffRole::Support]).await;
    let ts = member(&harness, vec![StaffRole::TrustSafety]).await;
    let support_token = sign_in(&harness, &support, 0).await;
    let ts_token = sign_in(&harness, &ts, 0).await;

    // support looks, but does not act
    let (status, list) = get(&harness, &support, &support_token, "/staff/teams?q=case").await;
    assert_eq!(status, Status::Ok, "{list}");
    assert_eq!(list["teams"][0]["_id"], team.as_str());
    let (status, one) = get(&harness, &support, &support_token, &format!("/staff/teams/{team}")).await;
    assert_eq!(status, Status::Ok, "{one}");
    assert_eq!(one["members"].as_array().unwrap().len(), 2);
    let path = format!("/staff/teams/{team}/actions");
    let (status, _) = send(
        &harness,
        &support,
        &support_token,
        Method::Post,
        &path,
        json!({ "action": "disband", "reason": "Hateful team name reported" }),
    )
    .await;
    assert_eq!(status, Status::Forbidden);

    // a reason is required
    let (status, body) = send(&harness, &ts, &ts_token, Method::Post, &path, json!({ "action": "rename", "reason": "", "name": "Renamed Team" })).await;
    assert_eq!(status, Status::BadRequest, "{body}");

    // rename (and tag), the name filter still applies
    let (status, body) = send(&harness, &ts, &ts_token, Method::Post, &path, json!({ "action": "rename", "reason": "Reported name", "name": "Zrzur Staff" })).await;
    assert_eq!(status, Status::BadRequest, "{body}");
    let (status, body) = send(
        &harness,
        &ts,
        &ts_token,
        Method::Post,
        &path,
        json!({ "action": "rename", "reason": "Reported name", "name": "Renamed Team", "tag": "RNM" }),
    )
    .await;
    assert_eq!(status, Status::Ok, "{body}");
    assert_eq!(body["team"]["name"], "Renamed Team");
    assert_eq!(body["team"]["tag"], "RNM");
    let stored = harness.db.fetch_team(&team).await.unwrap();
    assert_eq!(stored.name, "Renamed Team");

    // clearing a logo that is not there is refused
    let (status, _) = send(&harness, &ts, &ts_token, Method::Post, &path, json!({ "action": "clear_logo", "reason": "Reported logo" })).await;
    assert_eq!(status, Status::BadRequest);

    // disband
    let (status, body) = send(&harness, &ts, &ts_token, Method::Post, &path, json!({ "action": "disband", "reason": "Repeated abuse" })).await;
    assert_eq!(status, Status::Ok, "{body}");
    assert_eq!(body["deleted"], true);
    assert!(harness.db.fetch_team(&team).await.is_err());
    assert!(harness.db.fetch_user_team_memberships(&other).await.unwrap().is_empty());

    let actions = audit_actions(&harness).await;
    let done = actions
        .iter()
        .filter(|(a, o)| a == "staff.team.action" && o == "Success")
        .count();
    assert_eq!(done, 2, "{actions:?}");
}
