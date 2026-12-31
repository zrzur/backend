//! Server applications (proposal 0011): switching them on, forms and their
//! Wings limits, applying (requirements, cooldown, pending limit, answers),
//! who sees what, votes and notes, accepting with roles and role ranking,
//! refusing with a reason, withdrawing. Runs on REFERENCE and MONGODB
//! (TEST_DB).
//!
//! Every test here runs with the store open (billing on in test mode), so a
//! server without Wings has the free limits; a test raises a server to
//! Level 3 by hand. The config is set once for the whole process.

use revolt_config::overwrite_config;
use revolt_database::{Member, PartialRole, Server, Session, User};
use revolt_models::v0;
use rocket::http::{ContentType, Header, Method, Status};
use rocket::tokio::sync::OnceCell;
use serde_json::{json, Value};

use crate::util::test::TestHarness;

static CONFIG: OnceCell<()> = OnceCell::const_new();

async fn configure() {
    CONFIG
        .get_or_init(|| async {
            overwrite_config(|c| {
                c.features.applications = true;
                c.features.billing.enabled = true;
                c.features.billing.test_mode = true;
                c.features.billing.provider.name = String::new();
            })
            .await;
        })
        .await;
}

struct Person {
    user: User,
    session: Session,
}

struct T {
    harness: TestHarness,
    owner: Person,
    server: Server,
}

impl T {
    /// A server with applications switched on by its owner
    async fn new() -> T {
        let t = T::off().await;
        let (status, body) = t
            .call(
                Method::Patch,
                &format!("/servers/{}", t.server.id),
                &t.owner.session,
                Some(json!({ "applications": { "enabled": true } })),
            )
            .await;
        assert_eq!(status, Status::Ok, "{body}");
        t
    }

    /// A new server: applications are off until a manager turns them on
    async fn off() -> T {
        configure().await;
        let harness = TestHarness::new().await;
        let (_, session, user) = harness.new_user().await;
        let (server, _) = harness.new_server(&user).await;
        Member::create(&harness.db, &server, &user, None)
            .await
            .expect("owner");
        T {
            harness,
            owner: Person { user, session },
            server,
        }
    }

    async fn person(&self) -> Person {
        let (_, session, user) = self.harness.new_user().await;
        let server = self.harness.db.fetch_server(&self.server.id).await.unwrap();
        Member::create(&self.harness.db, &server, &user, None)
            .await
            .expect("member");
        Person { user, session }
    }

    async fn call(&self, method: Method, path: &str, session: &Session, body: Option<Value>) -> (Status, Value) {
        let client = &self.harness.client;
        let request = match method {
            Method::Get => client.get(path.to_string()),
            Method::Post => client.post(path.to_string()),
            Method::Patch => client.patch(path.to_string()),
            Method::Delete => client.delete(path.to_string()),
            other => panic!("unused method {other}"),
        }
        .header(Header::new("x-session-token", session.token.clone()))
        .header(ContentType::JSON);
        let request = match body {
            Some(body) => request.body(body.to_string()),
            None => request,
        };
        let response = request.dispatch().await;
        let status = response.status();
        let text = response.into_string().await.unwrap_or_default();
        (status, serde_json::from_str(&text).unwrap_or(Value::Null))
    }

    fn path(&self, rest: &str) -> String {
        format!("/servers/{}/member_applications{rest}", self.server.id)
    }

    /// A role of the server at this rank (a lower number ranks higher)
    async fn role(&self, rank: i64) -> String {
        let server = self.harness.db.fetch_server(&self.server.id).await.unwrap();
        let mut role = self.harness.new_role(&server, rank, None).await;
        role.update(
            &self.harness.db,
            &self.server.id,
            PartialRole {
                rank: Some(rank),
                ..Default::default()
            },
            vec![],
        )
        .await
        .unwrap();
        role.id
    }

    async fn give(&self, person: &Person, role: &str) {
        let member = self
            .harness
            .db
            .fetch_member(&self.server.id, &person.user.id)
            .await
            .unwrap();
        self.harness.db.add_member_role(&member.id, role).await.unwrap();
    }

    async fn level_three(&self) {
        self.harness
            .db
            .update_server(
                &self.server.id,
                &revolt_database::PartialServer {
                    supercharge: Some(v0::ServerSupercharge { count: 14, level: 3, perks: vec![] }),
                    ..Default::default()
                },
                vec![],
            )
            .await
            .unwrap();
    }

    /// Create a form as the owner; `extra` overrides the defaults
    async fn form(&self, extra: Value) -> Value {
        let (status, body) = self
            .call(Method::Post, &self.path("/forms"), &self.owner.session, Some(form_body(extra)))
            .await;
        assert_eq!(status, Status::Ok, "{body}");
        body
    }

    async fn apply(&self, person: &Person, form: &Value, answers: Value) -> (Status, Value) {
        self.call(
            Method::Post,
            &self.path(&format!("/forms/{}/apply", form["_id"].as_str().unwrap())),
            &person.session,
            Some(json!({ "answers": answers })),
        )
        .await
    }

    /// Apply with the default form's answers, expecting success
    async fn applied(&self, person: &Person, form: &Value) -> String {
        let (status, body) = self.apply(person, form, good_answers()).await;
        assert_eq!(status, Status::Ok, "{body}");
        body["_id"].as_str().unwrap().to_string()
    }

    /// What the official Zrzur account wrote to someone
    async fn told(&self, user: &str) -> Vec<String> {
        let Ok(channel) = self
            .harness
            .db
            .find_direct_message_channel(revolt_database::OfficialAccount::Zrzur.id(), user)
            .await
        else {
            return vec![];
        };
        self.harness
            .db
            .fetch_messages(revolt_database::MessageQuery {
                limit: Some(20),
                filter: revolt_database::MessageFilter {
                    channel: Some(channel.id().to_string()),
                    ..Default::default()
                },
                time_period: revolt_database::MessageTimePeriod::Absolute {
                    before: None,
                    after: None,
                    sort: None,
                },
            })
            .await
            .unwrap()
            .into_iter()
            .filter_map(|message| message.content)
            .collect()
    }
}

