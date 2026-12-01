//! One form, one Confirm (owner, 2026-12-01): a room press whose form
//! carries the person's code signs them in when needed and counts as the
//! card's fresh code, so the card's Confirm runs at once; the person's id
//! can be typed in the same form; and Give badge with a program badge its
//! record doesn't back becomes the leadership's "give now" in that press.

use revolt_database::{Interaction, StaffRole, held_badges};
use revolt_models::v0::{InteractionType, ModalFieldValue};
use rocket::http::Status;
use serde_json::Value;

use super::moderation_tests::{Card, all_areas, confirm, shown};
use super::tests::{Person, Stage, code, error_type, stage};

/// A room form `zd:act:<action>:<id>` sent with these fields
async fn form(
    s: &Stage,
    who: &Person,
    custom_id: &str,
    fields: &[(&str, &str)],
) -> (String, Status, Value) {
    let (mut interaction, token) = Interaction::new(
        InteractionType::ModalSubmit,
        s.bot.id.clone(),
        who.user.id.clone(),
        Some(s.server_id.clone()),
        s.place.id().to_string(),
        ulid::Ulid::new().to_string(),
    );
    interaction.custom_id = Some(custom_id.to_string());
    interaction.session_id = Some(who.session.id.clone());
    interaction.modal_fields = fields
        .iter()
        .map(|(id, value)| ModalFieldValue {
            custom_id: id.to_string(),
            value: Some(value.to_string()),
            values: None,
            checked: None,
        })
        .collect();
    s.harness.db.insert_interaction(&interaction).await.unwrap();
    let id = interaction.id.clone();
    let (status, body) = s.hand("act", &(interaction.id, token)).await;
    (id, status, body)
}

/// The form's card, shown by the bot
async fn form_card(s: &Stage, who: &Person, custom_id: &str, fields: &[(&str, &str)]) -> Card {
    let (run, status, view) = form(s, who, custom_id, fields).await;
    assert_eq!(status, Status::Ok, "{custom_id}: {view}");
    shown(s, run, view).await
}

async fn holds(s: &Stage, user: &str, badge: &str) -> bool {
    held_badges(&s.harness.db, user).await.unwrap().contains(badge)
}

/// Signed out: one form (person, badge, reason, code) and one Confirm give
/// a program badge; the sign-in and the code are recorded
#[rocket::async_test]
async fn one_form_and_one_confirm_give_a_program_badge() {
    let s = stage().await;
    all_areas(&s);
    let owner = s.person(vec![StaffRole::Owner]).await;
    let (_, _, someone) = s.harness.new_user().await;

    let typed = code(0);
    let card = form_card(
        &s,
        &owner,
        "zd:act:badge-give-direct:-",
        &[
            ("target", &someone.id),
            ("badge", "content_creator"),
            ("reason", "Known creator, given by the owner"),
            ("code", &typed),
        ],
    )
    .await;
    assert!(card.danger(), "{}", card.view);
    // nothing given before Confirm
    assert!(!holds(&s, &someone.id, "content_creator").await);

    let (status, body) = confirm(&s, &owner, &card).await;
    assert_eq!(status, Status::Ok, "{body}");
    assert!(holds(&s, &someone.id, "content_creator").await);

    let records = s.records(&owner).await;
    let has = |action: &str, summary: &str| {
        records
            .iter()
            .any(|(a, o, m)| a == action && o == "Success" && m == summary)
    };
    assert!(has("staff.session.create", "desk sign-in (code in the form)"), "{records:?}");
    assert!(has("staff.session.step_up", "desk step-up (code in the form)"), "{records:?}");
    assert!(records.iter().any(|(a, o, _)| a == "staff.badge.owner_grant.give" && o == "Success"));
}

/// Give badge with a program badge the record doesn't back: for the owner,
/// the same press is "give now" (no refusal, no second form)
#[rocket::async_test]
async fn give_badge_with_a_program_badge_is_give_now_for_the_leadership() {
    let s = stage().await;
    all_areas(&s);
    let owner = s.person(vec![StaffRole::Owner]).await;
    s.sign_in(&owner, -1).await;
    let (_, _, someone) = s.harness.new_user().await;

    let typed = code(0);
    let card = form_card(
        &s,
        &owner,
        &format!("zd:act:badge-give:{}", someone.id),
        &[
            ("badge", "content_creator"),
            ("reason", "Known creator"),
            ("code", &typed),
        ],
    )
    .await;
    let (status, body) = confirm(&s, &owner, &card).await;
    assert_eq!(status, Status::Ok, "{body}");
    assert!(holds(&s, &someone.id, "content_creator").await);
    let records = s.records(&owner).await;
    assert!(records.iter().any(|(a, o, _)| a == "staff.badge.owner_grant.give" && o == "Success"), "{records:?}");
    // already signed in: no second desk session
    assert_eq!(s.desk_sessions(&owner).await.len(), 1);
}

/// Without the leadership, Give badge of a program badge still refuses
#[rocket::async_test]
async fn give_badge_of_a_program_badge_still_refuses_without_the_leadership() {
    let s = stage().await;
    all_areas(&s);
    let senior = s.person(vec![StaffRole::SeniorSupport]).await;
    s.sign_in(&senior, -1).await;
    let (_, _, someone) = s.harness.new_user().await;
    let (_, status, body) = form(
        &s,
        &senior,
        &format!("zd:act:badge-give:{}", someone.id),
        &[("badge", "content_creator"), ("reason", "Known creator")],
    )
    .await;
    assert_ne!(status, Status::Ok, "{body}");
    assert!(!holds(&s, &someone.id, "content_creator").await);
}

/// A wrong code in the form: refused, no desk session, no card
#[rocket::async_test]
async fn a_wrong_code_in_the_form_opens_nothing() {
    let s = stage().await;
    all_areas(&s);
    let owner = s.person(vec![StaffRole::Owner]).await;
    let (_, _, someone) = s.harness.new_user().await;
    let (_, status, body) = form(
        &s,
        &owner,
        "zd:act:badge-give-direct:-",
        &[
            ("target", &someone.id),
            ("badge", "content_creator"),
            ("reason", "Known creator"),
            ("code", "wrong!"),
        ],
    )
    .await;
    assert_ne!(status, Status::Ok, "{body}");
    assert_eq!(error_type(&body), "InvalidCredentials", "{body}");
    assert!(s.desk_sessions(&owner).await.is_empty());
    let records = s.records(&owner).await;
    assert!(records.iter().any(|(_, o, m)| o == "Denied" && m == "desk: second factor wrong (code in the form)"), "{records:?}");
}

/// No code in the form: as before (sign in first)
#[rocket::async_test]
async fn no_code_in_the_form_works_as_before() {
    let s = stage().await;
    all_areas(&s);
    let owner = s.person(vec![StaffRole::Owner]).await;
    let (_, _, someone) = s.harness.new_user().await;
    let (_, _, body) = form(
        &s,
        &owner,
        "zd:act:badge-give-direct:-",
        &[("target", &someone.id), ("badge", "content_creator"), ("reason", "Known creator")],
    )
    .await;
    assert_eq!(error_type(&body), "InvalidSession", "{body}");

    // signed in, no code: the card, then Confirm asks for the fresh code
    s.sign_in(&owner, -1).await;
    let card = form_card(
        &s,
        &owner,
        "zd:act:badge-give-direct:-",
        &[("target", &someone.id), ("badge", "content_creator"), ("reason", "Known creator")],
    )
    .await;
    let (_, body) = confirm(&s, &owner, &card).await;
    assert_eq!(error_type(&body), "NotElevated", "{body}");
}
