//! The owners' own grant of a program badge (`/desk-review badge
//! propose_grant`, `confirm_grant`, `refuse_grant`, `grants_pending`): one
//! Owner proposes, the other confirms, both with a fresh code, neither of
//! them the person. A plain `badge give` keeps refusing program badges.

use revolt_database::{
    BadgeSource, OwnerGrantRequest, OwnerGrantStatus, StaffRole, held_badges, staff_now,
};
use revolt_models::v0::ApplicationCommand;
use revolt_result::ErrorType;
use rocket::http::Status;
use serde_json::{Value, json};

use super::super::owner_grant::{
    DataOwnerGrantProposal, DataOwnerGrantRefusal, confirm_owner_grant, inbox_line,
    pending_owner_grants, propose_owner_grant, refuse_owner_grant, status_of,
};
use super::framework_tests::context_of;
use super::moderation_tests::{all_areas, card, confirm, press, recorded, step_up, text, user_opt};
use super::tests::{Person, Stage, error_type, register_served, stage};

async fn register_review(s: &Stage) -> ApplicationCommand {
    register_served(s).await.remove("desk-review").unwrap()
}

/// The card is refused at `/run`; gives the error
async fn refused_card(
    s: &Stage,
    who: &Person,
    command: &ApplicationCommand,
    name: &str,
    options: Value,
) -> String {
    let pressed = press(s, who, command, "badge", name, options).await;
    let (status, body) = s.hand("run", &pressed).await;
    assert_ne!(status, Status::Ok, "badge {name}: {body}");
    error_type(&body).to_string()
}

fn proposal(badge: &str) -> DataOwnerGrantProposal {
    DataOwnerGrantProposal {
        badge: badge.to_string(),
        reason: "Known creator, the owners agreed".to_string(),
        days: None,
    }
}

/// The last record of a person: (action, outcome, summary)
async fn last(s: &Stage, who: &Person) -> (String, String, String) {
    s.records(who).await.pop().unwrap()
}

/// Two Owners signed in on the desk, and the review command. A fresh code
/// is asked for after a card is made (`step_up`), once per person.
async fn two_owners(s: &Stage) -> (Person, Person, ApplicationCommand) {
    all_areas(s);
    let first = s.person(vec![StaffRole::Owner]).await;
    let second = s.person(vec![StaffRole::Owner]).await;
    s.sign_in(&first, -1).await;
    s.sign_in(&second, -1).await;
    let command = register_review(s).await;
    (first, second, command)
}

/// A plain `badge give` of a program badge is refused as before: no
/// program application backs it
#[rocket::async_test]
async fn plain_badge_give_still_refuses_a_program_badge() {
    let s = stage().await;
    let (owner, _, command) = two_owners(&s).await;
    let (_, _, someone) = s.harness.new_user().await;
    for badge in ["content_creator", "partner"] {
        let error = refused_card(
            &s,
            &owner,
            &command,
            "give",
            json!([
                user_opt(&someone.id),
                text("badge", badge),
                text("reason", "Known creator")
            ]),
        )
        .await;
        assert_eq!(error, "FailedValidation", "{badge}");
        let (action, outcome, summary) = last(&s, &owner).await;
        assert_eq!(
            (action.as_str(), outcome.as_str()),
            ("staff.desk.badge.grant", "Denied")
        );
        assert_eq!(summary, format!("{badge} denied:ineligible via desk"));
    }
    assert!(
        !held_badges(&s.harness.db, &someone.id)
            .await
            .unwrap()
            .contains("content_creator")
    );
}

