//! League seasons in the admin console (proposal 0030): who may open them,
//! the rules a season must keep, what changes once it has started, closing
//! and deleting, and the audit log.

use iso8601_timestamp::{Duration, Timestamp};
use revolt_config::overwrite_config;
use revolt_database::StaffRole;
use rocket::http::{Method, Status};
use serde_json::{Value, json};

use super::{audit_actions, get, member, send, sign_in};
use crate::util::test::TestHarness;

fn at(days: i64) -> Value {
    serde_json::to_value(Timestamp::now_utc() + Duration::days(days)).unwrap()
}

fn season(name: &str, game: &str, from: i64, to: i64) -> Value {
    json!({
        "name": name,
        "game": game,
        "region": "Mena",
        "starts_at": at(from),
        "ends_at": at(to),
        "reason": "Season planned with the community",
    })
}

async fn harness() -> TestHarness {
    overwrite_config(|c| {
        c.api.games.igdb_client_id = String::new();
        c.api.games.steam = true;
    })
    .await;
    let harness = TestHarness::new().await;
    crate::util::games::forget("league", 10, &["steam:570", "steam:730", "steam:620"]).await;
    harness
}

#[rocket::async_test]
async fn operations_staff_open_seasons_with_a_reason() {
    let harness = harness().await;
    let support = member(&harness, vec![StaffRole::Support]).await;
    let ops = member(&harness, vec![StaffRole::Operations]).await;
    let support_token = sign_in(&harness, &support, 0).await;
    let ops_token = sign_in(&harness, &ops, 0).await;

    let body = season("Dota Spring", "steam:570", 0, 60);
    let (status, _) = send(
        &harness,
        &support,
        &support_token,
        Method::Post,
        "/staff/leagues",
        body.clone(),
    )
    .await;
    assert_eq!(status, Status::Forbidden);

    let mut no_reason = body.clone();
    no_reason["reason"] = json!("");
    let (status, _) = send(
        &harness,
        &ops,
        &ops_token,
        Method::Post,
        "/staff/leagues",
        no_reason,
    )
    .await;
    assert_eq!(status, Status::BadRequest);

    let (status, created) = send(
        &harness,
        &ops,
        &ops_token,
        Method::Post,
        "/staff/leagues",
        body,
    )
    .await;
    assert_eq!(status, Status::Ok, "{created}");
    assert_eq!(created["state"], "Active");
    assert_eq!(created["game"]["name"], "Dota 2", "from the catalogue");
    assert_eq!(created["points"]["first"], 100, "the defaults");
    assert_eq!(created["best_results"], 5);
    assert_eq!(created["per_server"], 2);
    assert_eq!(created["min_entries"], 4);
    let id = created["_id"].as_str().unwrap().to_string();

    // anyone signed in reads it
    let (status, list) = get(
        &harness,
        &support,
        &support_token,
        "/leagues?game=steam:570",
    )
    .await;
    assert_eq!(status, Status::Ok, "{list}");
    assert_eq!(list[0]["_id"], id.as_str());
    let (status, list) = get(
        &harness,
        &support,
        &support_token,
        "/leagues?state=Upcoming",
    )
    .await;
    assert_eq!(status, Status::Ok);
    assert_eq!(list.as_array().unwrap().len(), 0);
    let (status, table) = get(
        &harness,
        &support,
        &support_token,
        &format!("/leagues/{id}"),
    )
    .await;
    assert_eq!(status, Status::Ok, "{table}");
    assert_eq!(table["total"], 0);

    assert!(
        audit_actions(&harness)
            .await
            .contains(&("staff.league.create".to_string(), "Success".to_string()))
    );
}

#[rocket::async_test]
async fn a_season_keeps_its_rules() {
    let harness = harness().await;
    let ops = member(&harness, vec![StaffRole::Operations]).await;
    let token = sign_in(&harness, &ops, 0).await;
    let post = |body: Value| {
        let (harness, ops, token) = (&harness, &ops, token.clone());
        async move { send(harness, ops, &token, Method::Post, "/staff/leagues", body).await }
    };

    // too short, too long, in the past, an unknown game, a free-text game
    assert_eq!(
        post(season("Short", "steam:570", 1, 5)).await.0,
        Status::BadRequest
    );
    assert_eq!(
        post(season("Long", "steam:570", 1, 400)).await.0,
        Status::BadRequest
    );
    assert_eq!(
        post(season("Past", "steam:570", -10, 20)).await.0,
        Status::BadRequest
    );
    assert_eq!(
        post(season("Nothing", "steam:1", 1, 30)).await.0,
        Status::NotFound
    );
    assert_eq!(
        post(season("Free", "Chess", 1, 30)).await.0,
        Status::NotFound
    );
    let mut bad_points = season("Points", "steam:570", 1, 30);
    bad_points["points"] =
        json!({ "first": 10, "second": 70, "top4": 50, "top8": 30, "played": 10 });
    assert_eq!(post(bad_points).await.0, Status::BadRequest);

    let (status, first) = post(season("First", "steam:570", 1, 30)).await;
    assert_eq!(status, Status::Ok, "{first}");
    assert_eq!(first["state"], "Upcoming");
    // the same game and region may not overlap; another region or game may
    let (status, body) = post(season("Overlap", "steam:570", 20, 50)).await;
    assert_eq!(status, Status::BadRequest, "{body}");
    let mut europe = season("Europe", "steam:570", 20, 50);
    europe["region"] = json!("Europe");
    assert_eq!(post(europe).await.0, Status::Ok);
    assert_eq!(post(season("CS", "steam:730", 20, 50)).await.0, Status::Ok);
    assert_eq!(
        post(season("After", "steam:570", 31, 60)).await.0,
        Status::Ok
    );
}

