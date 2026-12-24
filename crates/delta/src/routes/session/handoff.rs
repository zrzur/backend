//! Sign a companion app (Zrzur Voice) in with a session you already have
//! POST /session/handoff, GET /session/handoff/<code>,
//! POST /session/handoff/<code>/allow, POST /session/handoff/<code>/claim
//!
//! How it works, and why it is safe: see `revolt_database::util::session_handoff`.
use revolt_database::{
    util::{mail, session_handoff},
    Database, Session,
};
use revolt_models::v0;
use revolt_result::{create_error, Result};
use rocket::serde::json::Json;
use rocket::State;
use rocket_empty::EmptyResponse;

use crate::routes::safety::public_report::ClientAddress;

/// # Start Handoff
///
/// For a companion app: ask to be signed in by a session the person already
/// has. Open `code` where they are signed in (`zrzur://voice-sign-in?code=…`
/// or `/voice-sign-in?code=…` on the web app), then claim with `secret`
/// every few seconds. Works for five minutes, from the same network only.
///
/// With `qr`, for the Zrzur app on a computer: show `code` as a QR
/// (`zrzur://qr-sign-in?code=…`) with `number` beside it. A phone that is
/// signed in scans it and allows it from any network by picking that number.
#[openapi(tag = "Session")]
#[post("/handoff", data = "<data>")]
pub async fn start(
    data: Json<v0::DataSessionHandoff>,
    address: ClientAddress,
) -> Result<Json<v0::SessionHandoff>> {
    let data = data.into_inner();
    let name = data.name.trim().to_string();
    // a QR handoff names only its platform: the phone shows its own words,
    // so the computer cannot write what the approval screen says
    if data.qr && session_handoff::qr_session_name(&name).is_none() {
        return Err(create_error!(FailedValidation {
            error: "name: windows, macos or linux for a QR handoff".to_string()
        }));
    }
    let length = name.chars().count();
    if length == 0 || length > 64 || name.chars().any(|c| c.is_control() || hidden_or_direction(c)) {
        return Err(create_error!(FailedValidation {
            error: "name: 1 to 64 characters".to_string()
        }));
    }
    // a plain handoff may not pass for a QR sign-in in the session list
    if !data.qr && is_qr_session_name(&name) {
        return Err(create_error!(FailedValidation {
            error: "name: kept for QR sign-in".to_string()
        }));
    }
    let started =
        session_handoff::start(&name, &address.0, data.qr.then_some(name.as_str())).await?;
    Ok(Json(v0::SessionHandoff {
        code: started.code,
        secret: started.secret,
        expires_in: session_handoff::HANDOFF_SECONDS,
        number: started.number,
    }))
}

/// The names QR sign-in gives its sessions, in any case
fn is_qr_session_name(name: &str) -> bool {
    ["windows", "macos", "linux"]
        .iter()
        .filter_map(|p| session_handoff::qr_session_name(p))
        .any(|qr| qr.eq_ignore_ascii_case(name.trim()))
}

/// Characters that turn text around or hide in it (bidi controls,
/// zero-width), refused in a name another person reads before allowing
fn hidden_or_direction(c: char) -> bool {
    matches!(
        c,
        '\u{00AD}' // soft hyphen
            | '\u{034F}' // combining grapheme joiner
            | '\u{061C}'
            | '\u{115F}' | '\u{1160}' // Hangul fillers
            | '\u{180E}' // Mongolian vowel separator
            | '\u{200B}'..='\u{200F}'
            | '\u{2028}' | '\u{2029}' // line and paragraph separators
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{206F}'
            | '\u{2800}' // braille blank
            | '\u{3164}' // Hangul filler
            | '\u{FEFF}'
            | '\u{FFA0}' // halfwidth Hangul filler
            | '\u{FFF9}'..='\u{FFFB}' // interlinear annotation
            | '\u{E0000}'..='\u{E007F}' // tags
    )
}

/// # Fetch Handoff
///
/// What a waiting handoff asks for, for its Allow page.
#[openapi(tag = "Session")]
#[get("/handoff/<code>")]
pub async fn fetch(
    _session: Session,
    code: String,
    address: ClientAddress,
) -> Result<Json<v0::SessionHandoffInfo>> {
    let waiting = session_handoff::describe(&code, &address.0)
        .await?
        .ok_or_else(|| create_error!(NotFound))?;
    Ok(Json(v0::SessionHandoffInfo {
        name: waiting.name,
        same_network: waiting.same_network,
        choices: waiting.choices.map(|choices| choices.to_vec()),
        platform: waiting.platform,
    }))
}