fn question(id: &str, required: bool) -> Value {
    json!({
        "type": "Field",
        "label": format!("Question {id}"),
        "component": {
            "type": "TextInput",
            "custom_id": id,
            "style": "Paragraph",
            "label": format!("Question {id}"),
            "required": required
        }
    })
}

fn questions(n: usize) -> Value {
    let mut fields = vec![question("why", true)];
    for i in 1..n {
        fields.push(question(&format!("q{i}"), false));
    }
    json!({ "custom_id": "x", "title": "x", "components": fields })
}

fn form_body(extra: Value) -> Value {
    let mut body = json!({
        "title": "تقديم إداري",
        "description": "Join the staff",
        "form": questions(2),
    });
    for (key, value) in extra.as_object().unwrap() {
        body[key] = value.clone();
    }
    body
}

fn good_answers() -> Value {
    json!([{ "custom_id": "why", "value": "I moderate well" }])
}

fn assert_error(status: Status, body: &Value, expected: Status, kind: &str) {
    assert_eq!(status, expected, "{body}");
    assert_eq!(body["type"], kind, "{body}");
}

#[rocket::async_test]
async fn off_until_switched_on_and_only_managers_switch() {
    let t = T::off().await;
    let member = t.person().await;

    let (status, body) = t.call(Method::Get, &t.path("/forms"), &member.session, None).await;
    assert_error(status, &body, Status::Forbidden, "ApplicationsDisabled");

    // a member may not switch them on
    let (status, body) = t
        .call(
            Method::Patch,
            &format!("/servers/{}", t.server.id),
            &member.session,
            Some(json!({ "applications": { "enabled": true } })),
        )
        .await;
    assert_error(status, &body, Status::Forbidden, "MissingPermission");

    // reviewer roles and the log channel must be this server's
    let (status, body) = t
        .call(
            Method::Patch,
            &format!("/servers/{}", t.server.id),
            &t.owner.session,
            Some(json!({ "applications": { "enabled": true, "reviewer_roles": ["01ARZ3NDEKTSV4RRFFQ69G5FAV"] } })),
        )
        .await;
    assert_error(status, &body, Status::BadRequest, "ApplicationInvalid");
    let (status, body) = t
        .call(
            Method::Patch,
            &format!("/servers/{}", t.server.id),
            &t.owner.session,
            Some(json!({ "applications": { "enabled": true, "log_channel": "01ARZ3NDEKTSV4RRFFQ69G5FAV" } })),
        )
        .await;
    assert_error(status, &body, Status::BadRequest, "ApplicationInvalid");

    let reviewers = t.role(5).await;
    let log = t.server.channels[0].clone();
    let (status, body) = t
        .call(
            Method::Patch,
            &format!("/servers/{}", t.server.id),
            &t.owner.session,
            Some(json!({ "applications": { "enabled": true, "reviewer_roles": [reviewers], "log_channel": log } })),
        )
        .await;
    assert_eq!(status, Status::Ok, "{body}");
    assert_eq!(body["applications"]["enabled"], true, "{body}");
    let (status, _) = t.call(Method::Get, &t.path("/forms"), &member.session, None).await;
    assert_eq!(status, Status::Ok);

    // an outsider learns nothing
    let (_, session, _) = t.harness.new_user().await;
    let (status, _) = t.call(Method::Get, &t.path("/forms"), &session, None).await;
    assert_eq!(status, Status::NotFound);

    // switched off again: every route answers 403, applying too
    let form = t.form(json!({})).await;
    let (status, _) = t
        .call(
            Method::Patch,
            &format!("/servers/{}", t.server.id),
            &t.owner.session,
            Some(json!({ "applications": { "enabled": false } })),
        )
        .await;
    assert_eq!(status, Status::Ok);
    let (status, body) = t.apply(&member, &form, good_answers()).await;
    assert_error(status, &body, Status::Forbidden, "ApplicationsDisabled");
    let (status, body) = t.call(Method::Get, &t.path(""), &t.owner.session, None).await;
    assert_error(status, &body, Status::Forbidden, "ApplicationsDisabled");
    let (status, body) = t
        .call(Method::Get, "/users/@me/applications", &member.session, None)
        .await;
    assert_eq!(status, Status::Ok, "the person's own list stays: {body}");
}

