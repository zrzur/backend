//! Invites to play and join requests (proposal 0031). Both are short-lived:
//! a document is never given out after `expires_at`, and expired ones are
//! deleted whenever a new one is written.

use iso8601_timestamp::{Duration, Timestamp};
use revolt_models::v0;
use revolt_result::Result;

use crate::util::activity::{APPLICATION_ID_MAX, NAME_MAX};

/// Minutes an invite stays valid when the sender does not say
pub const INVITE_DEFAULT_MINUTES: u32 = 15;
/// Shortest and longest an invite may be valid, in minutes
pub const INVITE_MINUTES: (u32, u32) = (5, 60);
/// Seconds a join request can be answered
pub const JOIN_REQUEST_SECONDS: i64 = 120;
/// Longest join secret taken from a game
pub const SECRET_MAX: usize = 256;
/// Biggest party
pub const PARTY_MAX: u32 = 100;
/// Join requests one person may have waiting at once (one per host)
pub const PENDING_REQUESTS_MAX: usize = 5;

auto_derived!(
    /// What a document is
    #[derive(Copy)]
    pub enum GameInviteKind {
        /// An invite sent into a chat by the person playing
        Invite,
        /// Someone asked to join the person playing
        Request,
    }

    /// An invite to play or a join request
    pub struct GameInvite {
        /// Unique id
        #[serde(rename = "_id")]
        pub id: String,
        pub kind: GameInviteKind,
        /// The person playing
        pub host: String,
        /// Invite: the chat it was sent to
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub channel: Option<String>,
        /// Invite: the message that carries it
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub message: Option<String>,
        /// Request: who asked
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub requester: Option<String>,
        pub game: v0::GameRef,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub party: Option<v0::ActivityParty>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub voice_channel: Option<String>,
        /// Invite: the game's join secret. Never in an API answer except
        /// `GameJoin` for a member who pressed Join.
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub secret: Option<String>,
        /// Milliseconds since the epoch
        pub expires_at: i64,
    }
);

/// Milliseconds since the epoch of a timestamp
pub fn millis(time: Timestamp) -> i64 {
    time.duration_since(Timestamp::UNIX_EPOCH)
        .whole_milliseconds() as i64
}

/// The timestamp of milliseconds since the epoch
pub fn timestamp(ms: i64) -> Timestamp {
    Timestamp::UNIX_EPOCH + Duration::milliseconds(ms)
}

fn refuse(error: impl Into<String>) -> revolt_result::Error {
    create_error!(FailedValidation {
        error: error.into()
    })
}

impl GameInvite {
    /// Whether it can no longer be used at `now`
    pub fn expired(&self, now: Timestamp) -> bool {
        self.expires_at <= millis(now)
    }

    /// The invite as its message shows it
    pub fn message_part(&self) -> v0::MessageGameInvite {
        v0::MessageGameInvite {
            id: self.id.clone(),
            game: self.game.clone(),
            party: self.party,
            voice_channel: self.voice_channel.clone(),
            joinable: self.secret.is_some(),
            expires_at: timestamp(self.expires_at),
        }
    }

    /// The request as the host is told
    pub fn request_part(&self) -> v0::GameJoinRequest {
        v0::GameJoinRequest {
            id: self.id.clone(),
            user: self.requester.clone().unwrap_or_default(),
            host: self.host.clone(),
            game: self.game.clone(),
            expires_at: timestamp(self.expires_at),
        }
    }
}

/// Check a game as sent. The picture must already be on Zrzur's servers
/// (the activity check put it there); `large_image` is otherwise dropped.
pub fn check_game(game: v0::GameRef, own_hosts: &[&str]) -> Result<v0::GameRef> {
    let name: String = game
        .name
        .chars()
        .filter(|c| !c.is_control() && !crate::util::activity::hidden_char(*c))
        .collect::<String>()
        .trim()
        .to_string();
    if name.is_empty() || name.chars().count() > NAME_MAX {
        return Err(refuse("game.name must be 1 to 128 characters"));
    }
    let id_like = |value: &str, max: usize| {
        !value.is_empty()
            && value.len() <= max
            && value
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    };
    let application_id = match game.application_id.map(|id| id.trim().to_string()) {
        Some(id) if id.is_empty() => None,
        Some(id) if id_like(&id, APPLICATION_ID_MAX) => Some(id),
        Some(_) => return Err(refuse("game.application_id is not an id")),
        None => None,
    };
    let game_id = match game.game_id.map(|id| id.trim().to_string()) {
        Some(id) if id.is_empty() => None,
        Some(id) if id_like(&id, APPLICATION_ID_MAX) => Some(id),
        Some(_) => return Err(refuse("game.game_id is not an id")),
        None => None,
    };
    let large_image = game.large_image.filter(|url| {
        url.len() <= crate::util::activity::URL_MAX
            && !url.chars().any(|c| c.is_whitespace() || c.is_control())
            && own_hosts
                .iter()
                .any(|host| !host.is_empty() && url.starts_with(&format!("{host}/")))
    });
    Ok(v0::GameRef {
        name,
        application_id,
        game_id,
        large_image,
    })
}

