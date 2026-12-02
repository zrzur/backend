//! Fetch recovery codes for an account.
//! POST /mfa/recovery
use rocket::serde::json::Json;
use revolt_database::Account;
use revolt_result::{create_error, Result};

/// # Fetch Recovery Codes
///
/// Recovery codes are stored only as hashes, so they can't be shown again:
/// this always fails with `FeatureDisabled` (`feature`:
/// `fetch_recovery_codes`). Generate new codes with `PATCH /auth/mfa/recovery`
/// instead; they are shown once, in its response.
#[openapi(tag = "MFA")]
#[post("/recovery")]
pub async fn fetch_recovery(_account: Account) -> Result<Json<Vec<String>>> {
    Err(create_error!(FeatureDisabled {
        feature: "fetch_recovery_codes".to_string()
    }))
}

#[cfg(test)]
mod tests {
    use crate::{rocket, util::test::TestHarness};
    use revolt_database::MFATicket;
    use revolt_result::{Error, ErrorType};
    use rocket::http::{ContentType, Header, Status};

    #[rocket::async_test]
    async fn codes_are_never_shown_again() {
        let harness = TestHarness::new().await;
        let (mut account, session, _) = harness.new_user().await;
        account.mfa.generate_recovery_codes();
        account.save(&harness.db).await.unwrap();

        let ticket = MFATicket::new(account.id, true);
        ticket.save(&harness.db).await.unwrap();

        let res = harness.client
            .post("/auth/mfa/recovery")
            .header(Header::new("X-Session-Token", session.token))
            .header(Header::new("X-MFA-Ticket", ticket.token))
            .header(ContentType::JSON)
            .dispatch()
            .await;

        assert_eq!(res.status(), Status::BadRequest);
        assert!(matches!(
            res.into_json::<Error>().await.unwrap().error_type,
            ErrorType::FeatureDisabled { feature } if feature == "fetch_recovery_codes"
        ));
    }
}
