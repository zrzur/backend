use axum::{extract::{FromRef, FromRequestParts}, http::request::Parts};

use revolt_result::{create_error, Error, Result};

use crate::{Database, Session, User};

#[async_trait::async_trait]
impl<S> FromRequestParts<S> for User
where
    Database: FromRef<S>,
    S: Send + Sync
{
    type Rejection = Error;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<User> {
        let db = Database::from_ref(state);

        if let Some(Ok(bot_token)) = parts.headers.get("x-bot-token").map(|v| v.to_str()) {
            // a token nobody knows (reset, or never valid) is an invalid
            // session, as in the API, not a missing file
            let bot = db
                .fetch_bot_by_token(bot_token)
                .await
                .map_err(User::token_lookup_error)?;
            // a disabled bot, or one whose owner was suspended or banned
            if !crate::bot_may_act(&db, &bot).await? {
                return Err(create_error!(InvalidSession));
            }
            Ok(db
                .fetch_user(&bot.id)
                .await
                .map_err(User::token_lookup_error)?
                .confirm_privileged(&db, None)
                .await)
        } else if let Some(Ok(session_token)) =
            parts.headers.get("x-session-token").map(|v| v.to_str())
        {
            let session = Session::from_token(&db, session_token)
                .await
                .map_err(User::token_lookup_error)?;
            let user = db
                .fetch_user(&session.user_id)
                .await?
                .confirm_privileged(&db, Some(&session.id))
                .await;
            // the server refuses everything until an age is declared, the
            // files and GIF services too (as the API's own guard does)
            if !crate::util::age::has_declared_age(&db, &user).await {
                return Err(create_error!(AgeNotDeclared));
            }
            Ok(user)
        } else {
            Err(create_error!(NotAuthenticated))
        }
    }
}

#[cfg(test)]
mod tests {
    use axum::{extract::FromRequestParts, http::Request};
    use revolt_result::ErrorType;

    use crate::{Account, AccountAge, Database, EmailVerification, User};

    async fn session_of(db: &Database, age: Option<AccountAge>) -> String {
        let user = User::create(db, format!("age{}", ulid::Ulid::new()).chars().take(20).collect(), None, None)
            .await
            .unwrap();
        let account = Account {
            id: user.id.clone(),
            email: format!("{}@zrzur.cc", user.id),
            email_normalised: format!("{}@zrzur.cc", user.id),
            password: String::new(),
            disabled: false,
            verification: EmailVerification::Verified,
            password_reset: None,
            deletion: None,
            lockout: None,
            mfa: Default::default(),
            age,
            terms: None,
            provisional: None,
            email_revert: None,
            passkeys: vec![],
        };
        db.save_account(&account).await.unwrap();
        account.create_session(db, String::new()).await.unwrap().token
    }

    async fn extract(db: &Database, token: &str) -> revolt_result::Result<User> {
        let (mut parts, _) = Request::builder()
            .header("x-session-token", token)
            .body(())
            .unwrap()
            .into_parts();
        User::from_request_parts(&mut parts, db).await
    }

    /// The files and GIF services take their user from this extractor: an
    /// account that has not declared an age gets nothing there either
    #[tokio::test]
    async fn a_session_without_a_declared_age_is_refused() {
        use lapin::{options::ExchangeDeclareOptions, types::FieldTable, ExchangeKind};

        database_test!(|db| async move {
            let token = session_of(&db, None).await;
            let error = extract(&db, &token).await.unwrap_err();
            assert!(matches!(error.error_type, ErrorType::AgeNotDeclared), "{error:?}");

            let token = session_of(&db, Some(AccountAge::declare((2000, 1)))).await;
            assert!(extract(&db, &token).await.is_ok());
        });
    }
}
