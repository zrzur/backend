//! Linked accounts and three strikes: staff link accounts of one person
//! (`POST /staff/users/<id>/links`); after two warnings or other penalties
//! on any of them, the third bans every linked account. A child of `test`,
//! so it uses the same staff helpers.

use super::*;
use revolt_models::v0::{SafetyAction, SafetyActionKind, UserFlags};
use rocket::http::Method::{Get, Post};

use crate::routes::safety::actions::THREE_STRIKES_REASON;

/// A Trust & Safety member with a staff session
async fn reviewer(harness: &TestHarness) -> (Member, String) {
    let ts = member(harness, vec![StaffRole::TrustSafety]).await;
    let token = sign_in(harness, &ts, 0).await;
    (ts, token)
}

/// A warning from the user page; gives the action
async fn warn(harness: &TestHarness, ts: &Member, token: &str, user: &str) -> SafetyAction {
    let (status, body) = send(
        harness,
        ts,
        token,
        Post,
        &format!("/staff/users/{user}/actions"),
        json!({ "kind": "Warning", "category": "Spam", "public_reason": "Sending the same link everywhere" }),
    )
    .await;
    assert_eq!(status, Status::Ok, "{body}");
    serde_json::from_value(body).unwrap()
}

async fn link(harness: &TestHarness, ts: &Member, token: &str, user: &str, other: &str) -> (Status, Value) {
    send(
        harness,
        ts,
        token,
        Post,
        &format!("/staff/users/{user}/links"),
        json!({ "other_id": other, "note": "Same e-mail provider and the same writing" }),
    )
    .await
}

async fn banned(harness: &TestHarness, user: &str) -> bool {
    let user = harness.db.fetch_user(user).await.unwrap();
    user.flags.unwrap_or_default() & UserFlags::Banned as i32 != 0
}

/// The automatic bans recorded for an account
async fn automatic_bans(harness: &TestHarness, user: &str) -> Vec<SafetyAction> {
    harness
        .db
        .fetch_safety_actions_for_user(user)
        .await
        .unwrap()
        .into_iter()
        .filter(|a| a.kind == SafetyActionKind::BanAccount)
        .collect()
}

#[rocket::async_test]
async fn a_third_violation_after_two_warnings_bans_the_account() {
    let harness = TestHarness::new().await;
    let (ts, token) = reviewer(&harness).await;
    let (_, _, target) = harness.new_user().await;

    warn(&harness, &ts, &token, &target.id).await;
    warn(&harness, &ts, &token, &target.id).await;
    assert!(!banned(&harness, &target.id).await, "two warnings are not a ban");
    let third = warn(&harness, &ts, &token, &target.id).await;
    assert_eq!(third.kind, SafetyActionKind::Warning, "the third action itself is taken");

    assert!(banned(&harness, &target.id).await, "the third violation bans");
    assert!(harness.db.fetch_account(&target.id).await.unwrap().disabled);
    let bans = automatic_bans(&harness, &target.id).await;
    assert_eq!(bans.len(), 1, "{bans:?}");
    let ban = &bans[0];
    assert!(ban.automated_decision && !ban.automated_detection);
    assert_eq!(ban.actor_id, "system");
    assert_eq!(ban.public_reason, THREE_STRIKES_REASON);
    assert_eq!(ban.case_id, third.case_id, "filed under the case of the third violation");
    assert_eq!(ban.category, third.category);
    assert!(ban.appealable && ban.revoked.is_none() && ban.expires_at.is_none());

    // once banned, another action bans nothing twice
    warn(&harness, &ts, &token, &target.id).await;
    assert_eq!(automatic_bans(&harness, &target.id).await.len(), 1);
}

#[rocket::async_test]
async fn a_violation_on_one_linked_account_bans_every_account_of_the_person() {
    let harness = TestHarness::new().await;
    let (ts, token) = reviewer(&harness).await;
    let (_, _, a) = harness.new_user().await;
    let (_, _, b) = harness.new_user().await;
    let (_, _, c) = harness.new_user().await;
    let (_, _, stranger) = harness.new_user().await;
    let (status, body) = link(&harness, &ts, &token, &a.id, &b.id).await;
    assert_eq!(status, Status::Ok, "{body}");
    assert_eq!(body["user_ids"], json!([a.id, b.id]));
    assert_eq!(body["actor_id"], json!(ts.user.id));
    // linked through b
    let (status, body) = link(&harness, &ts, &token, &c.id, &b.id).await;
    assert_eq!(status, Status::Ok, "{body}");

    // staff see the links in the account's history
    let (status, history) = send(&harness, &ts, &token, Get, &format!("/staff/safety/users/{}", a.id), Value::Null).await;
    assert_eq!(status, Status::Ok, "{history}");
    let mut linked: Vec<String> = serde_json::from_value(history["linked_accounts"].clone()).unwrap();
    linked.sort();
    let mut expected = vec![b.id.clone(), c.id.clone()];
    expected.sort();
    assert_eq!(linked, expected);

    warn(&harness, &ts, &token, &a.id).await;
    warn(&harness, &ts, &token, &a.id).await;
    assert!(!banned(&harness, &a.id).await && !banned(&harness, &b.id).await);
    let third = warn(&harness, &ts, &token, &b.id).await;

    for user in [&a, &b, &c] {
        assert!(banned(&harness, &user.id).await, "{} is banned", user.id);
        let bans = automatic_bans(&harness, &user.id).await;
        assert_eq!(bans.len(), 1, "{bans:?}");
        assert_eq!(bans[0].case_id, third.case_id);
        assert!(bans[0].automated_decision);
    }
    assert!(!banned(&harness, &stranger.id).await, "nobody else");

    let actions = audit_actions(&harness).await;
    assert!(actions.iter().any(|(a, o)| a == "staff.user.link" && o == "Success"), "{actions:?}");
}