/// # Allow Handoff
///
/// Let the app that started this handoff have a session of its own on your
/// account. Only from the network it was started from, and not before the
/// account's e-mail is confirmed. A QR handoff: from any network, with the
/// `number` the computer shows (a wrong one ends the handoff).
#[openapi(tag = "Session")]
#[post("/handoff/<code>/allow", data = "<data>")]
pub async fn allow(
    db: &State<Database>,
    session: Session,
    code: String,
    address: ClientAddress,
    data: Option<Json<v0::DataAllowSessionHandoff>>,
) -> Result<EmptyResponse> {
    let number = data.and_then(|data| data.into_inner().number);
    // an account made from an invite link, e-mail not confirmed yet: its
    // session must not spread to other apps
    let account = db.fetch_account(&session.user_id).await?;
    if account.provisional.is_some() {
        return Err(create_error!(InvalidOperation));
    }
    session_handoff::allow(&code, &session.user_id, &session.id, &address.0, number).await?;
    Ok(EmptyResponse)
}

/// # Claim Handoff
///
/// For the app that started the handoff: `Waiting` until the person allows
/// it, then its new session (once).
#[openapi(tag = "Session")]
#[post("/handoff/<code>/claim", data = "<data>")]
pub async fn claim(
    db: &State<Database>,
    code: String,
    data: Json<v0::DataClaimSessionHandoff>,
) -> Result<Json<v0::ResponseSessionHandoff>> {
    match session_handoff::claim(&code, &data.secret).await? {
        session_handoff::Claim::Waiting => Ok(Json(v0::ResponseSessionHandoff::Waiting)),
        session_handoff::Claim::Allowed {
            user,
            session: allowed_by,
            name,
            qr,
        } => {
            // the session that allowed it was ended since (signed out, a
            // password reset, "sign out everywhere"): no new session
            match db.fetch_session(&allowed_by).await {
                Ok(session) if session.user_id == user => {}
                _ => return Err(create_error!(InvalidCredentials)),
            }
            let account = db.fetch_account(&user).await?;
            // closed after allowing, or not confirmed: no new session
            if account.disabled || account.provisional.is_some() {
                return Err(create_error!(InvalidCredentials));
            }
            // as at sign-in: a device the account has no session for, while it
            // has others, is told by email. A QR sign-in always is: its name
            // is one of three, so a same-named session proves nothing
            // (security review 2026-12-22).
            let new_device = qr
                || match db.fetch_sessions(&account.id).await {
                    Ok(sessions) => {
                        !sessions.is_empty()
                            && !sessions.iter().any(|session| session.name == name)
                    }
                    Err(_) => false,
                };
            let session = account.create_session(db, name.clone()).await?;
            if new_device {
                mail::account::new_sign_in(db, &account, name).await;
            }
            Ok(Json(v0::ResponseSessionHandoff::Success(session.into())))
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn every_listed_hidden_character_is_refused() {
        for c in [
            '\u{00AD}', '\u{034F}', '\u{115F}', '\u{1160}', '\u{180E}', '\u{2028}', '\u{2029}',
            '\u{206A}', '\u{206F}', '\u{2800}', '\u{3164}', '\u{FFA0}', '\u{FFF9}', '\u{FFFB}',
            '\u{E0001}', '\u{E007F}',
        ] {
            assert!(super::hidden_or_direction(c), "{:04X}", c as u32);
        }
        assert!(!super::hidden_or_direction('a'));
        assert!(!super::hidden_or_direction('ز'));
        assert!(super::is_qr_session_name(" ZRZUR FOR LINUX "));
        assert!(!super::is_qr_session_name("Zrzur Voice"));
    }

    use crate::{rocket, util::test::TestHarness};
    use revolt_models::v0;
    use rocket::http::{ContentType, Header, Status};

    async fn begin(harness: &TestHarness) -> v0::SessionHandoff {
        let res = harness
            .client
            .post("/auth/session/handoff")
            .header(ContentType::JSON)
            .body(r#"{"name":"Zrzur Voice on Mac"}"#)
            .dispatch()
            .await;
        assert_eq!(res.status(), Status::Ok);
        res.into_json().await.unwrap()
    }

    async fn claim(
        harness: &TestHarness,
        handoff: &v0::SessionHandoff,
    ) -> (Status, Option<v0::ResponseSessionHandoff>) {
        let res = harness
            .client
            .post(format!("/auth/session/handoff/{}/claim", handoff.code))
            .header(ContentType::JSON)
            .body(format!(r#"{{"secret":"{}"}}"#, handoff.secret))
            .dispatch()
            .await;
        let status = res.status();
        (status, res.into_json().await)
    }

    async fn assert_waiting(harness: &TestHarness, handoff: &v0::SessionHandoff) {
        let (status, body) = claim(harness, handoff).await;
        assert_eq!(status, Status::Ok);
        assert!(matches!(body, Some(v0::ResponseSessionHandoff::Waiting)));
    }

    #[rocket::async_test]
    async fn an_allowed_handoff_gives_the_app_its_own_session() {
        let harness = TestHarness::new().await;
        let (_, session, user) = harness.new_user().await;
        let handoff = begin(&harness).await;
        assert_eq!(handoff.expires_in, 300);

        // waiting until the person allows it
        assert_waiting(&harness, &handoff).await;

        let res = harness
            .client
            .get(format!("/auth/session/handoff/{}", handoff.code))
            .header(Header::new("x-session-token", session.token.to_string()))
            .dispatch()
            .await;
        assert_eq!(res.status(), Status::Ok);
        let info: v0::SessionHandoffInfo = res.into_json().await.unwrap();
        assert_eq!(info.name, "Zrzur Voice on Mac");
        assert!(info.same_network);

        let res = harness
            .client
            .post(format!("/auth/session/handoff/{}/allow", handoff.code))
            .header(Header::new("x-session-token", session.token.to_string()))
            .dispatch()
            .await;
        assert_eq!(res.status(), Status::NoContent);

        let (status, body) = claim(&harness, &handoff).await;
        assert_eq!(status, Status::Ok);
        let Some(v0::ResponseSessionHandoff::Success(new)) = body else {
            panic!("no session");
        };
        assert_eq!(new.user_id, user.id);
        assert_eq!(new.name, "Zrzur Voice on Mac");
        assert_ne!(new.token, session.token);

        // used up
        assert_eq!(claim(&harness, &handoff).await.0, Status::NotFound);
    }

    /// A header sent by someone on the open internet does not make two
    /// networks one: the same network is the one that connected
    #[rocket::async_test]
    async fn a_forwarding_header_from_a_stranger_does_not_prove_the_network() {
        let harness = TestHarness::new().await;
        let (_, session, _) = harness.new_user().await;
        let from = |ip: &str| -> std::net::SocketAddr { format!("{ip}:40000").parse().unwrap() };

        let res = harness
            .client
            .post("/auth/session/handoff")
            .remote(from("203.0.113.10"))
            .header(Header::new("X-Forwarded-For", "198.51.100.77"))
            .header(ContentType::JSON)
            .body(r#"{"name":"Zrzur Voice on Mac"}"#)
            .dispatch()
            .await;
        assert_eq!(res.status(), Status::Ok);
        let handoff: v0::SessionHandoff = res.into_json().await.unwrap();

        // another network, claiming in a header to be the first one
        let res = harness
            .client
            .post(format!("/auth/session/handoff/{}/allow", handoff.code))
            .remote(from("192.0.2.50"))
            .header(Header::new("X-Forwarded-For", "198.51.100.77"))
            .header(Header::new("x-session-token", session.token.to_string()))
            .dispatch()
            .await;
        assert_ne!(res.status(), Status::NoContent);
        drop(res);
        assert_waiting(&harness, &handoff).await;

        // the network that started it still can
        let res = harness
            .client
            .post(format!("/auth/session/handoff/{}/allow", handoff.code))
            .remote(from("203.0.113.10"))
            .header(Header::new("x-session-token", session.token.to_string()))
            .dispatch()
            .await;
        assert_eq!(res.status(), Status::NoContent);
    }

    #[rocket::async_test]
    async fn allowing_needs_a_session() {
        let harness = TestHarness::new().await;
        let handoff = begin(&harness).await;
        let res = harness
            .client
            .post(format!("/auth/session/handoff/{}/allow", handoff.code))
            .dispatch()
            .await;
        assert_eq!(res.status(), Status::Unauthorized);
        assert_waiting(&harness, &handoff).await;
    }

    #[rocket::async_test]
    async fn a_wrong_secret_gets_nothing() {
        let harness = TestHarness::new().await;
        let (_, session, _) = harness.new_user().await;
        let handoff = begin(&harness).await;
        harness
            .client
            .post(format!("/auth/session/handoff/{}/allow", handoff.code))
            .header(Header::new("x-session-token", session.token.to_string()))
            .dispatch()
            .await;
        let res = harness
            .client
            .post(format!("/auth/session/handoff/{}/claim", handoff.code))
            .header(ContentType::JSON)
            .body(r#"{"secret":"guess"}"#)
            .dispatch()
            .await;
        assert_eq!(res.status(), Status::NotFound);
    }

    async fn allow(harness: &TestHarness, handoff: &v0::SessionHandoff, token: &str) -> Status {
        harness
            .client
            .post(format!("/auth/session/handoff/{}/allow", handoff.code))
            .header(Header::new("x-session-token", token.to_string()))
            .dispatch()
            .await
            .status()
    }

    #[rocket::async_test]
    async fn an_ended_session_cannot_hand_off_any_more() {
        // a stolen session allows a handoff, then its owner resets the
        // password ("sign out everywhere"): the handoff makes no session
        let harness = TestHarness::new().await;
        let (_, session, _) = harness.new_user().await;
        let handoff = begin(&harness).await;
        assert_eq!(
            allow(&harness, &handoff, &session.token).await,
            Status::NoContent
        );

        harness
            .db
            .delete_all_sessions(&session.user_id, None)
            .await
            .unwrap();

        let (status, body) = claim(&harness, &handoff).await;
        assert_eq!(status, Status::Unauthorized);
        assert!(!matches!(
            body,
            Some(v0::ResponseSessionHandoff::Success(_))
        ));
        // and it is used up: no second try
        assert_eq!(claim(&harness, &handoff).await.0, Status::NotFound);
    }

    #[rocket::async_test]
    async fn an_unconfirmed_invite_account_cannot_hand_off() {
        let harness = TestHarness::new().await;
        let (mut account, session, _) = harness.new_user().await;
        account.provisional = Some(revolt_database::ProvisionalAccount {
            since: iso8601_timestamp::Timestamp::now_utc(),
            password_unset: true,
        });
        account.save(&harness.db).await.unwrap();

        let handoff = begin(&harness).await;
        assert_eq!(
            allow(&harness, &handoff, &session.token).await,
            Status::BadRequest
        );
        assert_waiting(&harness, &handoff).await;
    }

    #[rocket::async_test]
    async fn a_name_must_be_short_and_plain() {
        let harness = TestHarness::new().await;
        for body in [
            r#"{"name":""}"#.to_string(),
            format!(r#"{{"name":"{}"}}"#, "a".repeat(65)),
            // text that turns itself around or hides in the name
            r#"{"name":"Zrzur \u202eswodniW"}"#.to_string(),
            r#"{"name":"Zrzur\u200bVoice"}"#.to_string(),
            r#"{"name":"Zrzur \u2067Voice"}"#.to_string(),
            // more that hide (re-check N3)
            r#"{"name":"Zrzur\u00adVoice"}"#.to_string(),
            r#"{"name":"Zrzur\u3164Voice"}"#.to_string(),
            r#"{"name":"Zrzur\u2028Voice"}"#.to_string(),
            r#"{"name":"Zrzur\u206aVoice"}"#.to_string(),
            r#"{"name":"Zrzur\ufff9Voice"}"#.to_string(),
            r#"{"name":"Zrzur\udb40\udc41Voice"}"#.to_string(),
            // a plain handoff may not take a QR session's name
            r#"{"name":"Zrzur for Windows"}"#.to_string(),
            r#"{"name":"zrzur for macos"}"#.to_string(),
        ] {
            let res = harness
                .client
                .post("/auth/session/handoff")
                .header(ContentType::JSON)
                .body(body)
                .dispatch()
                .await;
            assert_eq!(res.status(), Status::BadRequest);
        }
    }

    #[rocket::async_test]
    async fn a_qr_handoff_is_allowed_with_the_number_the_computer_shows() {
        let harness = TestHarness::new().await;
        let (_, session, user) = harness.new_user().await;
        let res = harness
            .client
            .post("/auth/session/handoff")
            .header(ContentType::JSON)
            .body(r#"{"name":"windows","qr":true}"#)
            .dispatch()
            .await;
        assert_eq!(res.status(), Status::Ok);
        let handoff: v0::SessionHandoff = res.into_json().await.unwrap();
        let number = handoff.number.expect("a QR handoff shows a number");

        let res = harness
            .client
            .get(format!("/auth/session/handoff/{}", handoff.code))
            .header(Header::new("x-session-token", session.token.to_string()))
            .dispatch()
            .await;
        let info: v0::SessionHandoffInfo = res.into_json().await.unwrap();
        let choices = info.choices.expect("the phone is offered three numbers");
        assert_eq!(choices.len(), 3);
        assert!(choices.contains(&number));

        // without the number it is not allowed
        assert_eq!(
            allow(&harness, &handoff, &session.token).await,
            Status::BadRequest
        );
        assert_waiting(&harness, &handoff).await;

        let res = harness
            .client
            .post(format!("/auth/session/handoff/{}/allow", handoff.code))
            .header(Header::new("x-session-token", session.token.to_string()))
            .header(ContentType::JSON)
            .body(format!(r#"{{"number":{number}}}"#))
            .dispatch()
            .await;
        assert_eq!(res.status(), Status::NoContent);
        let (status, body) = claim(&harness, &handoff).await;
        assert_eq!(status, Status::Ok);
        let Some(v0::ResponseSessionHandoff::Success(new)) = body else {
            panic!("no session");
        };
        assert_eq!(new.user_id, user.id);
        assert_eq!(new.name, "Zrzur for Windows");
        assert_eq!(info.platform.as_deref(), Some("windows"));
    }

    #[rocket::async_test]
    async fn a_wrong_number_ends_the_qr_handoff() {
        let harness = TestHarness::new().await;
        let (_, session, _) = harness.new_user().await;
        let res = harness
            .client
            .post("/auth/session/handoff")
            .header(ContentType::JSON)
            .body(r#"{"name":"windows","qr":true}"#)
            .dispatch()
            .await;
        let handoff: v0::SessionHandoff = res.into_json().await.unwrap();
        let number = handoff.number.unwrap();
        let wrong = if number == 99 { 10 } else { number + 1 };
        let res = harness
            .client
            .post(format!("/auth/session/handoff/{}/allow", handoff.code))
            .header(Header::new("x-session-token", session.token.to_string()))
            .header(ContentType::JSON)
            .body(format!(r#"{{"number":{wrong}}}"#))
            .dispatch()
            .await;
        assert_eq!(res.status(), Status::BadRequest);
        // gone: the computer has to show a new code
        assert_eq!(claim(&harness, &handoff).await.0, Status::NotFound);
    }

    #[rocket::async_test]
    async fn a_qr_handoff_takes_no_free_text_name() {
        let harness = TestHarness::new().await;
        for name in ["Zrzur on Windows", "Your bank: pick 42", "Windows", "WINDOWS", ""] {
            let res = harness
                .client
                .post("/auth/session/handoff")
                .header(ContentType::JSON)
                .body(format!(r#"{{"name":"{name}","qr":true}}"#))
                .dispatch()
                .await;
            assert_eq!(res.status(), Status::BadRequest, "{name}");
        }
    }

    /// The new-sign-in e-mails maildev holds for `address`
    async fn sign_in_mails(address: &str) -> usize {
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        let all: Vec<serde_json::Value> = reqwest::get("http://localhost:14080/email")
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        all.iter()
            .filter(|mail| {
                mail["to"]
                    .as_array()
                    .is_some_and(|to| to.iter().any(|to| to["address"] == address))
            })
            .count()
    }

    #[rocket::async_test]
    async fn a_qr_sign_in_is_always_mailed_even_beside_a_same_named_session() {
        let harness = TestHarness::new().await;
        let (account, session, _) = harness.new_user().await;
        // a session already called what the QR sign-in makes
        account
            .create_session(&harness.db, "Zrzur for Windows".to_string())
            .await
            .unwrap();
        let before = sign_in_mails(&account.email).await;

        let res = harness
            .client
            .post("/auth/session/handoff")
            .header(ContentType::JSON)
            .body(r#"{"name":"windows","qr":true}"#)
            .dispatch()
            .await;
        let handoff: v0::SessionHandoff = res.into_json().await.unwrap();
        let res = harness
            .client
            .post(format!("/auth/session/handoff/{}/allow", handoff.code))
            .header(Header::new("x-session-token", session.token.to_string()))
            .header(ContentType::JSON)
            .body(format!(r#"{{"number":{}}}"#, handoff.number.unwrap()))
            .dispatch()
            .await;
        assert_eq!(res.status(), Status::NoContent);
        assert!(matches!(
            claim(&harness, &handoff).await.1,
            Some(v0::ResponseSessionHandoff::Success(_))
        ));
        assert_eq!(sign_in_mails(&account.email).await, before + 1);
    }

    #[rocket::async_test]
    async fn a_plain_handoff_shows_no_number() {
        let harness = TestHarness::new().await;
        let handoff = begin(&harness).await;
        assert_eq!(handoff.number, None);
    }
}
