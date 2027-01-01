//! Activities of bots (proposal 0067, 4.5 and 7.4): the page is the
//! developer's, and everything it loads or says goes through here.
//!
//! Three things are strange to each other: the page, the developer's server
//! and us. The page reaches its own address and nothing else; the developer
//! learns a number and a name, no address and no account; we never connect to
//! an address inside. Who may be here is the API's decision, asked again and
//! again.
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use axum::{
    body::{Body, Bytes},
    extract::Request,
    http::{header::HeaderName, HeaderMap, HeaderValue, Method, StatusCode},
};
use futures::StreamExt as _;
use revolt_activity_ticket::{beside, open_ask_print, Fingerprint, Print, AWAY, RESTLESS,
    open_ticket, passing_key, seal_ask, seal_ask_face, Answer, Ask, AskFace, LaunchKey, Passed, Place, Ticket, FACE_BYTES, PASSED_SECONDS,
};
use tokio::sync::{watch, Semaphore};

use crate::{apps::{self, Apps}, cookie, now, page, plain, secret, Page};

mod names;
pub mod patient;
mod rules;
mod socket;
#[cfg(test)]
mod tests;

use names::Names;
use rules::Way;
pub use rules::seat_cookie;

/// How often the API is asked who is still there
const ASK_EVERY: Duration = Duration::from_secs(4);
/// Without an answer for this long nothing passes: no answer means no. The
/// seats rest until the API says again who may be here.
const PATIENCE: Duration = Duration::from_secs(20);
/// Without an answer for this long the seats are gone
const FORGOTTEN: Duration = Duration::from_secs(10 * 60);
/// After this the page has to be opened again
const LONGEST: Duration = Duration::from_secs(4 * 60 * 60);
/// Sessions in one question, so that one slow one holds up few
pub const ASK_ABOUT: usize = 20;
/// People in one question, unless one session has more
const ASK_PEOPLE: usize = 200;
/// Questions of one activity at once
const ASKS_OF_ONE: usize = 4;
const ASKS_AT_ONCE: usize = 16;
const MAX_SEATS: usize = 20_000;
const MAX_BODY: u64 = 5 << 20;
/// Of one person at once
const MAX_REQUESTS: usize = 64;
const MAX_SOCKETS: usize = 4;
/// No byte for this long: over
const STALLED: Duration = Duration::from_secs(15);

/// A fingerprint is made of so much of a file at most
const PRINTED: usize = 20 << 20;
/// Files looked at at once: 22 of them, each as slow as it may be, are done
/// within the two minutes the API waits
const PRINTS_AT_ONCE: usize = 5;
const ONE_PRINT: Duration = Duration::from_secs(20);
/// Where a file leads on to another one, so many times
const LED_ON: usize = 5;
/// Requests a minute of a person, a session and an activity
/// (a game in hundreds of small files loads at once)
const REQUESTS: [u32; 3] = [1500, 30_000, 120_000];

/// How much may pass, in bytes. The host sets these; everything is
/// counted on its way, whatever an answer says about its length.
#[derive(Clone, Copy)]
pub struct Limits {
    /// one file
    file: u64,
    /// one person in one activity in an hour, files and messages together.
    /// Opening it again gives nothing new
    person: u64,
    /// one activity in an hour, everywhere
    app: u64,
    /// all activities of this host in an hour; without a limit unless set
    host: u64,
}

impl Limits {
    /// `ACTIVITIES_FILE_MB`, `ACTIVITIES_PERSON_MB`, `ACTIVITIES_APP_GB`,
    /// `ACTIVITIES_HOST_GB`
    pub fn read(value: impl Fn(&str) -> Option<String>) -> Self {
        let of = |name, usual: u64, most: u64| value(name).and_then(|v| v.trim().parse().ok()).filter(|n| (1..=most).contains(n)).unwrap_or(usual);
        Self {
            file: of("ACTIVITIES_FILE_MB", 200, 2048) << 20,
            person: of("ACTIVITIES_PERSON_MB", 1024, 100 << 10) << 20,
            app: of("ACTIVITIES_APP_GB", 20, 100 << 10) << 30,
            host: match of("ACTIVITIES_HOST_GB", 0, 1 << 20) {
                0 => u64::MAX,
                gb => gb << 30,
            },
        }
    }

    /// As much as a session of 25 people, but never more than a quarter of
    /// what its activity has: one room cannot shut out the others
    fn session(&self) -> u64 {
        self.person.saturating_mul(25).min(self.app / 4)
    }
}

struct Spent {
    most: (u32, u64),
    /// since when, how much
    now: Mutex<((Instant, u32), (Instant, u64))>,
}

impl Spent {
    fn new(most: (u32, u64)) -> Self {
        Self { most, now: Mutex::new(((Instant::now(), 0), (Instant::now(), 0))) }
    }