/// Owner A proposes, owner B confirms: the badge is given, recorded as an
/// owner grant with both ids; A can't confirm their own proposal
#[rocket::async_test]
async fn one_owner_proposes_and_the_other_confirms() {
    let s = stage().await;
    let (a, b, command) = two_owners(&s).await;
    let (_, _, someone) = s.harness.new_user().await;

    let c = card(
        &s,
        &a,
        &command,
        "badge",
        "propose_grant",
        json!([
            user_opt(&someone.id),
            text("badge", "content_creator"),
            text("reason", "Known creator, the owners agreed"),
            { "type": "Integer", "name": "days", "value": 30 }
        ]),
    )
    .await;
    assert!(c.danger(), "{}", c.view);
    // a fresh code, made after the card
    let (_, body) = confirm(&s, &a, &c).await;
    assert_eq!(error_type(&body), "NotElevated", "{body}");
    step_up(&s, &a, 0).await;
    let (status, body) = confirm(&s, &a, &c).await;
    assert_eq!(status, Status::Ok, "{body}");
    recorded(&s, &a, "staff.badge.owner_grant.propose").await;
    // nothing is given yet
    assert!(
        !held_badges(&s.harness.db, &someone.id)
            .await
            .unwrap()
            .contains("content_creator")
    );
    let pending = s
        .harness
        .db
        .fetch_pending_owner_grant_requests()
        .await
        .unwrap();
    let request = pending.iter().find(|r| r.user_id == someone.id).unwrap();
    assert_eq!(request.requested_by, a.user.id);
    assert_eq!(request.badge, "content_creator");
    assert_eq!(request.days, Some(30));

    // the two-person rule: never your own proposal
    let error = refused_card(
        &s,
        &a,
        &command,
        "confirm_grant",
        json!([text("request", &request.id)]),
    )
    .await;
    assert_eq!(error, "NotPrivileged");
    let (action, outcome, summary) = last(&s, &a).await;
    assert_eq!(
        (action.as_str(), outcome.as_str()),
        ("staff.badge.owner_grant.confirm", "Denied")
    );
    assert!(summary.ends_with("denied:same_person"), "{summary}");
    let staff = context_of(&s, &a).await;
    let error = confirm_owner_grant(&s.harness.db, &staff, &request.id)
        .await
        .unwrap_err();
    assert!(matches!(error.error_type, ErrorType::NotPrivileged));

    // the other Owner confirms
    let c = card(
        &s,
        &b,
        &command,
        "badge",
        "confirm_grant",
        json!([text("request", &request.id)]),
    )
    .await;
    assert!(c.danger());
    step_up(&s, &b, 0).await;
    let (status, body) = confirm(&s, &b, &c).await;
    assert_eq!(status, Status::Ok, "{body}");
    recorded(&s, &b, "staff.badge.owner_grant.confirm").await;

    let grants = s.harness.db.fetch_badge_grants(&someone.id).await.unwrap();
    let grant = grants
        .iter()
        .find(|g| g.badge == "content_creator")
        .unwrap();
    assert!(grant.held(staff_now()));
    assert_eq!(grant.source, BadgeSource::OwnerGrant);
    assert_eq!(grant.granted_by, b.user.id);
    assert_eq!(
        grant.source_ref.as_deref(),
        Some(format!("owner_grant:{}:{}:{}", request.id, a.user.id, b.user.id).as_str())
    );
    assert!(grant.expires_at.is_some());
    let decided = s
        .harness
        .db
        .fetch_owner_grant_request(&request.id)
        .await
        .unwrap();
    assert_eq!(decided.status, OwnerGrantStatus::Confirmed);
    assert_eq!(decided.decided_by.as_deref(), Some(b.user.id.as_str()));
    // the record names both owners
    let (_, _, summary) = s
        .records(&b)
        .await
        .into_iter()
        .rev()
        .find(|r| r.0 == "staff.badge.owner_grant.confirm" && r.1 == "Success")
        .unwrap();
    assert!(summary.contains(&a.user.id) && summary.contains(&b.user.id), "{summary}");

    // confirmed once: never again
    let staff = context_of(&s, &b).await;
    let error = confirm_owner_grant(&s.harness.db, &staff, &request.id)
        .await
        .unwrap_err();
    assert!(matches!(error.error_type, ErrorType::InvalidOperation));
}