#[rocket::async_test]
async fn forms_are_managed_by_managers_within_the_free_and_level_three_limits() {
    let t = T::new().await;
    let member = t.person().await;
    let role_a = t.role(3).await;
    let role_b = t.role(4).await;

    // perks say what the free level allows
    let (_, perks) = t
        .call(Method::Get, &format!("/servers/{}/perks", t.server.id), &t.owner.session, None)
        .await;
    assert_eq!(perks["level"], 0, "{perks}");
    assert_eq!(perks["limits"]["application_forms"], 1, "{perks}");
    assert_eq!(perks["limits"]["application_questions"], 5, "{perks}");
    assert_eq!(perks["limits"]["application_roles"], 1, "{perks}");
    assert_eq!(perks["limits"]["application_votes"], false, "{perks}");

    // members do not make forms
    let (status, body) = t
        .call(Method::Post, &t.path("/forms"), &member.session, Some(form_body(json!({}))))
        .await;
    assert_error(status, &body, Status::Forbidden, "MissingPermission");

    // free: 5 questions, 1 role on accept
    for (extra, feature) in [
        (json!({ "form": questions(6) }), "application_questions"),
        (json!({ "roles_on_accept": [role_a, role_b] }), "application_roles"),
    ] {
        let (status, body) = t
            .call(Method::Post, &t.path("/forms"), &t.owner.session, Some(form_body(extra)))
            .await;
        assert_error(status, &body, Status::Forbidden, "LevelRequired");
        assert_eq!(body["level"], 3, "{body}");
        assert_eq!(body["feature"], feature, "{body}");
    }
    // a file question without its label, or a broken form, is refused
    let upload = json!({ "custom_id": "x", "title": "x", "components": [{
        "type": "Field", "label": "",
        "component": { "type": "FileUpload", "custom_id": "cv", "file_types": ["exe"] }
    }] });
    let (status, body) = t
        .call(Method::Post, &t.path("/forms"), &t.owner.session, Some(form_body(json!({ "form": upload }))))
        .await;
    assert_error(status, &body, Status::BadRequest, "FailedValidation");
    let (status, body) = t
        .call(Method::Post, &t.path("/forms"), &t.owner.session, Some(form_body(json!({ "cooldown_days": 91 }))))
        .await;
    assert_error(status, &body, Status::BadRequest, "ApplicationInvalid");

    let form = t
        .form(json!({ "form": questions(5), "roles_on_accept": [role_a], "cooldown_days": 7 }))
        .await;
    let id = form["_id"].as_str().unwrap().to_string();
    assert_eq!(form["form"]["custom_id"], "za:form");
    assert_eq!(form["open"], true);
    assert_eq!(form["max_pending"], 50);

    // one form on the free level
    let (status, body) = t
        .call(Method::Post, &t.path("/forms"), &t.owner.session, Some(form_body(json!({}))))
        .await;
    assert_error(status, &body, Status::Forbidden, "LevelRequired");
    assert_eq!(body["feature"], "application_forms");

    // edit: title, closed; the panel follows
    let channel = t.server.channels[0].clone();
    let (status, body) = t
        .call(
            Method::Post,
            &t.path(&format!("/forms/{id}/panel")),
            &t.owner.session,
            Some(json!({ "channel": channel, "label": "قدّم الآن" })),
        )
        .await;
    assert_eq!(status, Status::Ok, "{body}");
    let message_id = body["panel"]["message"].as_str().unwrap().to_string();
    let message = t.harness.db.fetch_message(&message_id).await.unwrap();
    let design = serde_json::to_string(&message.components).unwrap();
    assert!(design.contains(&format!("za:apply:{id}")), "{design}");
    assert!(design.contains("قدّم الآن"), "{design}");

    let (status, body) = t
        .call(
            Method::Patch,
            &t.path(&format!("/forms/{id}")),
            &t.owner.session,
            Some(json!({ "title": "Team application", "open": false })),
        )
        .await;
    assert_eq!(status, Status::Ok, "{body}");
    assert_eq!(body["title"], "Team application");
    assert_eq!(body["open"], false);
    let message = t.harness.db.fetch_message(&message_id).await.unwrap();
    let design = serde_json::to_string(&message.components).unwrap();
    assert!(design.contains("Team application"), "{design}");
    assert!(design.contains("\"disabled\":true"), "a closed form's button is off: {design}");
    assert!(design.contains("قدّم الآن"), "the label stays: {design}");

    // members see open forms only; managers see all
    let (_, list) = t.call(Method::Get, &t.path("/forms"), &member.session, None).await;
    assert_eq!(list["forms"].as_array().unwrap().len(), 0, "{list}");
    assert_eq!(list["manager"], false);
    let (_, list) = t.call(Method::Get, &t.path("/forms"), &t.owner.session, None).await;
    assert_eq!(list["forms"].as_array().unwrap().len(), 1, "{list}");
    assert_eq!(list["manager"], true);

    // Level 3: more forms, questions and roles
    t.level_three().await;
    let (_, perks) = t
        .call(Method::Get, &format!("/servers/{}/perks", t.server.id), &t.owner.session, None)
        .await;
    assert_eq!(perks["limits"]["application_forms"], 20, "{perks}");
    let big = t
        .form(json!({ "form": questions(25), "roles_on_accept": [role_a, role_b] }))
        .await;
    assert_eq!(big["roles_on_accept"].as_array().unwrap().len(), 2);
    let (status, body) = t
        .call(Method::Post, &t.path("/forms"), &t.owner.session, Some(form_body(json!({ "form": questions(26) }))))
        .await;
    assert_error(status, &body, Status::BadRequest, "FailedValidation");

    // delete: the form, its panel and its applications go
    let (status, _) = t
        .call(Method::Delete, &t.path(&format!("/forms/{id}")), &t.owner.session, None)
        .await;
    assert_eq!(status, Status::NoContent);
    assert!(t.harness.db.fetch_application_form(&id).await.is_err());
    assert!(t.harness.db.fetch_message(&message_id).await.is_err());
    let (status, _) = t
        .call(Method::Delete, &t.path(&format!("/forms/{id}")), &t.owner.session, None)
        .await;
    assert_eq!(status, Status::NotFound);
}

