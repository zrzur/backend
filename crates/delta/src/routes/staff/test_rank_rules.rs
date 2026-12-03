//! The rank rules (owner, 2026-12-03) through the admin panel's own routes:
//! open ranks for anyone with two-factor (adults for moderation), appointed
//! ranks only from the owner or Leadership, for an adult whose identity was
//! checked and who has been on the team 90 days (the owner may waive the
//! days), billing and retired ranks for nobody. A child of `test`.

use super::*;
use revolt_database::{rank_roles, StaffRanks, TeamIdentity};
use rocket::http::Method::Post;

async fn about_you(harness: &TestHarness, user_id: &str, age: u8) {
    harness
        .db
        .upsert_team_identity(&TeamIdentity {
            id: user_id.to_string(),
            name: "Test Person".to_string(),
            age,
            country: "AT".to_string(),
            rules_version: "1".to_string(),
            rules_at: staff_now(),
            purge_at: None,
            reviewer: false,
        })
        .await
        .unwrap();
}

fn rank(key: &str, give: bool) -> Value {
    json!({ "rank": key, "give": give, "reason": "Team change" })
}

async fn give(harness: &TestHarness, actor: &Member, token: &str, target: &str, key: &str) -> (Status, Value) {
    send(harness, actor, token, Post, &format!("/staff/members/{target}/ranks"), rank(key, true)).await
}

async fn check_identity(harness: &TestHarness, actor: &Member, token: &str, target: &str) -> (Status, Value) {
    send(
        harness,
        actor,
        token,
        Post,
        &format!("/staff/members/{target}/identity-check"),
        json!({ "checked": true, "reason": "Saw an identity document" }),
    )
    .await
}

fn refused_for(body: &Value, why: &str) -> bool {
    body["type"] == "FailedValidation" && body["error"].as_str().unwrap_or_default().contains(why)
}

#[rocket::async_test]
async fn appointed_ranks_need_a_checked_identity() {
    let harness = TestHarness::new().await;
    let owner = member(&harness, vec![StaffRole::Owner]).await;
    let person = member(&harness, vec![]).await;
    let token = sign_in(&harness, &owner, 0).await;
    step_up(&harness, &owner, &token).await;

    let (status, body) = give(&harness, &owner, &token, &person.user.id, "head_support").await;
    assert_eq!(status, Status::BadRequest, "{body}");
    assert!(refused_for(&body, "NeedsVerifiedIdentity"), "{body}");

    // no "About you" yet: nothing to check
    let (status, body) = check_identity(&harness, &owner, &token, &person.user.id).await;
    assert_eq!(status, Status::BadRequest, "{body}");
    // under 18 in "About you": no check either
    about_you(&harness, &person.user.id, 17).await;
    assert_eq!(check_identity(&harness, &owner, &token, &person.user.id).await.0, Status::BadRequest);
    about_you(&harness, &person.user.id, 25).await;
    let (status, body) = check_identity(&harness, &owner, &token, &person.user.id).await;
    assert_eq!(status, Status::Ok, "{body}");
    assert_eq!(body["by"], json!(owner.user.id));

    // the owner may waive the 90 days
    let (status, body) = give(&harness, &owner, &token, &person.user.id, "head_support").await;
    assert_eq!(status, Status::Ok, "{body}");
    let actions = audit_actions(&harness).await;
    assert!(actions.iter().any(|(a, o)| a == "staff.identity.check" && o == "Success"));
    assert!(actions.iter().any(|(a, o)| a == "staff.rank.give" && o == "Denied"));
    assert!(actions.iter().any(|(a, o)| a == "staff.rank.give" && o == "Success"));

    // the ladder and who holds what
    let (status, body) = get(&harness, &owner, &token, "/staff/ranks").await;
    assert_eq!(status, Status::Ok, "{body}");
    let ladder = body["ladder"].as_array().unwrap();
    let head = ladder.iter().find(|r| r["key"] == "head_support").unwrap();
    assert_eq!(head["class"], "appointed");
    assert_eq!(head["adult"], true);
    let billing = ladder.iter().find(|r| r["key"] == "billing").unwrap();
    assert_eq!(billing["assignable"], false);
    assert!(body["members"]
        .as_array()
        .unwrap()
        .iter()
        .any(|m| m["user"] == json!(person.user.id) && m["ranks"] == json!(["head_support"])));
}

