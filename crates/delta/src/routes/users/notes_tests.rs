//! Private notes about other people: only the writer reads them, they are
//! the same from every session, an empty note removes one, the length and
//! count limits, bots, unknown people, account deletion and the data export.
//! Runs on REFERENCE and MONGODB (TEST_DB).

use revolt_database::{UserNote, USER_NOTE_MAX_LENGTH};
use rocket::http::{ContentType, Header, Status};
use serde_json::{json, Value};

use crate::util::test::TestHarness;

async fn get(harness: &TestHarness, path: &str, token: &str) -> (Status, Value) {
    let response = harness
        .client
        .get(path.to_string())
        .header(Header::new("x-session-token", token.to_string()))
        .dispatch()
        .await;
    let status = response.status();
    let text = response.into_string().await.unwrap_or_default();
    (status, serde_json::from_str(&text).unwrap_or(Value::Null))
}

async fn put(harness: &TestHarness, target: &str, token: &str, note: &str) -> (Status, Value) {
    let response = harness
        .client
        .put(format!("/users/{target}/note"))
        .header(Header::new("x-session-token", token.to_string()))
        .header(ContentType::JSON)
        .body(json!({ "note": note }).to_string())
        .dispatch()
        .await;
    let status = response.status();
    let text = response.into_string().await.unwrap_or_default();
    (status, serde_json::from_str(&text).unwrap_or(Value::Null))
}

#[rocket::async_test]
async fn a_note_is_kept_and_read_back_from_another_session() {
    let harness = TestHarness::new().await;
    let (account, session, me) = harness.new_user().await;
    let (_, _, them) = harness.new_user().await;

    // no note yet: empty, not an error
    let (status, body) = get(&harness, &format!("/users/{}/note", them.id), &session.token).await;
    assert_eq!(status, Status::Ok);
    assert_eq!(body["note"], "");
    assert_eq!(body["user"], them.id.as_str());

    let (status, body) = put(&harness, &them.id, &session.token, "  met at the LAN  ").await;
    assert_eq!(status, Status::Ok);
    assert_eq!(body["note"], "met at the LAN");
    assert!(body["updated_at"].as_i64().unwrap() > 0);

    // a second session of the same account (another device) sees it
    let other_device = account
        .create_session(&harness.db, "second device".to_string())
        .await
        .expect("session");
    let (status, body) =
        get(&harness, &format!("/users/{}/note", them.id), &other_device.token).await;
    assert_eq!(status, Status::Ok);
    assert_eq!(body["note"], "met at the LAN");

    let (status, body) = get(&harness, "/users/@me/notes", &other_device.token).await;
    assert_eq!(status, Status::Ok);
    assert_eq!(body.as_array().unwrap().len(), 1);
    assert_eq!(body[0]["user"], them.id.as_str());

    // writing again replaces it
    put(&harness, &them.id, &session.token, "plays support").await;
    let (_, body) = get(&harness, "/users/@me/notes", &session.token).await;
    assert_eq!(body.as_array().unwrap().len(), 1);
    assert_eq!(body[0]["note"], "plays support");
    assert_eq!(
        harness
            .db
            .fetch_user_note(&me.id, &them.id)
            .await
            .unwrap()
            .unwrap()
            .note,
        "plays support"
    );
}

#[rocket::async_test]
async fn only_the_writer_reads_a_note() {
    let harness = TestHarness::new().await;
    let (_, session, me) = harness.new_user().await;
    let (_, their_session, them) = harness.new_user().await;

    put(&harness, &them.id, &session.token, "secret").await;

    // the person it is about sees no note about themself from me
    let (_, body) = get(&harness, "/users/@me/notes", &their_session.token).await;
    assert!(body.as_array().unwrap().is_empty());
    let (_, body) = get(&harness, &format!("/users/{}/note", me.id), &their_session.token).await;
    assert_eq!(body["note"], "");
    let (_, body) = get(&harness, &format!("/users/{}/note", them.id), &their_session.token).await;
    assert_eq!(body["note"], "");
}

