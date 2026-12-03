//! The panel gate (`panel.rs`, `gate.rs`): who may open a staff session at
//! all. A child of `test`, so it uses the same staff helpers. The harness
//! starts with the gate open to all; these tests close it first.

use super::*;
use revolt_database::{StaffPanelGate, StaffRanks, PANEL_GATE_MAX_LEVEL};
use rocket::http::Method::{Delete, Post, Put};

/// Set the gate as the owner would, past the API
async fn set_gate(harness: &TestHarness, level: u8, departments: &[&str]) {
    let current = harness.db.fetch_staff_panel_gate().await.unwrap();
    let gate = StaffPanelGate {
        open_level: level,
        departments: departments.iter().map(|d| d.to_string()).collect(),
        version: current.as_ref().map(|g| g.version + 1).unwrap_or(1),
        updated_by: "test".to_string(),
        ..StaffPanelGate::closed()
    };
    assert!(harness
        .db
        .save_staff_panel_gate(&gate, current.map(|g| g.version))
        .await
        .unwrap());
}

async fn give_ranks(harness: &TestHarness, user_id: &str, ranks: &[&str]) {
    let row = StaffRanks {
        id: user_id.to_string(),
        ranks: ranks.iter().map(|r| r.to_string()).collect(),
        version: 1,
        updated_at: staff_now(),
        updated_by: "test".to_string(),
        since: None,
        identity_checked: None,
    };
    assert!(harness.db.save_staff_ranks(&row, None).await.unwrap());
}

async fn access(harness: &TestHarness, session: &Session) -> Value {
    let res = harness
        .client
        .get("/staff/access")
        .header(Header::new("x-session-token", session.token.clone()))
        .dispatch()
        .await;
    assert_eq!(res.status(), Status::Ok);
    res.into_json().await.unwrap()
}

fn has(actions: &[(String, String)], action: &str, outcome: &str) -> bool {
    actions.iter().any(|(a, o)| a == action && o == outcome)
}

#[rocket::async_test]
async fn closed_gate_lets_only_owners_in() {
    let harness = TestHarness::new().await;
    set_gate(&harness, 0, &[]).await;
    let owner = member(&harness, vec![StaffRole::Owner]).await;
    let leader = member(&harness, vec![StaffRole::Security, StaffRole::TrustSafety]).await;
    give_ranks(&harness, &leader.user.id, &["leadership"]).await;
    let support = member(&harness, vec![StaffRole::Support]).await;

    sign_in(&harness, &owner, 0).await;
    for m in [&leader, &support] {
        let (status, body) = open(&harness, &m.session, &code(0)).await;
        assert_eq!(status, Status::Forbidden, "{body}");
        assert_eq!(body["type"], "MissingPlatformPermission");
        assert_eq!(body["permission"], "platform.panel");
    }
    assert!(has(&audit_actions(&harness).await, "staff.panel.closed", "Denied"));

    // the refused code was not spent: once the gate opens, it works
    set_gate(&harness, 1, &[]).await;
    sign_in(&harness, &leader, 0).await;
    // Support is not Leadership
    assert_eq!(open(&harness, &support.session, &code(1)).await.0, Status::Forbidden);
}

#[rocket::async_test]
async fn closing_the_gate_ends_live_sessions() {
    let harness = TestHarness::new().await;
    let owner = member(&harness, vec![StaffRole::Owner]).await;
    let support = member(&harness, vec![StaffRole::Support]).await;
    give_ranks(&harness, &support.user.id, &["support"]).await;
    let owner_token = sign_in(&harness, &owner, 0).await;
    let token = sign_in(&harness, &support, -1).await;
    assert_eq!(get(&harness, &support, &token, "/staff/me").await.0, Status::Ok);

    set_gate(&harness, 0, &[]).await;
    assert_eq!(get(&harness, &support, &token, "/staff/me").await.0, Status::Unauthorized);
    assert!(has(&audit_actions(&harness).await, "staff.panel.closed", "Denied"));
    // and stays ended when the gate opens again: a new sign-in is needed
    set_gate(&harness, PANEL_GATE_MAX_LEVEL, &[]).await;
    assert_eq!(get(&harness, &support, &token, "/staff/me").await.0, Status::Unauthorized);
    // the owner was never touched
    assert_eq!(get(&harness, &owner, &owner_token, "/staff/me").await.0, Status::Ok);
}

