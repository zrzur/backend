//! What the API and the activities service (`crates/services/activities`)
//! tell each other. They share one key and nothing else: the service has no
//! database, and it never learns who a person is on this host, only a number
//! that is another one in every activity.
use base64::{engine::general_purpose::URL_SAFE_NO_PAD as B64, Engine as _};
use aes_gcm::{
    aead::{Aead as _, AeadCore as _, OsRng, Payload},
    Aes256Gcm, Nonce,
};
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

/// How long a link names who shared it
pub const REFERRER_SECONDS: u64 = 7 * 24 * 60 * 60;
/// Longest sealed one
pub const REFERRER_MAX: usize = 256;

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

/// The API's question to the service: what do the start page and its scripts
/// look like now? Only the service speaks to developers' servers.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AskPrint {
    pub app: String,
    /// (path in the activity's address, developer's address)
    pub ways: Vec<(String, String)>,
    pub expires: u64,
}

/// (path, fingerprint): the start page `/` first, then its scripts
pub type Print = Vec<(String, String)>;

/// Instead of a fingerprint: the page is another one each time it is asked for
pub const RESTLESS: &str = "restless";
/// Instead of a fingerprint: it does not come
pub const AWAY: &str = "away";

pub fn fingerprint(bytes: &[u8]) -> String {
    let mut print = Fingerprint::default();
    print.add(bytes);
    print.end()
}

/// The fingerprint of a file that comes in parts and is not kept
#[derive(Default)]
pub struct Fingerprint(Sha256);

impl Fingerprint {
    pub fn add(&mut self, bytes: &[u8]) {
        sha2::Digest::update(&mut self.0, bytes);
    }

    pub fn end(self) -> String {
        sha2::Digest::finalize(self.0).iter().map(|byte| format!("{byte:02x}")).collect()
    }
}

/// Largest picture of a person that is passed on
pub const FACE_BYTES: usize = 256 * 1024;

const TICKET: &str = "zrzur-activity-ticket-v1";
const ASK: &str = "zrzur-activity-ask-v1";
const FACE: &str = "zrzur-activity-face-v1";
const PRINT: &str = "zrzur-activity-print-v1";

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

/// Whether a session with this channel is the test version beside a published
/// activity: the API names its place `<channel>~<app>`
pub fn beside(channel: &str) -> bool {
    channel.contains('~')
}

pub fn seal_ask(key: &str, ask: &Ask) -> String {
    seal(key, ASK, ask)
}

pub fn open_ask(key: &str, sealed: &str, now: u64) -> Option<Ask> {
    open::<Ask>(key, ASK, sealed).filter(|a| a.expires > now && a.sessions.len() <= ASK_MAX)
}

fn referrer_cipher(key: &str) -> Option<Aes256Gcm> {
    // an unset key seals nothing
    let own = mac(key, "zrzur-activity-referrer-v1", "").finalize().into_bytes();
    (key.len() >= 32).then(|| <Aes256Gcm as aes_gcm::KeyInit>::new(&own))
}

/// Who shared a link into this activity: their number there, for the page of
/// whoever opens it. Closed, not only signed: a chat it stands in would else
/// tell which account has which number, and anybody could write another one.
pub fn seal_referrer(key: &str, app: &str, person: &str, now: u64) -> Option<String> {
    let nonce = Aes256Gcm::generate_nonce(&mut OsRng);
    let text = format!("{person}.{}", now + REFERRER_SECONDS);
    let closed = referrer_cipher(key)?.encrypt(&nonce, Payload { msg: text.as_bytes(), aad: app.as_bytes() }).ok()?;
    Some(B64.encode([nonce.as_slice(), &closed].concat()))
}

/// The number, if it was sealed here for this activity and is not too old
pub fn open_referrer(key: &str, app: &str, sealed: &str, now: u64) -> Option<String> {
    let bytes = B64.decode(sealed).ok().filter(|bytes| sealed.len() <= REFERRER_MAX && bytes.len() > 12)?;
    let (nonce, closed) = bytes.split_at(12);
    let text = referrer_cipher(key)?.decrypt(Nonce::from_slice(nonce), Payload { msg: closed, aad: app.as_bytes() }).ok()?;
    let text = String::from_utf8(text).ok()?;
    let (person, until) = text.split_once('.')?;
    (until.parse::<u64>().ok()? > now).then(|| person.to_owned())
}

pub fn seal_ask_print(key: &str, ask: &AskPrint) -> String {
    seal(key, PRINT, ask)
}

pub fn open_ask_print(key: &str, sealed: &str, now: u64) -> Option<AskPrint> {
    open::<AskPrint>(key, PRINT, sealed).filter(|a| a.expires > now)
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

/// A mark for the files of an activity's page: another one as soon as its
/// owner changed it, the team decided about it or it leads elsewhere, and the
/// same one for everybody. An app that keeps files knows by it when to forget
/// them; it says nothing else.
pub fn files_mark(key: &str, app: &str, revision: i64, ways: &[(String, String)]) -> String {
    let what = serde_json::to_string(&(app, revision, ways)).unwrap_or_default();
    mac(key, "zrzur-activity-files-v1", &what).finalize().into_bytes()[..16].iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str = "a-key-for-tests-of-32-characters!!";

    #[test]
    fn a_mark_changes_with_the_version_and_the_address() {
        let ways = |to: &str| vec![("/".to_owned(), to.to_owned())];
        let one = files_mark(KEY, "app", 1, &ways("https://a.org"));
        assert_eq!((one.len(), &one), (32, &files_mark(KEY, "app", 1, &ways("https://a.org"))));
        for other in [files_mark(KEY, "app", 2, &ways("https://a.org")), files_mark(KEY, "app", 1, &ways("https://b.org")), files_mark(KEY, "ap", 1, &ways("https://a.org"))] {
            assert_ne!(one, other);
        }
        assert!(beside("CHANNEL~APP") && !beside("CHANNEL"));
    }

    #[test]
    fn who_shared_a_link() {
        let sealed = seal_referrer(KEY, "app", "123456789012345678", 1000).unwrap();
        assert!(sealed.len() <= REFERRER_MAX && !sealed.contains("123456789012345678"));
        assert!(sealed.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b)), "fits into a link: {sealed}");
        // the number is not to be read out of it
        assert!(!String::from_utf8_lossy(&B64.decode(&sealed).unwrap()).contains("1234"));
        assert_ne!(sealed, seal_referrer(KEY, "app", "123456789012345678", 1000).unwrap());
        assert_eq!(open_referrer(KEY, "app", &sealed, 1001).as_deref(), Some("123456789012345678"));
        let mut other = sealed.clone().into_bytes();
        other[20] = if other[20] == b'A' { b'B' } else { b'A' };
        let other = String::from_utf8(other).unwrap();
        for (key, app, sealed, now) in [(KEY, "other", &sealed, 1001), (KEY, "app", &sealed, 1000 + REFERRER_SECONDS), ("another-key-of-more-than-32-characters", "app", &sealed, 1001), (KEY, "app", &other, 1001)] {
            assert_eq!(open_referrer(key, app, sealed, now), None);
        }
        assert_eq!(open_referrer(KEY, "app", "123456789012345678", 1001), None);
        assert_eq!(seal_referrer("short", "app", "1", 1000), None);
    }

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