/// Check a party as sent
pub fn check_party(party: Option<v0::ActivityParty>) -> Result<Option<v0::ActivityParty>> {
    match party {
        None => Ok(None),
        Some(party) if party.size >= 1 && party.max <= PARTY_MAX && party.size <= party.max => {
            Ok(Some(party))
        }
        Some(_) => Err(refuse("party.size must be 1 to party.max, at most 100")),
    }
}

/// Check a join secret as sent: one line of printable text
pub fn check_secret(secret: Option<String>) -> Result<Option<String>> {
    match secret {
        None => Ok(None),
        Some(secret) if secret.is_empty() => Ok(None),
        Some(secret) if secret.len() <= SECRET_MAX && !secret.chars().any(|c| c.is_control()) => {
            Ok(Some(secret))
        }
        Some(_) => Err(refuse("secret must be one line of at most 256 bytes")),
    }
}

/// When an invite sent at `now` expires
pub fn invite_expiry(now: Timestamp, minutes: Option<u32>) -> Result<i64> {
    let minutes = minutes.unwrap_or(INVITE_DEFAULT_MINUTES);
    if minutes < INVITE_MINUTES.0 || minutes > INVITE_MINUTES.1 {
        return Err(refuse("lifetime_minutes must be 5 to 60"));
    }
    Ok(millis(now) + i64::from(minutes) * 60_000)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn game(name: &str) -> v0::GameRef {
        v0::GameRef {
            name: name.into(),
            application_id: Some("1234567890".into()),
            game_id: Some("game.counter-strike-2".into()),
            large_image: Some("https://media.example/proxy?url=x".into()),
        }
    }

    #[test]
    fn a_game_keeps_ids_and_own_pictures_only() {
        let ok = check_game(game("  Counter-Strike 2 "), &["https://media.example"]).unwrap();
        assert_eq!(ok.name, "Counter-Strike 2");
        assert!(ok.large_image.is_some());
        let elsewhere = check_game(game("CS2"), &["https://other.example"]).unwrap();
        assert_eq!(elsewhere.large_image, None);
        assert!(check_game(game(""), &[]).is_err());
        assert!(check_game(game(&"x".repeat(129)), &[]).is_err());
        let mut bad = game("CS2");
        bad.game_id = Some("steam://run/730".into());
        assert!(check_game(bad, &[]).is_err());
        let mut bad = game("CS2");
        bad.application_id = Some("a b".into());
        assert!(check_game(bad, &[]).is_err());
    }

    #[test]
    fn parties_secrets_and_lifetimes_have_limits() {
        assert!(check_party(Some(v0::ActivityParty { size: 2, max: 5 })).is_ok());
        assert!(check_party(Some(v0::ActivityParty { size: 0, max: 5 })).is_err());
        assert!(check_party(Some(v0::ActivityParty { size: 6, max: 5 })).is_err());
        assert!(check_party(Some(v0::ActivityParty { size: 1, max: 101 })).is_err());
        assert_eq!(check_secret(Some(String::new())).unwrap(), None);
        assert!(check_secret(Some("abc:123".into())).unwrap().is_some());
        assert!(check_secret(Some("a\nb".into())).is_err());
        assert!(check_secret(Some("x".repeat(257))).is_err());
        let now = Timestamp::now_utc();
        assert_eq!(invite_expiry(now, None).unwrap(), millis(now) + 15 * 60_000);
        assert!(invite_expiry(now, Some(4)).is_err());
        assert!(invite_expiry(now, Some(61)).is_err());
    }

    #[test]
    fn the_message_part_never_carries_the_secret() {
        let invite = GameInvite {
            id: "01INV".into(),
            kind: GameInviteKind::Invite,
            host: "01HOST".into(),
            channel: Some("01CH".into()),
            message: Some("01MSG".into()),
            requester: None,
            game: game("CS2"),
            party: None,
            voice_channel: None,
            secret: Some("top-secret".into()),
            expires_at: millis(Timestamp::now_utc()) + 60_000,
        };
        let part = serde_json::to_string(&invite.message_part()).unwrap();
        assert!(part.contains("\"joinable\":true"));
        assert!(!part.contains("top-secret"));
        assert!(!invite.expired(Timestamp::now_utc()));
    }
}
