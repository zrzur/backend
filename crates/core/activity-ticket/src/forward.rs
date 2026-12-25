//! What the service that forwards to developers' servers shares with the API:
//! where a session leads to, and the statement it adds to every request.
use ed25519_dalek::SigningKey;
use hmac::Mac as _;
use serde::{Deserialize, Serialize};

use crate::{mac, LaunchKey};

/// Seconds a forwarded request's statement is good for
pub const PASSED_SECONDS: u64 = 60;
pub const PASSED_KIND: &str = "zrzur-gateway+jwt";

/// Where a session of a bot's activity leads to. It never changes while the
/// session runs: a change of the activity ends its sessions.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Place {
    /// Empty in a private chat
    pub server: String,
    /// What the page is told instead of the channel's id, in a private chat
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub room: Option<String>,
    /// Which version the page's files are of (`files_mark`)
    #[serde(default)]
    pub files: String,
    /// (path in the activity's address, developer's address)
    pub ways: Vec<(String, String)>,
}

/// Added to every request to a developer's server (`x-zrzur-gateway`): it
/// came through us, for this person, and is this very request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Passed {
    /// The activity's own address
    pub iss: String,
    /// The bot's id
    pub aud: String,
    /// The person's number in this activity
    pub sub: String,
    pub session: String,
    pub method: String,
    /// With the query
    pub path: String,
    pub iat: u64,
    pub exp: u64,
}

/// The forwarding service's own signing key. It is made from the key shared
/// with the API, so the service needs no further secret, and it is another
/// one than the launch key: this service can never write a launch token.
pub fn passing_key(key: &str) -> LaunchKey {
    let seed = mac(key, "zrzur-activity-passing-v1", "").finalize().into_bytes();
    LaunchKey(SigningKey::from_bytes(&seed.into()))
}

impl LaunchKey {
    pub fn sign_passed(&self, passed: &Passed) -> String {
        self.sign_as(PASSED_KIND, passed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_passed_request_is_no_launch_token() {
        let key = passing_key("test-activities-key-of-32-characters");
        assert_eq!(key.id(), passing_key("test-activities-key-of-32-characters").id(), "the same after a restart");
        assert_ne!(key.id(), passing_key("another-key-of-32-characters-or-more").id());
        let passed = Passed {
            iss: "https://b.example.org".into(),
            aud: "B".into(),
            sub: "1".into(),
            session: "s".into(),
            method: "GET".into(),
            path: "/".into(),
            iat: 1,
            exp: 61,
        };
        assert_eq!(key.open(&key.sign_passed(&passed)), None);
    }
}
