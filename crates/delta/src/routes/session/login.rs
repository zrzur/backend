//! Login to an account
//! POST /session/login
use std::time::Duration;

use iso8601_timestamp::Timestamp;
use revolt_config::config;
use revolt_database::{
    util::{
        captcha::check_captcha,
        email::normalise_email,
        login_limit::{clear_login_failures, count_login_failure, login_gate, LoginGate},
        mail,
        mfa_limit::{clear_mfa_failures, mfa_is_paused, release_mfa_attempt, reserve_mfa_attempt},
        passkey,
    },
    Account, Database, DeletionInfo, EmailVerification, MFATicket,
};
use revolt_models::v0;
use revolt_result::{create_error, ErrorType, Result};

use crate::routes::safety::public_report::ClientAddress;
use rocket::serde::json::Json;
use rocket::State;
use tokio::time::sleep;

/// # Login
///
/// Login to an account.
#[openapi(tag = "Session")]
#[post("/login", data = "<data>")]
pub async fn login(
    db: &State<Database>,
    client: ClientAddress,
    data: Json<v0::DataLogin>,
) -> Result<Json<v0::ResponseLogin>> {
    // Random jitter from 0-1000ms
    sleep(Duration::from_millis(
        (rand::random::<f32>() * 1000.) as u64,
    ))
    .await;

    let data = data.into_inner();
    let keep_account = match &data {
        v0::DataLogin::Email { keep_account, .. }
        | v0::DataLogin::MFA { keep_account, .. }
        | v0::DataLogin::Passkey { keep_account, .. } => *keep_account,
    };
    let (account, name) = match data {
        v0::DataLogin::Email {
            email,
            password,
            friendly_name,
            captcha,
            ..
        } => {
            let email_normalised = normalise_email(email);

            // Many wrong passwords for this address: a captcha (when the
            // server has one), or else a wait for the network they came
            // from. Counted per address whether or not an account has it, so
            // the answer tells nothing about accounts. Many wrong passwords
            // from this client address, for any e-mail: a captcha, and past
            // a higher count no sign-in from it for a while.
            let captcha_enabled = !config().await.api.security.captcha.turnstile_secret.is_empty();
            match login_gate(&email_normalised, &client.0, captcha_enabled).await {
                LoginGate::Open => {}
                LoginGate::Captcha => check_captcha(captcha.as_deref()).await?,
                LoginGate::Paused(_) => return Err(create_error!(LockedOut)),
                LoginGate::Refused(seconds) => {
                    // retry_after is in milliseconds, like every 429
                    return Err(create_error!(RateLimited {
                        retry_after: seconds * 1000,
                        global: false
                    }));
                }
            }

            // Lookup the email in database
            let Some(mut account) = db
                .fetch_account_by_normalised_email(&email_normalised)
                .await?
            else {
                // Same work and same answer as a wrong password
                Account::spend_password_check_time(&password);
                count_login_failure(&email_normalised, &client.0, captcha_enabled).await;
                return Err(create_error!(InvalidCredentials));
            };

            // Verify the password is correct. Nothing else about the
            // account is told before this passes (enumeration).
            if let Err(err) = account.verify_password(&password).await {
                count_login_failure(&email_normalised, &client.0, captcha_enabled).await;
                return Err(err);
            }
            clear_login_failures(&email_normalised).await;
            // a hash from before the pepper is replaced now (0024)
            account.upgrade_password_hash(db, &password).await?;

            // Make sure the account has been verified
            if let EmailVerification::Pending { .. } = account.verification {
                return Err(create_error!(UnverifiedAccount));
            }

            // Check whether an MFA step is required
            if account.mfa.is_active() {
                // Create a new ticket
                let mut ticket = MFATicket::new(account.id, false);
                ticket.populate(&account.mfa).await;
                ticket.save(db).await?;

                // Return applicable methods
                return Ok(Json(v0::ResponseLogin::MFA {
                    ticket: ticket.token,
                    allowed_methods: account
                        .mfa
                        .get_methods()
                        .into_iter()
                        .map(Into::into)
                        .collect(),
                }));
            }

            // The per-account lock of earlier releases is not used any more
            // (only real accounts got it, so it told who has one): clear
            // what is left of it
            if account.lockout.is_some() {
                account.lockout = None;
                account.save(db).await?;
            }

            (account, friendly_name)
        }
        v0::DataLogin::MFA {
            mfa_ticket,
            mfa_response,
            friendly_name,
            ..
        } => {
            // Resolve the MFA ticket
            let ticket = &mut db.fetch_ticket_by_token(&mfa_ticket).await?;

            // Find the corresponding account
            let mut account = db.fetch_account(&ticket.account_id).await?;

            // Too many wrong answers for this account, here or at
            // PUT /auth/mfa/ticket (five in fifteen minutes): pause,
            // whichever ticket is asking
            // The answer is taken before it is checked, so answers at once
            // cannot get past the limit together
            if mfa_response.is_none() {
                if mfa_is_paused(&account.id).await {
                    return Err(create_error!(LockedOut));
                }
            } else if !reserve_mfa_attempt(&account.id).await {
                return Err(create_error!(LockedOut));
            }

            // Verify the MFA response
            if let Some(mfa_response) = mfa_response {
                if let Err(err) = account
                    .consume_mfa_response(db, mfa_response, Some(ticket))
                    .await
                {
                    if matches!(err.error_type, ErrorType::DisallowedMFAMethod) {
                        release_mfa_attempt(&account.id).await;
                    }
                    return Err(err);
                }
                clear_mfa_failures(&account.id).await;
            } else if ticket.authorised {
                // The ticket from confirming an e-mail signs in once: a
                // second sign-in with it finds it gone
                db.delete_ticket(&ticket.id).await?;
            } else {
                return Err(create_error!(InvalidToken));
            }

            // MFA passed, clear lockout information if present
            if account.lockout.is_some() {
                account.lockout = None;
                account.save(db).await?;
            }

            (account, friendly_name)
        }
        v0::DataLogin::Passkey {
            passkey,
            friendly_name,
            ..
        } => (passkey_sign_in(db, passkey).await?, friendly_name),
    };

    // Generate a session name
    let name = name.unwrap_or_else(|| "Unknown".to_string());

    // A Trust & Safety suspension that has run out is lifted here, even if
    // the retention job has not got to it yet
    let mut account = account;
    if account.disabled
        && let Ok(mut user) = db.fetch_user(&account.id).await
        && user.flags.unwrap_or_default() & v0::UserFlags::SuspendedUntil as i32 != 0
        && user
            .suspended_until
            .is_some_and(|until| until <= Timestamp::now_utc())
    {
        user.unsuspend(db).await?;
        // a banned account stays closed: read what the lift left
        account.disabled = db.fetch_account(&account.id).await?.disabled;
    }

    // Their own deletion is waiting: the person who gave the password (and
    // passed MFA) may keep the account, which cancels the deletion and signs
    // in; until then the answer says when it will be deleted. Never for a
    // deletion staff asked for, or an account closed for another reason.
    if account.disabled
        && let Some(after) = own_deletion(db, &account).await
    {
        if !keep_account {
            return Ok(Json(v0::ResponseLogin::Disabled {
                user_id: account.id,
                restriction: Some(v0::AccountRestriction {
                    kind: "DeletionScheduled".to_string(),
                    until: Some(after.format().to_string()),
                    reason: None,
                    reference: None,
                    appealable: false,
                }),
            }));
        }
        account.deletion = None;
        account.disabled = false;
        account.save(db).await?;
        mail::account::deletion_cancelled(db, &account).await;
    }

    // Prevent disabled accounts from logging in
    if account.disabled {
        let restriction = restriction_of(db, &account.id).await;
        return Ok(Json(v0::ResponseLogin::Disabled {
            user_id: account.id,
            restriction,
        }));
    }

    // A device the account has no session for, while it has others: the
    // owner hears of it by email (never for the very first session)
    let new_device = match db.fetch_sessions(&account.id).await {
        Ok(sessions) => !sessions.is_empty() && !sessions.iter().any(|session| session.name == name),
        Err(_) => false,
    };

    // Create and return a new session
    let session = account.create_session(db, name.clone()).await?;
    if new_device {
        mail::account::new_sign_in(db, &account, name).await;
    }
    Ok(Json(v0::ResponseLogin::Success(session.into())))
}