/// Only Owners propose and confirm: a senior support member (who may give
/// ordinary badges) is refused and recorded
#[rocket::async_test]
async fn a_non_owner_can_neither_propose_nor_confirm() {
    let s = stage().await;
    let (a, _, command) = two_owners(&s).await;
    let senior = s.person(vec![StaffRole::SeniorSupport]).await;
    s.sign_in(&senior, -1).await;
    let (_, _, someone) = s.harness.new_user().await;

    let error = refused_card(
        &s,
        &senior,
        &command,
        "propose_grant",
        json!([
            user_opt(&someone.id),
            text("badge", "partner"),
            text("reason", "Our partner")
        ]),
    )
    .await;
    assert_eq!(error, "NotPrivileged");
    let (action, outcome, summary) = last(&s, &senior).await;
    assert_eq!(
        (action.as_str(), outcome.as_str()),
        ("staff.badge.owner_grant.propose", "Denied")
    );
    assert!(summary.ends_with("denied:owner_only"), "{summary}");
    // with a fresh code too
    step_up(&s, &senior, 0).await;
    let staff = context_of(&s, &senior).await;
    let error = propose_owner_grant(&s.harness.db, &staff, &someone.id, proposal("partner"))
        .await
        .unwrap_err();
    assert!(matches!(error.error_type, ErrorType::NotPrivileged));

    // a real proposal by an Owner: the senior can't confirm it
    step_up(&s, &a, 0).await;
    let owner = context_of(&s, &a).await;
    let request = propose_owner_grant(&s.harness.db, &owner, &someone.id, proposal("partner"))
        .await
        .unwrap();
    let error = refused_card(
        &s,
        &senior,
        &command,
        "confirm_grant",
        json!([text("request", &request.id)]),
    )
    .await;
    assert_eq!(error, "NotPrivileged");
    let error = confirm_owner_grant(&s.harness.db, &staff, &request.id)
        .await
        .unwrap_err();
    assert!(matches!(error.error_type, ErrorType::NotPrivileged));
    let error = pending_owner_grants(&s.harness.db, &staff)
        .await
        .unwrap_err();
    assert!(matches!(error.error_type, ErrorType::NotPrivileged));
    assert!(
        !held_badges(&s.harness.db, &someone.id)
            .await
            .unwrap()
            .contains("partner")
    );
}

/// The person can be neither owner; a badge outside the list, or one the
/// record already backs, is refused
#[rocket::async_test]
async fn the_receiver_is_never_an_owner() {
    let s = stage().await;
    let (a, b, command) = two_owners(&s).await;
    for (user, code) in [(&a.user.id, "self"), (&b.user.id, "owner")] {
        let error = refused_card(
            &s,
            &a,
            &command,
            "propose_grant",
            json!([
                user_opt(user),
                text("badge", "partner"),
                text("reason", "Our partner")
            ]),
        )
        .await;
        assert_eq!(error, "NotPrivileged", "{code}");
        let (action, outcome, summary) = last(&s, &a).await;
        assert_eq!(
            (action.as_str(), outcome.as_str()),
            ("staff.badge.owner_grant.propose", "Denied")
        );
        assert!(summary.ends_with(&format!("denied:{code}")), "{summary}");
    }
    step_up(&s, &a, 0).await;
    let staff = context_of(&s, &a).await;
    let error = propose_owner_grant(&s.harness.db, &staff, &b.user.id, proposal("partner"))
        .await
        .unwrap_err();
    assert!(matches!(error.error_type, ErrorType::NotPrivileged));

    // a proposal stored about the confirmer: B can't confirm it
    let request = OwnerGrantRequest {
        id: ulid::Ulid::new().to_string(),
        user_id: b.user.id.clone(),
        badge: "partner".to_string(),
        reason: "Our partner".to_string(),
        days: None,
        requested_by: a.user.id.clone(),
        status: OwnerGrantStatus::Pending,
        created_at: staff_now(),
        expires_at: staff_now() + 60_000,
        decided_by: None,
        decided_at: None,
    };
    s.harness
        .db
        .insert_owner_grant_request(&request)
        .await
        .unwrap();
    step_up(&s, &b, 0).await;
    let other = context_of(&s, &b).await;
    let error = confirm_owner_grant(&s.harness.db, &other, &request.id)
        .await
        .unwrap_err();
    assert!(matches!(error.error_type, ErrorType::NotPrivileged));
    assert!(
        !held_badges(&s.harness.db, &b.user.id)
            .await
            .unwrap()
            .contains("partner")
    );

    // only the program badges
    let (_, _, someone) = s.harness.new_user().await;
    for badge in ["developer", "community_helper", "founder", "staff"] {
        let error = propose_owner_grant(&s.harness.db, &staff, &someone.id, proposal(badge))
            .await
            .unwrap_err();
        assert!(
            matches!(error.error_type, ErrorType::InvalidOperation),
            "{badge}"
        );
    }
}

