//! Undo an e-mail change from the old address
//! POST /account/revert_email/<id>/<token>
use revolt_database::Database;
use revolt_result::{create_error, Result};
use rocket::State;
use rocket_empty::EmptyResponse;

/// # This Wasn't Me
///
/// Undo a change of the account's e-mail address with the link sent to the
/// old address (good for 48 hours, once). The old address comes back, every
/// session ends, the password stops working, two-factor sign-in and passkeys
/// added since the change are removed (the account's earlier ones stay) and
/// a password reset goes to the old address.
#[openapi(tag = "Account")]
#[post("/revert_email/<id>/<token>")]
pub async fn revert_email(db: &State<Database>, id: String, token: String) -> Result<EmptyResponse> {
    // the same answer for an unknown account as for a wrong link
    let mut account = db
        .fetch_account(&id)
        .await
        .map_err(|_| create_error!(InvalidToken))?;
    account.revert_email(db, &token).await?;
    Ok(EmptyResponse)
}

#[cfg(test)]
mod tests {
    use crate::{rocket, util::test::TestHarness};
    use revolt_database::Totp;
    use revolt_result::{Error, ErrorType};
    use rocket::http::Status;

    async fn revert(harness: &TestHarness, id: &str, token: &str) -> Status {
        harness
            .client
            .post(format!("/auth/account/revert_email/{id}/{token}"))
            .dispatch()
            .await
            .status()
    }

    /// Someone changed the address: the old one takes the account back
    #[rocket::async_test]
    async fn the_old_address_takes_the_account_back() {
        let harness = TestHarness::new().await;
        let (mut account, session, _) = harness.new_user().await;
        let old = account.email.clone();

        // what verify_email does when a move is confirmed
        let token = account.offer_email_revert(&old).expect("a link");
        account.email = format!("{}@zrzur.cc", TestHarness::rand_string());
        account.email_normalised =
            revolt_database::util::email::normalise_email(account.email.clone());
        account.mfa.totp_token = Totp::Enabled {
            secret: "JBSWY3DPEHPK3PXP".to_string(),
        };
        account.save(&harness.db).await.unwrap();

        // the token is kept only as its hash
        let stored = harness.db.fetch_account(&account.id).await.unwrap();
        assert_ne!(stored.email_revert.as_ref().unwrap().token, token);

        assert_eq!(revert(&harness, &account.id, "wrong").await, Status::Unauthorized);
        assert_eq!(revert(&harness, &account.id, &token).await, Status::NoContent);

        let stored = harness.db.fetch_account(&account.id).await.unwrap();
        assert_eq!(stored.email, old);
        assert!(stored.email_revert.is_none());
        assert!(!stored.mfa.is_active());
        assert!(harness.db.fetch_session(&session.id).await.is_err());

        // the link works once
        assert_eq!(revert(&harness, &account.id, &token).await, Status::Unauthorized);
    }

    /// The old mailbox alone never takes an account past the owner's own
    /// two-factor sign-in or passkeys, and whoever changed the address (who
    /// knew the password) cannot sign in with it afterwards
    #[rocket::async_test]
    async fn the_owners_factors_stay_and_the_password_stops() {
        let harness = TestHarness::new().await;
        let (mut account, _, _) = harness.new_user().await;
        let old = account.email.clone();
        let passkey = |id: &str| revolt_database::Passkey {
            id: id.to_string(),
            public_key: "key".to_string(),
            counter: 0,
            name: id.to_string(),
            created_at: iso8601_timestamp::Timestamp::now_utc(),
            last_used_at: None,
        };
        // the owner's own setup, from before the change
        account.mfa.totp_token = Totp::Enabled {
            secret: "JBSWY3DPEHPK3PXP".to_string(),
        };
        account.passkeys.push(passkey("owners"));
        account.password = revolt_database::util::password::hash_password("owner-password-1".to_string())
            .await
            .unwrap();

        // the address changes; then a passkey is added
        let token = account.offer_email_revert(&old).expect("a link");
        account.email = format!("{}@zrzur.cc", TestHarness::rand_string());
        account.email_normalised =
            revolt_database::util::email::normalise_email(account.email.clone());
        account.passkeys.push(passkey("intruders"));
        account.save(&harness.db).await.unwrap();

        assert_eq!(revert(&harness, &account.id, &token).await, Status::NoContent);
        let stored = harness.db.fetch_account(&account.id).await.unwrap();
        assert_eq!(stored.email, old);
        assert!(stored.mfa.is_active(), "the owner's TOTP stays");
        let ids: Vec<&str> = stored.passkeys.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, vec!["owners"]);
        assert!(stored.verify_password("owner-password-1").await.is_err());
        assert!(stored.password_reset.is_some());
    }

    /// A second change while the first can still be undone keeps the first
    /// link: whoever changed the address cannot replace the owner's
    #[rocket::async_test]
    async fn a_second_change_keeps_the_first_link() {
        let harness = TestHarness::new().await;
        let (mut account, _, _) = harness.new_user().await;
        let first = account.offer_email_revert("owner@zrzur.cc").expect("a link");
        assert!(account.offer_email_revert("intruder@zrzur.cc").is_none());
        assert_eq!(account.email_revert.as_ref().unwrap().old_email, "owner@zrzur.cc");
        assert!(!first.is_empty());
    }

    /// An address another account uses by now is not taken from it
    #[rocket::async_test]
    async fn an_address_in_use_is_not_taken() {
        let harness = TestHarness::new().await;
        let (mut account, _, _) = harness.new_user().await;
        let (other, _, _) = harness.new_user().await;
        let token = account.offer_email_revert(&other.email).expect("a link");
        account.save(&harness.db).await.unwrap();

        let res = harness
            .client
            .post(format!("/auth/account/revert_email/{}/{token}", account.id))
            .dispatch()
            .await;
        assert!(matches!(
            res.into_json::<Error>().await.unwrap().error_type,
            ErrorType::InvalidOperation
        ));
    }
}