#[rocket::async_test]
async fn leadership_appoints_only_after_ninety_days() {
    let harness = TestHarness::new().await;
    let leader = member(&harness, rank_roles(&["leadership".to_string()])).await;
    harness
        .db
        .save_staff_ranks(
            &StaffRanks {
                id: leader.user.id.clone(),
                ranks: vec!["leadership".to_string()],
                version: 1,
                updated_at: staff_now(),
                updated_by: "test".to_string(),
                since: Some(staff_now() - 400 * 86_400_000),
                identity_checked: None,
            },
            None,
        )
        .await
        .unwrap();
    let person = member(&harness, vec![]).await;
    about_you(&harness, &person.user.id, 30).await;
    let token = sign_in(&harness, &leader, 0).await;
    step_up(&harness, &leader, &token).await;
    assert_eq!(check_identity(&harness, &leader, &token, &person.user.id).await.0, Status::Ok);

    // an open rank first: fine
    let (status, body) = give(&harness, &leader, &token, &person.user.id, "trial_helper").await;
    assert_eq!(status, Status::Ok, "{body}");
    // appointed, but new on the team: Leadership can't waive the days
    let (status, body) = give(&harness, &leader, &token, &person.user.id, "senior_support").await;
    assert_eq!(status, Status::BadRequest, "{body}");
    assert!(refused_for(&body, "NeedsTeamDays"), "{body}");

    // Leadership itself is the owner's to give
    let other = member(&harness, vec![]).await;
    let (status, _) = give(&harness, &leader, &token, &other.user.id, "leadership").await;
    assert_ne!(status, Status::Ok);
}

#[rocket::async_test]
async fn billing_and_retired_ranks_go_to_nobody() {
    let harness = TestHarness::new().await;
    let owner = member(&harness, vec![StaffRole::Owner]).await;
    let person = member(&harness, vec![]).await;
    about_you(&harness, &person.user.id, 40).await;
    let token = sign_in(&harness, &owner, 0).await;
    step_up(&harness, &owner, &token).await;
    assert_eq!(check_identity(&harness, &owner, &token, &person.user.id).await.0, Status::Ok);
    for key in ["billing", "senior_billing", "billing_lead", "trial", "reviewer", "trust_safety"] {
        let (status, body) = give(&harness, &owner, &token, &person.user.id, key).await;
        assert_eq!(status, Status::BadRequest, "{key}: {body}");
        assert!(refused_for(&body, "NotAssignable"), "{key}: {body}");
    }
}

#[rocket::async_test]
async fn open_ranks_need_two_factor_and_moderation_an_adult() {
    let harness = TestHarness::new().await;
    let owner = member(&harness, vec![StaffRole::Owner]).await;
    let token = sign_in(&harness, &owner, 0).await;
    step_up(&harness, &owner, &token).await;

    // no authenticator app
    let (_, _, plain) = harness.new_user().await;
    let (status, body) = give(&harness, &owner, &token, &plain.id, "trial_helper").await;
    assert_eq!(status, Status::BadRequest, "{body}");
    assert!(refused_for(&body, "NeedsTwoFactor"), "{body}");

    // no declared age: not an adult, so no moderation
    let (mut account, _, teen) = harness.new_user_without_age().await;
    enable_totp(&harness, &mut account).await;
    let (status, body) = give(&harness, &owner, &token, &teen.id, "trial_moderator").await;
    assert_eq!(status, Status::BadRequest, "{body}");
    assert!(refused_for(&body, "NeedsAdult"), "{body}");
    // but helping in support is open to them
    let (status, body) = give(&harness, &owner, &token, &teen.id, "trial_helper").await;
    assert_eq!(status, Status::Ok, "{body}");
}

#[rocket::async_test]
async fn identity_checks_are_for_the_owner_and_leadership() {
    let harness = TestHarness::new().await;
    let head = member(&harness, vec![StaffRole::Support]).await;
    let person = member(&harness, vec![]).await;
    about_you(&harness, &person.user.id, 30).await;
    let token = sign_in(&harness, &head, 0).await;
    step_up(&harness, &head, &token).await;
    let (status, _) = check_identity(&harness, &head, &token, &person.user.id).await;
    assert_eq!(status, Status::Forbidden);
    assert!(audit_actions(&harness)
        .await
        .iter()
        .any(|(a, o)| a == "staff.identity.check" && o == "Denied"));
    // nor for oneself, even the owner
    let owner = member(&harness, vec![StaffRole::Owner]).await;
    about_you(&harness, &owner.user.id, 30).await;
    let owner_token = sign_in(&harness, &owner, 0).await;
    step_up(&harness, &owner, &owner_token).await;
    assert_eq!(check_identity(&harness, &owner, &owner_token, &owner.user.id).await.0, Status::Forbidden);
}