#[rocket::async_test]
async fn a_started_season_changes_only_its_name_and_end() {
    let harness = harness().await;
    let ops = member(&harness, vec![StaffRole::Operations]).await;
    let token = sign_in(&harness, &ops, 0).await;
    let (status, upcoming) = send(
        &harness,
        &ops,
        &token,
        Method::Post,
        "/staff/leagues",
        season("Later", "steam:620", 2, 40),
    )
    .await;
    assert_eq!(status, Status::Ok, "{upcoming}");
    let later = upcoming["_id"].as_str().unwrap();
    let (status, body) = send(&harness, &ops, &token, Method::Patch, &format!("/staff/leagues/{later}"),
        json!({ "best_results": 3, "prizes": [{ "from": 1, "to": 1, "note": "To be decided" }], "reason": "Fewer results count" })).await;
    assert_eq!(status, Status::Ok, "{body}");
    assert_eq!(body["best_results"], 3);
    assert_eq!(body["prizes"][0]["note"], "To be decided");

    let (status, active) = send(
        &harness,
        &ops,
        &token,
        Method::Post,
        "/staff/leagues",
        season("Now", "steam:570", 0, 40),
    )
    .await;
    assert_eq!(status, Status::Ok, "{active}");
    let now = active["_id"].as_str().unwrap();
    let path = format!("/staff/leagues/{now}");
    let (status, _) = send(
        &harness,
        &ops,
        &token,
        Method::Patch,
        &path,
        json!({ "best_results": 3, "reason": "Change the rules" }),
    )
    .await;
    assert_eq!(
        status,
        Status::BadRequest,
        "rules are fixed once it started"
    );
    let (status, body) = send(
        &harness,
        &ops,
        &token,
        Method::Patch,
        &path,
        json!({ "name": "Now Renamed", "ends_at": at(50), "reason": "One more week" }),
    )
    .await;
    assert_eq!(status, Status::Ok, "{body}");
    assert_eq!(body["name"], "Now Renamed");

    // close early: frozen, closed, no more changes
    let (status, closed) = send(
        &harness,
        &ops,
        &token,
        Method::Post,
        &format!("{path}/close"),
        json!({ "reason": "Ended early" }),
    )
    .await;
    assert_eq!(status, Status::Ok, "{closed}");
    assert_eq!(closed["state"], "Closed");
    assert!(closed["final_table"].is_array());
    let (status, _) = send(
        &harness,
        &ops,
        &token,
        Method::Patch,
        &path,
        json!({ "name": "Again", "reason": "Rename it" }),
    )
    .await;
    assert_eq!(status, Status::BadRequest);
    let (status, _) = send(
        &harness,
        &ops,
        &token,
        Method::Post,
        &format!("{path}/close"),
        json!({ "reason": "Ended early" }),
    )
    .await;
    assert_eq!(status, Status::BadRequest, "closes once");
    // an upcoming season does not close
    let (status, _) = send(
        &harness,
        &ops,
        &token,
        Method::Post,
        &format!("/staff/leagues/{later}/close"),
        json!({ "reason": "Ended early" }),
    )
    .await;
    assert_eq!(status, Status::BadRequest);

    // a season without points may be deleted
    let (status, body) = send(
        &harness,
        &ops,
        &token,
        Method::Delete,
        &format!("/staff/leagues/{later}"),
        json!({ "reason": "Planned by mistake" }),
    )
    .await;
    assert_eq!(status, Status::Ok, "{body}");
    let (status, _) = get(&harness, &ops, &token, &format!("/leagues/{later}")).await;
    assert_eq!(status, Status::NotFound);

    let actions = audit_actions(&harness).await;
    for action in [
        "staff.league.edit",
        "staff.league.close",
        "staff.league.delete",
    ] {
        assert!(
            actions.contains(&(action.to_string(), "Success".to_string())),
            "{action}: {actions:?}"
        );
    }
}

#[rocket::async_test]
async fn leagues_switched_off_answer_leagues_disabled() {
    overwrite_config(|c| c.features.leagues.enabled = false).await;
    let harness = TestHarness::new().await;
    let ops = member(&harness, vec![StaffRole::Operations]).await;
    let token = sign_in(&harness, &ops, 0).await;
    let (status, body) = get(&harness, &ops, &token, "/leagues").await;
    assert_eq!(status, Status::Forbidden);
    assert_eq!(body["type"], "LeaguesDisabled");
    let (status, _) = send(
        &harness,
        &ops,
        &token,
        Method::Post,
        "/staff/leagues",
        season("Off", "steam:570", 0, 30),
    )
    .await;
    assert_eq!(status, Status::Forbidden);
}
