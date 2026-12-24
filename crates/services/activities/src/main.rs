//! The activities service (proposal 0067): the only address an activity's
//! page can reach. It serves our reviewed pages and runs their games.
//!
//! It has no database and no secret of the platform except the key it shares
//! with the API. A person gets in with a ticket from the API, once, and is
//! put out within seconds of leaving the voice room. For the first version
//! only our own activities are served; nothing is forwarded to anybody.
use std::{collections::HashMap, net::{Ipv4Addr, SocketAddr}, sync::{Arc, Mutex}, time::{Duration, Instant, SystemTime, UNIX_EPOCH}};

use axum::{
    Router,
    body::Body,
    extract::{FromRequestParts, Request, State, WebSocketUpgrade, ws::{Message, WebSocket}},
    http::{HeaderMap, HeaderName, HeaderValue, Method, Response, StatusCode},
};
use futures::{SinkExt as _, StreamExt as _};
use revolt_activity_ticket::{ASK_MAX, Answer, Ask, Ticket, open_ticket, seal_ask};
use tokio::sync::mpsc;

mod draw;
use draw::{Game, Player, QUEUE};

const APP: &str = "draw";
const COOKIE: &str = "__Host-zrzur-activity";
/// How often the API is asked who is still there
const ASK_EVERY: Duration = Duration::from_secs(3);
/// Without an answer for this long everybody is out: no answer means no
const PATIENCE: Duration = Duration::from_secs(20);
const MAX_SEATS: usize = 20_000;
/// Messages a second from one page, and at once
const PACE: f32 = 60.;
const BURST: f32 = 120.;
const POLICY: &str = "accelerometer=(), ambient-light-sensor=(), autoplay=(self), bluetooth=(), browsing-topics=(), camera=(), clipboard-read=(), clipboard-write=(), display-capture=(), fullscreen=(), geolocation=(), gyroscope=(), hid=(), identity-credentials-get=(), idle-detection=(), keyboard-map=(), local-fonts=(), magnetometer=(), microphone=(), midi=(), otp-credentials=(), payment=(), picture-in-picture=(), publickey-credentials-create=(), publickey-credentials-get=(), screen-wake-lock=(), serial=(), storage-access=(), usb=(), window-management=(), xr-spatial-tracking=()";

/// The reviewed files, part of the program: no path ever reaches the disk
fn file(path: &str) -> Option<(&'static str, &'static str)> {
    Some(match path {
        "/" | "/index.html" => ("text/html; charset=utf-8", include_str!("../draw/index.html")),
        "/style.css" => ("text/css; charset=utf-8", include_str!("../draw/style.css")),
        "/game.js" => ("text/javascript; charset=utf-8", include_str!("../draw/game.js")),
        "/activities.js" => ("text/javascript; charset=utf-8", include_str!("../draw/activities.js")),
        _ => return None,
    })
}

struct Seat {
    ticket: Ticket,
    since: Instant,
}

struct Service {
    /// `https://draw.example.com`, without a slash at the end
    origin: String,
    host: String,
    api: String,
    key: String,
    /// by the secret in the person's cookie
    seats: Mutex<HashMap<String, Seat>>,
    /// tickets already used, until they are too old anyway
    used: Mutex<HashMap<String, u64>>,
    /// by session
    games: Mutex<HashMap<String, Game>>,
    http: reqwest::Client,
}
type S = Arc<Service>;
type Page = Response<Body>;

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn secret() -> String {
    use rand::RngCore as _;
    let mut b = [0u8; 24];
    rand::rngs::OsRng.fill_bytes(&mut b);
    b.iter().map(|b| format!("{b:02x}")).collect()
}

fn page(status: StatusCode, kind: &str, body: impl Into<Body>, csp: &str) -> Page {
    let mut r = Response::new(body.into());
    *r.status_mut() = status;
    let h = r.headers_mut();
    for (k, v) in [
        ("content-type", kind),
        ("content-security-policy", csp),
        ("permissions-policy", POLICY),
        ("referrer-policy", "same-origin"),
        ("x-content-type-options", "nosniff"),
        ("x-dns-prefetch-control", "off"),
        ("cross-origin-resource-policy", "same-origin"),
        ("cache-control", "no-store"),
    ] {
        h.insert(HeaderName::from_static(k), HeaderValue::from_str(v).expect("plain text"));
    }
    r
}