/// When the account's own scheduled deletion happens, if that is the only
/// reason it is closed: the person asked for it (not staff), it was open
/// before, and it is not suspended, banned or marked as spam
/// Check a passkey sign-in and keep its new signature counter. Every
/// refusal is the same `InvalidCredentials`, whether the passkey is unknown,
/// the challenge was used or the signature is wrong.
async fn passkey_sign_in(db: &Database, assertion: v0::PasskeyAssertion) -> Result<Account> {
    let refused = || create_error!(InvalidCredentials);
    let rp = passkey::RelyingParty::current().await.ok_or_else(refused)?;
    let client_data = passkey::unb64(&assertion.client_data_json).ok_or_else(refused)?;
    let authenticator_data = passkey::unb64(&assertion.authenticator_data).ok_or_else(refused)?;
    let signature = passkey::unb64(&assertion.signature).ok_or_else(refused)?;
    // the challenge works once, whatever the answer
    let challenge = passkey::challenge_of(&client_data).ok_or_else(refused)?;
    if passkey::take_challenge(&challenge).await != Some(passkey::purpose_sign_in()) {
        return Err(refused());
    }
    let id = passkey::b64(&passkey::unb64(&assertion.id).ok_or_else(refused)?);
    let mut account = db.fetch_account_by_passkey(&id).await?.ok_or_else(refused)?;
    let stored = account
        .passkeys
        .iter_mut()
        .find(|stored| stored.id == id)
        .ok_or_else(refused)?;
    match passkey::verify_assertion(
        &rp,
        &challenge,
        &stored.public_key,
        stored.counter,
        &client_data,
        &authenticator_data,
        &signature,
    ) {
        Ok(counter) => {
            stored.counter = counter;
            stored.last_used_at = Some(Timestamp::now_utc());
        }
        Err(reason) => {
            log::info!("passkey sign-in refused for {}: {reason}", account.id);
            return Err(refused());
        }
    }
    // not `disabled` or `deletion`: a ban made while this ran must stay
    account.save_own_changes(db).await?;

    // as after a password: an unconfirmed e-mail cannot sign in
    if let EmailVerification::Pending { .. } = account.verification {
        return Err(create_error!(UnverifiedAccount));
    }
    Ok(account)
}

async fn own_deletion(db: &Database, account: &Account) -> Option<Timestamp> {
    let Some(DeletionInfo::Scheduled {
        after,
        requested_by: None,
        disabled_before: false,
    }) = &account.deletion
    else {
        return None;
    };
    let user = db.fetch_user(&account.id).await.ok()?;
    let held = v0::UserFlags::SuspendedUntil as i32
        | v0::UserFlags::Banned as i32
        | v0::UserFlags::Spam as i32;
    (user.flags.unwrap_or_default() & held == 0 && user.suspended_until.is_none())
        .then_some(*after)
}