#[rocket::async_test]
async fn gate_levels_and_departments() {
    let harness = TestHarness::new().await;
    let head = member(&harness, vec![StaffRole::Support]).await;
    give_ranks(&harness, &head.user.id, &["head_support"]).await;
    let moderator = member(&harness, vec![StaffRole::TrustSafety]).await;
    give_ranks(&harness, &moderator.user.id, &["trust_safety"]).await;
    let rankless = member(&harness, vec![StaffRole::Analyst]).await;

    // heads of departments only
    set_gate(&harness, 2, &[]).await;
    sign_in(&harness, &head, 0).await;
    assert_eq!(open(&harness, &moderator.session, &code(0)).await.0, Status::Forbidden);
    assert_eq!(open(&harness, &rankless.session, &code(0)).await.0, Status::Forbidden);

    // every level, Support only
    set_gate(&harness, PANEL_GATE_MAX_LEVEL, &["support"]).await;
    assert_eq!(open(&harness, &moderator.session, &code(1)).await.0, Status::Forbidden);
    assert_eq!(open(&harness, &rankless.session, &code(1)).await.0, Status::Forbidden);

    // everyone: a grant without a rank too
    set_gate(&harness, PANEL_GATE_MAX_LEVEL, &[]).await;
    sign_in(&harness, &moderator, 1).await;
    sign_in(&harness, &rankless, 1).await;
}

#[rocket::async_test]
async fn access_tells_only_what_the_app_needs() {
    let harness = TestHarness::new().await;
    set_gate(&harness, 0, &[]).await;
    let (_, outsider, _) = harness.new_user().await;
    let body = access(&harness, &outsider).await;
    assert_eq!(body["staff"], false);
    assert_eq!(body["admitted"], false);
    assert_eq!(body["ranks"], json!([]));

    let support = member(&harness, vec![StaffRole::Support]).await;
    give_ranks(&harness, &support.user.id, &["support", "translator"]).await;
    let body = access(&harness, &support.session).await;
    assert_eq!(body["staff"], true);
    assert_eq!(body["admitted"], false);
    assert_eq!(body["owner"], false);
    assert_eq!(body["totp"], true);
    assert_eq!(body["ranks"][0]["key"], "support");

    let owner = member(&harness, vec![StaffRole::Owner]).await;
    let body = access(&harness, &owner.session).await;
    assert_eq!(body["admitted"], true);
    assert_eq!(body["owner"], true);

    // no ordinary session: nothing at all
    let res = harness.client.get("/staff/access").dispatch().await;
    assert_eq!(res.status(), Status::Unauthorized);
}

#[rocket::async_test]
async fn only_the_owner_moves_the_gate_with_a_step_up() {
    let harness = TestHarness::new().await;
    let owner = member(&harness, vec![StaffRole::Owner]).await;
    // every role there is but Owner: still not enough
    let strong = member(
        &harness,
        StaffRole::ALL
            .iter()
            .copied()
            .filter(|r| *r != StaffRole::Owner)
            .collect(),
    )
    .await;
    let owner_token = sign_in(&harness, &owner, 0).await;
    let strong_token = sign_in(&harness, &strong, -1).await;
    let version = harness.db.fetch_staff_panel_gate().await.unwrap().unwrap().version;
    let change = json!({ "open_level": 0, "departments": [], "version": version, "reason": "owners only for now" });

    let (status, _) = get(&harness, &strong, &strong_token, "/staff/panel-gate").await;
    assert_eq!(status, Status::Forbidden);
    let (status, _) = send(&harness, &strong, &strong_token, Put, "/staff/panel-gate", change.clone()).await;
    assert_eq!(status, Status::Forbidden);

    // the owner, without a fresh code
    let (status, body) = send(&harness, &owner, &owner_token, Put, "/staff/panel-gate", change.clone()).await;
    assert_eq!(status, Status::Forbidden);
    assert_eq!(body["type"], "NotElevated");

    step_up(&harness, &owner, &owner_token).await;
    // a bad change is refused, nothing written
    let bad = json!({ "open_level": 9, "departments": [], "version": version, "reason": "x" });
    assert_eq!(send(&harness, &owner, &owner_token, Put, "/staff/panel-gate", bad).await.0, Status::BadRequest);
    let stale = json!({ "open_level": 0, "departments": [], "version": version + 5, "reason": "x" });
    assert_eq!(send(&harness, &owner, &owner_token, Put, "/staff/panel-gate", stale).await.0, Status::BadRequest);

    let (status, body) = send(&harness, &owner, &owner_token, Put, "/staff/panel-gate", change).await;
    assert_eq!(status, Status::Ok, "{body}");
    assert_eq!(body["open_level"], 0);
    assert_eq!(body["version"], version + 1);
    let actions = audit_actions(&harness).await;
    assert!(has(&actions, "staff.panel.gate", "Success"));
    assert!(has(&actions, "staff.access.denied", "Denied"));

    // and it took effect: the strong one's session is over
    assert_eq!(get(&harness, &strong, &strong_token, "/staff/me").await.0, Status::Unauthorized);
    let (status, body) = get(&harness, &owner, &owner_token, "/staff/panel-gate").await;
    assert_eq!(status, Status::Ok);
    assert!(body["known_departments"].as_array().unwrap().contains(&json!("support")));
}

