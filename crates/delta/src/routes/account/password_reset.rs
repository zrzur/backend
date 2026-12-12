//! Confirm a password reset.
//! PATCH /account/reset_password
use rocket::serde::json::Json;
use rocket::State;
use rocket_empty::EmptyResponse;
use revolt_database::util::login_limit::clear_login_failures;
use revolt_database::util::mail;
use revolt_database::util::password::{hash_password, assert_safe};
use revolt_database::{AccountToken, Database};
use revolt_models::v0;
use revolt_result::{create_error, Result};

/// # Password Reset
///
/// Confirm password reset and change the password.
#[openapi(tag = "Account")]
#[patch("/reset_password", data = "<data>")]
pub async fn password_reset(
    db: &State<Database>,
    data: Json<v0::DataPasswordReset>,
) -> Result<EmptyResponse> {
    let data = data.into_inner();

    // Find the relevant account
    let mut account = db
        .fetch_account_with_password_reset(&data.token)
        .await?;

    // Verify password can be used
    assert_safe(&data.password)
        .await?;

    // one use, even for two requests at once
    let token_hash = revolt_database::hash_one_time_secret(&data.token);
    if !db
        .take_account_token(&account.id, AccountToken::PasswordReset, &token_hash)
        .await?
    {
        return Err(create_error!(InvalidToken));
    }

    // Update the account
    account.password = hash_password(data.password).await?;
    account.password_reset = None;
    account.lockout = None;

    // Commit to database
    account.save_own_changes(db).await?;

    // A reset means the old password may be known to someone else: every
    // session ends, whatever `remove_sessions` says
    account.delete_all_sessions(db, None).await?;

    // the owner proved they hold the mailbox: no wait after wrong passwords
    clear_login_failures(&account.email_normalised).await;

    mail::account::security_notice(db, &account, "password-changed").await;
    Ok(EmptyResponse)
}

#[cfg(test)]
mod tests {
    use iso8601_timestamp::{Timestamp, Duration};
    use revolt_database::{hash_one_time_secret, PasswordReset};
    use revolt_models::v0;
    use revolt_result::{ErrorType, Error};
    use crate::{rocket, util::test::TestHarness};
    use rocket::http::{ContentType, Status};

    /// Two requests with one link: only one can take it
    #[rocket::async_test]
    async fn a_link_is_taken_once() {
        let harness = TestHarness::new().await;
        let (mut account, _, _) = harness.new_user().await;
        account.password_reset = Some(PasswordReset {
            token: hash_one_time_secret("token"),
            expiry: Timestamp::now_utc() + Duration::seconds(100),
        });
        account.save(&harness.db).await.unwrap();

        let hash = hash_one_time_secret("token");
        let kind = revolt_database::AccountToken::PasswordReset;
        assert!(harness.db.take_account_token(&account.id, kind, &hash).await.unwrap());
        assert!(!harness.db.take_account_token(&account.id, kind, &hash).await.unwrap());

        // the request that lost the race is refused
        let res = harness.client
            .patch("/auth/account/reset_password")
            .header(ContentType::JSON)
            .body(json!({ "token": "token", "password": "valid password" }).to_string())
            .dispatch()
            .await;
        assert_eq!(res.status(), Status::Unauthorized);
    }

    #[rocket::async_test]
    async fn sessions_end_even_when_not_asked_for() {
        let harness = TestHarness::new().await;
        let (mut account, session, _) = harness.new_user().await;

        account.password_reset = Some(PasswordReset {
            token: hash_one_time_secret("token"),
            expiry: Timestamp::now_utc() + Duration::seconds(100),
        });
        account.save(&harness.db).await.unwrap();

        let res = harness.client
            .patch("/auth/account/reset_password")
            .header(ContentType::JSON)
            .body(
                json!({
                    "token": "token",
                    "password": "valid password",
                    "remove_sessions": false
                })
                .to_string(),
            )
            .dispatch()
            .await;

        assert_eq!(res.status(), Status::NoContent);
        assert!(harness.db.fetch_session(&session.id).await.is_err());
    }

    #[rocket::async_test]
    async fn success() {
        let harness = TestHarness::new().await;
        let (mut account, session, _) = harness.new_user().await;

        account.password_reset = Some(PasswordReset {
            token: hash_one_time_secret("token"),
            expiry: Timestamp::now_utc() + Duration::seconds(100),
        });

        account.save(&harness.db).await.unwrap();

        let res = harness.client
            .patch("/auth/account/reset_password")
            .header(ContentType::JSON)
            .body(
                json!({
                    "token": "token",
                    "password": "valid-password",
                    "remove_sessions": true
                })
                .to_string(),
            )
            .dispatch()
            .await;

        assert_eq!(res.status(), Status::NoContent);

        // Make sure it was used and can't be used again
        assert!(harness.db
            .fetch_account_with_password_reset("token")
            .await
            .is_err());

        let res = harness.client
            .post("/auth/session/login")
            .header(ContentType::JSON)
            .body(
                json!({
                    "email": account.email.clone(),
                    "password": "valid-password"
                })
                .to_string(),
            )
            .dispatch()
            .await;

        assert_eq!(res.status(), Status::Ok);
        assert!(res.into_json::<v0::Session>().await.is_some());

        // Ensure sessions were deleted
        assert!(matches!(
            harness
                .db
                .fetch_session(&session.id)
                .await
                .unwrap_err().error_type,
            ErrorType::UnknownUser
        ));
    }

    #[rocket::async_test]
    async fn fail_invalid_token() {
        let harness = TestHarness::new().await;

        let res = harness.client
            .patch("/auth/account/reset_password")
            .header(ContentType::JSON)
            .body(
                json!({
                    "token": "invalid",
                    "password": "valid password"
                })
                .to_string(),
            )
            .dispatch()
            .await;

        assert_eq!(res.status(), Status::Unauthorized);
        assert!(matches!(
            res.into_json::<Error>().await.unwrap().error_type,
            ErrorType::InvalidToken
        ));
    }

    /// Wrong passwords made the address wait; a reset ends the wait at once
    #[rocket::async_test]
    async fn a_reset_ends_the_wait_after_wrong_passwords() {
        let harness = TestHarness::new().await;
        let (mut account, _, _) = harness.new_user().await;
        let email = account.email.clone();
        let login = |password: &'static str| {
            harness
                .client
                .post("/auth/session/login")
                .header(ContentType::JSON)
                .body(json!({ "email": email.clone(), "password": password }).to_string())
        };
        for _ in 0..revolt_database::util::login_limit::LOGIN_STEP_UP_AFTER {
            assert_eq!(login("wrong_password").dispatch().await.status(), Status::Unauthorized);
        }
        assert_eq!(login("password_insecure").dispatch().await.status(), Status::Forbidden);

        let token = format!("reset-{}", TestHarness::rand_string());
        account.password_reset = Some(PasswordReset {
            token: hash_one_time_secret(&token),
            expiry: Timestamp::now_utc() + Duration::seconds(100),
        });
        account.save(&harness.db).await.unwrap();
        let res = harness.client
            .patch("/auth/account/reset_password")
            .header(ContentType::JSON)
            .body(json!({ "token": token, "password": "a new valid password", "remove_sessions": false }).to_string())
            .dispatch()
            .await;
        assert_eq!(res.status(), Status::NoContent);

        assert_eq!(login("a new valid password").dispatch().await.status(), Status::Ok);
    }
}
