use revolt_database::{Database, User, UserSettingsImpl};
use revolt_models::v0;

use chrono::prelude::*;
use revolt_result::{create_error, Result};
use rocket::{serde::json::Json, State};
use rocket_empty::EmptyResponse;
use std::collections::HashMap;

type Data = HashMap<String, String>;

/// Most conversations and channels one person may pin (the `pins` setting)
pub const PINS_MAX: usize = 20;
/// Longest id a pin may hold
const PIN_ID_MAX: usize = 64;

/// The `pins` setting is the one setting the server reads: pinned direct
/// messages, groups and channels, `{"channels": ["<id>", …]}` in pin
/// order. Every other key stays opaque.
pub fn check_pins(value: &str) -> Result<()> {
    let refuse = |error: &str| {
        Err(create_error!(FailedValidation {
            error: format!("pins: {error}")
        }))
    };
    let Ok(serde_json::Value::Object(pins)) = serde_json::from_str::<serde_json::Value>(value)
    else {
        return refuse("must be an object");
    };
    let Some(channels) = pins.get("channels") else {
        return Ok(());
    };
    let Some(channels) = channels.as_array() else {
        return refuse("channels must be a list");
    };
    if channels.len() > PINS_MAX {
        return refuse(&format!("at most {PINS_MAX} pins"));
    }
    let mut seen = std::collections::HashSet::new();
    for id in channels {
        match id.as_str() {
            Some(id) if !id.is_empty() && id.len() <= PIN_ID_MAX && seen.insert(id) => {}
            _ => return refuse("channels must be distinct ids"),
        }
    }
    Ok(())
}

/// # Set Settings
///
/// Upload data to save to settings.
#[openapi(tag = "Sync")]
#[post("/settings/set?<options..>", data = "<data>")]
pub async fn set(
    db: &State<Database>,
    user: User,
    data: Json<Data>,
    options: v0::OptionsSetSettings,
) -> Result<EmptyResponse> {
    let data = data.into_inner();
    let current_time = Utc::now().timestamp_millis();
    let timestamp = if let Some(timestamp) = options.timestamp {
        if timestamp > current_time {
            current_time
        } else {
            timestamp
        }
    } else {
        current_time
    };

    if let Some(pins) = data.get("pins") {
        check_pins(pins)?;
    }

    let mut settings = HashMap::new();
    for (key, data) in data {
        settings.insert(key, (timestamp, data));
    }

    settings.set(db, &user.id).await.map(|_| EmptyResponse)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::test::TestHarness;
    use rocket::http::{ContentType, Header, Status};

    #[test]
    fn pins_are_checked() {
        assert!(check_pins(r#"{"channels":[]}"#).is_ok());
        assert!(check_pins(r#"{"channels":["01ABC","01DEF"]}"#).is_ok());
        assert!(check_pins(r#"{}"#).is_ok());
        assert!(check_pins(r#"[]"#).is_err());
        assert!(check_pins("not json").is_err());
        assert!(check_pins(r#"{"channels":"x"}"#).is_err());
        assert!(check_pins(r#"{"channels":["a","a"]}"#).is_err());
        assert!(check_pins(r#"{"channels":[""]}"#).is_err());
        assert!(check_pins(r#"{"channels":[1]}"#).is_err());
        let long = format!(r#"{{"channels":["{}"]}}"#, "x".repeat(65));
        assert!(check_pins(&long).is_err());
        let many: Vec<String> = (0..=PINS_MAX).map(|i| format!("id{i}")).collect();
        let too_many = serde_json::json!({ "channels": many }).to_string();
        assert!(check_pins(&too_many).is_err());
        let most: Vec<String> = (0..PINS_MAX).map(|i| format!("id{i}")).collect();
        assert!(check_pins(&serde_json::json!({ "channels": most }).to_string()).is_ok());
    }

    #[rocket::async_test]
    async fn pins_sync_through_settings() {
        let harness = TestHarness::new().await;
        let (_, session, _) = harness.new_user().await;
        let token = Header::new("x-session-token", session.token.to_string());

        let saved = harness
            .client
            .post("/sync/settings/set")
            .header(ContentType::JSON)
            .header(token.clone())
            .body(serde_json::json!({ "pins": r#"{"channels":["A","B"]}"# }).to_string())
            .dispatch()
            .await;
        assert_eq!(saved.status(), Status::NoContent);

        let refused = harness
            .client
            .post("/sync/settings/set")
            .header(ContentType::JSON)
            .header(token.clone())
            .body(serde_json::json!({ "pins": r#"{"channels":["A","A"]}"# }).to_string())
            .dispatch()
            .await;
        assert_eq!(refused.status(), Status::BadRequest);

        let fetched = harness
            .client
            .post("/sync/settings/fetch")
            .header(ContentType::JSON)
            .header(token)
            .body(serde_json::json!({ "keys": ["pins"] }).to_string())
            .dispatch()
            .await;
        assert_eq!(fetched.status(), Status::Ok);
        let body: serde_json::Value =
            serde_json::from_str(&fetched.into_string().await.unwrap()).unwrap();
        assert_eq!(body["pins"][1], r#"{"channels":["A","B"]}"#);
    }
}