/// Why a closed account is closed, for the person who just gave its
/// password: a ban or a suspension and the decision behind it (its reason,
/// reference and whether it can be appealed). Best effort: a closed account
/// with nothing on file says only that it is closed.
async fn restriction_of(db: &Database, user_id: &str) -> Option<v0::AccountRestriction> {
    let user = db.fetch_user(user_id).await.ok()?;
    let flags = user.flags.unwrap_or_default();
    let banned = flags & v0::UserFlags::Banned as i32 != 0;
    let suspended = flags & v0::UserFlags::SuspendedUntil as i32 != 0 || user.suspended_until.is_some();
    let kind = if banned {
        v0::SafetyActionKind::BanAccount
    } else if suspended {
        v0::SafetyActionKind::SuspendAccount
    } else {
        return Some(v0::AccountRestriction {
            kind: "Disabled".to_string(),
            until: None,
            reason: None,
            reference: None,
            appealable: false,
        });
    };
    let action = db
        .fetch_safety_actions_for_user(user_id)
        .await
        .unwrap_or_default()
        .into_iter()
        .filter(|a| a.kind == kind && a.revoked.is_none())
        .max_by_key(|a| a.created_at);
    Some(v0::AccountRestriction {
        kind: if banned { "Banned" } else { "Suspended" }.to_string(),
        until: if banned {
            None
        } else {
            user.suspended_until.map(|until| until.format().to_string())
        },
        reason: action.as_ref().map(|a| a.public_reason.clone()).filter(|r| !r.is_empty()),
        reference: action.as_ref().map(|a| v0::safety_reference(&a.id)),
        appealable: action.as_ref().is_some_and(|a| a.appealable),
    })
}

#[cfg(test)]
mod tests {
    use crate::{rocket, util::test::TestHarness};
    use iso8601_timestamp::Timestamp;
    use revolt_config::overwrite_config;
    use revolt_database::{
        events::client::EventV1,
        util::{
            email::normalise_email,
            login_limit::{clear_login_failures, LOGIN_IP_REFUSE_AFTER, LOGIN_STEP_UP_AFTER},
            mfa_limit::clear_mfa_failures,
        },
        Account, EmailVerification, Lockout, MFATicket, Totp,
    };
    use revolt_models::v0;
    use revolt_result::{Error, ErrorType};
    use crate::util::test::PubSubTestHelper;
    use rocket::http::{ContentType, Status};

    #[rocket::async_test]
    async fn success() {
        let harness = TestHarness::new().await;

        let account = Account::new(
            &harness.db,
            "example@validemail.com".into(),
            "password_insecure".into(),
            false,
        )
        .await
        .unwrap();

        let mut pubsub = PubSubTestHelper::new("global").await;

        let res = harness
            .client
            .post("/auth/session/login")
            .header(ContentType::JSON)
            .body(
                json!({
                    "email": "EXAMPLE@validemail.com",
                    "password": "password_insecure"
                })
                .to_string(),
            )
            .dispatch()
            .await;

        assert_eq!(res.status(), Status::Ok);
        assert!(res.into_json::<v0::Session>().await.is_some());

        let event = pubsub.wait_for_event(|event| match event {
            EventV1::CreateSession { session } => session.user_id == account.id,
            _ => false,
        }).await;
        if !matches!(event, EventV1::CreateSession { .. }) {
            panic!("Received incorrect event type. {:?}", event);
        }
    }

    #[rocket::async_test]
    async fn a_sign_in_over_the_limit_closes_the_oldest_with_its_event() {
        let harness = TestHarness::new().await;
        let (account, first, _) = harness.new_user().await;
        let mut pubsub = PubSubTestHelper::new(&format!("{}!", &account.id)).await;

        // the first session has the oldest last_seen
        let mut oldest = first.clone();
        oldest.last_seen = Timestamp::now_utc() + iso8601_timestamp::Duration::days(-2);
        oldest.subscription = Some(revolt_database::WebPushSubscription {
            endpoint: "https://fcm.googleapis.com/fcm/send/a".to_string(),
            p256dh: "key".to_string(),
            auth: "auth".to_string(),
        });
        harness.db.save_session(&oldest).await.unwrap();

        for number in 1..10 {
            account
                .create_session(&harness.db, format!("session{number}"))
                .await
                .unwrap();
        }

        let res = harness
            .client
            .post("/auth/session/login")
            .header(ContentType::JSON)
            .body(
                json!({
                    "email": account.email,
                    "password": "password_insecure",
                })
                .to_string(),
            )
            .dispatch()
            .await;
        assert_eq!(res.status(), Status::Ok);
        let new = res.into_json::<v0::Session>().await.unwrap();

        let closed = first.id.clone();
        pubsub
            .wait_for_event(move |event| {
                matches!(event, EventV1::DeleteSession { session_id, .. } if *session_id == closed)
            })
            .await;

        let left = harness.db.fetch_sessions(&account.id).await.unwrap();
        assert_eq!(left.len(), 10);
        assert!(left.iter().any(|session| session.id == new.id));
        // the push subscription lives on the session and goes with it
        assert!(harness.db.fetch_session(&first.id).await.is_err());
        assert!(harness.db.fetch_session_by_token(&first.token).await.is_err());
    }

    #[rocket::async_test]
    async fn success_totp_mfa() {
        let harness = TestHarness::new().await;
        let (mut account, _, _) = harness.new_user().await;

        let totp = Totp::Enabled {
            secret: "secret".to_string(),
        };

        account.mfa.totp_token = totp.clone();
        account.save(&harness.db).await.unwrap();

        let res = harness
            .client
            .post("/auth/session/login")
            .header(ContentType::JSON)
            .body(
                json!({
                    "email": &account.email,
                    "password": "password_insecure"
                })
                .to_string(),
            )
            .dispatch()
            .await;

        assert_eq!(res.status(), Status::Ok);
        let response = serde_json::from_str::<v0::ResponseLogin>(&res.into_string().await.unwrap())
            .expect("`ResponseLogin`");

        if let v0::ResponseLogin::MFA {
            ticket,
            allowed_methods,
        } = response
        {
            assert!(allowed_methods.contains(&v0::MFAMethod::Totp));

            let res = harness
                .client
                .post("/auth/session/login")
                .header(ContentType::JSON)
                .body(
                    json!({
                        "mfa_ticket": ticket,
                        "mfa_response": {
                            "totp_code": totp.generate_code().expect("totp code")
                        }
                    })
                    .to_string(),
                )
                .dispatch()
                .await;

            assert_eq!(res.status(), Status::Ok);
            assert!(serde_json::from_str::<v0::Session>(&res.into_string().await.unwrap()).is_ok());
        } else {
            panic!("expected `ResponseLogin::MFA`")
        }
    }