fn plain(status: StatusCode, text: &'static str) -> Page {
    page(status, "text/plain; charset=utf-8", text, "default-src 'none'; sandbox")
}

fn cookie(h: &HeaderMap) -> Option<&str> {
    h.get_all("cookie").iter().filter_map(|v| v.to_str().ok()).flat_map(|v| v.split(';')).find_map(|c| c.trim().strip_prefix(COOKIE)?.strip_prefix('='))
}

impl Service {
    fn new(address: &str, api: &str, key: &str) -> Self {
        let origin = address.replace("{app}", APP).trim_end_matches('/').to_ascii_lowercase();
        let host = origin.split_once("://").map_or("", |(_, h)| h).to_owned();
        Self {
            origin,
            host,
            api: api.trim_end_matches('/').to_owned(),
            key: key.to_owned(),
            seats: Mutex::default(),
            used: Mutex::default(),
            games: Mutex::default(),
            http: reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).timeout(Duration::from_secs(5)).build().expect("client"),
        }
    }

    /// Takes a ticket for a seat; `None` when it is false, old or used.
    fn sit(&self, sealed: &str) -> Option<String> {
        let now = now();
        let ticket = open_ticket(&self.key, sealed, now).filter(|t| t.app == APP)?;
        {
            let mut used = self.used.lock().unwrap();
            used.retain(|_, until| *until > now);
            if used.insert(ticket.id.clone(), ticket.expires).is_some() {
                return None;
            }
        }
        let mut seats = self.seats.lock().unwrap();
        // one seat per person and session: a new one takes the old one's place
        seats.retain(|_, s| s.ticket.session != ticket.session || s.ticket.person != ticket.person);
        if seats.len() >= MAX_SEATS {
            return None;
        }
        let id = secret();
        seats.insert(id.clone(), Seat { ticket, since: Instant::now() });
        Some(id)
    }

    fn seat(&self, h: &HeaderMap) -> Option<Ticket> {
        self.seats.lock().unwrap().get(cookie(h)?).map(|s| s.ticket.clone())
    }

    /// Puts out everyone the API does not name any more. Whoever sat down
    /// after the question was asked is not in the answer yet.
    fn keep_only(&self, asked: Instant, sessions: &HashMap<String, Vec<String>>) {
        self.seats.lock().unwrap().retain(|_, s| s.since >= asked || sessions.get(&s.ticket.session).is_some_and(|p| p.contains(&s.ticket.person)));
        self.tidy();
    }

    /// Players without a seat go, and so do empty games.
    fn tidy(&self) {
        let seats = self.seats.lock().unwrap();
        self.games.lock().unwrap().retain(|session, game| {
            let before = game.people.len();
            game.people.retain(|person, _| seats.values().any(|s| s.ticket.session == *session && s.ticket.person == *person));
            if game.people.len() != before {
                game.state();
            }
            !game.people.is_empty()
        });
    }

    async fn ask(&self, sessions: Vec<(String, String)>) -> Option<Answer> {
        let ask = seal_ask(&self.key, &Ask { app: APP.into(), sessions, expires: now() + 30 });
        let r = self.http.post(format!("{}/activities/still_there", self.api)).body(ask).send().await.ok()?;
        if !r.status().is_success() {
            return None;
        }
        r.json().await.ok()
    }

    async fn watch_seats(self: S) {
        let mut heard = Instant::now();
        loop {
            tokio::time::sleep(ASK_EVERY).await;
            let asked = Instant::now();
            let mut sessions: Vec<_> = self.seats.lock().unwrap().values().map(|s| (s.ticket.channel.clone(), s.ticket.session.clone())).collect();
            sessions.sort();
            sessions.dedup();
            let mut there = HashMap::new();
            let mut answered = true;
            for part in sessions.chunks(ASK_MAX) {
                match self.ask(part.to_vec()).await {
                    Some(a) => there.extend(a.sessions),
                    None => { answered = false; break }
                }
            }
            if answered {
                heard = Instant::now();
                self.keep_only(asked, &there);
            } else {
                tracing::warn!("the API does not answer");
                if heard.elapsed() > PATIENCE {
                    self.keep_only(asked, &HashMap::new());
                }
            }
        }
    }

    async fn run_games(self: S) {
        loop {
            tokio::time::sleep(Duration::from_millis(250)).await;
            for game in self.games.lock().unwrap().values_mut() {
                game.tick();
            }
        }
    }
}