    /// Whether there was still something left for it
    fn take(&self, requests: u32, bytes: u64) -> bool {
        let (minute, hour) = &mut *self.now.lock().unwrap();
        if minute.0.elapsed() > Duration::from_secs(60) {
            *minute = (Instant::now(), 0);
        }
        if hour.0.elapsed() > Duration::from_secs(3600) {
            *hour = (Instant::now(), 0);
        }
        minute.1 = minute.1.saturating_add(requests);
        hour.1 = hour.1.saturating_add(bytes);
        // an answer that is on its way is not cut because of later requests
        (requests == 0 || minute.1 <= self.most.0) && hour.1 <= self.most.1
    }

    fn old(&self) -> bool {
        self.now.lock().unwrap().1.0.elapsed() > Duration::from_secs(3600)
    }
}

/// What a person's traffic counts for: their own first, the host last
#[derive(Clone)]
struct Purse([Arc<Spent>; 4]);

/// Questions about who is still there: whole sessions, each question with
/// about as much work for the API
fn parts(sessions: HashMap<(String, String), usize>) -> Vec<Vec<(String, String)>> {
    let mut parts: Vec<Vec<_>> = vec![];
    let mut people = 0;
    for (session, count) in sessions {
        match parts.last_mut() {
            Some(part) if part.len() < ASK_ABOUT && people + count <= ASK_PEOPLE => {
                people += count;
                part.push(session);
            }
            _ => {
                people = count;
                parts.push(vec![session]);
            }
        }
    }
    parts
}

impl Purse {
    fn take(&self, requests: u32, bytes: u64) -> bool {
        // what a person is refused is not taken from the others
        self.0.iter().all(|spent| spent.take(requests, bytes))
    }
}

/// A person in an activity, from the ticket until they leave
#[derive(Clone)]
struct Guest {
    ticket: Arc<Ticket>,
    server: String,
    /// Told to the page instead of the channel, in a private chat
    room: Option<String>,
    /// For the app that keeps files of the page: which version they are of
    files: String,
    lang: String,
    platform: &'static str,
    /// the app in a browser that shows it in a frame; none: the desktop app
    app: Option<String>,
    ways: Arc<[Way]>,
    purse: Purse,
    requests: Arc<Semaphore>,
    sockets: Arc<Semaphore>,
    /// ends when the seat is taken away
    here: watch::Receiver<()>,
}

struct Seat {
    guest: Guest,
    since: Instant,
    /// the last time the API said they may be here
    heard: Instant,
    /// dropped with the seat: everything of this person that runs then ends.
    /// None while the seat rests
    there: Option<watch::Sender<()>>,
}

pub struct Gate {
    /// `.example.org` or `.localhost:14710`: what follows the bot's id
    zone: String,
    secure: bool,
    api: String,
    key: String,
    /// `localhost` as a target; never on a host others can reach
    local: bool,
    signer: LaunchKey,
    /// by the secret in the person's cookie
    seats: Mutex<HashMap<String, Seat>>,
    /// tickets already used, until they are too old anyway
    used: Mutex<HashMap<String, u64>>,
    spent: Mutex<HashMap<String, Arc<Spent>>>,
    /// where developers' servers are
    names: Arc<Names>,
    limits: Limits,
    /// the apps that may show an activity in a frame
    apps: Arc<Apps>,
    /// everything the API is asked at once
    asks: Semaphore,
    /// of these, by activity
    asks_of: Mutex<HashMap<String, Arc<Semaphore>>>,
    /// sessions the API is being asked about now
    asking: Mutex<HashSet<String>>,
    /// to the API
    inside: reqwest::Client,
    /// to developers: connects to public addresses only
    outside: reqwest::Client,
}


/// What follows `/?` when a page starts
fn start_query(session: &str, platform: &str, room: &str, server: &str, lang: &str) -> String {
    format!("frame_id={}&instance_id={session}&platform={platform}&channel_id={room}&guild_id={server}&lang={lang}", &secret()[..16])
}

/// An id like those of our database, `before` milliseconds old
fn made_up_id(before: u64) -> String {
    let id = u128::from(now() * 1000 - before) << 80 | u128::from(rand::random::<u64>()) << 16 | u128::from(rand::random::<u16>());
    (0..26).rev().map(|at| b"0123456789ABCDEFGHJKMNPQRSTVWXYZ"[(id >> (5 * at)) as usize & 31] as char).collect()
}