    #[rocket::async_test]
    async fn success_totp_stored_mfa() {
        let harness = TestHarness::new().await;
        let (mut account, _, _) = harness.new_user().await;

        let totp = Totp::Enabled {
            secret: "secret".to_string(),
        };

        account.mfa.totp_token = totp.clone();
        account.save(&harness.db).await.unwrap();

        let mut ticket = MFATicket::new(account.id.to_string(), true);
        ticket.set_issued_totp_code(Some("token from earlier")).await;
        ticket.save(&harness.db).await.unwrap();

        let res = harness
            .client
            .post("/auth/session/login")
            .header(ContentType::JSON)
            .body(
                json!({
                    "mfa_ticket": ticket.token,
                    "mfa_response": {
                        "totp_code": "token from earlier"
                    }
                })
                .to_string(),
            )
            .dispatch()
            .await;

        assert_eq!(res.status(), Status::Ok);
        assert!(serde_json::from_str::<v0::Session>(&res.into_string().await.unwrap()).is_ok());
    }

    #[rocket::async_test]
    async fn fail_totp_invalid_mfa() {
        let harness = TestHarness::new().await;
        let (mut account, _, _) = harness.new_user().await;

        let totp = Totp::Enabled {
            secret: "secret".to_string(),
        };

        account.mfa.totp_token = totp.clone();
        account.save(&harness.db).await.unwrap();

        let res = harness
            .client
            .post("/auth/session/login")
            .json(&json!({
                "email": account.email.clone(),
                "password": "password_insecure"
            }))
            .dispatch()
            .await;

        assert_eq!(res.status(), Status::Ok);
        let response = serde_json::from_str::<v0::ResponseLogin>(&res.into_string().await.unwrap())
            .expect("`ResponseLogin`");

        if let v0::ResponseLogin::MFA {
            ticket,
            allowed_methods,
        } = response
        {
            assert!(allowed_methods.contains(&v0::MFAMethod::Totp));

            let res = harness
                .client
                .post("/auth/session/login")
                .json(&json!({
                    "mfa_ticket": ticket,
                    "mfa_response": {
                        "totp_code": "some random data"
                    }
                }))
                .dispatch()
                .await;

            assert_eq!(res.status(), Status::Unauthorized);
            assert!(matches!(
                res.into_json::<Error>().await.unwrap().error_type,
                ErrorType::InvalidToken,
            ));
        } else {
            panic!("expected `ResponseLogin::MFA`")
        }
    }

    #[rocket::async_test]
    async fn fail_invalid_user() {
        let harness = TestHarness::new().await;

        let res = harness
            .client
            .post("/auth/session/login")
            .json(&json!({
                "email": "example@validemail.com",
                "password": "password_insecure"
            }))
            .dispatch()
            .await;

        assert_eq!(res.status(), Status::Unauthorized);
        assert!(matches!(
            res.into_json::<Error>().await.unwrap().error_type,
            ErrorType::InvalidCredentials,
        ));
    }

    #[rocket::async_test]
    async fn fail_disabled_account() {
        let harness = TestHarness::new().await;

        let mut account = Account::new(
            &harness.db,
            "example@validemail.com".into(),
            "password_insecure".into(),
            false,
        )
        .await
        .unwrap();

        account.disabled = true;
        account.save(&harness.db).await.unwrap();

        let res = harness
            .client
            .post("/auth/session/login")
            .header(ContentType::JSON)
            .body(
                json!({
                    "email": "example@validemail.com",
                    "password": "password_insecure"
                })
                .to_string(),
            )
            .dispatch()
            .await;

        assert_eq!(res.status(), Status::Ok);
        let response = serde_json::from_str::<v0::ResponseLogin>(&res.into_string().await.unwrap())
            .expect("`ResponseLogin`");

        assert!(matches!(response, v0::ResponseLogin::Disabled { .. }));
    }

    /// A banned person who gives the right password is told so in the app:
    /// a ban, its reason and reference, never a bare refusal
    #[rocket::async_test]
    async fn a_banned_account_is_told_why_at_sign_in() {
        let harness = TestHarness::new().await;
        let (mut account, _, user) = harness.new_user().await;
        account.disabled = true;
        account.save(&harness.db).await.unwrap();
        harness
            .db
            .update_user(
                &user.id,
                &revolt_database::PartialUser {
                    flags: Some(v0::UserFlags::Banned as i32),
                    ..Default::default()
                },
                vec![],
            )
            .await
            .unwrap();

        let res = harness
            .client
            .post("/auth/session/login")
            .header(ContentType::JSON)
            .body(json!({ "email": account.email, "password": "password_insecure" }).to_string())
            .dispatch()
            .await;
        assert_eq!(res.status(), Status::Ok);
        let response = serde_json::from_str::<v0::ResponseLogin>(&res.into_string().await.unwrap())
            .expect("`ResponseLogin`");
        let v0::ResponseLogin::Disabled { restriction, .. } = response else {
            panic!("not disabled: {response:?}");
        };
        let restriction = restriction.expect("the restriction");
        assert_eq!(restriction.kind, "Banned");
        assert!(restriction.until.is_none());
    }

    async fn sign_in(harness: &TestHarness, email: &str, keep: bool) -> v0::ResponseLogin {
        let res = harness
            .client
            .post("/auth/session/login")
            .header(ContentType::JSON)
            .body(
                json!({ "email": email, "password": "password_insecure", "keep_account": keep })
                    .to_string(),
            )
            .dispatch()
            .await;
        assert_eq!(res.status(), Status::Ok);
        serde_json::from_str::<v0::ResponseLogin>(&res.into_string().await.unwrap())
            .expect("`ResponseLogin`")
    }