/// Our page around the activity's page. It passes messages on and holds no
/// secret: the page inside could reach it, so the app believes neither.
fn wrapper(ticket: &Ticket) -> Page {
    let nonce = secret();
    let body = format!(
        r#"<!doctype html><html lang="en"><meta charset="utf-8"><title>activity</title><style>html,body,iframe{{margin:0;width:100%;height:100%;border:0;display:block;overflow:hidden;background:#0a0b12}}</style><iframe id="f" src="/?frame_id={}&amp;instance_id={}&amp;platform=desktop"></iframe><script nonce="{nonce}">
const app=window.chrome&&window.chrome.webview,f=document.getElementById('f');
addEventListener('message',e=>{{if(e.source===f.contentWindow&&e.origin===location.origin&&app)app.postMessage(JSON.stringify(e.data))}});
if(app)app.addEventListener('message',e=>f.contentWindow.postMessage(e.data,location.origin));
</script></html>"#,
        &secret()[..16],
        ticket.session.chars().filter(char::is_ascii_alphanumeric).collect::<String>(),
    );
    let csp = format!("default-src 'none'; script-src 'nonce-{nonce}'; style-src 'unsafe-inline'; frame-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'; webrtc 'block'; sandbox allow-scripts allow-same-origin allow-forms");
    page(StatusCode::OK, "text/html; charset=utf-8", body, &csp)
}

async fn serve(State(s): State<S>, req: Request) -> Page {
    let (mut parts, _) = req.into_parts();
    let h = &parts.headers;
    let host = h.get("host").and_then(|v| v.to_str().ok()).unwrap_or("").to_ascii_lowercase();
    if host != s.host {
        return plain(StatusCode::NOT_FOUND, "no such activity");
    }
    if parts.method != Method::GET {
        return plain(StatusCode::METHOD_NOT_ALLOWED, "only reading");
    }
    // a program that stays behind would replace our rules
    if h.contains_key("service-worker") || h.get("sec-fetch-dest").is_some_and(|v| v == "serviceworker") {
        return plain(StatusCode::FORBIDDEN, "no service workers");
    }
    let path = parts.uri.path().to_owned();
    if path == "/.zrzur/start" {
        let Some(id) = parts.uri.query().and_then(|q| q.strip_prefix("ticket=")).and_then(|t| s.sit(t)) else {
            return plain(StatusCode::FORBIDDEN, "this ticket is used or too old");
        };
        let mut r = page(StatusCode::SEE_OTHER, "text/plain; charset=utf-8", "", "default-src 'none'; sandbox");
        r.headers_mut().insert("location", HeaderValue::from_static("/.zrzur/frame"));
        r.headers_mut().insert("set-cookie", HeaderValue::from_str(&format!("{COOKIE}={id}; Path=/; Secure; HttpOnly; SameSite=Lax")).expect("plain text"));
        return r;
    }
    let Some(ticket) = s.seat(h) else { return plain(StatusCode::FORBIDDEN, "no seat in this session") };
    if path == "/.zrzur/frame" {
        return wrapper(&ticket);
    }
    if path == "/api/play" {
        if h.get("origin").and_then(|v| v.to_str().ok()) != Some(&s.origin) {
            return plain(StatusCode::FORBIDDEN, "foreign origin");
        }
        return match WebSocketUpgrade::from_request_parts(&mut parts, &s).await {
            Ok(up) => up.max_message_size(16 << 10).max_frame_size(16 << 10).on_upgrade(move |ws| play(s, ticket, ws)),
            Err(_) => plain(StatusCode::BAD_REQUEST, "a socket is expected"),
        };
    }
    let Some((kind, body)) = file(&path) else { return plain(StatusCode::NOT_FOUND, "nothing here") };
    let ws = s.origin.replacen("http", "ws", 1);
    let csp = format!("default-src 'none'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; font-src 'self'; connect-src 'self' {ws}; base-uri 'none'; form-action 'self'; frame-ancestors 'self'; webrtc 'block'; sandbox allow-scripts allow-same-origin allow-forms");
    page(StatusCode::OK, kind, body, &csp)
}

