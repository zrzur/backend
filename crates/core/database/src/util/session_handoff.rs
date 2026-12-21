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
//! A QR handoff (`qr`: the Zrzur app on a computer, signed in by scanning
//! its code with the phone) is the one exception to the network rule: the
//! phone is often on mobile data. In its place the computer shows a number
//! and the phone offers three; only the right one allows it, and a wrong one
//! deletes the handoff at once (no second guess). The three are picked at
//! the start and kept, so asking again never tells which one is right.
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
    /// A QR handoff: the number the computer shows, and the three the phone
    /// offers (the number among them)
    #[serde(default)]
    qr: Option<QrCheck>,
    /// A QR handoff: the computer's platform (`windows`, `macos`, `linux`);
    /// the session name is built from it, never taken from the computer
    #[serde(default)]
    platform: Option<String>,
}

/// The platforms a QR handoff may name, with the session name each makes.
/// Nothing else is accepted: the phone's approval screen shows only its own
/// translated words for these, so a computer cannot write what it says
/// (security review 2026-12-22).
pub fn qr_session_name(platform: &str) -> Option<&'static str> {
    match platform {
        "windows" => Some("Zrzur for Windows"),
        "macos" => Some("Zrzur for macOS"),
        "linux" => Some("Zrzur for Linux"),
        _ => None,
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
struct QrCheck {
    number: u8,
    choices: [u8; 3],
}

impl QrCheck {
    fn new() -> QrCheck {
        use rand::seq::SliceRandom;
        let mut pool: Vec<u8> = (10..=99).collect();
        let mut rng = rand::thread_rng();
        pool.shuffle(&mut rng);
        let mut choices = [pool[0], pool[1], pool[2]];
        let number = choices[0];
        choices.shuffle(&mut rng);
        QrCheck { number, choices }
    }
}

/// A started handoff, for the app that started it
#[derive(Debug)]
pub struct Started {
    pub code: String,
    pub secret: String,
    /// For a QR handoff: the number to show beside the code
    pub number: Option<u8>,
}

/// A waiting handoff, for its Allow page
#[derive(Debug, PartialEq, Eq)]
pub struct Waiting {
    /// The session's name
    pub name: String,
    /// Started from the network this request comes from
    pub same_network: bool,
    /// For a QR handoff: the three numbers to choose from
    pub choices: Option<[u8; 3]>,
    /// For a QR handoff: the computer's platform
    pub platform: Option<String>,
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

/// Start a handoff for a session called `name`, from `network`: the code,
/// the secret. A QR one names its `platform` instead (see
/// [`qr_session_name`]; anything else is refused) and gets the number too.
pub async fn start(name: &str, network: &str, platform: Option<&str>) -> Result<Started> {
    let (name, check) = match platform {
        Some(platform) => (
            qr_session_name(platform).ok_or_else(|| create_error!(InvalidOperation))?,
            Some(QrCheck::new()),
        ),
        None => (name, None),
    };
    let code = nanoid::nanoid!(CODE_LENGTH);
    let secret = nanoid::nanoid!(64);
    let handoff = Handoff {
        secret: digest(&secret),
        name: name.to_string(),
        network: network.to_string(),
        user: None,
        session: None,
        qr: check,
        platform: platform.map(str::to_string),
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
    Ok(Started {
        code,
        secret,
        number: check.map(|check| check.number),
    })
}

/// What a waiting handoff asks for. None once it is allowed, claimed or
/// expired.
pub async fn describe(code: &str, network: &str) -> Result<Option<Waiting>> {
    Ok(read(code)
        .await?
        .filter(|(handoff, _)| handoff.user.is_none())
        .map(|(handoff, _)| Waiting {
            same_network: handoff.network == network,
            choices: handoff.qr.map(|check| check.choices),
            platform: handoff.platform,
            name: handoff.name,
        }))
}

/// Allow, in one step inside Redis (security review 2026-12-22): two
/// approvals at once give exactly one success, and a wrong number deletes
/// the handoff in the same step it is checked. KEYS[1] the handoff;
/// ARGV: user, session, network, number ("" when none). Answers `ok`,
/// `gone` (missing, already allowed, or about to expire) or `refused`.
const ALLOW_SCRIPT: &str = r#"
local raw = redis.call('GET', KEYS[1])
if not raw then return 'gone' end
local h = cjson.decode(raw)
if h.user ~= nil and h.user ~= cjson.null then return 'gone' end
if h.qr ~= nil and h.qr ~= cjson.null then
  if ARGV[4] == '' then return 'refused' end
  if tonumber(ARGV[4]) ~= tonumber(h.qr.number) then
    redis.call('DEL', KEYS[1])
    return 'refused'
  end
elseif h.network ~= ARGV[3] then
  return 'refused'
end
local left = redis.call('TTL', KEYS[1])
if left < 2 then return 'gone' end
h.user = ARGV[1]
h.session = ARGV[2]
redis.call('SET', KEYS[1], cjson.encode(h), 'EX', left, 'XX')
return 'ok'
"#;

/// Allow a waiting handoff for `user`, from their session `session`, asked
/// from `network`, with the `number` chosen for a QR handoff. Fails when it
/// is not waiting any more, was started from another network (plain), or
/// the number is missing or wrong (QR; a wrong one also deletes it).
pub async fn allow(
    code: &str,
    user: &str,
    session: &str,
    network: &str,
    number: Option<u8>,
) -> Result<()> {
    if !is_code(code) {
        return Err(create_error!(NotFound));
    }
    let mut conn = get_connection()
        .await
        .map_err(|_| create_error!(InternalError))?
        .into_inner();
    let answer: String = redis::Script::new(ALLOW_SCRIPT)
        .key(key(code))
        .arg(user)
        .arg(session)
        .arg(network)
        .arg(number.map(|n| n.to_string()).unwrap_or_default())
        .invoke_async(&mut conn)
        .await
        .map_err(|_| create_error!(InternalError))?;
    match answer.as_str() {
        "ok" => Ok(()),
        "refused" => Err(create_error!(InvalidOperation)),
        _ => Err(create_error!(NotFound)),
    }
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
        /// A QR handoff (the new-sign-in e-mail always goes out for one)
        qr: bool,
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
        qr: handoff.qr.is_some(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn waiting(name: &str, same_network: bool) -> Option<Waiting> {
        Some(Waiting {
            name: name.to_string(),
            same_network,
            choices: None,
            platform: None,
        })
    }

    #[test]
    fn a_qr_check_offers_its_number_among_three_different_ones() {
        for _ in 0..200 {
            let check = QrCheck::new();
            assert!((10..=99).contains(&check.number));
            assert!(check.choices.contains(&check.number));
            let [a, b, c] = check.choices;
            assert!(a != b && b != c && a != c);
            assert!(check.choices.iter().all(|n| (10..=99).contains(n)));
        }
    }

    #[tokio::test]
    async fn a_handoff_is_allowed_once_and_claimed_once() {
        let started = start("Zrzur Voice on Mac", "10.0.0.1", None)
            .await
            .unwrap();
        let (code, secret) = (started.code, started.secret);
        assert!(is_code(&code));
        assert_eq!(started.number, None);
        assert_eq!(
            describe(&code, "10.0.0.1").await.unwrap(),
            waiting("Zrzur Voice on Mac", true)
        );
        assert_eq!(claim(&code, &secret).await.unwrap(), Claim::Waiting);

        allow(&code, "user-a", "session-a", "10.0.0.1", None)
            .await
            .unwrap();
        // allowed: no longer shown, and cannot be allowed again
        assert_eq!(describe(&code, "10.0.0.1").await.unwrap(), None);
        assert!(allow(&code, "user-b", "session-b", "10.0.0.1", None)
            .await
            .is_err());

        assert_eq!(
            claim(&code, &secret).await.unwrap(),
            Claim::Allowed {
                user: "user-a".to_string(),
                session: "session-a".to_string(),
                name: "Zrzur Voice on Mac".to_string(),
                qr: false,
            }
        );
        assert!(claim(&code, &secret).await.is_err());
    }

    #[tokio::test]
    async fn only_the_secret_claims_it() {
        let started = start("Zrzur Voice", "10.0.0.2", None).await.unwrap();
        allow(&started.code, "user-a", "session-a", "10.0.0.2", None)
            .await
            .unwrap();
        assert!(claim(&started.code, "not-the-secret").await.is_err());
        assert!(claim(&started.code, &started.secret).await.is_ok());
    }

    #[tokio::test]
    async fn another_network_cannot_allow_it() {
        let started = start("Zrzur Voice", "10.0.0.3", None).await.unwrap();
        assert_eq!(
            describe(&started.code, "192.0.2.9").await.unwrap(),
            waiting("Zrzur Voice", false)
        );
        assert!(
            allow(&started.code, "user-a", "session-a", "192.0.2.9", None)
                .await
                .is_err()
        );
        assert_eq!(
            claim(&started.code, &started.secret).await.unwrap(),
            Claim::Waiting
        );
    }

    #[tokio::test]
    async fn a_qr_handoff_is_allowed_from_anywhere_with_the_right_number() {
        let started = start("", "10.0.0.4", Some("windows")).await.unwrap();
        let number = started.number.expect("a QR handoff has a number");
        let shown = describe(&started.code, "192.0.2.10")
            .await
            .unwrap()
            .unwrap();
        assert!(!shown.same_network);
        // the name is the server's own, from the platform
        assert_eq!(shown.name, "Zrzur for Windows");
        assert_eq!(shown.platform.as_deref(), Some("windows"));
        let choices = shown.choices.expect("a QR handoff offers choices");
        assert!(choices.contains(&number));
        // asking again shows the same three
        assert_eq!(
            describe(&started.code, "192.0.2.10")
                .await
                .unwrap()
                .unwrap()
                .choices,
            Some(choices)
        );
        // no number: refused, still waiting
        assert!(
            allow(&started.code, "user-a", "session-a", "192.0.2.10", None)
                .await
                .is_err()
        );
        allow(
            &started.code,
            "user-a",
            "session-a",
            "192.0.2.10",
            Some(number),
        )
        .await
        .unwrap();
        assert!(matches!(
            claim(&started.code, &started.secret).await.unwrap(),
            Claim::Allowed { qr: true, .. }
        ));
    }

    #[tokio::test]
    async fn a_qr_handoff_names_only_a_known_platform() {
        assert!(start("", "10.0.0.6", Some("Your bank")).await.is_err());
        assert!(start("", "10.0.0.6", Some("Windows")).await.is_err());
        assert_eq!(qr_session_name("macos"), Some("Zrzur for macOS"));
    }

    #[tokio::test]
    async fn two_approvals_at_once_give_exactly_one() {
        for (plain, network) in [(true, "10.0.0.7"), (false, "10.0.0.8")] {
            let started = start("Zrzur Voice", network, (!plain).then_some("windows"))
                .await
                .unwrap();
            let number = started.number;
            let tries = (0..8).map(|i| {
                let code = started.code.clone();
                tokio::spawn(async move {
                    allow(
                        &code,
                        &format!("user-{i}"),
                        &format!("session-{i}"),
                        network,
                        number,
                    )
                    .await
                })
            });
            let mut won = 0;
            for task in tries.collect::<Vec<_>>() {
                if task.await.unwrap().is_ok() {
                    won += 1;
                }
            }
            assert_eq!(won, 1);
        }
    }

    #[tokio::test]
    async fn a_wrong_number_racing_the_right_one_never_signs_in_twice() {
        let started = start("", "10.0.0.9", Some("macos")).await.unwrap();
        let number = started.number.unwrap();
        let wrong = if number == 99 { 10 } else { number + 1 };
        let (a, b) = tokio::join!(
            allow(&started.code, "u", "s", "10.0.0.9", Some(wrong)),
            allow(&started.code, "u", "s", "10.0.0.9", Some(number)),
        );
        assert!(a.is_err());
        // either the right one came first (allowed) or the wrong one ended it
        if b.is_ok() {
            assert!(claim(&started.code, &started.secret).await.is_ok());
        } else {
            assert!(claim(&started.code, &started.secret).await.is_err());
        }
    }

    #[tokio::test]
    async fn a_wrong_number_ends_a_qr_handoff() {
        let started = start("", "10.0.0.5", Some("linux")).await.unwrap();
        let number = started.number.unwrap();
        let wrong = if number == 99 { 10 } else { number + 1 };
        assert!(allow(
            &started.code,
            "user-a",
            "session-a",
            "10.0.0.5",
            Some(wrong)
        )
        .await
        .is_err());
        // gone: no second guess, nothing to claim
        assert_eq!(describe(&started.code, "10.0.0.5").await.unwrap(), None);
        assert!(allow(
            &started.code,
            "user-a",
            "session-a",
            "10.0.0.5",
            Some(number)
        )
        .await
        .is_err());
        assert!(claim(&started.code, &started.secret).await.is_err());
    }

    #[tokio::test]
    async fn made_up_codes_are_never_looked_up() {
        assert!(!is_code("short"));
        assert!(!is_code("handoff:*:*:*:*:*:*:*:*:*:"));
        assert_eq!(describe("short", "10.0.0.1").await.unwrap(), None);
        assert!(allow("short", "user-a", "session-a", "10.0.0.1", None)
            .await
            .is_err());
        assert!(claim("short", "x").await.is_err());
    }
}
