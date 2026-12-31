//! Every staff route that takes a form: the permission comes first.
use super::*;
use super::super::routes;
use rocket::http::Method::{self, Get, Post};

async fn post_text(h: &TestHarness, m: &Member, token: &str, method: Method, path: &str, text: &str) -> (Status, Value) {
    let request = h.client.req(method, path.to_string());
    let request = request.header(Header::new("x-session-token", m.session.token.clone()));
    let request = request.header(Header::new("x-staff-session", token.to_string())).header(ContentType::JSON);
    let answer = request.body(text).dispatch().await;
    (answer.status(), answer.into_json().await.unwrap_or(Value::Null))
}

#[rocket::async_test]
async fn a_wrong_form_never_comes_before_the_permission() {
    let h = TestHarness::new().await;
    // sees numbers, and may change nothing at all
    let analyst = member(&h, vec![StaffRole::Analyst]).await;
    let owner = member(&h, vec![StaffRole::Owner]).await;
    let (at, ot) = (sign_in(&h, &analyst, 0).await, sign_in(&h, &owner, 0).await);
    let (mut forms, mut wrong) = (0, vec![]);
    for route in routes() {
        let path = route.uri.path();
        // the form of the desk says who asks; the others are one's own session
        if route.method == Get || path.starts_with("/desk") || path.starts_with("/session") {
            continue;
        }
        let asked: String = path.split('/').skip(1).map(|part| format!("/{}", if part.starts_with('<') { "01JAAAAAAAAAAAAAAAAAAAAAAA" } else { part })).collect();
        let asked = format!("/staff{asked}");
        let (status, body) = post_text(&h, &owner, &ot, route.method, &asked, "\"x\"").await;
        if !body.to_string().contains("not valid JSON for this route") {
            continue;
        }
        assert_eq!(status, Status::UnprocessableEntity, "{path}");
        forms += 1;
        // no form, half of one, and another one
        for text in ["", "{", "\"x\"", "{}"] {
            let (status, body) = post_text(&h, &analyst, &at, route.method, &asked, text).await;
            let refused = ["MissingPlatformPermission", "NotPrivileged", "LeaguesDisabled"].iter().any(|name| body["type"] == *name);
            // what is all optional may look for the thing first; it says nothing of the form
            if (status != Status::Forbidden || !refused) && (text != "{}" || body.to_string().contains("not valid JSON")) {
                wrong.push(format!("{} {path} {text:?}: {status} {}", route.method, body["type"]));
            }
        }
    }
    assert!(wrong.is_empty(), "{} answers: {wrong:#?}", wrong.len());
    assert!(forms > 95, "only {forms} forms found");

    // refused attempts are written down, with the right that was missing
    let log = h.db.fetch_platform_audit(revolt_database::PlatformAuditQuery { actor_id: Some(analyst.user.id.clone()), limit: 500, ..Default::default() }).await.unwrap();
    let denied = log.iter().filter(|entry| entry.action == "staff.access.denied" && entry.outcome == revolt_database::AuditOutcome::Denied).count();
    assert!(denied >= forms, "{denied} of {forms}");

    // whoever may do it hears what is wrong with the form
    let reviewer = member(&h, vec![StaffRole::BotReviewer]).await;
    let token = sign_in(&h, &reviewer, 0).await;
    let path = "/staff/room-apps/01JAAAAAAAAAAAAAAAAAAAAAAA/take-up";
    assert_eq!(post_text(&h, &reviewer, &token, Post, path, "{}").await.0, Status::UnprocessableEntity);
    assert_eq!(post_text(&h, &reviewer, &token, Post, path, "{\"revision\": 1}").await.0, Status::NotFound);
}
