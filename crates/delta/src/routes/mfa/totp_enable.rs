//! Generate a new secret for TOTP.
//! POST /mfa/totp
use revolt_database::{Account, Database, Session};
use revolt_models::v0;
use revolt_database::util::mail;
use revolt_result::Result;
use rocket::serde::json::Json;
use rocket::State;
use rocket_empty::EmptyResponse;

/// # Enable TOTP 2FA
///
/// Generate a new secret for TOTP.
#[openapi(tag = "MFA")]
#[put("/totp", data = "<data>")]
pub async fn totp_enable(
    db: &State<Database>,
    mut account: Account,
    session: Session,
    data: Json<v0::MFAResponse>,
) -> Result<EmptyResponse> {
    // Enable TOTP 2FA
    account.mfa.enable_totp(data.into_inner())?;

    // Save model to database
    account.save_own_changes(db).await?;

    // a new second step locks out whoever else was signed in: every other
    // session ends (review 2026-12-06, lower 9)
    account.delete_all_sessions(db, Some(session.id)).await?;

    mail::account::security_notice(db, &account, "mfa-on").await;
    Ok(EmptyResponse)
}

#[cfg(test)]
mod tests {
    use crate::{rocket, util::test::TestHarness};
    use revolt_database::{MFATicket, Totp};
    use rocket::http::{ContentType, Header, Status};
    use revolt_models::v0;

    /// 0024: the stored account holds no address, TOTP secret or plain
    /// password hash; sign-in by address and the TOTP step still work, and
    /// a hash from before the pepper is replaced at sign-in
    #[rocket::async_test]
    async fn the_stored_account_is_sealed() {
        use revolt_database::{
            mongodb::bson::{doc, Document},
            util::password::PEPPER_PREFIX,
            Database,
        };
        let harness = TestHarness::new().await;
        let (mut account, session, _) = harness.new_user().await;

        // a hash from before the pepper
        account.password = argon2::hash_encoded(b"password_insecure", b"saltsaltsaltsalt", &argon2::Config::default()).unwrap();
        harness.db.save_account(&account).await.unwrap();

        let ticket = MFATicket::new(account.id.to_string(), true);
        ticket.save(&harness.db).await.unwrap();
        let res = harness.client
            .post("/auth/mfa/totp")
            .header(Header::new("X-Session-Token", session.token.clone()))
            .header(Header::new("X-MFA-Ticket", ticket.token))
            .dispatch()
            .await;
        let secret = res.into_json::<v0::ResponseTotpSecret>().await.unwrap().secret;
        let code = Totp::Enabled { secret: secret.clone() }.generate_code().unwrap();
        let res = harness.client
            .put("/auth/mfa/totp")
            .header(Header::new("X-Session-Token", session.token))
            .header(ContentType::JSON)
            .body(json!({ "totp_code": code }).to_string())
            .dispatch()
            .await;
        assert_eq!(res.status(), Status::NoContent);

        // sign in by address (the keyed index) up to the TOTP step
        let res = harness.client
            .post("/auth/session/login")
            .header(ContentType::JSON)
            .body(json!({ "email": account.email.to_uppercase(), "password": "password_insecure" }).to_string())
            .dispatch()
            .await;
        assert_eq!(res.status(), Status::Ok);
        assert!(matches!(res.into_json::<v0::ResponseLogin>().await.unwrap(), v0::ResponseLogin::MFA { .. }));

        // what the server reads back is the real secret and address
        let read = harness.db.fetch_account(&account.id).await.unwrap();
        assert_eq!(read.email, account.email);
        assert_eq!(read.mfa.totp_token, Totp::Enabled { secret: secret.clone() });
        assert!(read.password.starts_with(PEPPER_PREFIX), "upgraded at sign-in");

        if let Database::MongoDb(mongo) = &harness.db {
            let raw = mongo
                .db()
                .collection::<Document>("accounts")
                .find_one(doc! { "_id": &account.id })
                .await
                .unwrap()
                .unwrap();
            let text = format!("{raw:?}").to_lowercase();
            let local = account.email.split('@').next().unwrap().to_lowercase();
            for plain in [local.as_str(), secret.to_lowercase().as_str(), "zrzur.cc"] {
                assert!(!text.contains(plain), "{plain} is stored in the clear");
            }
            assert!(raw.get_str("email_index").is_ok());
            assert!(raw.get_str("password").unwrap().starts_with(PEPPER_PREFIX));
        }
    }

    #[rocket::async_test]
    async fn success() {
        let harness = TestHarness::new().await;
        let (account, session, _) = harness.new_user().await;
        let other = account.create_session(&harness.db, "Other device".into()).await.unwrap();

        let ticket = MFATicket::new(account.id.to_string(), true);
        ticket.save(&harness.db).await.unwrap();

        let res = harness.client
            .post("/auth/mfa/totp")
            .header(Header::new("X-Session-Token", session.token.clone()))
            .header(Header::new("X-MFA-Ticket", ticket.token))
            .dispatch()
            .await;

        assert_eq!(res.status(), Status::Ok);

        let secret = res.into_json::<v0::ResponseTotpSecret>().await.unwrap().secret;

        let code = Totp::Enabled { secret }.generate_code().unwrap();

        let res = harness.client
            .put("/auth/mfa/totp")
            .header(Header::new("X-Session-Token", session.token))
            .header(ContentType::JSON)
            .body(json!({ "totp_code": code }).to_string())
            .dispatch()
            .await;

        assert_eq!(res.status(), Status::NoContent);
        // every other session ended, this one stays
        assert!(harness.db.fetch_session(&other.id).await.is_err());
        assert!(harness.db.fetch_session(&session.id).await.is_ok());

        let res = harness.client
            .post("/auth/session/login")
            .header(ContentType::JSON)
            .body(
                json!({
                    "email": account.email.clone(),
                    "password": "password_insecure"
                })
                .to_string(),
            )
            .dispatch()
            .await;

        assert_eq!(res.status(), Status::Ok);
        let response = res.into_json::<v0::ResponseLogin>().await.unwrap();

        if let v0::ResponseLogin::MFA { ticket, .. } = response {
            let res = harness.client
                .post("/auth/session/login")
                .header(ContentType::JSON)
                .body(
                    json!({
                        "mfa_ticket": ticket,
                        "mfa_response": {
                            "totp_code": code
                        }
                    })
                    .to_string(),
                )
                .dispatch()
                .await;

            assert_eq!(res.status(), Status::Ok);
        } else {
            unreachable!("Did not receive MFA challenge!");
        }
    }
}