/// Our page around the developer's page. It passes messages on and holds no
/// secret: the page inside could reach it, so the app believes neither.
fn wrapper(guest: &Guest) -> Page {
    let nonce = secret();
    let word = |text: &str| text.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-').collect::<String>();
    let plain = |text: &str| text.chars().filter(|c| c.is_ascii_alphanumeric() || "._~-".contains(*c)).collect::<String>();
    let link: String = [("custom_id", &guest.ticket.custom_id), ("referrer_id", &guest.ticket.referrer_id)]
        .into_iter()
        .filter_map(|(name, value)| Some(format!("&amp;{name}={}", plain(value.as_ref()?))))
        .collect();
    let body = format!(
        r#"<!doctype html><html lang="en"><meta charset="utf-8"><title>activity</title><style>html,body,iframe{{margin:0;width:100%;height:100%;border:0;display:block;overflow:hidden;background:#0a0b12}}</style><iframe id="f" src="/?{}{link}"></iframe><script nonce="{nonce}">
{}
</script></html>"#,
        start_query(
            &word(&guest.ticket.session),
            guest.platform,
            &word(guest.room.as_deref().unwrap_or(&guest.ticket.channel)),
            &word(&guest.server),
            &word(&guest.lang),
        )
        .replace('&', "&amp;"),
        apps::messenger(guest.app.as_deref()),
    );
    let csp = format!("default-src 'none'; script-src 'nonce-{nonce}'; style-src 'unsafe-inline'; frame-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors {}; webrtc 'block'; sandbox allow-scripts allow-same-origin allow-forms allow-pointer-lock", guest.app.as_deref().unwrap_or("'none'"));
    let mut page = page(StatusCode::OK, "text/html; charset=utf-8", body, &csp);
    with_gamepad(&mut page);
    // only here, where no developer has a word
    if (8..=64).contains(&guest.files.len()) && guest.files.bytes().all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b)) {
        page.headers_mut().insert("x-zrzur-files", HeaderValue::from_str(&guest.files).expect("plain text"));
    }
    page
}

/// Only for the pages of bots: a game may read the controller. Our page around
/// it has to allow it too.
fn with_gamepad(page: &mut Page) {
    let policy = crate::POLICY.replace("gamepad=()", "gamepad=(self)");
    page.headers_mut().insert("permissions-policy", HeaderValue::from_str(&policy).expect("plain text"));
}

/// For the developer who tries it: which end to look at. Not the address:
/// players read this too
fn why_silent(error: &reqwest::Error) -> &'static str {
    let mut said = String::new();
    let mut next: Option<&dyn std::error::Error> = Some(error);
    while let Some(one) = next {
        said += &one.to_string().to_ascii_lowercase();
        next = one.source();
    }
    if said.contains("certificate") {
        "the activity's server has no valid certificate for its name"
    } else if error.is_timeout() {
        "the activity's server took too long to answer"
    } else if error.is_connect() {
        "the activity's server takes no connection: is it running, and reachable from outside?"
    } else {
        "the activity's server does not answer"
    }
}

fn too_large(most: u64) -> Page {
    let mut page = plain(StatusCode::BAD_GATEWAY, "");
    *page.body_mut() = Body::from(format!("this file is larger than {} MB, the most an activity may load in one piece: split it", most >> 20));
    page
}

fn text<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|value| value.to_str().ok())
}