#[rocket::async_test]
async fn applying_checks_requirements_answers_pending_limit_and_cooldown() {
    let t = T::new().await;
    let needed = t.role(5).await;
    let form = t
        .form(json!({
            "requirements": { "roles_any": [needed] },
            "cooldown_days": 3,
            "max_pending": 1
        }))
        .await;
    let form_id = form["_id"].as_str().unwrap().to_string();
    let first = t.person().await;
    let second = t.person().await;

    let (status, body) = t.apply(&first, &form, good_answers()).await;
    assert_error(status, &body, Status::Forbidden, "ApplicationIneligible");
    assert_eq!(body["reason"], "roles");
    t.give(&first, &needed).await;
    t.give(&second, &needed).await;

    // the required answer
    let (status, body) = t.apply(&first, &form, json!([])).await;
    assert_error(status, &body, Status::BadRequest, "FailedValidation");

    // answers are stored as shown: no formatting of the person's own
    let (status, body) = t
        .apply(&first, &form, json!([{ "custom_id": "why", "value": "**bold** <@everyone>" }]))
        .await;
    assert_eq!(status, Status::Ok, "{body}");
    assert_eq!(body["status"], "Pending");
    assert_eq!(body["answers"][0]["question"], "why");
    assert_eq!(body["answers"][0]["label"], "Question why");
    assert!(!body["answers"][0]["value"].as_str().unwrap().contains("**bold**"), "{body}");
    let id = body["_id"].as_str().unwrap().to_string();

    let (status, body) = t.apply(&first, &form, good_answers()).await;
    assert_error(status, &body, Status::Conflict, "ApplicationConflict");
    assert_eq!(body["reason"], "already_pending");

    // the form holds one pending application
    let (status, body) = t.apply(&second, &form, good_answers()).await;
    assert_error(status, &body, Status::Conflict, "ApplicationConflict");
    assert_eq!(body["reason"], "form_full");

    // refused: the cooldown starts
    let (status, body) = t
        .call(Method::Post, &t.path(&format!("/{id}/refuse")), &t.owner.session, Some(json!({})))
        .await;
    assert_eq!(status, Status::Ok, "{body}");
    let (status, body) = t.apply(&first, &form, good_answers()).await;
    assert_error(status, &body, Status::Forbidden, "ApplicationIneligible");
    assert_eq!(body["reason"], "cooldown");
    assert!(body["until"].is_string(), "{body}");

    // the second person may apply now
    t.applied(&second, &form).await;

    // member and account age
    let (status, _) = t
        .call(
            Method::Patch,
            &t.path(&format!("/forms/{form_id}")),
            &t.owner.session,
            Some(json!({ "requirements": { "min_member_days": 2 }, "max_pending": 10 })),
        )
        .await;
    assert_eq!(status, Status::Ok);
    let third = t.person().await;
    let (status, body) = t.apply(&third, &form, good_answers()).await;
    assert_error(status, &body, Status::Forbidden, "ApplicationIneligible");
    assert_eq!(body["reason"], "member_age");
    let (status, _) = t
        .call(
            Method::Patch,
            &t.path(&format!("/forms/{form_id}")),
            &t.owner.session,
            Some(json!({ "requirements": { "min_account_age_days": 30 } })),
        )
        .await;
    assert_eq!(status, Status::Ok);
    let (status, body) = t.apply(&third, &form, good_answers()).await;
    assert_error(status, &body, Status::Forbidden, "ApplicationIneligible");
    assert_eq!(body["reason"], "account_age");

    // a closed form takes nobody
    let (status, _) = t
        .call(
            Method::Patch,
            &t.path(&format!("/forms/{form_id}")),
            &t.owner.session,
            Some(json!({ "requirements": {}, "open": false })),
        )
        .await;
    assert_eq!(status, Status::Ok);
    let (status, body) = t.apply(&third, &form, good_answers()).await;
    assert_error(status, &body, Status::Conflict, "ApplicationConflict");
    assert_eq!(body["reason"], "form_closed");

    // "my applications": both of the first person's, newest first
    let (status, mine) = t
        .call(Method::Get, "/users/@me/applications", &first.session, None)
        .await;
    assert_eq!(status, Status::Ok, "{mine}");
    let mine = mine.as_array().unwrap();
    assert_eq!(mine.len(), 1);
    assert_eq!(mine[0]["status"], "Refused");
    assert!(mine[0].get("decided_by").is_none(), "{mine:?}");
}

#[rocket::async_test]
async fn only_reviewers_see_applications() {
    let t = T::new().await;
    let reviewers = t.role(5).await;
    let form = t.form(json!({ "reviewer_roles": [reviewers] })).await;
    let applicant = t.person().await;
    let reviewer = t.person().await;
    let member = t.person().await;
    t.give(&reviewer, &reviewers).await;
    let id = t.applied(&applicant, &form).await;

    // a plain member sees no list and no application
    let (status, body) = t.call(Method::Get, &t.path(""), &member.session, None).await;
    assert_error(status, &body, Status::Forbidden, "MissingPermission");
    let (status, _) = t.call(Method::Get, &t.path(&format!("/{id}")), &member.session, None).await;
    assert_eq!(status, Status::NotFound);
    let (status, _) = t
        .call(Method::Post, &t.path(&format!("/{id}/refuse")), &member.session, Some(json!({})))
        .await;
    assert_eq!(status, Status::Forbidden);

    // the reviewer: the list with the applicant, the pending count
    let (status, list) = t
        .call(Method::Get, &t.path("?status=Pending"), &reviewer.session, None)
        .await;
    assert_eq!(status, Status::Ok, "{list}");
    assert_eq!(list["pending"], 1);
    assert_eq!(list["applications"][0]["_id"], id.as_str());
    assert_eq!(list["users"][0]["_id"], applicant.user.id.as_str());
    assert_eq!(list["members"][0]["_id"]["user"], applicant.user.id.as_str());
    let (status, list) = t
        .call(Method::Get, &t.path("?status=Accepted"), &reviewer.session, None)
        .await;
    assert_eq!(status, Status::Ok);
    assert_eq!(list["applications"].as_array().unwrap().len(), 0);
    let (status, view) = t.call(Method::Get, &t.path(&format!("/{id}")), &reviewer.session, None).await;
    assert_eq!(status, Status::Ok, "{view}");
    assert_eq!(view["reviewer"], true);

    // the applicant sees their own, as an applicant
    let (status, view) = t.call(Method::Get, &t.path(&format!("/{id}")), &applicant.session, None).await;
    assert_eq!(status, Status::Ok, "{view}");
    assert_eq!(view["reviewer"], false);
    let (status, _) = t.call(Method::Get, &t.path(""), &applicant.session, None).await;
    assert_eq!(status, Status::Forbidden);

    // the forms list says which forms you review
    let (_, forms) = t.call(Method::Get, &t.path("/forms"), &reviewer.session, None).await;
    assert_eq!(forms["reviews"][0], form["_id"]);
    let (_, forms) = t.call(Method::Get, &t.path("/forms"), &member.session, None).await;
    assert_eq!(forms["reviews"].as_array().unwrap().len(), 0);
}

