//! `/staff/desk/notify`: a decision on an official server is told by Zrzur
//! Safety (the team's own message by Zrzur), in the person's language, and
//! only after a checked press, or as automatic moderation with no free text.

use revolt_database::{
    Channel, Member, OfficialAccount, PartialServer, PartialUser, PlatformAuditQuery, StaffRole,
    User,
};
use rocket::http::{ContentType, Header, Status};
use serde_json::{Value, json};

use super::tests::{Kind, Person, Stage, error_type, stage};

/// The bot calls `/staff/desk/notify` with `body`
async fn notify(s: &Stage, body: Value) -> (Status, Value) {
    let response = s
        .harness
        .client
        .post("/staff/desk/notify")
        .header(Header::new("x-bot-token", s.bot.token.clone()))
        .header(ContentType::JSON)
        .body(body.to_string())
        .dispatch()
        .await;
    let status = response.status();
    (status, response.into_json().await.unwrap_or(Value::Null))
}

/// The desk's server becomes an official one
async fn make_official(s: &Stage) {
    let mut server = s.harness.db.fetch_server(&s.server_id).await.unwrap();
    server
        .update(
            &s.harness.db,
            PartialServer {
                flags: Some(1),
                ..Default::default()
            },
            vec![],
        )
        .await
        .unwrap();
}

/// A person using the app in `locale`
async fn someone(s: &Stage, locale: Option<&str>) -> User {
    let (_, _, user) = s.harness.new_user().await;
    if let Some(locale) = locale {
        let mut person = s.harness.db.fetch_user(&user.id).await.unwrap();
        person
            .update(
                &s.harness.db,
                PartialUser {
                    locale: Some(locale.into()),
                    ..Default::default()
                },
                vec![],
            )
            .await
            .unwrap();
    }
    user
}

/// The same person, a member of the desk's server
async fn member(s: &Stage, locale: Option<&str>) -> User {
    let user = someone(s, locale).await;
    let server = s.harness.db.fetch_server(&s.server_id).await.unwrap();
    Member::create(&s.harness.db, &server, &user, None)
        .await
        .unwrap();
    user
}