    /// During the grace period of their own deletion, the person who gives
    /// the password is told when it happens, and "Keep my account" cancels
    /// it and signs in
    #[rocket::async_test]
    async fn keep_my_account_cancels_an_own_deletion() {
        let harness = TestHarness::new().await;
        let (mut account, _, _) = harness.new_user().await;
        account.schedule_deletion(&harness.db).await.unwrap();

        let v0::ResponseLogin::Disabled { restriction, .. } =
            sign_in(&harness, &account.email, false).await
        else {
            panic!("not disabled");
        };
        let restriction = restriction.expect("the restriction");
        assert_eq!(restriction.kind, "DeletionScheduled");
        assert!(restriction.until.is_some());
        // nothing changed by asking
        let stored = harness.db.fetch_account(&account.id).await.unwrap();
        assert!(stored.disabled && stored.deletion.is_some());

        assert!(matches!(
            sign_in(&harness, &account.email, true).await,
            v0::ResponseLogin::Success(_)
        ));
        let stored = harness.db.fetch_account(&account.id).await.unwrap();
        assert!(!stored.disabled);
        assert!(stored.deletion.is_none());
    }

    /// A deletion staff asked for, or an account that was closed already,
    /// is never cancelled by signing in
    #[rocket::async_test]
    async fn keep_my_account_is_not_for_staff_deletions_or_closed_accounts() {
        let harness = TestHarness::new().await;

        let (mut staff_asked, _, _) = harness.new_user().await;
        staff_asked
            .schedule_deletion_for(&harness.db, Some("01STAFF".to_string()))
            .await
            .unwrap();

        let (mut closed, _, _) = harness.new_user().await;
        closed.disabled = true;
        closed.save(&harness.db).await.unwrap();
        closed.schedule_deletion(&harness.db).await.unwrap();

        let (mut banned, _, user) = harness.new_user().await;
        banned.schedule_deletion(&harness.db).await.unwrap();
        harness
            .db
            .update_user(
                &user.id,
                &revolt_database::PartialUser {
                    flags: Some(v0::UserFlags::Banned as i32),
                    ..Default::default()
                },
                vec![],
            )
            .await
            .unwrap();

        for account in [staff_asked, closed, banned] {
            let v0::ResponseLogin::Disabled { restriction, .. } =
                sign_in(&harness, &account.email, true).await
            else {
                panic!("signed in");
            };
            assert_ne!(restriction.map(|r| r.kind).as_deref(), Some("DeletionScheduled"));
            let stored = harness.db.fetch_account(&account.id).await.unwrap();
            assert!(stored.disabled && stored.deletion.is_some());
        }
    }

    #[rocket::async_test]
    async fn fail_unverified_account() {
        let harness = TestHarness::new().await;

        let mut account = Account::new(
            &harness.db,
            "example@validemail.com".into(),
            "password_insecure".into(),
            false,
        )
        .await
        .unwrap();

        account.verification = EmailVerification::Pending {
            token: "".to_string(),
            expiry: Timestamp::now_utc(),
        };

        account.save(&harness.db).await.unwrap();

        let res = harness
            .client
            .post("/auth/session/login")
            .header(ContentType::JSON)
            .body(
                json!({
                    "email": "example@validemail.com",
                    "password": "password_insecure"
                })
                .to_string(),
            )
            .dispatch()
            .await;

        assert_eq!(res.status(), Status::Forbidden);
        assert!(matches!(
            res.into_json::<Error>().await.unwrap().error_type,
            ErrorType::UnverifiedAccount,
        ));
    }

    #[rocket::async_test]
    async fn login_tells_nothing_before_the_password_is_right() {
        let harness = TestHarness::new().await;

        // Wrong passwords are counted per address in Redis, which outlives a
        // test run: fixed addresses reached the limit after a few runs and
        // the test then saw the wait (403) instead of what it checks. A new
        // address every run keeps the count at one.
        let run = ulid::Ulid::new().to_string().to_lowercase();
        let nobody = format!("nobody_{run}@validemail.com");
        let probe = format!("probe_{run}@validemail.com");

        // unknown address
        let unknown = attempt(&harness, &nobody, "password1234").await;

        // known address, unverified, and a password from a breach list
        let mut account = Account::new(
            &harness.db,
            probe.clone(),
            "password_insecure".into(),
            false,
        )
        .await
        .unwrap();
        account.verification = EmailVerification::Pending {
            token: "token".into(),
            expiry: Timestamp::now_utc() + iso8601_timestamp::Duration::hours(1),
        };
        account.save(&harness.db).await.unwrap();
        let known = attempt(&harness, &probe, "password1234").await;

        assert_eq!(unknown.0, Status::Unauthorized);
        assert_eq!(known.0, unknown.0);
        assert!(matches!(unknown.1, Some(ErrorType::InvalidCredentials)));
        assert!(matches!(known.1, Some(ErrorType::InvalidCredentials)));
    }

    async fn attempt(harness: &TestHarness, email: &str, password: &str) -> (Status, Option<ErrorType>) {
        let res = harness
            .client
            .post("/auth/session/login")
            .header(ContentType::JSON)
            .body(json!({ "email": email, "password": password }).to_string())
            .dispatch()
            .await;
        let status = res.status();
        let error = res.into_json::<Error>().await.map(|e| e.error_type);
        (status, error)
    }

    fn unknown_address() -> String {
        format!("nobody_{}@validemail.com", TestHarness::rand_string().to_lowercase())
    }

    /// A header from someone on the open internet does not pick the address
    /// the wrong passwords are counted against
    #[rocket::async_test]
    async fn a_forged_forwarding_header_does_not_dodge_the_pause() {
        let harness = TestHarness::new().await;
        let (account, _, _) = harness.new_user().await;
        // a network of its own, so earlier runs leave nothing behind
        let peer: std::net::SocketAddr = format!("198.51.{}.23:40000", rand::random::<u8>()).parse().unwrap();
        let from = |header: String, password: &str| {
            harness
                .client
                .post("/auth/session/login")
                .remote(peer)
                .header(rocket::http::Header::new("X-Forwarded-For", header))
                .header(ContentType::JSON)
                .body(json!({ "email": account.email.clone(), "password": password }).to_string())
        };

        for number in 0..LOGIN_STEP_UP_AFTER {
            let res = from(format!("10.0.{number}.7"), "wrong_password").dispatch().await;
            assert_eq!(res.status(), Status::Unauthorized);
        }
        // the right password waits too, whatever the header says now
        let res = from("10.9.9.9".to_string(), "password_insecure").dispatch().await;
        assert_eq!(res.status(), Status::Forbidden);

        clear_login_failures(&normalise_email(account.email.clone())).await;
    }

