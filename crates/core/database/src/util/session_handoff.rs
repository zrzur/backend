//! Signing a companion app (Zrzur Voice) in with a session the person already
//! has, so they never type a password or a two-factor code there:
//!
//! 1. The app starts a handoff: it gets a public `code` and a `secret` only
//!    it knows (the server keeps a hash of it).
//! 2. It opens the Zrzur app (or the website) at the code. The person, signed
//!    in there, sees which app asks and presses Allow.
//! 3. The app, asking every few seconds with its secret, gets a new session
//!    of its own; the handoff is gone after that.
//!
//! A handoff lives [`HANDOFF_SECONDS`] and makes one session. It can only be
//! allowed from the network it was started from (the same IPv4 address or
//! IPv6 /64, as the rate limits see it): the app and the Zrzur app run on the
//! same computer, while a code someone sends from elsewhere is of no use to
//! them. Kept in Redis; without Redis there are no handoffs.
//!
//! A handoff is only as good as the session that allowed it: it remembers
//! that session, and the claim makes no session once it is gone (signed
//! out, a password reset, "sign out everywhere"). Otherwise someone holding
//! a stolen session could keep handoffs running and get a fresh session
//! back after its owner reset the password.

use redis_kiss::{get_connection, redis};
use revolt_result::{create_error, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Seconds a handoff can be allowed and claimed
pub const HANDOFF_SECONDS: u64 = 5 * 60;
/// Characters in a code
pub const CODE_LENGTH: usize = 24;

#[derive(Serialize, Deserialize)]
struct Handoff {
    /// SHA-256 of the secret, hex
    secret: String,
    /// The session's name, from the app
    name: String,
    /// Where the handoff was started (address group)
    network: String,
    /// The person who allowed it
    #[serde(default)]
    user: Option<String>,
    /// The session they allowed it from (its id)
    #[serde(default)]
    session: Option<String>,
}

fn key(code: &str) -> String {
    format!("handoff:{code}")
}

fn digest(secret: &str) -> String {
    hex::encode(Sha256::digest(secret.as_bytes()))
}

/// A code as handoffs make them: anything else is never looked up
pub fn is_code(code: &str) -> bool {
    code.len() == CODE_LENGTH
        && code
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

async fn read(code: &str) -> Result<Option<(Handoff, i64)>> {
    if !is_code(code) {
        return Ok(None);
    }
    let mut conn = get_connection()
        .await
        .map_err(|_| create_error!(InternalError))?
        .into_inner();
    let raw: Option<String> = redis::cmd("GET")
        .arg(key(code))
        .query_async(&mut conn)
        .await
        .map_err(|_| create_error!(InternalError))?;
    let Some(handoff) = raw.and_then(|raw| serde_json::from_str::<Handoff>(&raw).ok()) else {
        return Ok(None);
    };
    let left: i64 = redis::cmd("TTL")
        .arg(key(code))
        .query_async(&mut conn)
        .await
        .map_err(|_| create_error!(InternalError))?;
    Ok(Some((handoff, left)))
}

/// Start a handoff for a session called `name`, from `network`:
/// the code and the secret
pub async fn start(name: &str, network: &str) -> Result<(String, String)> {
    let code = nanoid::nanoid!(CODE_LENGTH);
    let secret = nanoid::nanoid!(64);
    let handoff = Handoff {
        secret: digest(&secret),
        name: name.to_string(),
        network: network.to_string(),
        user: None,
        session: None,
    };
    let mut conn = get_connection()
        .await
        .map_err(|_| create_error!(InternalError))?
        .into_inner();
    // NX: a code is never reused, however unlikely a repeat is
    let set: Option<String> = redis::cmd("SET")
        .arg(key(&code))
        .arg(serde_json::to_string(&handoff).map_err(|_| create_error!(InternalError))?)
        .arg("EX")
        .arg(HANDOFF_SECONDS)
        .arg("NX")
        .query_async(&mut conn)
        .await
        .map_err(|_| create_error!(InternalError))?;
    if set.is_none() {
        return Err(create_error!(InternalError));
    }
    Ok((code, secret))
}

/// What a waiting handoff asks for: its session's name, and whether it was
/// started from `network`. None once it is allowed, claimed or expired.
pub async fn describe(code: &str, network: &str) -> Result<Option<(String, bool)>> {
    Ok(read(code)
        .await?
        .filter(|(handoff, _)| handoff.user.is_none())
        .map(|(handoff, _)| {
            let same = handoff.network == network;
            (handoff.name, same)
        }))
}

/// Allow a waiting handoff for `user`, from their session `session`, asked
/// from `network`. Fails when it is not waiting any more, or was started
/// from another network.
pub async fn allow(code: &str, user: &str, session: &str, network: &str) -> Result<()> {
    let Some((mut handoff, left)) = read(code).await? else {
        return Err(create_error!(NotFound));
    };
    if handoff.user.is_some() {
        return Err(create_error!(NotFound));
    }
    if handoff.network != network {
        return Err(create_error!(InvalidOperation));
    }
    // a second or less left: let it run out rather than race the expiry
    if left < 2 {
        return Err(create_error!(NotFound));
    }
    handoff.user = Some(user.to_string());
    handoff.session = Some(session.to_string());
    let mut conn = get_connection()
        .await
        .map_err(|_| create_error!(InternalError))?
        .into_inner();
    // XX: only while it still exists (never brings an expired one back)
    let set: Option<String> = redis::cmd("SET")
        .arg(key(code))
        .arg(serde_json::to_string(&handoff).map_err(|_| create_error!(InternalError))?)
        .arg("EX")
        .arg(left)
        .arg("XX")
        .query_async(&mut conn)
        .await
        .map_err(|_| create_error!(InternalError))?;
    if set.is_none() {
        return Err(create_error!(NotFound));
    }
    Ok(())
}

/// Where a claim stands
#[derive(Debug, PartialEq, Eq)]
pub enum Claim {
    /// Not allowed yet
    Waiting,
    /// Allowed by this person from their session `session`, for a new
    /// session with this name; the handoff is gone now, so this is answered
    /// once. The caller makes the new session only while `session` exists.
    Allowed {
        user: String,
        session: String,
        name: String,
    },
}

/// Claim a handoff with its secret. NotFound for a wrong secret, an unknown
/// code, or one that expired or was claimed already.
pub async fn claim(code: &str, secret: &str) -> Result<Claim> {
    let Some((handoff, _)) = read(code).await? else {
        return Err(create_error!(NotFound));
    };
    if handoff.secret != digest(secret) {
        return Err(create_error!(NotFound));
    }
    let Some(user) = handoff.user else {
        return Ok(Claim::Waiting);
    };
    let mut conn = get_connection()
        .await
        .map_err(|_| create_error!(InternalError))?
        .into_inner();
    // whoever deletes it gets the session: two claims at once make one
    let deleted: i64 = redis::cmd("DEL")
        .arg(key(code))
        .query_async(&mut conn)
        .await
        .map_err(|_| create_error!(InternalError))?;
    if deleted != 1 {
        return Err(create_error!(NotFound));
    }
    // allowed before handoffs remembered the session: allow it again
    let Some(session) = handoff.session else {
        return Err(create_error!(NotFound));
    };
    Ok(Claim::Allowed {
        user,
        session,
        name: handoff.name,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_handoff_is_allowed_once_and_claimed_once() {
        let (code, secret) = start("Zrzur Voice on Mac", "10.0.0.1").await.unwrap();
        assert!(is_code(&code));
        assert_eq!(
            describe(&code, "10.0.0.1").await.unwrap(),
            Some(("Zrzur Voice on Mac".to_string(), true))
        );
        assert_eq!(claim(&code, &secret).await.unwrap(), Claim::Waiting);

        allow(&code, "user-a", "session-a", "10.0.0.1")
            .await
            .unwrap();
        // allowed: no longer shown, and cannot be allowed again
        assert_eq!(describe(&code, "10.0.0.1").await.unwrap(), None);
        assert!(allow(&code, "user-b", "session-b", "10.0.0.1")
            .await
            .is_err());

        assert_eq!(
            claim(&code, &secret).await.unwrap(),
            Claim::Allowed {
                user: "user-a".to_string(),
                session: "session-a".to_string(),
                name: "Zrzur Voice on Mac".to_string()
            }
        );
        assert!(claim(&code, &secret).await.is_err());
    }

    #[tokio::test]
    async fn only_the_secret_claims_it() {
        let (code, secret) = start("Zrzur Voice", "10.0.0.2").await.unwrap();
        allow(&code, "user-a", "session-a", "10.0.0.2")
            .await
            .unwrap();
        assert!(claim(&code, "not-the-secret").await.is_err());
        assert!(claim(&code, &secret).await.is_ok());
    }

    #[tokio::test]
    async fn another_network_cannot_allow_it() {
        let (code, secret) = start("Zrzur Voice", "10.0.0.3").await.unwrap();
        assert_eq!(
            describe(&code, "192.0.2.9").await.unwrap(),
            Some(("Zrzur Voice".to_string(), false))
        );
        assert!(allow(&code, "user-a", "session-a", "192.0.2.9")
            .await
            .is_err());
        assert_eq!(claim(&code, &secret).await.unwrap(), Claim::Waiting);
    }

    #[tokio::test]
    async fn made_up_codes_are_never_looked_up() {
        assert!(!is_code("short"));
        assert!(!is_code("handoff:*:*:*:*:*:*:*:*:*:"));
        assert_eq!(describe("short", "10.0.0.1").await.unwrap(), None);
        assert!(allow("short", "user-a", "session-a", "10.0.0.1")
            .await
            .is_err());
        assert!(claim("short", "x").await.is_err());
    }
}