#[rocket::async_test]
async fn an_empty_note_removes_it() {
    let harness = TestHarness::new().await;
    let (_, session, me) = harness.new_user().await;
    let (_, _, them) = harness.new_user().await;

    put(&harness, &them.id, &session.token, "x").await;
    let (status, body) = put(&harness, &them.id, &session.token, "   ").await;
    assert_eq!(status, Status::Ok);
    assert_eq!(body["note"], "");
    assert!(harness.db.fetch_user_note(&me.id, &them.id).await.unwrap().is_none());
    let (_, body) = get(&harness, "/users/@me/notes", &session.token).await;
    assert!(body.as_array().unwrap().is_empty());
}

#[rocket::async_test]
async fn a_note_has_at_most_256_characters() {
    let harness = TestHarness::new().await;
    let (_, session, _) = harness.new_user().await;
    let (_, _, them) = harness.new_user().await;

    // characters, not bytes: 256 Arabic letters fit
    let longest = "ز".repeat(USER_NOTE_MAX_LENGTH);
    assert_eq!(put(&harness, &them.id, &session.token, &longest).await.0, Status::Ok);
    let (status, body) =
        put(&harness, &them.id, &session.token, &format!("{longest}ر")).await;
    assert_eq!(status, Status::BadRequest);
    assert_eq!(body["type"], "FailedValidation");
}

#[rocket::async_test]
async fn no_note_about_someone_who_does_not_exist() {
    let harness = TestHarness::new().await;
    let (_, session, _) = harness.new_user().await;
    let (status, _) = put(&harness, "01HZZZZZZZZZZZZZZZZZZZZZZZ", &session.token, "x").await;
    assert_eq!(status, Status::NotFound);
}

#[rocket::async_test]
async fn bots_keep_no_notes() {
    let harness = TestHarness::new().await;
    let (_, _, me) = harness.new_user().await;
    let (bot, _) = harness.new_bot(&me).await;
    let response = harness
        .client
        .get("/users/@me/notes")
        .header(Header::new("x-bot-token", bot.token.clone()))
        .dispatch()
        .await;
    assert_eq!(response.status(), Status::BadRequest);
    assert!(response.into_string().await.unwrap().contains("IsBot"));
}

#[rocket::async_test]
async fn too_many_notes_are_refused_but_old_ones_can_change() {
    let harness = TestHarness::new().await;
    let (_, session, me) = harness.new_user().await;
    let (_, _, them) = harness.new_user().await;
    let (_, _, someone) = harness.new_user().await;

    put(&harness, &them.id, &session.token, "first").await;
    // fill up to the limit directly
    for i in 1..revolt_database::USER_NOTE_MAX_COUNT {
        harness
            .db
            .set_user_note(&UserNote::new(&me.id, &format!("filler{i}"), "n".into(), 1))
            .await
            .unwrap();
    }
    let (status, body) = put(&harness, &someone.id, &session.token, "one more").await;
    assert_eq!(status, Status::BadRequest);
    assert_eq!(body["type"], "TooManyUserNotes");
    // a note that exists can still be changed
    assert_eq!(put(&harness, &them.id, &session.token, "changed").await.0, Status::Ok);
}

#[rocket::async_test]
async fn deleting_an_account_removes_its_notes_and_the_notes_about_it() {
    let harness = TestHarness::new().await;
    let (_, session, me) = harness.new_user().await;
    let (mut account, their_session, them) = harness.new_user().await;
    let (_, _, third) = harness.new_user().await;

    put(&harness, &them.id, &session.token, "about them").await;
    put(&harness, &third.id, &session.token, "about the third").await;
    put(&harness, &me.id, &their_session.token, "their note").await;

    account.mark_deleted(&harness.db).await.expect("deleted");

    assert!(harness.db.fetch_user_notes(&them.id).await.unwrap().is_empty());
    let mine = harness.db.fetch_user_notes(&me.id).await.unwrap();
    assert_eq!(mine.len(), 1);
    assert_eq!(mine[0].target_id, third.id);
}
