//! Verify an account
//! POST /verify/<code>
use rocket::{serde::json::Json, State};
use revolt_database::{AccountToken, Database, EmailVerification, MFATicket, util::{email::normalise_email, mail, password::{assert_safe, hash_password}}};
use revolt_result::{create_error, Result};
use revolt_models::v0;

/// # Verification Link Information
///
/// Whether confirming with this link needs a password to be chosen (an
/// account made from an invite link has none yet). Uses nothing up.
#[openapi(tag = "Account")]
#[get("/verify/<code>")]
pub async fn verify_email_info(
    db: &State<Database>,
    code: String,
) -> Result<Json<v0::VerifyEmailInfo>> {
    let account = db.fetch_account_with_email_verification(&code).await?;
    Ok(Json(v0::VerifyEmailInfo {
        needs_password: account
            .provisional
            .as_ref()
            .is_some_and(|provisional| provisional.password_unset),
    }))
}

/// # Verify Email
///
/// Verify an email address. An account made from an invite link sends the
/// password it wants with it.
#[openapi(tag = "Account")]
#[post("/verify/<code>", data = "<data>")]
pub async fn verify_email(
    db: &State<Database>,
    code: String,
    data: Option<Json<v0::DataVerifyEmail>>,
) -> Result<Json<v0::ResponseVerify>> {
    // Find the account
    let mut account = db
        .fetch_account_with_email_verification(&code)
        .await?;

    // one use, even for two requests at once (each could mint a sign-in
    // ticket); a new account that must still choose its password keeps the
    // link until it does (taken below, once the password is accepted)
    let token_hash = revolt_database::hash_one_time_secret(&code);
    let password_pending = account
        .provisional
        .as_ref()
        .is_some_and(|provisional| provisional.password_unset);
    if !password_pending
        && !db
            .take_account_token(&account.id, AccountToken::Verification, &token_hash)
            .await?
    {
        return Err(create_error!(InvalidToken));
    }

    // Whoever made a provisional account from an invite link already holds
    // a session for it, without having proven they own this e-mail address
    let was_provisional = account.provisional.is_some();

    // An account made from an invite link chooses its password here; the
    // link stays good until it does
    if account
        .provisional
        .as_ref()
        .is_some_and(|provisional| provisional.password_unset)
    {
        let Some(password) = data.and_then(|data| data.into_inner().password) else {
            return Err(create_error!(IncorrectData {
                with: "password".to_string()
            }));
        };
        assert_safe(&password).await?;
        if !db
            .take_account_token(&account.id, AccountToken::Verification, &token_hash)
            .await?
        {
            return Err(create_error!(InvalidToken));
        }
        account.password = hash_password(password).await?;
    }
    account.provisional = None;

    // Update account email
    let mut old_email = None;
    let mut revert_token = None;
    let response = if let EmailVerification::Moving { new_email, .. } = &account.verification {
        old_email = Some(account.email.clone());
        account.email = new_email.clone();
        account.email_normalised = normalise_email(new_email.clone());
        v0::ResponseVerify::NoTicket
    } else {
        let mut ticket = MFATicket::new(account.id.to_string(), false);
        ticket.authorised = true;
        ticket.save(db).await?;
        v0::ResponseVerify::WithTicket { ticket: ticket.into() }
    };

    // Mark as verified
    account.verification = EmailVerification::Verified;

    // the old address can undo the change for a while ("This wasn't me")
    if let Some(old_email) = &old_email {
        revert_token = account.offer_email_revert(old_email);
    }

    // The real owner of the e-mail address takes the account over: end
    // every session made before it was confirmed
    if was_provisional {
        account.delete_all_sessions(db, None).await?;
    }

    // Save to database (not `disabled` or `deletion`: a ban or deletion
    // started while this ran must not be undone)
    account.save_own_changes(db).await?;

    // the old address hears that it no longer is the account's; a new
    // account is welcomed
    match old_email {
        Some(old_email) => {
            mail::account::email_changed(db, &account, old_email, revert_token).await
        }
        None => mail::account::welcome(db, &account).await,
    }
    Ok(Json(response))
}

#[cfg(test)]
mod tests {
    use iso8601_timestamp::{Timestamp, Duration};
    use revolt_database::{hash_one_time_secret, EmailVerification, ProvisionalAccount};
    use crate::{rocket, util::test::TestHarness};
    use rocket::http::{ContentType, Status};
    use revolt_models::v0;
    use revolt_result::{Error, ErrorType};
    
    #[rocket::async_test]
    async fn success() {
        let harness = TestHarness::new().await;
        let (mut account, _, _) = harness.new_user().await;

        account.verification = EmailVerification::Pending {
            token: hash_one_time_secret("token"),
            expiry: Timestamp::now_utc() + Duration::seconds(100),
        };

        account.save(&harness.db).await.unwrap();

        let res = harness.client.post("/auth/account/verify/token").dispatch().await;

        assert_eq!(res.status(), Status::Ok);

        // Make sure it was used and can't be used again
        assert!(harness.db
            .fetch_account_with_email_verification("token")
            .await
            .is_err());

        // Check that we can login using the received MFA ticket
        let response = res.into_json::<v0::ResponseVerify>().await
            .expect("`ResponseVerify`");

        if let v0::ResponseVerify::WithTicket { ticket } = response {
            let res = harness.client
                .post("/auth/session/login")
                .header(ContentType::JSON)
                .body(json!({ "mfa_ticket": ticket.token.clone() }).to_string())
                .dispatch()
                .await;

            assert_eq!(res.status(), Status::Ok);
            assert!(res.into_json::<v0::Session>().await.is_some());

            // The ticket signs in once
            let res = harness.client
                .post("/auth/session/login")
                .header(ContentType::JSON)
                .body(json!({ "mfa_ticket": ticket.token }).to_string())
                .dispatch()
                .await;
            assert_eq!(res.status(), Status::Unauthorized);
        } else {
            panic!("Expected `ResponseVerify::WithTicket`");
        }
    }

    #[rocket::async_test]
    async fn provisional_account_sessions_end() {
        let harness = TestHarness::new().await;
        let (mut account, session, _) = harness.new_user().await;

        account.verification = EmailVerification::Pending {
            token: hash_one_time_secret("token"),
            expiry: Timestamp::now_utc() + Duration::seconds(100),
        };
        account.provisional = Some(ProvisionalAccount {
            since: Timestamp::now_utc(),
            password_unset: true,
        });

        account.save(&harness.db).await.unwrap();

        let res = harness.client
            .post("/auth/account/verify/token")
            .header(ContentType::JSON)
            .body(json!({ "password": "valid password" }).to_string())
            .dispatch()
            .await;

        assert_eq!(res.status(), Status::Ok);

        // The session made before the e-mail was confirmed is gone
        assert!(harness.db.fetch_session(&session.id).await.is_err());
    }

    #[rocket::async_test]
    async fn fail_invalid_token() {
        let harness = TestHarness::new().await;

        let res = harness.client.post("/auth/account/verify/token").dispatch().await;

        assert_eq!(res.status(), Status::Unauthorized);
        assert!(matches!(
            res.into_json::<Error>().await.unwrap().error_type,
            ErrorType::InvalidToken,
        ));
    }
}