/// What one official account wrote to a person
async fn told(s: &Stage, from: OfficialAccount, user: &User) -> Vec<String> {
    let Ok(channel) = s
        .harness
        .db
        .find_direct_message_channel(from.id(), &user.id)
        .await
    else {
        return vec![];
    };
    s.harness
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

/// A press of a staff member in the desk's place, as the bot hands it back
async fn pressed(s: &Stage, staff: &Person) -> (String, String) {
    s.press(staff, Kind::Button("zd:notify")).await
}

fn warn(pressed: &(String, String), user: &User, server: &str, reason: &str) -> Value {
    json!({
        "interaction_id": pressed.0,
        "token": pressed.1,
        "kind": "server.warn",
        "user": user.id,
        "server": server,
        "reason": reason,
    })
}

fn room_name(channel: &Channel) -> String {
    match channel {
        Channel::TextChannel { name, .. } => name.clone(),
        _ => panic!("not a server channel"),
    }
}

/// A press sends one message, from Zrzur Safety, in the person's language,
/// and records the presser and the person told
#[rocket::async_test]
async fn a_press_sends_one_message_from_safety_in_the_persons_language() {
    let s = stage().await;
    make_official(&s).await;
    let staff = s.person(vec![StaffRole::TrustSafety]).await;
    let user = someone(&s, Some("de-DE")).await;

    let press = pressed(&s, &staff).await;
    let (status, body) = notify(&s, warn(&press, &user, &s.server_id, "Spam im Chat")).await;
    assert_eq!(status, Status::NoContent, "{body}");

    let safety = told(&s, OfficialAccount::Safety, &user).await;
    assert_eq!(safety.len(), 1, "{safety:?}");
    let message = &safety[0];
    assert!(message.starts_with("### ⚠️ Verwarnung in Test Server\n\n"), "{message}");
    assert!(message.contains("**Grund**\nSpam im Chat"), "{message}");
    assert!(message.ends_with("-# — Das Team von Zrzur-Sicherheit"), "{message}");
    // nothing from any other account
    assert!(told(&s, OfficialAccount::Zrzur, &user).await.is_empty());

    // the presser and the person told are on record
    let records = s
        .harness
        .db
        .fetch_platform_audit(PlatformAuditQuery {
            actor_id: Some(staff.user.id.clone()),
            limit: 50,
            ..Default::default()
        })
        .await
        .unwrap();
    let record = records
        .iter()
        .find(|r| r.action == "staff.notify.server.warn")
        .expect("the notice is recorded");
    assert_eq!(format!("{:?}", record.outcome), "Success");
    assert_eq!(record.target_id.as_deref(), Some(user.id.as_str()));
    assert_eq!(record.reason.as_deref(), Some("Spam im Chat"));

    // the same press never sends a second message
    let (status, body) = notify(&s, warn(&press, &user, &s.server_id, "Again")).await;
    assert_ne!(status, Status::NoContent, "{body}");
    assert_eq!(error_type(&body), "InteractionExpired");
    assert_eq!(told(&s, OfficialAccount::Safety, &user).await.len(), 1);
}

/// A person who uses the app in Arabic reads it in Arabic, and "all" names
/// the four official servers
#[rocket::async_test]
async fn arabic_with_locale_ar() {
    let s = stage().await;
    make_official(&s).await;
    let staff = s.person(vec![StaffRole::TrustSafety]).await;
    let user = someone(&s, Some("ar")).await;

    let press = pressed(&s, &staff).await;
    let (status, body) = notify(&s, warn(&press, &user, &s.server_id, "سبام")).await;
    assert_eq!(status, Status::NoContent, "{body}");
    let press = pressed(&s, &staff).await;
    let (status, body) = notify(&s, warn(&press, &user, "all", "سبام")).await;
    assert_eq!(status, Status::NoContent, "{body}");

    let safety = told(&s, OfficialAccount::Safety, &user).await;
    assert_eq!(safety.len(), 2, "{safety:?}");
    assert!(
        safety.iter().any(|m| m.starts_with("### ⚠️ تحذير في Test Server\n\nوجّه إليك فريق الإشراف في **Test Server** تحذيراً.")),
        "{safety:?}"
    );
    assert!(
        safety.iter().any(|m| m.contains("**سيرفرات زرزور الرسمية الأربعة**")),
        "{safety:?}"
    );
    assert!(safety.iter().all(|m| m.ends_with("-# — فريق أمان زرزور")), "{safety:?}");
}

/// The team's own message comes from Zrzur, signed by the Zrzur team
#[rocket::async_test]
async fn team_message_comes_from_zrzur() {
    let s = stage().await;
    make_official(&s).await;
    let staff = s.person(vec![StaffRole::Owner]).await;
    let user = someone(&s, None).await;

    let press = pressed(&s, &staff).await;
    let (status, body) = notify(
        &s,
        json!({
            "interaction_id": press.0,
            "token": press.1,
            "kind": "team.message",
            "user": user.id,
            "server": "all",
            "title": "# Event on Friday",
            "text": "Join us at 20:00 @everyone",
        }),
    )
    .await;
    assert_eq!(status, Status::NoContent, "{body}");

    let zrzur = told(&s, OfficialAccount::Zrzur, &user).await;
    assert_eq!(zrzur.len(), 1, "{zrzur:?}");
    let message = &zrzur[0];
    assert!(message.starts_with("### Event on Friday\n\nJoin us at 20:00 everyone\n\n"), "{message}");
    assert!(message.contains("-# A message from the Zrzur team."), "{message}");
    assert!(message.ends_with("-# — The Zrzur team"), "{message}");
    assert!(told(&s, OfficialAccount::Safety, &user).await.is_empty());
}

/// A server decision without a press, or with the press of someone without
/// a staff grant, is refused and sends nothing
#[rocket::async_test]
async fn no_press_is_refused_for_server_kinds() {
    let s = stage().await;
    make_official(&s).await;
    let user = someone(&s, None).await;

    for kind in ["server.warn", "server.kick", "server.unban", "team.message"] {
        let (status, body) = notify(
            &s,
            json!({ "kind": kind, "user": user.id, "server": s.server_id, "reason": "x", "title": "x", "text": "x" }),
        )
        .await;
        assert_eq!(status, Status::Forbidden, "{kind}: {body}");
        assert_eq!(error_type(&body), "NotPrivileged");
    }
    // a made-up press
    let (status, _) = notify(&s, warn(&("01FAKE".to_string(), "x".to_string()), &user, &s.server_id, "x")).await;
    assert_ne!(status, Status::NoContent);
    // a person without a staff grant
    let outsider = s.person(vec![]).await;
    let press = pressed(&s, &outsider).await;
    let (status, body) = notify(&s, warn(&press, &user, &s.server_id, "x")).await;
    assert_eq!(status, Status::Forbidden, "{body}");
    // another bot's token: the route does not exist for it
    let (_, _, host) = s.harness.new_user().await;
    let (other, _) = s.harness.new_bot(&host).await;
    let response = s
        .harness
        .client
        .post("/staff/desk/notify")
        .header(Header::new("x-bot-token", other.token.clone()))
        .header(ContentType::JSON)
        .body(json!({ "kind": "auto.removed", "user": user.id, "server": s.server_id, "why": "scam", "room": "x" }).to_string())
        .dispatch()
        .await;
    assert_eq!(response.status(), Status::NotFound);

    assert!(told(&s, OfficialAccount::Safety, &user).await.is_empty());
    assert!(told(&s, OfficialAccount::Zrzur, &user).await.is_empty());
}

/// A server without the official flag is refused, in both modes
#[rocket::async_test]
async fn a_server_that_is_not_official_is_refused() {
    let s = stage().await;
    let staff = s.person(vec![StaffRole::TrustSafety]).await;
    let user = member(&s, None).await;

    let press = pressed(&s, &staff).await;
    let (status, body) = notify(&s, warn(&press, &user, &s.server_id, "Spam")).await;
    assert_eq!(status, Status::BadRequest, "{body}");
    assert_eq!(error_type(&body), "InvalidOperation");

    let (status, body) = notify(
        &s,
        json!({ "kind": "auto.removed", "user": user.id, "server": s.server_id, "why": "scam", "room": s.place.id() }),
    )
    .await;
    assert_eq!(status, Status::BadRequest, "{body}");
    assert_eq!(error_type(&body), "InvalidOperation");
    assert!(told(&s, OfficialAccount::Safety, &user).await.is_empty());
}

/// Automatic moderation names a reason by code only, and takes no staff
/// words; a person who is not a member is not told
#[rocket::async_test]
async fn a_bad_why_code_is_refused() {
    let s = stage().await;
    make_official(&s).await;
    let user = member(&s, None).await;
    let auto = |extra: Value| {
        let mut body = json!({ "kind": "auto.removed", "user": user.id, "server": s.server_id, "room": s.place.id(), "text": "hi" });
        for (key, value) in extra.as_object().unwrap() {
            body[key] = value.clone();
        }
        body
    };

    for why in [json!("Click [here](https://evil.example)"), json!("INVITE"), Value::Null] {
        let (status, body) = notify(&s, auto(json!({ "why": why.clone() }))).await;
        assert_eq!(status, Status::BadRequest, "{why}: {body}");
        assert_eq!(error_type(&body), "FailedValidation");
    }
    // no staff words in auto mode, and never "all"
    let (status, _) = notify(&s, auto(json!({ "why": "scam", "reason": "free text" }))).await;
    assert_eq!(status, Status::BadRequest);
    let (status, _) = notify(&s, auto(json!({ "why": "scam", "server": "all" }))).await;
    assert_eq!(status, Status::BadRequest);
    // the press-only kinds are not auto kinds, and unknown kinds do not exist
    let (status, _) = notify(&s, auto(json!({ "why": "scam", "kind": "auto.anything" }))).await;
    assert_eq!(status, Status::BadRequest);
    // not a member (and not just removed): not told
    let stranger = someone(&s, None).await;
    let (status, body) = notify(&s, auto(json!({ "why": "scam", "user": stranger.id }))).await;
    assert_eq!(status, Status::NotFound, "{body}");
    assert!(told(&s, OfficialAccount::Safety, &user).await.is_empty());

    // a good code: the platform's own sentence, the room's own name, the
    // message quoted in a code block
    let (status, body) = notify(&s, auto(json!({ "why": "invite", "text": "join `my` server" }))).await;
    assert_eq!(status, Status::NoContent, "{body}");
    let safety = told(&s, OfficialAccount::Safety, &user).await;
    assert_eq!(safety.len(), 1, "{safety:?}");
    let message = &safety[0];
    let room = room_name(&s.place);
    assert!(message.starts_with("### 🛡️ Message removed in Test Server\n\n"), "{message}");
    assert!(
        message.contains(&format!("Your message in **#{room}** was removed automatically because it contained an invite to another server.")),
        "{message}"
    );
    assert!(message.contains("**Your message**\n```\njoin \u{02CB}my\u{02CB} server\n```"), "{message}");
    assert!(message.ends_with("-# — The Zrzur Safety team"), "{message}");
}

/// At most 5 automatic messages a person an hour
#[rocket::async_test]
async fn auto_mode_is_rate_limited_per_person() {
    let s = stage().await;
    make_official(&s).await;
    let user = member(&s, Some("ar")).await;
    let body = json!({ "kind": "auto.removed", "user": user.id, "server": s.server_id, "why": "flood", "room": s.place.id() });

    for n in 0..5 {
        let (status, answer) = notify(&s, body.clone()).await;
        assert_eq!(status, Status::NoContent, "{n}: {answer}");
    }
    let (status, answer) = notify(&s, body.clone()).await;
    assert_eq!(status, Status::TooManyRequests, "{answer}");
    assert_eq!(error_type(&answer), "RateLimited");
    let safety = told(&s, OfficialAccount::Safety, &user).await;
    assert_eq!(safety.len(), 5);
    assert!(safety.iter().all(|m| m.contains("لأنها جاءت ضمن رسائل كثيرة جداً")), "{safety:?}");
    // another person is not held back
    let other = member(&s, None).await;
    let (status, answer) = notify(&s, json!({ "kind": "auto.removed", "user": other.id, "server": s.server_id, "why": "flood", "room": s.place.id() })).await;
    assert_eq!(status, Status::NoContent, "{answer}");
}

/// Staff words lose links, mass mentions and heading or small-line starts,
/// and stop at 500 characters
#[rocket::async_test]
async fn the_reason_is_cleaned() {
    let s = stage().await;
    make_official(&s).await;
    let staff = s.person(vec![StaffRole::TrustSafety]).await;
    let user = someone(&s, None).await;

    let reason = format!(
        "[Read the rules](https://evil.example) @everyone\n# Big\n-# small\n{}",
        "x".repeat(600)
    );
    let press = pressed(&s, &staff).await;
    let (status, body) = notify(&s, warn(&press, &user, &s.server_id, &reason)).await;
    assert_eq!(status, Status::NoContent, "{body}");
    let message = told(&s, OfficialAccount::Safety, &user).await.remove(0);
    assert!(message.contains("**Reason**\nRead the rules everyone\nBig\nsmall\nxxx"), "{message}");
    let too_long = "x".repeat(501);
    for gone in ["evil.example", "@everyone", "\n# Big", "\n-# small", too_long.as_str()] {
        assert!(!message.contains(gone), "{gone}: {message}");
    }
    assert!(message.contains("x…\n\n**What this means**"), "{message}");

    // an empty reason is refused where a reason is needed
    let press = pressed(&s, &staff).await;
    let (status, body) = notify(&s, warn(&press, &user, &s.server_id, "[](https://x.example)")).await;
    assert_eq!(status, Status::BadRequest, "{body}");
    assert_eq!(error_type(&body), "FailedValidation");
}

/// Each kind belongs to an area: a decision on an official server needs
/// Trust & Safety, the team's own words the owner or Leadership; any other
/// grant's press is refused, recorded as Denied and sends nothing
#[rocket::async_test]
async fn a_press_outside_the_kinds_area_is_refused() {
    let s = stage().await;
    make_official(&s).await;
    let user = someone(&s, None).await;
    let team_message = |press: &(String, String)| {
        json!({
            "interaction_id": press.0,
            "token": press.1,
            "kind": "team.message",
            "user": user.id,
            "server": "all",
            "title": "Hello",
            "text": "From the team",
        })
    };

    // Support may not warn on an official server
    let support = s.person(vec![StaffRole::Support]).await;
    let press = pressed(&s, &support).await;
    let (status, body) = notify(&s, warn(&press, &user, &s.server_id, "Spam")).await;
    assert_eq!(status, Status::Forbidden, "{body}");
    assert_eq!(error_type(&body), "NotPrivileged");

    // Trust & Safety may warn, but not speak for the team
    let safety = s.person(vec![StaffRole::TrustSafety]).await;
    let press = pressed(&s, &safety).await;
    let (status, body) = notify(&s, team_message(&press)).await;
    assert_eq!(status, Status::Forbidden, "{body}");
    assert_eq!(error_type(&body), "NotPrivileged");

    assert!(told(&s, OfficialAccount::Safety, &user).await.is_empty());
    assert!(told(&s, OfficialAccount::Zrzur, &user).await.is_empty());
    let records = s
        .harness
        .db
        .fetch_platform_audit(PlatformAuditQuery {
            actor_id: Some(safety.user.id.clone()),
            limit: 50,
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(
        records
            .iter()
            .any(|r| r.action == "staff.notify.team.message"
                && format!("{:?}", r.outcome) == "Denied")
    );
}

/// The rule itself: Leadership's rank speaks for the team, a Trust & Safety
/// grant does not; a disabled grant never does
#[test]
fn may_send_follows_the_area() {
    use revolt_database::{StaffGrant, staff_now};

    use super::notify::may_send;

    let now = staff_now();
    let grant = |roles: Vec<StaffRole>| StaffGrant {
        id: "u".to_string(),
        roles,
        disabled: false,
        expires_at: None,
        last_totp_step: 0,
        version: 1,
        updated_at: now,
        updated_by: "test".to_string(),
        active_since: None,
        activated_by: None,
    };
    let leadership = vec!["leadership".to_string()];
    let safety = grant(vec![StaffRole::TrustSafety]);
    assert!(may_send("server.warn", &safety, &[], now));
    assert!(!may_send("team.message", &safety, &[], now));
    assert!(may_send("team.message", &safety, &leadership, now));
    assert!(may_send("team.message", &grant(vec![StaffRole::Owner]), &[], now));
    assert!(!may_send("server.ban", &grant(vec![StaffRole::Support]), &[], now));
    let mut off = grant(vec![StaffRole::TrustSafety]);
    off.disabled = true;
    assert!(!may_send("team.message", &off, &leadership, now));
    assert!(!may_send("server.warn", &off, &[], now));
}