async fn play(s: S, who: Ticket, ws: WebSocket) {
    let (mut out, mut inp) = ws.split();
    let (tx, mut rx) = mpsc::channel(QUEUE);
    let me = secret();
    {
        // the seat may have gone since the page asked
        let seats = s.seats.lock().unwrap();
        if !seats.values().any(|x| x.ticket.id == who.id) {
            return;
        }
        s.games.lock().unwrap().entry(who.session.clone()).or_insert_with(Game::new).enter(&who.person, Player::new(who.name.clone(), me.clone(), tx));
    }
    let (mut tokens, mut last) = (BURST, Instant::now());
    loop {
        tokio::select! {
            m = inp.next() => match m {
                Some(Ok(Message::Text(text))) => {
                    tokens = (tokens + last.elapsed().as_secs_f32() * PACE).min(BURST) - 1.;
                    last = Instant::now();
                    if tokens < 0. { break }
                    let Ok(v) = serde_json::from_str(&text) else { continue };
                    if let Some(g) = s.games.lock().unwrap().get_mut(&who.session) { g.said(&who.person, &v) }
                }
                Some(Ok(Message::Ping(_) | Message::Pong(_))) => {
                    tokens -= 1.;
                    if tokens < 0. { break }
                }
                _ => break,
            },
            m = rx.recv() => match m {
                Some(v) => if out.send(Message::Text(v.to_string())).await.is_err() { break },
                // out of the game: no seat any more, or too far behind
                None => break,
            },
        }
    }
    let _ = tokio::time::timeout(Duration::from_secs(2), out.send(Message::Close(None))).await;
    let mut games = s.games.lock().unwrap();
    if let Some(g) = games.get_mut(&who.session) {
        g.exit(&who.person, &me);
        if g.people.is_empty() {
            games.remove(&who.session);
        }
    }
}

fn router(s: S) -> Router {
    Router::new().fallback(serve).with_state(s)
}