/// A proposal not confirmed within its time is void
#[rocket::async_test]
async fn an_expired_proposal_is_refused() {
    let s = stage().await;
    let (a, b, command) = two_owners(&s).await;
    let (_, _, someone) = s.harness.new_user().await;
    let request = OwnerGrantRequest {
        id: ulid::Ulid::new().to_string(),
        user_id: someone.id.clone(),
        badge: "content_creator".to_string(),
        reason: "Known creator".to_string(),
        days: None,
        requested_by: a.user.id.clone(),
        status: OwnerGrantStatus::Pending,
        created_at: staff_now() - 8 * 24 * 60 * 60 * 1000,
        expires_at: staff_now() - 1,
        decided_by: None,
        decided_at: None,
    };
    s.harness
        .db
        .insert_owner_grant_request(&request)
        .await
        .unwrap();
    assert_eq!(status_of(&request, staff_now()), "Expired");

    let error = refused_card(
        &s,
        &b,
        &command,
        "confirm_grant",
        json!([text("request", &request.id)]),
    )
    .await;
    assert_eq!(error, "InvalidOperation");
    let (action, outcome, summary) = last(&s, &b).await;
    assert_eq!(
        (action.as_str(), outcome.as_str()),
        ("staff.badge.owner_grant.confirm", "Denied")
    );
    assert!(summary.ends_with("denied:not_pending"), "{summary}");
    step_up(&s, &b, 0).await;
    let staff = context_of(&s, &b).await;
    let error = confirm_owner_grant(&s.harness.db, &staff, &request.id)
        .await
        .unwrap_err();
    assert!(matches!(error.error_type, ErrorType::InvalidOperation));
    // not listed as waiting either
    assert!(
        pending_owner_grants(&s.harness.db, &staff)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        !held_badges(&s.harness.db, &someone.id)
            .await
            .unwrap()
            .contains("content_creator")
    );
}

/// A refusal (or the proposer's withdrawal) ends the proposal: it can't be
/// confirmed afterwards
#[rocket::async_test]
async fn a_refusal_ends_the_proposal() {
    let s = stage().await;
    let (a, b, command) = two_owners(&s).await;
    let (_, _, someone) = s.harness.new_user().await;
    step_up(&s, &a, 0).await;
    let owner = context_of(&s, &a).await;
    let request = propose_owner_grant(&s.harness.db, &owner, &someone.id, proposal("partner"))
        .await
        .unwrap();
    assert_eq!(request.status, "Pending");
    // one open proposal per person and badge
    let error = propose_owner_grant(&s.harness.db, &owner, &someone.id, proposal("partner"))
        .await
        .unwrap_err();
    assert!(matches!(error.error_type, ErrorType::InvalidOperation));

    // listed for the owners
    let pressed = press(&s, &b, &command, "badge", "grants_pending", json!([])).await;
    let (status, body) = s.hand("run", &pressed).await;
    assert_eq!(status, Status::Ok, "{body}");
    assert!(body.to_string().contains(&request.id), "{body}");

    let c = card(
        &s,
        &b,
        &command,
        "badge",
        "refuse_grant",
        json!([
            text("request", &request.id),
            text("reason", "Needs the application first")
        ]),
    )
    .await;
    step_up(&s, &b, 0).await;
    let (status, body) = confirm(&s, &b, &c).await;
    assert_eq!(status, Status::Ok, "{body}");
    recorded(&s, &b, "staff.badge.owner_grant.refuse").await;
    let decided = s
        .harness
        .db
        .fetch_owner_grant_request(&request.id)
        .await
        .unwrap();
    assert_eq!(decided.status, OwnerGrantStatus::Refused);

    let staff = context_of(&s, &b).await;
    let error = confirm_owner_grant(&s.harness.db, &staff, &request.id)
        .await
        .unwrap_err();
    assert!(matches!(error.error_type, ErrorType::InvalidOperation));
    assert!(
        pending_owner_grants(&s.harness.db, &staff)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        !held_badges(&s.harness.db, &someone.id)
            .await
            .unwrap()
            .contains("partner")
    );

    // the proposer may withdraw their own
    let again = propose_owner_grant(&s.harness.db, &owner, &someone.id, proposal("partner"))
        .await
        .unwrap();
    let withdrawn = refuse_owner_grant(
        &s.harness.db,
        &owner,
        &again.id,
        DataOwnerGrantRefusal {
            reason: "Asked too early".to_string(),
        },
    )
    .await
    .unwrap();
    assert_eq!(withdrawn.status, "Withdrawn");
    recorded(&s, &a, "staff.badge.owner_grant.withdraw").await;
}