    /// Ten wrong passwords pause the address for a minute, and an address
    /// without an account answers exactly like one with an account.
    #[rocket::async_test]
    async fn ten_wrong_passwords_pause_known_and_unknown_addresses_alike() {
        let harness = TestHarness::new().await;
        let (account, _, _) = harness.new_user().await;
        let unknown = unknown_address();

        for _ in 0..LOGIN_STEP_UP_AFTER {
            for email in [account.email.as_str(), unknown.as_str()] {
                let (status, error) = attempt(&harness, email, "wrong_password").await;
                assert_eq!(status, Status::Unauthorized);
                assert!(matches!(error, Some(ErrorType::InvalidCredentials)));
            }
        }

        // the right password waits too: nobody else can tell it was right
        let known = attempt(&harness, &account.email, "password_insecure").await;
        let other = attempt(&harness, &unknown, "password_insecure").await;
        assert_eq!(known.0, Status::Forbidden);
        assert!(matches!(known.1, Some(ErrorType::LockedOut)));
        assert_eq!(other.0, known.0);
        assert!(matches!(other.1, Some(ErrorType::LockedOut)));

        clear_login_failures(&normalise_email(account.email.clone())).await;
        clear_login_failures(&normalise_email(unknown)).await;
    }

    #[rocket::async_test]
    async fn a_right_password_forgets_the_wrong_ones() {
        let harness = TestHarness::new().await;
        let (account, _, _) = harness.new_user().await;

        for _ in 0..2 {
            for _ in 0..LOGIN_STEP_UP_AFTER - 1 {
                let (status, _) = attempt(&harness, &account.email, "wrong_password").await;
                assert_eq!(status, Status::Unauthorized);
            }
            let (status, _) = attempt(&harness, &account.email, "password_insecure").await;
            assert_eq!(status, Status::Ok);
        }
    }

    /// With a captcha set up, many wrong passwords never lock the owner out:
    /// the address asks for a captcha instead, for accounts and non-accounts
    /// alike, and a fresh address needs none.
    #[rocket::async_test]
    async fn with_a_captcha_many_wrong_passwords_ask_for_one() {
        overwrite_config(|config| {
            config.api.security.captcha.turnstile_secret =
                "1x0000000000000000000000000000000AA".to_string()
        })
        .await;
        let harness = TestHarness::new().await;
        let (account, _, _) = harness.new_user().await;
        let (fresh, _, _) = harness.new_user().await;
        let unknown = unknown_address();

        for _ in 0..LOGIN_STEP_UP_AFTER {
            for email in [account.email.as_str(), unknown.as_str()] {
                let (status, error) = attempt(&harness, email, "wrong_password").await;
                assert_eq!(status, Status::Unauthorized);
                assert!(matches!(error, Some(ErrorType::InvalidCredentials)));
            }
        }

        // from now on the captcha comes first, for wrong and right passwords
        for password in ["wrong_password", "password_insecure"] {
            for email in [account.email.as_str(), unknown.as_str()] {
                let (status, error) = attempt(&harness, email, password).await;
                assert_eq!(status, Status::BadRequest);
                assert!(matches!(error, Some(ErrorType::CaptchaFailed)));
            }
        }

        let (status, _) = attempt(&harness, &fresh.email, "password_insecure").await;
        assert_eq!(status, Status::Ok);

        clear_login_failures(&normalise_email(account.email.clone())).await;
        clear_login_failures(&normalise_email(unknown)).await;
    }

    /// A lock written by an earlier release (only accounts had one, so it
    /// told who has an account) no longer stops the right password
    #[rocket::async_test]
    async fn an_old_account_lock_is_ignored_and_cleared() {
        let harness = TestHarness::new().await;
        let (mut account, _, _) = harness.new_user().await;
        account.lockout = Some(Lockout {
            attempts: 5,
            expiry: Some(Timestamp::now_utc() + iso8601_timestamp::Duration::minutes(10)),
            last_attempt: None,
        });
        account.save(&harness.db).await.unwrap();

        let (status, _) = attempt(&harness, &account.email, "password_insecure").await;
        assert_eq!(status, Status::Ok);
        let after = harness.db.fetch_account(&account.id).await.unwrap();
        assert!(after.lockout.is_none());
    }

    async fn mfa_ticket(harness: &TestHarness, email: &str) -> String {
        let res = harness
            .client
            .post("/auth/session/login")
            .json(&json!({ "email": email, "password": "password_insecure" }))
            .dispatch()
            .await;
        assert_eq!(res.status(), Status::Ok);
        match serde_json::from_str::<v0::ResponseLogin>(&res.into_string().await.unwrap()).unwrap() {
            v0::ResponseLogin::MFA { ticket, .. } => ticket,
            _ => panic!("expected `ResponseLogin::MFA`"),
        }
    }

    async fn wrong_code(harness: &TestHarness, ticket: &str) -> (Status, Option<ErrorType>) {
        let res = harness
            .client
            .post("/auth/session/login")
            .json(&json!({ "mfa_ticket": ticket, "mfa_response": { "totp_code": "000000" } }))
            .dispatch()
            .await;
        let status = res.status();
        (status, res.into_json::<Error>().await.map(|e| e.error_type))
    }

