//! Re-generate recovery codes for an account.
//! PATCH /mfa/recovery
use revolt_database::{Account, ValidatedTicket, Database};
use revolt_database::util::mail;
use revolt_result::Result;
use rocket::serde::json::Json;
use rocket::State;

/// # Generate Recovery Codes
///
/// Re-generate recovery codes for an account. The response is the only time
/// the codes are shown: only their hashes are kept.
#[openapi(tag = "MFA")]
#[patch("/recovery")]
pub async fn generate_recovery(
    db: &State<Database>,
    mut account: Account,
    _ticket: ValidatedTicket,
) -> Result<Json<Vec<String>>> {
    // Generate new codes
    let codes = account.mfa.generate_recovery_codes();

    // Save account model
    account.save_own_changes(db).await?;

    mail::account::security_notice(db, &account, "recovery-codes").await;

    // Return them to the user
    Ok(Json(codes))
}

#[cfg(test)]
mod tests {
    use crate::{rocket, util::test::TestHarness};
    use revolt_database::{util::mfa_limit::clear_mfa_failures, MFATicket, Totp, HASHED_SECRET_PREFIX};
    use revolt_result::{Error, ErrorType};
    use rocket::http::{ContentType, Header, Status};

    #[rocket::async_test]
    async fn success() {
        let harness = TestHarness::new().await;
        let (mut account, session, _) = harness.new_user().await;
        account.mfa.totp_token = Totp::Enabled {
            secret: "secret".to_string(),
        };
        account.save(&harness.db).await.unwrap();

        let ticket = MFATicket::new(account.id.to_string(), true);
        ticket.save(&harness.db).await.unwrap();

        let res = harness.client
            .patch("/auth/mfa/recovery")
            .header(Header::new("X-Session-Token", session.token.clone()))
            .header(Header::new("X-MFA-Ticket", ticket.token))
            .header(ContentType::JSON)
            .dispatch()
            .await;

        assert_eq!(res.status(), Status::Ok);
        let codes = res.into_json::<Vec<String>>().await.unwrap();
        assert_eq!(codes.len(), 10);

        // only hashes are stored
        let stored = harness.db.fetch_account(&account.id).await.unwrap().mfa.recovery_codes;
        assert_eq!(stored.len(), 10);
        for hash in &stored {
            assert!(hash.starts_with(HASHED_SECRET_PREFIX), "{hash}");
            assert!(!codes.iter().any(|code| hash.contains(code.as_str())));
        }

        // a code works once
        let use_code = |code: String| {
            harness.client
                .put("/auth/mfa/ticket")
                .header(Header::new("X-Session-Token", session.token.clone()))
                .header(ContentType::JSON)
                .body(json!({ "recovery_code": code }).to_string())
        };
        assert_eq!(use_code(codes[0].clone()).dispatch().await.status(), Status::Ok);
        let res = use_code(codes[0].clone()).dispatch().await;
        assert_eq!(res.status(), Status::Unauthorized);
        assert!(matches!(
            res.into_json::<Error>().await.unwrap().error_type,
            ErrorType::InvalidToken
        ));
        assert_eq!(
            harness.db.fetch_account(&account.id).await.unwrap().mfa.recovery_codes.len(),
            9
        );

        clear_mfa_failures(&account.id).await;
    }

    /// Two requests at once with the same code: one is let through
    #[rocket::async_test]
    async fn a_code_used_twice_at_once_works_once() {
        let harness = TestHarness::new().await;
        let (mut account, session, _) = harness.new_user().await;
        account.mfa.totp_token = Totp::Enabled {
            secret: "secret".to_string(),
        };
        let codes = account.mfa.generate_recovery_codes();
        account.save(&harness.db).await.unwrap();

        let use_code = || {
            harness.client
                .put("/auth/mfa/ticket")
                .header(Header::new("X-Session-Token", session.token.clone()))
                .header(ContentType::JSON)
                .body(json!({ "recovery_code": codes[0].clone() }).to_string())
                .dispatch()
        };
        let (first, second) = futures::join!(use_code(), use_code());
        let passed = [first.status(), second.status()]
            .into_iter()
            .filter(|status| *status == Status::Ok)
            .count();
        assert_eq!(passed, 1);
        assert_eq!(
            harness.db.fetch_account(&account.id).await.unwrap().mfa.recovery_codes.len(),
            codes.len() - 1
        );

        clear_mfa_failures(&account.id).await;
    }
}