/// The inbox line names the proposal with its own mark, and nothing a
/// person wrote
#[test]
fn the_inbox_line_ends_with_the_owner_grant_mark() {
    let request = OwnerGrantRequest {
        id: "01REQUEST".to_string(),
        user_id: "01PERSON".to_string(),
        badge: "partner".to_string(),
        reason: "a secret reason".to_string(),
        days: None,
        requested_by: "01OWNER".to_string(),
        status: OwnerGrantStatus::Pending,
        created_at: 0,
        expires_at: 1,
        decided_by: None,
        decided_at: None,
    };
    let line = inbox_line(&request);
    assert!(line.ends_with(" ‹zr:owner-grant:01REQUEST›"), "{line}");
    assert!(line.contains("partner") && line.contains("01PERSON"));
    assert!(!line.contains("secret"));
}

/// A badge the owners gave without its record stays when the record's own
/// check runs (Verified Bot Developer without a verified bot)
#[rocket::async_test]
async fn an_owner_grant_is_not_taken_back_by_the_record() {
    let s = stage().await;
    let (a, b, _) = two_owners(&s).await;
    let (_, _, someone) = s.harness.new_user().await;
    step_up(&s, &a, 0).await;
    step_up(&s, &b, 0).await;
    let owner = context_of(&s, &a).await;
    let request = propose_owner_grant(
        &s.harness.db,
        &owner,
        &someone.id,
        proposal("verified_bot_developer"),
    )
    .await
    .unwrap();
    let other = context_of(&s, &b).await;
    confirm_owner_grant(&s.harness.db, &other, &request.id)
        .await
        .unwrap();
    revolt_database::sync_verified_bot_developer(&s.harness.db, &someone.id)
        .await
        .unwrap();
    assert!(
        held_badges(&s.harness.db, &someone.id)
            .await
            .unwrap()
            .contains("verified_bot_developer")
    );
}

/// The leadership gives a program badge at once (owner, 2026-11-30): one
/// Owner, one fresh code, no second person; a Leadership rank may too, a
/// Senior Support may not
#[rocket::async_test]
async fn the_leadership_gives_a_program_badge_at_once() {
    let s = stage().await;
    let (owner, _, command) = two_owners(&s).await;
    let (_, _, someone) = s.harness.new_user().await;
    let give = |user: &str, badge: &str| {
        json!([
            user_opt(user),
            text("badge", badge),
            text("reason", "Known creator, given by the owner")
        ])
    };
    let c = card(&s, &owner, &command, "badge", "give_direct", give(&someone.id, "content_creator")).await;
    let (_, body) = confirm(&s, &owner, &c).await;
    assert_eq!(error_type(&body), "NotElevated", "{body}");
    step_up(&s, &owner, 0).await;
    let (status, body) = confirm(&s, &owner, &c).await;
    assert_eq!(status, Status::Ok, "{body}");
    recorded(&s, &owner, "staff.badge.owner_grant.give").await;
    recorded(&s, &owner, "staff.badge.owner_grant.confirm").await;
    let db = &s.harness.db;
    assert!(held_badges(db, &someone.id).await.unwrap().contains("content_creator"));

    // the Leadership rank: the same, without an Owner grant
    let leader = s.person(vec![StaffRole::SeniorSupport]).await;
    db.save_staff_ranks(
        &revolt_database::StaffRanks {
            id: leader.user.id.clone(),
            ranks: vec!["leadership".to_string()],
            version: 1,
            updated_at: staff_now(),
            updated_by: owner.user.id.clone(),
            since: None,
            identity_checked: None,
        },
        None,
    )
    .await
    .unwrap();
    let senior = s.person(vec![StaffRole::SeniorSupport]).await;
    s.sign_in(&leader, -1).await;
    s.sign_in(&senior, -1).await;
    let (_, _, other) = s.harness.new_user().await;
    let c = card(&s, &leader, &command, "badge", "give_direct", give(&other.id, "content_creator")).await;
    step_up(&s, &leader, 0).await;
    let (status, body) = confirm(&s, &leader, &c).await;
    assert_eq!(status, Status::Ok, "{body}");
    assert!(held_badges(db, &other.id).await.unwrap().contains("content_creator"));
    // badges.manage alone is not the leadership
    let (_, _, third) = s.harness.new_user().await;
    let error = refused_card(&s, &senior, &command, "give_direct", give(&third.id, "content_creator")).await;
    assert_eq!(error, "NotPrivileged");
    assert!(last(&s, &senior).await.2.contains("leadership_only"));
}
