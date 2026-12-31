//! Change account password.
//! PATCH /account/change/password
use revolt_database::{
    util::{
        mail,
        password::{assert_safe, hash_password},
    },
    Account, Database, Session, ValidatedTicket,
};
use revolt_models::v0;
use revolt_result::{create_error, Result};
use rocket::serde::json::Json;
use rocket::State;
use rocket_empty::EmptyResponse;

/// # Change Password
///
/// Change the current account password.
#[openapi(tag = "Account")]
#[patch("/change/password", data = "<data>")]
pub async fn change_password(
    db: &State<Database>,
    validated_ticket: Option<ValidatedTicket>,
    mut account: Account,
    session: Session,
    data: Json<v0::DataChangePassword>,
) -> Result<EmptyResponse> {
    let data = data.into_inner();

    if account.mfa.is_active() && validated_ticket.is_none() {
        return Err(create_error!(InvalidCredentials));
    }

    // Verify password can be used
    assert_safe(&data.password).await?;

    // Ensure given password is correct
    account.confirm_password(&data.current_password).await?;

    // Hash and replace password
    account.password = hash_password(data.password).await?;
    // a reset link sent before this change no longer sets a password
    account.password_reset = None;

    // Commit to database
    account.save_own_changes(db).await?;

    // Whoever got in with the old password is out; this device stays signed in
    account.delete_all_sessions(db, Some(session.id)).await?;

    mail::account::security_notice(db, &account, "password-changed").await;
    Ok(EmptyResponse)
}

#[cfg(test)]
mod tests {
    use crate::{rocket, util::test::TestHarness};
    use revolt_database::{MFATicket, Totp};
    use rocket::http::{ContentType, Header, Status};

    #[rocket::async_test]
    async fn other_sessions_end_and_this_one_stays() {
        let harness = TestHarness::new().await;
        let (account, session, _) = harness.new_user().await;
        let stolen = account
            .create_session(&harness.db, "elsewhere".to_string())
            .await
            .unwrap();

        let res = harness
            .client
            .patch("/auth/account/change/password")
            .header(ContentType::JSON)
            .header(Header::new("X-Session-Token", session.token.clone()))
            .body(
                json!({
                    "password": "new password",
                    "current_password": "password_insecure"
                })
                .to_string(),
            )
            .dispatch()
            .await;

        assert_eq!(res.status(), Status::NoContent);
        assert!(harness.db.fetch_session(&session.id).await.is_ok());
        assert!(harness.db.fetch_session(&stolen.id).await.is_err());
    }

    /// Somebody at a signed-in device cannot try passwords without end, here
    /// or at any other route that asks for it again
    #[rocket::async_test]
    async fn wrong_passwords_are_counted_for_the_account() {
        let harness = TestHarness::new().await;
        let (account, session, _) = harness.new_user().await;
        let ask = async |method, path: &'static str, body: serde_json::Value| {
            harness
                .client
                .req(method, path)
                .header(ContentType::JSON)
                .header(Header::new("X-Session-Token", session.token.clone()))
                .body(body.to_string())
                .dispatch()
                .await
                .status()
        };
        let password = "/auth/account/change/password";
        let new = "a new password";
        use rocket::http::Method::Patch;
        for _ in 0..2 {
            ask(Patch, password, json!({ "password": new, "current_password": "wrong one" })).await;
        }
        // a right one starts the count again
        let right = json!({ "username": "someoneelse", "password": "password_insecure" });
        assert_eq!(ask(Patch, "/users/@me/username", right).await, Status::Ok);
        for _ in 0..3 {
            let status = ask(Patch, password, json!({ "password": new, "current_password": "wrong one" })).await;
            assert_eq!(status, Status::Unauthorized);
        }
        let email = json!({ "email": "other@example.com", "current_password": "wrong one" });
        assert_eq!(ask(Patch, "/auth/account/change/email", email).await, Status::Unauthorized);
        let name = json!({ "username": "another", "password": "wrong one" });
        assert_eq!(ask(Patch, "/users/@me/username", name.clone()).await, Status::Unauthorized);
        // the sixth, even a right one, waits
        assert_eq!(ask(Patch, "/users/@me/username", name).await, Status::Forbidden);
        let right = json!({ "password": new, "current_password": "password_insecure" });
        assert_eq!(ask(Patch, password, right).await, Status::Forbidden);
        // signing in is counted on its own
        assert!(account.verify_password("password_insecure").await.is_ok());
        assert!(!revolt_database::util::mfa_limit::mfa_is_paused(&account.id).await);
    }

    #[rocket::async_test]
    async fn success() {
        let harness = TestHarness::new().await;
        let (_, session, _) = harness.new_user().await;

        let res = harness
            .client
            .patch("/auth/account/change/password")
            .header(ContentType::JSON)
            .header(Header::new("X-Session-Token", session.token.clone()))
            .body(
                json!({
                    "password": "new password",
                    "current_password": "password_insecure"
                })
                .to_string(),
            )
            .dispatch()
            .await;

        assert_eq!(res.status(), Status::NoContent);

        let res = harness
            .client
            .patch("/auth/account/change/password")
            .header(ContentType::JSON)
            .header(Header::new("X-Session-Token", session.token))
            .body(
                json!({
                    "password": "sussy password",
                    "current_password": "new password"
                })
                .to_string(),
            )
            .dispatch()
            .await;

        assert_eq!(res.status(), Status::NoContent);
    }

    #[rocket::async_test]
    async fn success_mfa() {
        let harness = TestHarness::new().await;
        let (mut account, session, _) = harness.new_user().await;

        let totp = Totp::Enabled {
            secret: "secret".to_string(),
        };

        account.mfa.totp_token = totp.clone();
        account.save(&harness.db).await.unwrap();

        let ticket = MFATicket::new(account.id.to_string(), true);
        ticket.save(&harness.db).await.unwrap();

        let res = harness
            .client
            .patch("/auth/account/change/password")
            .header(ContentType::JSON)
            .header(Header::new("X-Session-Token", session.token.clone()))
            .header(Header::new("X-MFA-Ticket", ticket.token))
            .body(
                json!({
                    "password": "new password",
                    "current_password": "password_insecure"
                })
                .to_string(),
            )
            .dispatch()
            .await;

        assert_eq!(res.status(), Status::NoContent);
    }

    #[rocket::async_test]
    async fn fail_mfa_no_ticket() {
        let harness = TestHarness::new().await;
        let (mut account, session, _) = harness.new_user().await;

        let totp = Totp::Enabled {
            secret: "secret".to_string(),
        };

        account.mfa.totp_token = totp.clone();
        account.save(&harness.db).await.unwrap();

        let res = harness
            .client
            .patch("/auth/account/change/password")
            .header(ContentType::JSON)
            .header(Header::new("X-Session-Token", session.token.clone()))
            .body(
                json!({
                    "password": "new password",
                    "current_password": "password_insecure"
                })
                .to_string(),
            )
            .dispatch()
            .await;

        assert_eq!(res.status(), Status::Unauthorized);
    }

    #[rocket::async_test]
    async fn fail_mfa_invalid_password() {
        let harness = TestHarness::new().await;
        let (mut account, session, _) = harness.new_user().await;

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
            .patch("/auth/account/change/password")
            .header(ContentType::JSON)
            .header(Header::new("X-Session-Token", session.token.clone()))
            .header(Header::new("X-MFA-Ticket", ticket.token))
            .body(
                json!({
                    "password": "new password",
                    "current_password": "incorrect password"
                })
                .to_string(),
            )
            .dispatch()
            .await;

        assert_eq!(res.status(), Status::Unauthorized);
    }
}