#[rocket::async_test]
async fn the_gate_is_checked_before_the_code() {
    let harness = TestHarness::new().await;
    set_gate(&harness, 0, &[]).await;
    let support = member(&harness, vec![StaffRole::Support]).await;
    // wrong codes from a refused person: refused by the gate, not counted
    // as wrong codes (no lock-out), and no code check is made at all
    for _ in 0..6 {
        let (status, body) = open(&harness, &support.session, "000000").await;
        assert_eq!(status, Status::Forbidden, "{body}");
        assert_eq!(body["type"], "MissingPlatformPermission");
    }
    set_gate(&harness, PANEL_GATE_MAX_LEVEL, &[]).await;
    sign_in(&harness, &support, 0).await;
}

#[rocket::async_test]
async fn every_change_needs_a_code_of_its_own() {
    let harness = TestHarness::new().await;
    // as in production: a code for every change
    set_gate(&harness, PANEL_GATE_MAX_LEVEL, &[]).await;
    let ts = member(&harness, vec![StaffRole::TrustSafety]).await;
    let token = sign_in(&harness, &ts, -1).await;
    let word = |pattern: &str| json!({ "pattern": pattern, "category": "Spam", "allow": false, "reason": "Spam wave" });

    // reads need nothing more
    assert_eq!(get(&harness, &ts, &token, "/staff/me").await.0, Status::Ok);
    let check = json!({ "text": "hello" });
    assert_eq!(send(&harness, &ts, &token, Post, "/staff/words/check", check).await.0, Status::Ok);

    // a change without a code
    let (status, body) = send(&harness, &ts, &token, Post, "/staff/words", word("spamword")).await;
    assert_eq!(status, Status::Forbidden, "{body}");
    assert_eq!(body["type"], "NotElevated");
    assert!(has(&audit_actions(&harness).await, "staff.step_up.missing", "Denied"));

    // one code, one change
    step_up(&harness, &ts, &token).await;
    let (status, body) = send(&harness, &ts, &token, Post, "/staff/words", word("spamword")).await;
    assert_eq!(status, Status::Ok, "{body}");
    let (status, body) = send(&harness, &ts, &token, Post, "/staff/words", word("otherword")).await;
    assert_eq!(status, Status::Forbidden, "{body}");
    assert_eq!(body["type"], "NotElevated");

    // signing out needs no code
    assert_eq!(send(&harness, &ts, &token, Delete, "/staff/session", json!({})).await.0, Status::Ok);
}

#[rocket::async_test]
async fn a_session_lasts_ten_minutes_at_most() {
    let harness = TestHarness::new().await;
    let owner = member(&harness, vec![StaffRole::Owner]).await;
    let (status, body) = open(&harness, &owner.session, &code(0)).await;
    assert_eq!(status, Status::Ok, "{body}");
    let left = body["expires_at"].as_i64().unwrap() - staff_now();
    assert!(left <= 10 * 60 * 1000 && left > 9 * 60 * 1000, "{left}");
    assert!(body["idle_timeout_ms"].as_i64().unwrap() <= 10 * 60 * 1000);
}

#[test]
fn what_counts_as_a_change() {
    use super::super::guard::is_change;
    use rocket::http::Method;
    assert!(!is_change(Method::Get, "/staff/users"));
    assert!(!is_change(Method::Delete, "/staff/session"));
    assert!(!is_change(Method::Post, "/staff/session/step-up"));
    assert!(!is_change(Method::Post, "/staff/words/check"));
    assert!(is_change(Method::Post, "/staff/words"));
    assert!(is_change(Method::Delete, "/staff/words/abc"));
    assert!(is_change(Method::Put, "/staff/panel-gate"));
    assert!(is_change(Method::Patch, "/staff/safety/cases/x"));
    assert!(is_change(Method::Post, "/staff/members/x/revoke-sessions"));
}