    /// Wrong two-factor codes at sign-in count with those at
    /// PUT /auth/mfa/ticket: five in fifteen minutes pause the two-factor
    /// step of the account, whatever ticket asks
    #[rocket::async_test]
    async fn five_wrong_codes_at_sign_in_pause_two_factor() {
        let harness = TestHarness::new().await;
        let (mut account, _, _) = harness.new_user().await;
        account.mfa.totp_token = Totp::Enabled {
            secret: "secret".to_string(),
        };
        account.save(&harness.db).await.unwrap();

        // a ticket takes at most three tries, so two tickets
        for tries in [3, 2] {
            let ticket = mfa_ticket(&harness, &account.email).await;
            for _ in 0..tries {
                let (status, error) = wrong_code(&harness, &ticket).await;
                assert_eq!(status, Status::Unauthorized);
                assert!(matches!(error, Some(ErrorType::InvalidToken)));
            }
        }

        let ticket = mfa_ticket(&harness, &account.email).await;
        let (status, error) = wrong_code(&harness, &ticket).await;
        assert_eq!(status, Status::Forbidden);
        assert!(matches!(error, Some(ErrorType::LockedOut)));

        clear_mfa_failures(&account.id).await;
    }

    /// Requests that all read the ticket before any of them wrote it (as
    /// parallel requests do) still share the three tries of the ticket: the
    /// try is taken in the database before the code is looked at
    #[rocket::async_test]
    async fn parallel_requests_share_the_three_tries_of_a_ticket() {
        use revolt_database::AbstractMFATickets;
        const SECRET: &str = "JBSWY3DPEHPK3PXPJBSWY3DPEHPK3PXP";
        let harness = TestHarness::new().await;
        let (mut account, _, _) = harness.new_user().await;
        account.mfa.totp_token = Totp::Enabled {
            secret: SECRET.to_string(),
        };
        account.save(&harness.db).await.unwrap();
        let token = mfa_ticket(&harness, &account.email).await;

        // every request read the ticket with no tries used
        let mut stale = Vec::new();
        for _ in 0..12 {
            stale.push(harness.db.fetch_ticket_by_token(&token).await.unwrap());
        }
        let wrong = || v0::MFAResponse::Totp { totp_code: "000000".to_string() };
        let mut last = stale.pop().unwrap();
        for ticket in stale.iter_mut() {
            let mut account = harness.db.fetch_account(&account.id).await.unwrap();
            let result = account.consume_mfa_response(&harness.db, wrong(), Some(ticket)).await;
            assert!(result.is_err());
        }
        // the twelfth request has the right code, but the ticket is spent
        let code = account.mfa.totp_token.generate_code().unwrap();
        let mut account = harness.db.fetch_account(&account.id).await.unwrap();
        let result = account
            .consume_mfa_response(&harness.db, v0::MFAResponse::Totp { totp_code: code }, Some(&mut last))
            .await;
        assert!(result.is_err(), "a ticket takes three tries, however the requests overlap");

        clear_mfa_failures(&account.id).await;
    }

    async fn send_code(harness: &TestHarness, ticket: &str, code: &str) -> Status {
        harness
            .client
            .post("/auth/session/login")
            .json(&json!({ "mfa_ticket": ticket, "mfa_response": { "totp_code": code } }))
            .dispatch()
            .await
            .status()
    }

    /// Authenticator apps show a code as `123 456`, and a paste can bring a
    /// space or a line break: the digits are what counts
    #[rocket::async_test]
    async fn a_code_with_spaces_signs_in() {
        const SECRET: &str = "JBSWY3DPEHPK3PXPJBSWY3DPEHPK3PXP";
        let harness = TestHarness::new().await;
        let (mut account, _, _) = harness.new_user().await;
        account.mfa.totp_token = Totp::Enabled {
            secret: SECRET.to_string(),
        };
        account.save(&harness.db).await.unwrap();

        // both codes below belong to one time step: started in a step's last
        // seconds, the "step before" would become the code just used, which
        // the server rightly refuses as a replay (beta CI, 2026-11-25)
        let into_step = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs()
            % totp_lite::DEFAULT_STEP;
        if into_step + 12 >= totp_lite::DEFAULT_STEP {
            let wait = totp_lite::DEFAULT_STEP - into_step + 1;
            tokio::time::sleep(std::time::Duration::from_secs(wait)).await;
        }

        // the code of the moment, which the ticket already knows
        let code = account.mfa.totp_token.generate_code().unwrap();
        let ticket = mfa_ticket(&harness, &account.email).await;
        let spaced = format!(" {} {}\n", &code[..3], &code[3..]);
        assert_eq!(send_code(&harness, &ticket, &spaced).await, Status::Ok);

        // the code of the step before, checked against the secret
        let key = base32::decode(base32::Alphabet::RFC4648 { padding: false }, SECRET).unwrap();
        let before = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs()
            - totp_lite::DEFAULT_STEP;
        let earlier =
            totp_lite::totp_custom::<totp_lite::Sha1>(totp_lite::DEFAULT_STEP, 6, &key, before);
        let ticket = mfa_ticket(&harness, &account.email).await;
        let spaced = format!("{}\t{}", &earlier[..3], &earlier[3..]);
        assert_eq!(send_code(&harness, &ticket, &spaced).await, Status::Ok);

        clear_mfa_failures(&account.id).await;
    }

    /// Spaces don't open a way round the limits: a wrong code with spaces
    /// still counts, and a ticket still takes three tries
    #[rocket::async_test]
    async fn a_wrong_code_with_spaces_still_counts() {
        let harness = TestHarness::new().await;
        let (mut account, _, _) = harness.new_user().await;
        account.mfa.totp_token = Totp::Enabled {
            secret: "JBSWY3DPEHPK3PXPJBSWY3DPEHPK3PXP".to_string(),
        };
        account.save(&harness.db).await.unwrap();

        let ticket = mfa_ticket(&harness, &account.email).await;
        for _ in 0..3 {
            assert_eq!(send_code(&harness, &ticket, "000 000").await, Status::Unauthorized);
        }
        // the ticket is gone after three tries, even for the right code
        let code = account.mfa.totp_token.generate_code().unwrap();
        assert_eq!(send_code(&harness, &ticket, &code).await, Status::Unauthorized);

        clear_mfa_failures(&account.id).await;
    }