#[rocket::async_test]
async fn one_warning_and_another_violation_are_no_ban() {
    let harness = TestHarness::new().await;
    let (ts, token) = reviewer(&harness).await;
    let (_, _, target) = harness.new_user().await;
    warn(&harness, &ts, &token, &target.id).await;
    warn(&harness, &ts, &token, &target.id).await;
    assert!(!banned(&harness, &target.id).await);
    assert!(automatic_bans(&harness, &target.id).await.is_empty());
    assert!(!harness.db.fetch_account(&target.id).await.unwrap().disabled);
}

#[rocket::async_test]
async fn revoked_warnings_do_not_count() {
    let harness = TestHarness::new().await;
    let (ts, token) = reviewer(&harness).await;
    let (_, _, target) = harness.new_user().await;
    let first = warn(&harness, &ts, &token, &target.id).await;
    warn(&harness, &ts, &token, &target.id).await;
    let (status, body) = send(
        &harness,
        &ts,
        &token,
        Post,
        &format!("/staff/safety/actions/{}/revoke", first.id),
        json!({ "reason": "Given by mistake" }),
    )
    .await;
    assert_eq!(status, Status::Ok, "{body}");

    // one warning still counts: this is the second violation
    warn(&harness, &ts, &token, &target.id).await;
    assert!(!banned(&harness, &target.id).await, "a revoked warning is no strike");
    // and this the third
    warn(&harness, &ts, &token, &target.id).await;
    assert!(banned(&harness, &target.id).await);
    assert_eq!(automatic_bans(&harness, &target.id).await.len(), 1);
}

#[rocket::async_test]
async fn linking_refuses_one_account_twice_bots_and_repeats() {
    let harness = TestHarness::new().await;
    let (ts, token) = reviewer(&harness).await;
    let (_, _, a) = harness.new_user().await;
    let (_, _, b) = harness.new_user().await;
    let (bot, _) = harness.new_bot(&a).await;

    // the same account
    let (status, body) = link(&harness, &ts, &token, &a.id, &a.id).await;
    assert_eq!((status, body["type"].as_str()), (Status::BadRequest, Some("InvalidOperation")), "{body}");
    // a bot, either way round
    let (status, body) = link(&harness, &ts, &token, &a.id, &bot.id).await;
    assert_eq!((status, body["type"].as_str()), (Status::BadRequest, Some("IsBot")), "{body}");
    let (status, body) = link(&harness, &ts, &token, &bot.id, &a.id).await;
    assert_eq!(body["type"], json!("IsBot"), "{status} {body}");
    // an account that does not exist
    let (status, _) = link(&harness, &ts, &token, &a.id, "01ZZZZZZZZZZZZZZZZZZZZZZZZ").await;
    assert_eq!(status, Status::NotFound);

    // once, then never again, in either order
    assert_eq!(link(&harness, &ts, &token, &a.id, &b.id).await.0, Status::Ok);
    let (status, body) = link(&harness, &ts, &token, &b.id, &a.id).await;
    assert_eq!((status, body["type"].as_str()), (Status::BadRequest, Some("NoEffect")), "{body}");
    assert_eq!(harness.db.fetch_safety_account_links(&a.id).await.unwrap().len(), 1);
    assert!(harness.db.fetch_safety_account_links(&bot.id).await.unwrap().is_empty());

    // Support may not link accounts
    let support = member(&harness, vec![StaffRole::Support]).await;
    let s_token = sign_in(&harness, &support, 0).await;
    let (_, _, c) = harness.new_user().await;
    let (status, body) = link(&harness, &support, &s_token, &a.id, &c.id).await;
    assert_eq!(status, Status::Forbidden);
    assert_eq!(body["permission"], "platform.reports.resolve");
    assert!(harness.db.fetch_safety_account_links(&c.id).await.unwrap().is_empty());
}