#[rocket::async_test]
async fn votes_and_notes_are_level_three_and_notes_stay_with_reviewers() {
    let t = T::new().await;
    let reviewers = t.role(5).await;
    let form = t.form(json!({ "reviewer_roles": [reviewers] })).await;
    let applicant = t.person().await;
    let reviewer = t.person().await;
    t.give(&reviewer, &reviewers).await;
    let id = t.applied(&applicant, &form).await;

    for (path, body) in [("vote", json!({ "vote": "Yes" })), ("notes", json!({ "text": "Knows the rules" }))] {
        let (status, error) = t
            .call(Method::Post, &t.path(&format!("/{id}/{path}")), &reviewer.session, Some(body))
            .await;
        assert_error(status, &error, Status::Forbidden, "LevelRequired");
        assert_eq!(error["feature"], "application_votes");
        assert_eq!(error["level"], 3);
    }

    t.level_three().await;
    let (status, view) = t
        .call(Method::Post, &t.path(&format!("/{id}/vote")), &reviewer.session, Some(json!({ "vote": "No" })))
        .await;
    assert_eq!(status, Status::Ok, "{view}");
    let (status, view) = t
        .call(Method::Post, &t.path(&format!("/{id}/vote")), &reviewer.session, Some(json!({ "vote": "Yes" })))
        .await;
    assert_eq!(status, Status::Ok, "{view}");
    assert_eq!(view["application"]["votes"].as_array().unwrap().len(), 1, "a vote replaces the earlier one");
    assert_eq!(view["application"]["votes"][0]["vote"], "Yes");
    let (status, view) = t
        .call(
            Method::Post,
            &t.path(&format!("/{id}/notes")),
            &reviewer.session,
            Some(json!({ "text": "Knows the rules" })),
        )
        .await;
    assert_eq!(status, Status::Ok, "{view}");
    assert_eq!(view["application"]["notes"][0]["text"], "Knows the rules");
    let (status, error) = t
        .call(Method::Post, &t.path(&format!("/{id}/notes")), &reviewer.session, Some(json!({ "text": "   " })))
        .await;
    assert_eq!(status, Status::BadRequest, "{error}");

    // the applicant never sees votes or notes, and cannot vote on their own
    let (_, view) = t.call(Method::Get, &t.path(&format!("/{id}")), &applicant.session, None).await;
    assert!(view["application"].get("notes").is_none(), "{view}");
    assert!(view["application"].get("votes").is_none(), "{view}");
    let (status, _) = t
        .call(Method::Post, &t.path(&format!("/{id}/vote")), &applicant.session, Some(json!({ "vote": "Yes" })))
        .await;
    assert_eq!(status, Status::Forbidden);
    let (_, mine) = t.call(Method::Get, "/users/@me/applications", &applicant.session, None).await;
    assert!(mine[0].get("notes").is_none(), "{mine}");
}

#[rocket::async_test]
async fn accepting_gives_the_roles_and_respects_role_ranking() {
    let t = T::new().await;
    // ranks: high (1) above the reviewers' role (5) above low (8)
    let high = t.role(1).await;
    let reviewers = t.role(5).await;
    let low = t.role(8).await;
    let form = t
        .form(json!({ "reviewer_roles": [reviewers], "roles_on_accept": [high] }))
        .await;
    let form_id = form["_id"].as_str().unwrap().to_string();
    let applicant = t.person().await;
    let reviewer = t.person().await;
    t.give(&reviewer, &reviewers).await;

    // a reviewer below the role may not give it
    let id = t.applied(&applicant, &form).await;
    let (status, body) = t
        .call(Method::Post, &t.path(&format!("/{id}/accept")), &reviewer.session, Some(json!({})))
        .await;
    assert_error(status, &body, Status::Forbidden, "NotElevated");
    let still = t.harness.db.fetch_application(&id).await.unwrap();
    assert_eq!(still.status, v0::ApplicationStatus::Pending, "nothing changed");

    // a role below the reviewer: given
    let (status, body) = t
        .call(
            Method::Patch,
            &t.path(&format!("/forms/{form_id}")),
            &t.owner.session,
            Some(json!({ "roles_on_accept": [low] })),
        )
        .await;
    assert_eq!(status, Status::Ok, "{body}");
    let (status, view) = t
        .call(
            Method::Post,
            &t.path(&format!("/{id}/accept")),
            &reviewer.session,
            Some(json!({ "reason": "Welcome to the team" })),
        )
        .await;
    assert_eq!(status, Status::Ok, "{view}");
    assert_eq!(view["application"]["status"], "Accepted");
    assert_eq!(view["application"]["decided_by"], reviewer.user.id.as_str());
    let member = t.harness.db.fetch_member(&t.server.id, &applicant.user.id).await.unwrap();
    assert!(member.roles.contains(&low), "{:?}", member.roles);

    // decided once
    let (status, body) = t
        .call(Method::Post, &t.path(&format!("/{id}/refuse")), &t.owner.session, Some(json!({})))
        .await;
    assert_error(status, &body, Status::Conflict, "ApplicationConflict");
    assert_eq!(body["reason"], "not_pending");

    // told in their private messages, and in the audit log
    let told = t.told(&applicant.user.id).await;
    assert!(told.iter().any(|text| text.contains("Welcome to the team")), "{told:?}");
    let entries = t
        .harness
        .db
        .get_server_audit_logs(
            &t.server.id,
            revolt_database::AuditLogQuery {
                user: None,
                target: None,
                r#type: None,
                before: None,
                after: None,
                limit: 20,
            },
        )
        .await
        .unwrap();
    assert!(entries.iter().any(|entry| matches!(
        &entry.action,
        revolt_database::AuditLogEntryAction::ApplicationAccept { application, roles, .. }
            if application == &id && roles == &vec![low.clone()]
    )));

    // the owner gives a role above every reviewer
    let (status, body) = t
        .call(
            Method::Patch,
            &t.path(&format!("/forms/{form_id}")),
            &t.owner.session,
            Some(json!({ "roles_on_accept": [high] })),
        )
        .await;
    assert_eq!(status, Status::Ok, "{body}");
    let other = t.person().await;
    let id = t.applied(&other, &form).await;
    let (status, body) = t
        .call(Method::Post, &t.path(&format!("/{id}/accept")), &t.owner.session, Some(json!({})))
        .await;
    assert_eq!(status, Status::Ok, "{body}");
    let member = t.harness.db.fetch_member(&t.server.id, &other.user.id).await.unwrap();
    assert!(member.roles.contains(&high));

    // a reviewer cannot set up roles: forms are for managers
    let (status, _) = t
        .call(
            Method::Patch,
            &t.path(&format!("/forms/{form_id}")),
            &reviewer.session,
            Some(json!({ "roles_on_accept": [low] })),
        )
        .await;
    assert_eq!(status, Status::Forbidden);
}