impl Gate {
    /// `address` has been checked: `https://{app}.<zone>`, or a local one.
    pub fn new(address: &str, api: &str, key: &str, local: bool, limits: Limits, apps: Arc<Apps>) -> Self {
        let address = address.trim_end_matches('/').to_ascii_lowercase();
        let zone = address.split_once("{app}").map_or("", |(_, zone)| zone).to_owned();
        let on_this_computer = zone.split(':').next().is_some_and(|host| host.ends_with(".localhost"));
        let local = local && on_this_computer;
        let client = || {
            reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).no_proxy().connect_timeout(Duration::from_secs(5))
        };
        let names = Arc::new(Names::new(local));
        Self {
            zone,
            secure: address.starts_with("https://"),
            api: api.trim_end_matches('/').to_owned(),
            key: key.to_owned(),
            local,
            signer: passing_key(key),
            seats: Mutex::default(),
            used: Mutex::default(),
            spent: Mutex::default(),
            names: names.clone(),
            limits,
            apps,
            asks: Semaphore::new(ASKS_AT_ONCE),
            asks_of: Mutex::default(),
            asking: Mutex::default(),
            inside: client().timeout(Duration::from_secs(5)).build().expect("client"),
            outside: client()
                .dns_resolver(names)
                .https_only(!local)
                // sockets need it, and one page can't slow down another
                .http1_only()
                .tcp_nodelay(true)
                .read_timeout(Duration::from_secs(30))
                .pool_idle_timeout(Duration::from_secs(30))
                .pool_max_idle_per_host(32)
                .no_gzip()
                .no_brotli()
                .no_zstd()
                .no_deflate()
                .build()
                .expect("client"),
        }
    }

    /// The bot whose address this is, if it has the form of one
    pub fn app(&self, host: &str) -> Option<String> {
        let id = host.strip_suffix(&self.zone).filter(|_| !self.zone.is_empty())?;
        (id.len() == 26 && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())).then(|| id.to_ascii_uppercase())
    }

    fn origin(&self, app: &str) -> String {
        format!("{}://{}", if self.secure { "https" } else { "http" }, self.host(app))
    }

    fn host(&self, app: &str) -> String {
        format!("{}{}", app.to_ascii_lowercase(), self.zone)
    }

    /// A question to the API; `None`: no answer. `Some(None)`: a no
    async fn ask<T: serde::de::DeserializeOwned>(&self, what: &str, app: &str, sessions: Vec<(String, String)>) -> Option<Option<T>> {
        let ask = seal_ask(&self.key, &Ask { app: app.into(), sessions, expires: now() + 30 });
        let r = self.inside.post(format!("{}/activities/{what}", self.api)).body(ask).send().await.ok()?;
        match r.status().as_u16() {
            200 => r.json().await.ok().map(Some),
            400 | 403 | 404 => Some(None),
            _ => None,
        }
    }

    /// The picture of a person in the same session
    async fn face(&self, guest: &Guest, person: &str) -> Page {
        let nobody = || plain(StatusCode::NOT_FOUND, "no picture");
        if person.is_empty() || person.len() > 20 || !person.bytes().all(|b| b.is_ascii_digit()) {
            return nobody();
        }
        if !guest.purse.take(1, 0) {
            return plain(StatusCode::TOO_MANY_REQUESTS, "too much at once");
        }
        let Ok(_place) = guest.requests.clone().try_acquire_owned() else { return plain(StatusCode::TOO_MANY_REQUESTS, "too much at once") };
        let ticket = &guest.ticket;
        let ask = AskFace {
            app: ticket.app.clone(),
            channel: ticket.channel.clone(),
            session: ticket.session.clone(),
            person: person.to_owned(),
            expires: now() + 30,
        };
        let sent = self.inside.post(format!("{}/activities/avatar", self.api)).body(seal_ask_face(&self.key, &ask)).send().await;
        let mut r = match sent {
            Ok(r) if r.status().as_u16() == 200 => r,
            Ok(r) if matches!(r.status().as_u16(), 400..=499) => return nobody(),
            _ => return plain(StatusCode::BAD_GATEWAY, "try again"),
        };
        let kind = match r.headers().get("content-type").and_then(|v| v.to_str().ok()) {
            Some("image/webp") => "image/webp",
            Some("image/png") => "image/png",
            Some("image/jpeg") => "image/jpeg",
            _ => return nobody(),
        };
        let mut bytes = vec![];
        while let Ok(Some(part)) = r.chunk().await {
            if bytes.len() + part.len() > FACE_BYTES {
                return nobody();
            }
            bytes.extend_from_slice(&part);
        }
        if !guest.purse.take(0, bytes.len() as u64) {
            return plain(StatusCode::TOO_MANY_REQUESTS, "too much at once");
        }
        let mut page = page(StatusCode::OK, kind, bytes, "default-src 'none'; sandbox");
        page.headers_mut().insert("cache-control", HeaderValue::from_static("private, max-age=300"));
        page.headers_mut().insert("vary", HeaderValue::from_static("cookie"));
        page
    }

    /// Takes a ticket for a seat
    async fn sit(&self, app: &str, query: &str, shown_by: Option<String>) -> Result<String, Page> {
        let of = |name: &str| query.split('&').find_map(|part| part.strip_prefix(name)?.strip_prefix('='));
        let no = || plain(StatusCode::FORBIDDEN, "this ticket is used or too old");
        let ticket = open_ticket(&self.key, of("ticket").unwrap_or(""), now()).filter(|t| t.app == app).ok_or_else(no)?;
        {
            let mut used = self.used.lock().unwrap();
            used.retain(|_, until| *until > now());
            if used.insert(ticket.id.clone(), ticket.expires).is_some() {
                return Err(no());
            }
        }
        let since = Instant::now();
        let session = vec![(ticket.channel.clone(), ticket.session.clone())];
        let place: Place = match self.ask("place", app, session).await {
            Some(Some(place)) => place,
            Some(None) => return Err(plain(StatusCode::FORBIDDEN, "this session is over")),
            None => return Err(plain(StatusCode::BAD_GATEWAY, "try again")),
        };
        let Some(ways) = rules::ways(&place, self.local) else { return Err(plain(StatusCode::BAD_GATEWAY, "this activity has no good address")) };

        let purse = {
            let mut spent = self.spent.lock().unwrap();
            let mut of = |key: String, most| spent.entry(key).or_insert_with(|| Arc::new(Spent::new(most))).clone();
            Purse([
                // of the person, not of the seat: opening it again gives nothing new
                of(format!("p:{app}:{}", ticket.person), (REQUESTS[0], self.limits.person)),
                of(format!("s:{}", ticket.session), (REQUESTS[1], self.limits.session())),
                of(format!("a:{app}"), (REQUESTS[2], self.limits.app)),
                of("host".to_owned(), (u32::MAX, self.limits.host)),
            ])
        };
        let lang = of("lang").filter(|l| (2..=12).contains(&l.len()) && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'));
        let (there, here) = watch::channel(());
        let guest = Guest {
            server: place.server,
            room: place.room,
            files: place.files,
            lang: lang.unwrap_or("en").to_owned(),
            platform: if of("platform") == Some("mobile") { "mobile" } else { "desktop" },
            app: shown_by,
            ways: ways.into(),
            purse,
            requests: Arc::new(Semaphore::new(MAX_REQUESTS)),
            sockets: Arc::new(Semaphore::new(MAX_SOCKETS)),
            here,
            ticket: Arc::new(ticket),
        };
        let mut seats = self.seats.lock().unwrap();
        // one seat per person and session: a new one takes the old one's place
        seats.retain(|_, s| s.guest.ticket.session != guest.ticket.session || s.guest.ticket.person != guest.ticket.person);
        if seats.len() >= MAX_SEATS {
            return Err(plain(StatusCode::SERVICE_UNAVAILABLE, "too many people"));
        }
        let id = secret();
        seats.insert(id.clone(), Seat { guest, since, heard: since, there: Some(there) });
        Ok(id)
    }

    fn guest(&self, app: &str, headers: &HeaderMap) -> Result<Guest, Page> {
        let seats = self.seats.lock().unwrap();
        match cookie(headers).and_then(|id| seats.get(id)).filter(|seat| seat.guest.ticket.app == app) {
            Some(seat) if seat.there.is_some() => Ok(seat.guest.clone()),
            Some(_) => Err(plain(StatusCode::SERVICE_UNAVAILABLE, "nobody can say who is here: try again soon")),
            None => Err(plain(StatusCode::FORBIDDEN, "no seat in this session")),
        }
    }

    /// Takes the seats of those the API does not name any more in a session
    /// it was asked about. Whoever sat down after the question was asked is
    /// not in the answer yet.
    fn keep_only(&self, app: &str, asked: Instant, about: &[(String, String)], answer: &Answer) {
        self.seats.lock().unwrap().retain(|_, seat| {
            let ticket = &seat.guest.ticket;
            let concerned = ticket.app == app
                && seat.since < asked
                && about.iter().any(|(_, session)| *session == ticket.session)
                && !answer.failed.contains(&ticket.session);
            if !concerned {
                return true;
            }
            let stays = answer.sessions.iter().any(|(id, people)| *id == ticket.session && people.contains(&ticket.person));
            seat.heard = asked;
            // an answer that took too long wakes nobody
            if stays && seat.there.is_none() && asked.elapsed() < PATIENCE {
                let (there, here) = watch::channel(());
                (seat.there, seat.guest.here) = (Some(there), here);
            }
            stays
        });
    }

    /// The turns of one activity to ask who is still there
    fn turns_of(&self, app: &str) -> Arc<Semaphore> {
        let mut all = self.asks_of.lock().unwrap();
        all.retain(|_, turns| Arc::strong_count(turns) > 1);
        all.entry(app.to_owned()).or_insert_with(|| Arc::new(Semaphore::new(ASKS_OF_ONE))).clone()
    }

    /// Asks about every session that is not being asked about already; each
    /// answer counts as soon as it is there
    async fn look(&self) {
        // by activity: a session, and how many people of it are here
        let mut sessions: HashMap<String, HashMap<(String, String), usize>> = HashMap::new();
        {
            let mut asking = self.asking.lock().unwrap();
            for seat in self.seats.lock().unwrap().values() {
                let ticket = &seat.guest.ticket;
                if !asking.contains(&ticket.session) {
                    *sessions.entry(ticket.app.clone()).or_default().entry((ticket.channel.clone(), ticket.session.clone())).or_default() += 1;
                }
            }
            asking.extend(sessions.values().flat_map(HashMap::keys).map(|(_, session)| session.clone()));
        }
        let questions = sessions.into_iter().flat_map(|(app, sessions)| {
            parts(sessions).into_iter().map(|part| (app.clone(), part)).collect::<Vec<_>>()
        });
        let questions = questions.map(|(app, about)| async move {
            let answer = {
                // first its own turn, so that a large activity takes no place
                // from the others while it waits
                let own = self.turns_of(&app);
                let _own = own.acquire().await;
                let _turn = self.asks.acquire().await;
                let asked = Instant::now();
                self.ask::<Answer>("still_there", &app, about.clone()).await.map(|answer| (asked, answer))
            };
            match answer {
                // a no to the whole question: nothing of it runs
                Some((asked, answer)) => self.keep_only(&app, asked, &about, &answer.unwrap_or_default()),
                None => println!("the API does not answer"),
            }
            self.asking.lock().unwrap().retain(|session| !about.iter().any(|(_, s)| s == session));
        });
        futures::future::join_all(questions).await;
    }

    /// Seats nothing good was heard about for too long rest, then go, and so
    /// do the oldest
    fn sweep(&self) {
        self.seats.lock().unwrap().retain(|_, seat| {
            if seat.heard.elapsed() >= PATIENCE {
                seat.there = None;
            }
            seat.heard.elapsed() < FORGOTTEN && seat.since.elapsed() < LONGEST
        });
        self.spent.lock().unwrap().retain(|_, spent| Arc::strong_count(spent) > 1 || !spent.old());
    }

    pub async fn watch_seats(self: Arc<Self>) {
        loop {
            tokio::time::sleep(ASK_EVERY).await;
            self.sweep();
            // a slow answer does not hold up the next round
            let gate = self.clone();
            tokio::spawn(async move { gate.look().await });
        }
    }

    /// The statement that goes with a request to the developer
    fn passed(&self, ticket: &Ticket, method: &Method, url: &reqwest::Url) -> HeaderValue {
        let now = now();
        let statement = self.signer.sign_passed(&Passed {
            iss: self.origin(&ticket.app),
            aud: ticket.app.clone(),
            sub: ticket.person.clone(),
            session: ticket.session.clone(),
            method: method.to_string(),
            path: url.query().map_or_else(|| url.path().to_owned(), |query| format!("{}?{query}", url.path())),
            iat: now,
            exp: now + PASSED_SECONDS,
        });
        HeaderValue::from_str(&statement).expect("plain text")
    }

    /// Somebody who does not exist, to look at a page as a person would get
    /// it: another one each time, so that nobody can be shown a better page
    fn visitor(app: &str) -> Ticket {
        Ticket {
            app: app.to_owned(),
            person: (100_000_000_000_000_000 + rand::random::<u64>() % 900_000_000_000_000_000).to_string(),
            session: made_up_id(rand::random::<u64>() % 60_000),
            channel: String::new(),
            name: String::new(),
            id: String::new(),
            expires: 0,
            custom_id: None,
            referrer_id: None,
        }
    }

    /// The fingerprint of one file of a developer's server, and the file
    /// itself if it is a page
    async fn read(&self, visitor: &Ticket, ways: &[rules::Way], path: &str, is_page: bool) -> Option<(String, Vec<u8>)> {
        let mut path = path.to_owned();
        let look = async {
            for _ in 0..LED_ON {
                let (bare, query) = path.split_once('?').map_or((path.as_str(), None), |(path, query)| (path, Some(query)));
                let url = rules::lead(ways, bare, query).filter(|_| rules::good_path(bare))?;
                if !self.names.find(&visitor.app, url.host_str().unwrap_or_default()).await {
                    return None;
                }
                let headers = self.headers(visitor, &Method::GET, &url, &rules::as_a_browser(is_page, now()));
                let mut r = self.outside.get(url.clone()).headers(headers).send().await.ok()?;
                if r.status().is_redirection() {
                    // as the browser does with what `pass` answers
                    path = rules::lead_back(ways, &url, r.headers().get("location")?.to_str().ok()?)?;
                    continue;
                }
                if !r.status().is_success() {
                    return None;
                }
                let (mut print, mut left, mut all) = (Fingerprint::default(), PRINTED, vec![]);
                while let Some(part) = r.chunk().await.ok()? {
                    let part = &part[..part.len().min(left)];
                    print.add(part);
                    if is_page {
                        all.extend_from_slice(part);
                    }
                    left -= part.len();
                    if left == 0 {
                        break;
                    }
                }
                return Some((print.end(), all));
            }
            None
        };
        tokio::time::timeout(ONE_PRINT, look).await.ok()?
    }

    /// What the API asks once a day: fingerprints of the start page and its
    /// scripts, so that the team sees when a published page became another one
    async fn print(&self, app: &str, body: Body) -> Page {
        let ask = axum::body::to_bytes(body, 32 * 1024).await.ok().and_then(|body| open_ask_print(&self.key, std::str::from_utf8(&body).ok()?, now()));
        let Some(ask) = ask.filter(|ask| ask.app == app) else { return plain(StatusCode::FORBIDDEN, "not for you") };
        let place = Place { server: String::new(), room: None, files: String::new(), ways: ask.ways };
        let Some(ways) = rules::ways(&place, self.local) else { return plain(StatusCode::BAD_REQUEST, "not mapped") };
        const YEAR: u64 = 365 * 24 * 60 * 60 * 1000;
        let start = async |visitor: &Ticket| {
            let place = || made_up_id(rand::random::<u64>() % YEAR);
            let path = format!("/?{}", start_query(&visitor.session, "desktop", &place(), &place(), "en"));
            self.read(visitor, &ways, &path, true).await
        };
        // two people at once: what is made for each of them differs
        let (one, two) = (Self::visitor(app), Self::visitor(app));
        let (Some(first), Some(again)) = tokio::join!(start(&one), start(&two)) else {
            // a word of its own: a 502 may be that of a proxy before us
            return plain(StatusCode::FAILED_DEPENDENCY, "no start page");
        };
        let same = if first.0 == again.0 { first.0 } else { RESTLESS.to_owned() };
        let mut parts: Print = vec![("/".to_owned(), same)];
        let scripts = futures::stream::iter(rules::scripts(&String::from_utf8_lossy(&first.1))).map(|path| async {
            let print = self.read(&one, &ways, &path, false).await.map_or_else(|| AWAY.to_owned(), |(print, _)| print);
            (path, print)
        });
        parts.extend(scripts.buffered(PRINTS_AT_ONCE).collect::<Vec<_>>().await);
        page(StatusCode::OK, "application/json", serde_json::to_string(&parts).expect("plain data"), "default-src 'none'; sandbox")
    }

    /// The headers a developer's server gets: made anew, never copied whole
    fn headers(&self, ticket: &Ticket, method: &Method, url: &reqwest::Url, from: &HeaderMap) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for name in rules::PASS_ON {
            // a page comes as it is, for people as for the daily look, which
            // has to read it: a server cannot tell the two apart by this
            if name == "accept-encoding" && rules::for_a_page(from) {
                continue;
            }
            if let Some(value) = from.get(name) {
                headers.insert(HeaderName::from_static(name), value.clone());
            }
        }
        if let Ok(own) = HeaderValue::from_str(&rules::other_cookies(from))
            && !own.is_empty()
        {
            headers.insert("cookie", own);
        }
        headers.insert("x-zrzur-gateway", self.passed(ticket, method, url));
        headers
    }

    pub async fn serve(self: Arc<Self>, app: String, req: Request) -> Page {
        let (mut parts, body) = req.into_parts();
        let headers = parts.headers.clone();
        let (method, path) = (parts.method.clone(), parts.uri.path().to_owned());
        if !rules::good_path(&path) {
            return plain(StatusCode::BAD_REQUEST, "an odd path");
        }
        // a program that stays behind would replace our rules
        if headers.contains_key("service-worker") || text(&headers, "sec-fetch-dest") == Some("serviceworker") {
            return plain(StatusCode::FORBIDDEN, "no service workers");
        }
        if path == "/.zrzur/keys" && method == Method::GET {
            return page(StatusCode::OK, "application/json", self.signer.jwks().to_string(), "default-src 'none'; sandbox");
        }
        if path == "/.zrzur/start" && method == Method::GET {
            let Ok(shown_by) = self.apps.opens(&headers) else { return plain(StatusCode::FORBIDDEN, "not in this frame") };
            let framed = shown_by.is_some();
            let id = match self.sit(&app, parts.uri.query().unwrap_or(""), shown_by).await {
                Ok(id) => id,
                Err(no) => return no,
            };
            let mut r = page(StatusCode::SEE_OTHER, "text/plain; charset=utf-8", "", "default-src 'none'; sandbox");
            r.headers_mut().insert("location", HeaderValue::from_static("/.zrzur/frame"));
            r.headers_mut().insert("set-cookie", HeaderValue::from_str(&rules::seat_cookie(&id, framed)).expect("plain text"));
            let test = self.seats.lock().unwrap().get(&id).is_some_and(|seat| beside(&seat.guest.ticket.channel));
            if test {
                // the same origin as the published one: no file of that may
                // be taken for one of the new version
                r.headers_mut().insert("clear-site-data", HeaderValue::from_static("\"cache\""));
            }
            return r;
        }
        if path == "/.zrzur/print" && method == Method::POST {
            return self.print(&app, body).await;
        }
        let guest = match self.guest(&app, &headers) {
            Ok(guest) => guest,
            Err(no) => return no,
        };
        if guest.app.is_some() && !apps::from_the_page(&method, &headers, &self.origin(&app), path == "/.zrzur/frame") {
            return plain(StatusCode::FORBIDDEN, "foreign origin");
        }
        if path == "/.zrzur/frame" && method == Method::GET {
            return wrapper(&guest);
        }
        if let Some(person) = path.strip_prefix("/.zrzur/avatar/") {
            if method != Method::GET || text(&headers, "sec-fetch-site").is_some_and(|site| site != "same-origin") {
                return plain(StatusCode::FORBIDDEN, "only for the page itself");
            }
            return self.face(&guest, person).await;
        }
        if path == "/.zrzur" || path.starts_with("/.zrzur/") {
            return plain(StatusCode::NOT_FOUND, "nothing here");
        }
        // only the page itself speaks here, no other site in its name
        let origin = headers.get("origin");
        let own = origin.is_some_and(|value| value.as_bytes() == self.origin(&app).as_bytes());
        let socket = headers.contains_key("upgrade");
        if (origin.is_some() || socket) && !own || text(&headers, "sec-fetch-site").is_some_and(|site| !matches!(site, "same-origin" | "none")) {
            return plain(StatusCode::FORBIDDEN, "foreign origin");
        }
        if !matches!(method, Method::GET | Method::HEAD | Method::POST | Method::PUT | Method::PATCH | Method::DELETE) {
            return plain(StatusCode::METHOD_NOT_ALLOWED, "not this way");
        }
        if !guest.purse.take(1, 0) {
            return plain(StatusCode::TOO_MANY_REQUESTS, "too many requests in a minute, or too many bytes in an hour");
        }
        let Some(url) = rules::lead(&guest.ways, &path, parts.uri.query()) else { return plain(StatusCode::NOT_FOUND, "not mapped") };
        if socket {
            return socket::open(self, guest, url, &mut parts).await;
        }
        self.pass(guest, method, url, &headers, body).await
    }

    async fn pass(&self, guest: Guest, method: Method, url: reqwest::Url, headers: &HeaderMap, body: Body) -> Page {
        let Ok(place) = guest.requests.clone().try_acquire_owned() else { return plain(StatusCode::TOO_MANY_REQUESTS, "too much at once") };
        let length = match rules::length(headers) {
            Ok(length) if length.unwrap_or(0) > MAX_BODY => return plain(StatusCode::PAYLOAD_TOO_LARGE, "too large"),
            Ok(length) => length,
            Err(code) => return plain(code, "which length?"),
        };
        if !self.names.find(&guest.ticket.app, url.host_str().unwrap_or_default()).await {
            return plain(StatusCode::BAD_GATEWAY, "the activity's server has no address");
        }
        let mut out = self.outside.request(method.clone(), url.clone()).headers(self.headers(&guest.ticket, &method, &url, headers));
        if length.is_some_and(|l| l > 0) || headers.contains_key("transfer-encoding") {
            out = out.body(reqwest::Body::wrap(Alone(Mutex::new(Body::from_stream(limited(body.into_data_stream(), MAX_BODY, &guest))))));
        }
        let mut here = guest.here.clone();
        let sent = tokio::select! {
            sent = out.send() => sent,
            _ = here.changed() => return plain(StatusCode::FORBIDDEN, "no seat in this session"),
        };
        let r = match sent {
            Ok(r) => r,
            Err(error) => return plain(StatusCode::BAD_GATEWAY, why_silent(&error)),
        };

        let status = StatusCode::from_u16(r.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
        // said here only so that the page gets an answer; what counts is what comes
        if r.content_length().max(rules::whole(r.headers())).is_some_and(|l| l > self.limits.file) {
            return too_large(self.limits.file);
        }
        let mut back = HeaderMap::new();
        if status.is_redirection() && status != StatusCode::NOT_MODIFIED {
            // the browser follows, and so comes through here again
            let to = r.headers().get("location").and_then(|v| v.to_str().ok()).and_then(|to| rules::lead_back(&guest.ways, &url, to));
            let Some(to) = to.and_then(|to| HeaderValue::from_str(&to).ok()) else { return plain(StatusCode::BAD_GATEWAY, "it leads outside") };
            back.insert("location", to);
        }
        // and none of the new version for one of the published one
        let kept = if beside(&guest.ticket.channel) { HeaderValue::from_static("no-store") } else { rules::kept_by_nobody_else(r.headers()) };
        back.insert("cache-control", kept);
        back.insert("vary", rules::by_person(r.headers()));
        for name in rules::PASS_BACK {
            if let Some(value) = r.headers().get(name) {
                back.insert(HeaderName::from_static(name), value.clone());
            }
        }
        for value in r.headers().get_all("set-cookie").iter().take(20) {
            if let Some(own) = value.to_str().ok().and_then(|cookie| rules::own_cookie(cookie, guest.app.is_some())).and_then(|own| HeaderValue::from_str(&own).ok()) {
                back.append("set-cookie", own);
            }
        }
        let answer = limited(Body::new(axum::http::Response::from(r).into_body()).into_data_stream(), self.limits.file, &guest).map(move |part| {
            // the person's place is taken until the last byte
            let _held = &place;
            part
        });
        let host = self.host(&guest.ticket.app);
        let rules = rules::page_rules(&host, self.secure, guest.app.as_deref());
        let mut page = page(status, "application/octet-stream", Body::from_stream(answer), &rules);
        with_gamepad(&mut page);
        crate::with_live_connections(&mut page, &format!("{}://{host}", if self.secure { "wss" } else { "ws" }));
        for name in back.keys() {
            page.headers_mut().remove(name);
        }
        page.headers_mut().extend(back);
        page
    }
}