    /// Without a captcha the wait holds for the network the wrong passwords
    /// came from (IPv4 /24): someone guessing elsewhere does not lock the
    /// owner out at home
    #[rocket::async_test]
    async fn the_wait_holds_only_for_the_network_the_guesses_came_from() {
        let harness = TestHarness::new().await;
        let (account, _, _) = harness.new_user().await;
        let from = |ip: &str, password: &str| {
            let remote: std::net::SocketAddr = format!("{ip}:40000").parse().unwrap();
            harness
                .client
                .post("/auth/session/login")
                .remote(remote)
                .header(ContentType::JSON)
                .body(json!({ "email": account.email.clone(), "password": password }).to_string())
        };

        // wrong passwords are also counted per client address, in Redis,
        // which outlives a run: a /24 of its own each run
        let net = format!("10.{}.{}", rand::random::<u8>(), rand::random::<u8>());
        for _ in 0..LOGIN_STEP_UP_AFTER {
            assert_eq!(from(&format!("{net}.7"), "wrong_password").dispatch().await.status(), Status::Unauthorized);
        }
        // the same /24 waits, even with the right password
        let res = from(&format!("{net}.200"), "password_insecure").dispatch().await;
        assert_eq!(res.status(), Status::Forbidden);
        assert!(matches!(res.into_json::<Error>().await.map(|e| e.error_type), Some(ErrorType::LockedOut)));
        // another network signs in
        let other = format!("198.{}.{}.7", rand::random::<u8>() | 1, rand::random::<u8>());
        assert_eq!(from(&other, "password_insecure").dispatch().await.status(), Status::Ok);
    }

    /// Many e-mails tried from one client address: past the limit, no
    /// sign-in from it for a while (429 with the wait), whatever the e-mail
    #[rocket::async_test]
    async fn many_wrong_passwords_from_one_address_are_refused() {
        let harness = TestHarness::new().await;
        let (account, _, _) = harness.new_user().await;
        let ip = format!("10.{}.{}.9", rand::random::<u8>(), rand::random::<u8>());
        let from = |email: String, password: &str| {
            let remote: std::net::SocketAddr = format!("{ip}:40000").parse().unwrap();
            harness
                .client
                .post("/auth/session/login")
                .remote(remote)
                .header(ContentType::JSON)
                .body(json!({ "email": email, "password": password }).to_string())
        };

        for _ in 0..LOGIN_IP_REFUSE_AFTER {
            let status = from(unknown_address(), "wrong_password").dispatch().await.status();
            assert_eq!(status, Status::Unauthorized);
        }

        // even the right password of another account
        let res = from(account.email.clone(), "password_insecure").dispatch().await;
        assert_eq!(res.status(), Status::TooManyRequests);
        assert!(matches!(
            res.into_json::<Error>().await.map(|e| e.error_type),
            Some(ErrorType::RateLimited { retry_after, .. }) if retry_after > 0
        ));
    }

    /// The ticket from confirming an e-mail signs in once
    #[rocket::async_test]
    async fn an_authorised_ticket_signs_in_once() {
        let harness = TestHarness::new().await;
        let (account, _, _) = harness.new_user().await;
        let mut ticket = MFATicket::new(account.id.to_string(), false);
        ticket.authorised = true;
        ticket.save(&harness.db).await.unwrap();

        let sign_in = || {
            harness
                .client
                .post("/auth/session/login")
                .json(&json!({ "mfa_ticket": ticket.token.clone() }))
        };
        assert_eq!(sign_in().dispatch().await.status(), Status::Ok);
        assert_eq!(sign_in().dispatch().await.status(), Status::Unauthorized);
    }

    /// A sign-in ticket answered with a recovery code is used up: sending
    /// it again with another code signs nobody in, and that code is kept
    #[rocket::async_test]
    async fn a_ticket_answered_with_a_recovery_code_signs_in_once() {
        let harness = TestHarness::new().await;
        let (mut account, _, _) = harness.new_user().await;
        account.mfa.totp_token = Totp::Enabled {
            secret: "secret".to_string(),
        };
        let codes = account.mfa.generate_recovery_codes();
        account.save(&harness.db).await.unwrap();

        let ticket = mfa_ticket(&harness, &account.email).await;
        let send = |code: &str| {
            harness.client.post("/auth/session/login").json(&json!({
                "mfa_ticket": ticket.clone(),
                "mfa_response": { "recovery_code": code }
            }))
        };
        assert_eq!(send(codes[0].as_str()).dispatch().await.status(), Status::Ok);
        assert_eq!(send(codes[1].as_str()).dispatch().await.status(), Status::Unauthorized);
        assert_eq!(
            harness.db.fetch_account(&account.id).await.unwrap().mfa.recovery_codes.len(),
            codes.len() - 1
        );

        clear_mfa_failures(&account.id).await;
    }

    /// A time code works once for the account: also the one a ticket was
    /// made with, from a second ticket
    #[rocket::async_test]
    async fn a_ticket_code_works_once() {
        let harness = TestHarness::new().await;
        let (mut account, _, _) = harness.new_user().await;
        account.mfa.totp_token = Totp::Enabled {
            secret: "secret".to_string(),
        };
        account.save(&harness.db).await.unwrap();

        let code = format!("{}", rand::random::<u32>() % 1_000_000);
        let mut tickets = vec![];
        for _ in 0..2 {
            let mut ticket = MFATicket::new(account.id.to_string(), false);
            ticket.set_issued_totp_code(Some(&code)).await;
            ticket.save(&harness.db).await.unwrap();
            tickets.push(ticket.token);
        }

        assert_eq!(send_code(&harness, &tickets[0], &code).await, Status::Ok);
        assert_eq!(send_code(&harness, &tickets[1], &code).await, Status::Unauthorized);

        clear_mfa_failures(&account.id).await;
    }
}