#[rocket::async_test]
async fn refusing_tells_the_reason_and_withdrawing_is_for_the_applicant() {
    let t = T::new().await;
    let form = t.form(json!({ "cooldown_days": 2 })).await;
    let applicant = t.person().await;
    let other = t.person().await;
    let id = t.applied(&applicant, &form).await;

    let (status, view) = t
        .call(
            Method::Post,
            &t.path(&format!("/{id}/refuse")),
            &t.owner.session,
            Some(json!({ "reason": "Not enough experience yet" })),
        )
        .await;
    assert_eq!(status, Status::Ok, "{view}");
    assert_eq!(view["application"]["status"], "Refused");
    assert_eq!(view["application"]["reason"], "Not enough experience yet");
    let told = t.told(&applicant.user.id).await;
    assert!(
        told.iter().any(|text| text.contains("Not enough experience yet")),
        "{told:?}"
    );
    // the applicant sees the reason, not who decided
    let (_, mine) = t.call(Method::Get, &t.path(&format!("/{id}")), &applicant.session, None).await;
    assert_eq!(mine["application"]["reason"], "Not enough experience yet");
    assert!(mine["application"].get("decided_by").is_none(), "{mine}");

    // withdraw: only the applicant, only while pending
    let id = t.applied(&other, &form).await;
    let (status, _) = t.call(Method::Delete, &t.path(&format!("/{id}")), &applicant.session, None).await;
    assert_eq!(status, Status::NotFound);
    let (status, _) = t.call(Method::Delete, &t.path(&format!("/{id}")), &other.session, None).await;
    assert_eq!(status, Status::NoContent);
    let stored = t.harness.db.fetch_application(&id).await.unwrap();
    assert_eq!(stored.status, v0::ApplicationStatus::Withdrawn);
    let (status, body) = t.call(Method::Delete, &t.path(&format!("/{id}")), &other.session, None).await;
    assert_error(status, &body, Status::Conflict, "ApplicationConflict");
    let (status, body) = t
        .call(Method::Post, &t.path(&format!("/{id}/accept")), &t.owner.session, Some(json!({})))
        .await;
    assert_error(status, &body, Status::Conflict, "ApplicationConflict");
    // a withdrawal starts no cooldown
    t.applied(&other, &form).await;
}

#[rocket::async_test]
async fn installed_apps_keep_their_own_paths() {
    // `/servers/<id>/applications` lists the bot apps installed in the
    // server; member applications live under `member_applications`.
    let t = T::new().await;
    let member = t.person().await;
    let apps = format!("/servers/{}/applications", t.server.id);

    let (status, body) = t.call(Method::Get, &apps, &t.owner.session, None).await;
    assert_eq!(status, Status::Ok, "{body}");
    assert_eq!(body, json!([]), "the installed apps, not member applications");

    // its own permission check answers, not the member applications one
    let (status, body) = t.call(Method::Get, &apps, &member.session, None).await;
    assert_error(status, &body, Status::Forbidden, "MissingPermission");

    // and member applications answer on their new path
    let (status, body) = t.call(Method::Get, &t.path("/forms"), &t.owner.session, None).await;
    assert_eq!(status, Status::Ok, "{body}");
    assert!(body["forms"].is_array(), "{body}");

    // the same holds with member applications switched off
    let off = T::off().await;
    let apps = format!("/servers/{}/applications", off.server.id);
    let (status, body) = off.call(Method::Get, &apps, &off.owner.session, None).await;
    assert_eq!(status, Status::Ok, "{body}");
    assert_eq!(body, json!([]));
}