#[tokio::main]
async fn main() -> std::io::Result<()> {
    revolt_config::configure!(activities);
    let config = revolt_config::config().await;
    let features = config.features.room_activities;
    if !features.draw_on() {
        // stay up and answer nothing, so a restart policy does not spin
        tracing::warn!("activities are switched off (features.room_activities)");
        return std::future::pending().await;
    }
    let s = Arc::new(Service::new(&features.address, &config.hosts.api, &features.key));
    tokio::spawn(s.clone().watch_seats());
    tokio::spawn(s.clone().run_games());
    let listener = tokio::net::TcpListener::bind(SocketAddr::from((Ipv4Addr::UNSPECIFIED, 14710))).await?;
    axum::serve(listener, router(s)).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use revolt_activity_ticket::seal_ticket;
    use tower::ServiceExt as _;

    const KEY: &str = "a-key-for-tests-of-32-characters!!";

    fn service() -> S {
        Arc::new(Service::new("http://{app}.localhost:14710", "http://127.0.0.1:9", KEY))
    }
    fn ticket(id: &str, person: &str) -> Ticket {
        Ticket { app: APP.into(), channel: "c".into(), session: "s".into(), person: person.into(), name: "Lina".into(), id: id.into(), expires: now() + 30 }
    }
    async fn get(s: &S, path: &str, headers: &[(&str, &str)]) -> Page {
        let mut r = axum::http::Request::builder().uri(path);
        if !headers.iter().any(|(k, _)| *k == "host") { r = r.header("host", "draw.localhost:14710"); }
        for (k, v) in headers { r = r.header(*k, *v); }
        router(s.clone()).oneshot(r.body(Body::empty()).unwrap()).await.unwrap()
    }

    #[tokio::test]
    async fn a_ticket_opens_once_and_only_our_files_are_there() {
        let s = service();
        assert_eq!(get(&s, "/", &[]).await.status(), 403, "no seat");
        let start = format!("/.zrzur/start?ticket={}", seal_ticket(KEY, &ticket("1", "7")));
        let r = get(&s, &start, &[]).await;
        assert_eq!(r.status(), 303);
        let set = r.headers()["set-cookie"].to_str().unwrap().to_owned();
        assert!(set.contains("; Secure; HttpOnly"));
        let seat = set.split(';').next().unwrap();
        assert_eq!(get(&s, &start, &[]).await.status(), 403, "twice");
        for p in ["/", "/game.js", "/style.css", "/activities.js", "/.zrzur/frame"] {
            let r = get(&s, p, &[("cookie", seat)]).await;
            assert_eq!(r.status(), 200, "{p}");
            let csp = r.headers()["content-security-policy"].to_str().unwrap();
            assert!(csp.contains("webrtc 'block'") && csp.starts_with("default-src 'none'"));
        }
        for p in ["/C:/Windows/win.ini", "/index.html::$DATA", "/../Cargo.toml", "/%2e%2e/x", "/.zrzur/x", "/INDEX.HTML", "//game.js"] {
            assert_eq!(get(&s, p, &[("cookie", seat)]).await.status(), 404, "{p}");
        }
        assert_eq!(get(&s, "/", &[("cookie", seat), ("host", "evil.example")]).await.status(), 404);
        assert_eq!(get(&s, "/game.js", &[("cookie", seat), ("service-worker", "script")]).await.status(), 403);
        assert_eq!(get(&s, "/api/play", &[("cookie", seat), ("origin", "http://evil.example")]).await.status(), 403);
        assert_eq!(get(&s, "/api/play", &[("cookie", seat), ("origin", "http://draw.localhost:14710")]).await.status(), 400, "no socket");
    }

    #[tokio::test]
    async fn who_left_the_room_is_out() {
        let s = service();
        let (a, b) = (s.sit(&seal_ticket(KEY, &ticket("1", "7"))).unwrap(), s.sit(&seal_ticket(KEY, &ticket("2", "8"))).unwrap());
        let (tx, mut rx) = mpsc::channel(QUEUE);
        s.games.lock().unwrap().entry("s".into()).or_insert_with(Game::new).enter("8", Player::new("Omar".into(), "x".into(), tx));
        let asked = Instant::now() + Duration::from_millis(1);
        s.keep_only(asked, &HashMap::from([("s".to_owned(), vec!["7".to_owned()])]));
        assert!(s.seats.lock().unwrap().contains_key(&a) && !s.seats.lock().unwrap().contains_key(&b));
        assert!(s.games.lock().unwrap().is_empty());
        while rx.recv().await.is_some() {}
        // someone who came after the question stays for now
        let c = s.sit(&seal_ticket(KEY, &ticket("3", "9"))).unwrap();
        s.keep_only(asked - Duration::from_secs(1), &HashMap::new());
        assert!(s.seats.lock().unwrap().contains_key(&c));
    }

    #[test]
    fn one_seat_per_person() {
        let s = service();
        let a = s.sit(&seal_ticket(KEY, &ticket("1", "7"))).unwrap();
        let b = s.sit(&seal_ticket(KEY, &ticket("2", "7"))).unwrap();
        let seats = s.seats.lock().unwrap();
        assert!(!seats.contains_key(&a) && seats.contains_key(&b));
    }
}
