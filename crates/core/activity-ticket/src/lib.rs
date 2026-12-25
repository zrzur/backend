//! What the API and the activities service (`crates/services/activities`)
//! tell each other. They share one key and nothing else: the service has no
//! database, and it never learns who a person is on this host, only a number
//! that is another one in every activity.
use base64::{engine::general_purpose::URL_SAFE_NO_PAD as B64, Engine as _};
use hmac::{Hmac, Mac};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use sha2::Sha256;

mod forward;
mod launch;
mod targets;
pub use forward::*;
pub use launch::*;
pub use targets::*;

/// Seconds a ticket may be used after it was made (once)
pub const TICKET_SECONDS: u64 = 30;

/// Lets one person into one session, once.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ticket {
    pub app: String,
    /// The room, to ask about it again
    pub channel: String,
    pub session: String,
    /// The person's number in this activity, see [`person_number`]
    pub person: String,
    pub name: String,
    /// Different for every ticket
    pub id: String,
    /// Seconds since 1970
    pub expires: u64,
    /// From a shared link, for the page only: the developer's own word, and
    /// the number of whose link it was
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub referrer_id: Option<String>,
}

/// The service's question: who is still in these sessions?
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Ask {
    pub app: String,
    /// (channel, session), at most [`ASK_MAX`]
    pub sessions: Vec<(String, String)>,
    pub expires: u64,
}

/// For each session asked about that still runs, the numbers of its people.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Answer {
    pub sessions: Vec<(String, Vec<String>)>,
    /// Sessions nothing can be said about now: not a no
    #[serde(default)]
    pub failed: Vec<String>,
}

pub const ASK_MAX: usize = 200;

/// The service's question for the picture of a person in a session
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AskFace {
    pub app: String,
    pub channel: String,
    pub session: String,
    /// The person's number in this activity
    pub person: String,
    pub expires: u64,
}

/// Largest picture of a person that is passed on
pub const FACE_BYTES: usize = 256 * 1024;

const TICKET: &str = "zrzur-activity-ticket-v1";
const ASK: &str = "zrzur-activity-ask-v1";
const FACE: &str = "zrzur-activity-face-v1";

fn mac(key: &str, kind: &str, text: &str) -> Hmac<Sha256> {
    let mut mac = Hmac::<Sha256>::new_from_slice(key.as_bytes()).expect("any length");
    mac.update(kind.as_bytes());
    mac.update(b".");
    mac.update(text.as_bytes());
    mac
}

/// `payload.signature`. The kind is signed too, so a statement of one kind is
/// never taken for another.
fn seal<T: Serialize>(key: &str, kind: &str, body: &T) -> String {
    let payload = B64.encode(serde_json::to_vec(body).expect("plain data"));
    let tag = B64.encode(mac(key, kind, &payload).finalize().into_bytes());
    format!("{payload}.{tag}")
}

fn open<T: DeserializeOwned>(key: &str, kind: &str, sealed: &str) -> Option<T> {
    // an unset key opens nothing
    if key.len() < 32 || sealed.len() > 32 * 1024 {
        return None;
    }
    let (payload, tag) = sealed.split_once('.')?;
    mac(key, kind, payload).verify_slice(&B64.decode(tag).ok()?).ok()?;
    serde_json::from_slice(&B64.decode(payload).ok()?).ok()
}

pub fn seal_ticket(key: &str, ticket: &Ticket) -> String {
    seal(key, TICKET, ticket)
}

pub fn open_ticket(key: &str, sealed: &str, now: u64) -> Option<Ticket> {
    open::<Ticket>(key, TICKET, sealed).filter(|t| t.expires > now && t.expires <= now + 2 * TICKET_SECONDS)
}

pub fn seal_ask(key: &str, ask: &Ask) -> String {
    seal(key, ASK, ask)
}

pub fn open_ask(key: &str, sealed: &str, now: u64) -> Option<Ask> {
    open::<Ask>(key, ASK, sealed).filter(|a| a.expires > now && a.sessions.len() <= ASK_MAX)
}

pub fn seal_ask_face(key: &str, ask: &AskFace) -> String {
    seal(key, FACE, ask)
}

pub fn open_ask_face(key: &str, sealed: &str, now: u64) -> Option<AskFace> {
    open::<AskFace>(key, FACE, sealed).filter(|a| a.expires > now)
}

/// The number an activity knows a person by. Digits only: Discord's library
/// and samples read ids as numbers.
pub fn person_number(key: &str, app: &str, user: &str) -> String {
    let tag = mac(key, "zrzur-activity-person-v1", &format!("{app}:{user}")).finalize().into_bytes();
    let n = u64::from_be_bytes(tag[..8].try_into().expect("eight bytes"));
    format!("{}", 100_000_000_000_000_000 + n % 900_000_000_000_000_000)
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str = "a-key-for-tests-of-32-characters!!";

    fn ticket() -> Ticket {
        Ticket {
            app: "draw".into(),
            channel: "c".into(),
            session: "s".into(),
            person: "1".into(),
            name: "Lina".into(),
            id: "x".into(),
            expires: 1030,
            custom_id: None,
            referrer_id: None,
        }
    }

    #[test]
    fn a_ticket_opens_with_its_key_and_in_time_only() {
        let sealed = seal_ticket(KEY, &ticket());
        assert_eq!(open_ticket(KEY, &sealed, 1000), Some(ticket()));
        assert!(open_ticket(KEY, &sealed, 1030).is_none(), "too old");
        assert!(open_ticket(KEY, &sealed, 100).is_none(), "made for much later");
        assert!(open_ticket("another-key-for-tests-32-characters", &sealed, 1000).is_none());
        assert!(open_ticket("", &seal_ticket("", &ticket()), 1000).is_none(), "no key set");
        assert!(open_ask(KEY, &sealed, 1000).is_none(), "another kind");
        assert!(open_ask_face(KEY, &sealed, 1000).is_none(), "another kind");
        let ask = AskFace { app: "draw".into(), channel: "c".into(), session: "s".into(), person: "1".into(), expires: 1030 };
        let ask = seal_ask_face(KEY, &ask);
        assert!(open_ask_face(KEY, &ask, 1000).is_some() && open_ask_face(KEY, &ask, 1030).is_none());
        assert!(open_ask(KEY, &ask, 1000).is_none() && open_ticket(KEY, &ask, 1000).is_none());
        let (_, tag) = sealed.split_once('.').unwrap();
        let mut other = ticket();
        other.name = "Omar".into();
        let forged = format!("{}.{tag}", B64.encode(serde_json::to_vec(&other).unwrap()));
        assert!(open_ticket(KEY, &forged, 1000).is_none(), "changed");
        for bad in ["", ".", "a.b", "a"] {
            assert!(open_ticket(KEY, bad, 1000).is_none());
        }
    }

    #[test]
    fn people_have_another_number_in_every_activity() {
        let n = person_number(KEY, "draw", "u");
        assert_eq!(n, person_number(KEY, "draw", "u"));
        assert_ne!(n, person_number(KEY, "quiz", "u"));
        assert_ne!(n, person_number(KEY, "draw", "v"));
        assert!(n.len() == 18 && n.bytes().all(|b| b.is_ascii_digit()));
    }
}