/// An uploaded file of `owner`, not used by anything yet
async fn upload(t: &T, owner: &str, name: &str, content_type: &str) -> String {
    use revolt_database::{File, Metadata};
    let id = ulid::Ulid::new().to_string();
    t.harness
        .db
        .insert_attachment(&File {
            id: id.clone(),
            tag: "attachments".to_string(),
            filename: name.to_string(),
            hash: None,
            uploaded_at: None,
            uploader_id: Some(owner.to_string()),
            used_for: None,
            deleted: None,
            reported: None,
            purged: None,
            metadata: if content_type.starts_with("image/") {
                Metadata::Image {
                    width: 8,
                    height: 8,
                    thumbhash: None,
                    animated: None,
                }
            } else {
                Metadata::File
            },
            content_type: content_type.to_string(),
            size: 100,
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
async fn a_file_question_takes_the_applicants_own_files_of_its_kinds() {
    let t = T::new().await;
    let form = t
        .form(json!({ "form": { "custom_id": "x", "title": "x", "components": [
            question("why", true),
            { "type": "Field", "label": "Screenshots of your rank",
              "component": { "type": "FileUpload", "custom_id": "shots",
                             "min_values": 1, "max_values": 2, "file_types": ["image"] } },
            { "type": "Field", "label": "CV",
              "component": { "type": "FileUpload", "custom_id": "cv", "required": false,
                             "file_types": [".pdf"] } }
        ] } }))
        .await;
    let person = t.person().await;
    let other = t.person().await;
    let why = json!({ "custom_id": "why", "value": "I referee well" });

    // a required file question needs a file
    let (status, body) = t.apply(&person, &form, json!([why])).await;
    assert_error(status, &body, Status::BadRequest, "ApplicationInvalid");
    assert_eq!(body["reason"], "file_count", "{body}");

    // not a picture
    let text = upload(&t, &person.user.id, "notes.txt", "text/plain").await;
    let (status, body) = t
        .apply(&person, &form, json!([why, { "custom_id": "shots", "values": [text] }]))
        .await;
    assert_error(status, &body, Status::BadRequest, "ApplicationInvalid");
    assert_eq!(body["reason"], "file_type", "{body}");
    // and nothing was taken: the file can still be used
    let kept = t.harness.db.fetch_attachment("attachments", &text).await.unwrap();
    assert!(kept.used_for.is_none());

    // someone else's file
    let theirs = upload(&t, &other.user.id, "rank.png", "image/png").await;
    let (status, body) = t
        .apply(&person, &form, json!([why, { "custom_id": "shots", "values": [theirs] }]))
        .await;
    assert_error(status, &body, Status::BadRequest, "ApplicationInvalid");
    assert_eq!(body["reason"], "file", "{body}");

    // too many
    let a = upload(&t, &person.user.id, "a.png", "image/png").await;
    let b = upload(&t, &person.user.id, "b.jpg", "image/jpeg").await;
    let c = upload(&t, &person.user.id, "c.png", "image/png").await;
    let (status, body) = t
        .apply(&person, &form, json!([why, { "custom_id": "shots", "values": [a, b, c] }]))
        .await;
    assert_error(status, &body, Status::BadRequest, "ApplicationInvalid");
    assert_eq!(body["reason"], "file_count", "{body}");

    // two pictures and a PDF: kept with the application, in the form's order
    let cv = upload(&t, &person.user.id, "CV.PDF", "application/pdf").await;
    let (status, body) = t
        .apply(
            &person,
            &form,
            json!([{ "custom_id": "cv", "values": [cv] }, why, { "custom_id": "shots", "values": [a, b] }]),
        )
        .await;
    assert_eq!(status, Status::Ok, "{body}");
    let answers = body["answers"].as_array().unwrap();
    let questions: Vec<&str> = answers.iter().map(|a| a["question"].as_str().unwrap()).collect();
    assert_eq!(questions, ["why", "shots", "cv"]);
    assert_eq!(answers[1]["files"].as_array().unwrap().len(), 2);
    assert_eq!(answers[1]["files"][0]["_id"], a.as_str());
    assert_eq!(answers[2]["files"][0]["filename"], "CV.PDF");
    assert!(answers[0].get("files").is_none(), "{body}");
    let application = body["_id"].as_str().unwrap();
    let used = t.harness.db.fetch_attachment("attachments", &a).await.unwrap();
    let used_for = used.used_for.expect("taken");
    assert_eq!(used_for.id, application);
    assert!(matches!(used_for.object_type, revolt_database::FileUsedForType::ServerApplication));

    // a file is used once
    let again = t.person().await;
    let (status, body) = t
        .apply(&again, &form, json!([why, { "custom_id": "shots", "values": [a] }]))
        .await;
    assert_error(status, &body, Status::BadRequest, "ApplicationInvalid");
}

#[rocket::async_test]
async fn applying_and_withdrawing_is_limited_to_three_a_day() {
    let t = T::new().await;
    let form = t.form(json!({})).await;
    let person = t.person().await;

    // three tries, each taken back at once
    for _ in 0..3 {
        let id = t.applied(&person, &form).await;
        let (status, _) = t.call(Method::Delete, &t.path(&format!("/{id}")), &person.session, None).await;
        assert_eq!(status, Status::NoContent);
    }
    // the fourth waits until the first is a day old
    let (status, body) = t.apply(&person, &form, good_answers()).await;
    assert_error(status, &body, Status::Forbidden, "ApplicationIneligible");
    assert_eq!(body["reason"], "cooldown", "{body}");
    assert!(body["until"].is_string(), "{body}");

    // someone else is not held up
    let other = t.person().await;
    t.applied(&other, &form).await;
}

#[rocket::async_test]
async fn notes_stop_at_the_limit_in_the_write_itself() {
    let t = T::new().await;
    let form = t.form(json!({})).await;
    let person = t.person().await;
    let id = t.applied(&person, &form).await;
    let note = v0::ApplicationNote {
        user: t.owner.user.id.clone(),
        text: "ok".to_string(),
        at: revolt_database::iso8601_timestamp::Timestamp::now_utc(),
    };
    assert!(t.harness.db.add_application_note(&id, &note, 2).await.unwrap());
    assert!(t.harness.db.add_application_note(&id, &note, 2).await.unwrap());
    assert!(!t.harness.db.add_application_note(&id, &note, 2).await.unwrap(), "full");
    let stored = t.harness.db.fetch_application(&id).await.unwrap();
    assert_eq!(stored.notes.len(), 2);
}

#[rocket::async_test]
async fn application_files_are_for_the_applicant_and_reviewers_and_go_with_the_form() {
    let t = T::new().await;
    let reviewers = t.role(5).await;
    let form = t
        .form(json!({ "reviewer_roles": [reviewers], "form": { "custom_id": "x", "title": "x", "components": [
            question("why", true),
            { "type": "Field", "label": "Screenshot",
              "component": { "type": "FileUpload", "custom_id": "shot", "file_types": ["image"] } }
        ] } }))
        .await;
    let applicant = t.person().await;
    let reviewer = t.person().await;
    let member = t.person().await;
    t.give(&reviewer, &reviewers).await;
    let shot = upload(&t, &applicant.user.id, "shot.png", "image/png").await;
    let (status, body) = t
        .apply(
            &applicant,
            &form,
            json!([{ "custom_id": "why", "value": "I referee well" }, { "custom_id": "shot", "values": [shot] }]),
        )
        .await;
    assert_eq!(status, Status::Ok, "{body}");
    let application = body["_id"].as_str().unwrap().to_string();

    // who may download it
    let file = t.harness.db.fetch_attachment("attachments", &shot).await.unwrap();
    let (_, _, outsider) = t.harness.new_user().await;
    for (viewer, allowed) in [
        (Some(&applicant.user), true),
        (Some(&reviewer.user), true),
        (Some(&t.owner.user), true),
        (Some(&member.user), false),
        (Some(&outsider), false),
        (None, false),
    ] {
        assert_eq!(
            revolt_database::application_file_access(&t.harness.db, &file, viewer).await.unwrap(),
            allowed,
            "{:?}",
            viewer.map(|user| &user.id)
        );
    }

    // a file given back is only given back by the application that took it
    t.harness
        .db
        .release_attachments(&[shot.clone()], "someone-else")
        .await
        .unwrap();
    let still = t.harness.db.fetch_attachment("attachments", &shot).await.unwrap();
    assert_eq!(still.used_for.map(|used| used.id), Some(application.clone()));

    // the form goes, and with it the application and its file
    let (status, _) = t
        .call(
            Method::Delete,
            &t.path(&format!("/forms/{}", form["_id"].as_str().unwrap())),
            &t.owner.session,
            None,
        )
        .await;
    assert_eq!(status, Status::NoContent);
    assert!(t.harness.db.fetch_application(&application).await.is_err());
    let gone = t.harness.db.fetch_attachment("attachments", &shot).await.unwrap();
    assert_eq!(gone.deleted, Some(true));
}

/// A member with only Manage Server, by a role
async fn manager(t: &T) -> Person {
    let person = t.person().await;
    let role = t
        .harness
        .new_role(
            &t.server,
            2,
            Some(revolt_permissions::OverrideField {
                a: revolt_permissions::ChannelPermission::ManageServer as i64,
                d: 0,
            }),
        )
        .await;
    t.give(&person, &role.id).await;
    person
}

/// Reviewers give the roles on accept: naming default reviewers for a form
/// that gives roles needs Assign Roles, as on the form itself
#[rocket::async_test]
async fn default_reviewers_of_a_form_with_roles_need_assign_roles() {
    let t = T::new().await;
    t.level_three().await;
    let manager = manager(&t).await;
    let (given, first, second) = (t.role(9).await, t.role(8).await, t.role(7).await);
    let path = format!("/servers/{}", t.server.id);
    let settings = |roles: Vec<&String>| Some(json!({ "applications": { "enabled": true, "reviewer_roles": roles } }));

    // no form gives a role yet
    let (status, body) = t.call(Method::Patch, &path, &manager.session, settings(vec![&first])).await;
    assert_eq!(status, Status::Ok, "{body}");
    t.form(json!({ "roles_on_accept": [given] })).await;
    let (status, body) = t.call(Method::Patch, &path, &manager.session, settings(vec![&first, &second])).await;
    assert_error(status, &body, Status::Forbidden, "MissingPermission");
    assert_eq!(body["permission"], "AssignRoles", "{body}");
    // nothing new, or fewer: still theirs to change
    let (status, body) = t.call(Method::Patch, &path, &manager.session, settings(vec![])).await;
    assert_eq!(status, Status::Ok, "{body}");
    let (status, body) = t.call(Method::Patch, &path, &t.owner.session, settings(vec![&second])).await;
    assert_eq!(status, Status::Ok, "{body}");
}

/// Logs and announcements go only to a channel whoever picks it can see
/// and write in; one picked before stays
#[rocket::async_test]
async fn a_log_channel_is_one_the_manager_can_write_in() {
    let t = T::new().await;
    let manager = manager(&t).await;
    let hidden = t.harness.new_channel(&t.harness.db.fetch_server(&t.server.id).await.unwrap()).await;
    let hidden = hidden.id().to_string();
    let response = t
        .harness
        .client
        .put(format!("/channels/{hidden}/permissions/default"))
        .header(Header::new("x-session-token", t.owner.session.token.clone()))
        .header(ContentType::JSON)
        .body(json!({ "permissions": { "allow": 0, "deny": revolt_permissions::ChannelPermission::ViewChannel as u64 } }).to_string())
        .dispatch()
        .await;
    assert_eq!(response.status(), Status::Ok);
    drop(response);
    let path = format!("/servers/{}", t.server.id);

    let picks = [
        json!({ "applications": { "enabled": true, "log_channel": hidden } }),
        json!({ "tickets": { "enabled": true, "log_channel": hidden } }),
        json!({ "tournaments": { "enabled": true, "announce_channel": hidden } }),
    ];
    for pick in &picks {
        let (status, body) = t.call(Method::Patch, &path, &manager.session, Some(pick.clone())).await;
        assert_error(status, &body, Status::Forbidden, "MissingPermission");
        assert_eq!(body["permission"], "ViewChannel", "{pick}: {body}");
    }
    let (status, body) = t.call(Method::Patch, &path, &t.owner.session, Some(picks[0].clone())).await;
    assert_eq!(status, Status::Ok, "{body}");
    let (status, body) = t.call(Method::Patch, &path, &manager.session, Some(picks[0].clone())).await;
    assert_eq!(status, Status::Ok, "{body}");
    let open = t.server.channels[0].clone();
    let (status, body) = t
        .call(Method::Patch, &path, &manager.session, Some(json!({ "applications": { "enabled": true, "log_channel": open } })))
        .await;
    assert_eq!(status, Status::Ok, "{body}");
}