/// A body the client can share between threads; only one ever reads it
struct Alone(Mutex<Body>);

impl http_body::Body for Alone {
    type Data = Bytes;
    type Error = axum::Error;

    fn poll_frame(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Result<http_body::Frame<Bytes>, axum::Error>>> {
        std::pin::Pin::new(self.get_mut().0.get_mut().expect("one reader")).poll_frame(cx)
    }
}

/// Bytes on their way: counted, never waited for too long, and over when the
/// person is
fn limited<E: std::fmt::Display>(
    stream: impl futures::Stream<Item = Result<Bytes, E>> + Send + 'static,
    most: u64,
    guest: &Guest,
) -> impl futures::Stream<Item = std::io::Result<Bytes>> + Send + 'static {
    let (purse, here) = (guest.purse.clone(), guest.here.clone());
    let start = (Box::pin(stream), 0u64, false);
    futures::stream::unfold(start, move |(mut stream, got, over)| {
        let (purse, mut here) = (purse.clone(), here.clone());
        async move {
            if over {
                return None;
            }
            let end = |stream, why: &str| Some((Err(std::io::Error::other(why.to_owned())), (stream, got, true)));
            let next = tokio::select! {
                next = tokio::time::timeout(STALLED * 2, stream.next()) => next,
                _ = here.changed() => return end(stream, "the session is over"),
            };
            let bytes = match next {
                Ok(None) => return None,
                Ok(Some(Ok(bytes))) => bytes,
                Ok(Some(Err(error))) => return end(stream, &error.to_string()),
                Err(_) => return end(stream, "too slow"),
            };
            let got = got + bytes.len() as u64;
            if got > most || !purse.take(0, bytes.len() as u64) {
                return end(stream, "too much");
            }
            Some((Ok(bytes), (stream, got, false)))
        }
    })
}
