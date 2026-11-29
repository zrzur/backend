use revolt_database::{Database, Session, User, AMQP};
use revolt_result::{create_error, Result};
use rocket::{serde::json::Json, State};
use rocket_empty::EmptyResponse;
use serde::Deserialize;

/// The longest title and text a test may carry (characters)
const TITLE_CHARS: usize = 80;
const BODY_CHARS: usize = 200;

/// A test notification: its words in the person's language (the app knows
/// it, the server does not)
#[derive(Deserialize, JsonSchema)]
pub struct DataTestPush {
    /// Title, "Zrzur" when left out
    #[serde(default)]
    pub title: Option<String>,
    /// Text
    #[serde(default)]
    pub body: Option<String>,
}

/// # Test Push
///
/// Send a real push notification to this session's own subscription: the
/// same way as a message's, so Settings can show that notifications reach
/// this device while Zrzur is closed (owner, 2026-11-29: there was no way to
/// test them). Fails when this session has no push subscription.
#[openapi(tag = "Web Push")]
#[post("/test", data = "<data>")]
pub async fn test(
    db: &State<Database>,
    amqp: &State<AMQP>,
    user: User,
    session: Session,
    data: Json<DataTestPush>,
) -> Result<EmptyResponse> {
    // the session as stored: the guard's copy may predate a subscribe
    let session = db.fetch_session(&session.id).await?;
    if session.subscription.is_none() {
        return Err(create_error!(InvalidOperation));
    }

    let data = data.into_inner();
    let title = clip(data.title.as_deref(), TITLE_CHARS).unwrap_or_else(|| "Zrzur".into());
    let body = clip(data.body.as_deref(), BODY_CHARS)
        .unwrap_or_else(|| "Notifications work on this device.".into());
    let icon = format!(
        "{}/assets/logo.png",
        revolt_config::config().await.hosts.app.trim_end_matches('/')
    );

    amqp.generic_message(
        &user,
        title,
        body,
        Some(icon),
        Some(session.id.clone()),
        Some("/settings/notifications".into()),
    )
    .await
    .map_err(|_| create_error!(InternalError))?;

    Ok(EmptyResponse)
}

/// A text trimmed and cut to `max` characters; none when empty
fn clip(text: Option<&str>, max: usize) -> Option<String> {
    let text = text?.trim();
    (!text.is_empty()).then(|| text.chars().take(max).collect())
}

#[cfg(test)]
mod tests {
    use super::clip;
    use crate::{rocket, util::test::TestHarness};
    use rocket::http::{ContentType, Header, Status};

    #[test]
    fn words_are_trimmed_and_cut() {
        assert_eq!(clip(Some("  hi  "), 10).as_deref(), Some("hi"));
        assert_eq!(clip(Some("   "), 10), None);
        assert_eq!(clip(None, 10), None);
        assert_eq!(clip(Some("مرحبا بك"), 5).as_deref(), Some("مرحبا"));
    }

    #[rocket::async_test]
    async fn a_device_without_push_is_told_so() {
        let harness = TestHarness::new().await;
        let (_, session, _) = harness.new_user().await;
        let response = harness
            .client
            .post("/push/test")
            .header(ContentType::JSON)
            .header(Header::new("X-Session-Token", session.token.clone()))
            .body("{}")
            .dispatch()
            .await;
        assert_eq!(response.status(), Status::BadRequest);
    }
}
