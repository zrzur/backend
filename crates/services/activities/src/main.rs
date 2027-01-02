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
use revolt_activity_ticket::{Answer, Ask, Ticket, open_ticket, seal_ask};

mod apps;
mod draw;
mod forward;
use apps::Apps;
use draw::{Game, Player, post};

const APP: &str = "draw";
const COOKIE: &str = "__Host-zrzur-activity";
/// How often the API is asked who is still there
const ASK_EVERY: Duration = Duration::from_secs(3);
/// Without an answer for this long everybody is out: no answer means no. Who
/// may be here after all keeps the seat, and the page comes back by itself.
const PATIENCE: Duration = Duration::from_secs(20);
/// Without an answer for this long the seats are gone
const FORGOTTEN: Duration = Duration::from_secs(10 * 60);
const MAX_SEATS: usize = 20_000;
/// A socket that takes nothing for this long is closed
const STALLED: Duration = Duration::from_secs(10);
/// A request's head has to be here by then, the first and every later one
const HEAD: Duration = Duration::from_secs(10);
/// Connections at once. Not counted by address: behind a proxy all have one
const MAX_CONNECTIONS: usize = 2 * MAX_SEATS;
/// Between two sockets of one seat (the page waits two seconds itself)
const AGAIN: Duration = Duration::from_secs(1);
/// Messages a second from one page, and at once
const PACE: f32 = 60.;
const BURST: f32 = 120.;
const POLICY: &str = "accelerometer=(), ambient-light-sensor=(), autoplay=(self), bluetooth=(), browsing-topics=(), camera=(), clipboard-read=(), clipboard-write=(), display-capture=(), fullscreen=(), geolocation=(), gyroscope=(), hid=(), identity-credentials-get=(), idle-detection=(), keyboard-map=(), local-fonts=(), magnetometer=(), microphone=(), midi=(), otp-credentials=(), payment=(), gamepad=(), keyboard-lock=(), picture-in-picture=(), publickey-credentials-create=(), publickey-credentials-get=(), screen-wake-lock=(), serial=(), storage-access=(), usb=(), window-management=(), xr-spatial-tracking=()";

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
    /// when its last socket was opened
    socket: Option<Instant>,
    /// nobody could say for a while whether they may be here
    rests: bool,
    /// the app in a browser that shows it in a frame; none: the desktop app
    app: Option<String>,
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
    /// the apps that may show an activity in a frame
    apps: Arc<Apps>,
    /// activities of bots
    gate: Arc<forward::Gate>,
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

/// Where the page and its helpers may connect to at all: the address they came
/// from, with its live connections. This alone stops WebRTC in browsers of
/// today (Chrome 152 and newer): a direct connection would show the person's
/// address, and no browser follows `webrtc 'block'` of the other policy.
const CONNECTIONS: &str = "connection-allowlist";

/// [`CONNECTIONS`] of a page that has live connections to `ws` (`wss://host`).
/// A redirect is still held to `connect-src`.
fn with_live_connections(page: &mut Page, ws: &str) {
    let only = format!("(response-origin \"{ws}/*\"); redirects=allow");
    page.headers_mut().insert(HeaderName::from_static(CONNECTIONS), HeaderValue::from_str(&only).expect("plain text"));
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
    h.insert(HeaderName::from_static(CONNECTIONS), HeaderValue::from_static("(response-origin); redirects=allow"));
    r
}

fn plain(status: StatusCode, text: &'static str) -> Page {
    page(status, "text/plain; charset=utf-8", text, "default-src 'none'; sandbox")
}

fn cookie(h: &HeaderMap) -> Option<&str> {
    h.get_all("cookie").iter().filter_map(|v| v.to_str().ok()).flat_map(|v| v.split(';')).find_map(|c| c.trim().strip_prefix(COOKIE)?.strip_prefix('='))
}

impl Service {
    fn new(address: &str, api: &str, key: &str, apps: Apps) -> Self {
        let apps = Arc::new(apps);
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
            apps: apps.clone(),
            gate: Arc::new(forward::Gate::new(
                address,
                api,
                key,
                std::env::var("ACTIVITIES_LOCAL_TARGETS").is_ok_and(|v| v == "1"),
                forward::Limits::read(|name| std::env::var(name).ok()),
                apps,
            )),
        }
    }

    /// Takes a ticket for a seat; `None` when it is false, old or used.
    fn sit(&self, sealed: &str, app: Option<String>) -> Option<String> {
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
        seats.insert(id.clone(), Seat { ticket, since: Instant::now(), socket: None, rests: false, app });
        Some(id)
    }

    fn seat(&self, h: &HeaderMap) -> Option<(Ticket, Option<String>)> {
        self.seats.lock().unwrap().get(cookie(h)?).filter(|s| !s.rests).map(|s| (s.ticket.clone(), s.app.clone()))
    }

    /// Puts out everyone the API does not name any more in the sessions it
    /// said something `about`. Whoever sat down after the question was asked
    /// is not in the answer yet.
    fn keep_only(&self, asked: Instant, about: &[String], sessions: &HashMap<String, Vec<String>>) {
        self.seats.lock().unwrap().retain(|_, s| {
            let session = &s.ticket.session;
            if s.since >= asked || !about.contains(session) {
                return true;
            }
            let stays = sessions.get(session).is_some_and(|p| p.contains(&s.ticket.person));
            s.rests &= !stays;
            stays
        });
        self.tidy();
    }

    /// Players without a seat go, and so do empty games.
    fn tidy(&self) {
        let seats = self.seats.lock().unwrap();
        self.games.lock().unwrap().retain(|session, game| {
            let before = game.people.len();
            game.people.retain(|person, _| seats.values().any(|s| !s.rests && s.ticket.session == *session && s.ticket.person == *person));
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

    /// Asks about every session in small parts; each answer counts as soon as
    /// it is there. `heard`: when something was last known about a session.
    /// A fault says nothing about anybody, but not for ever.
    async fn look(&self, heard: &mut HashMap<String, Instant>) {
        let mut sessions: Vec<_> = self.seats.lock().unwrap().values().map(|s| (s.ticket.channel.clone(), s.ticket.session.clone())).collect();
        sessions.sort();
        sessions.dedup();
        heard.retain(|session, _| sessions.iter().any(|(_, s)| s == session));
        let parts: Vec<_> = sessions.chunks(forward::ASK_ABOUT).map(<[_]>::to_vec).collect();
        let parts = parts.into_iter().map(|part| async move {
            let asked = Instant::now();
            let answer = self.ask(part.clone()).await;
            (asked, part, answer)
        });
        let mut answers = futures::stream::iter(parts).buffer_unordered(8);
        while let Some((asked, part, answer)) = answers.next().await {
            if answer.is_none() {
                println!("the API does not answer");
            }
            let silent = answer.is_none();
            let Answer { sessions, failed } = answer.unwrap_or_default();
            let mut about = vec![];
            for (_, session) in &part {
                let known = !silent && !failed.contains(session);
                let last = heard.entry(session.clone()).or_insert(asked);
                if known {
                    *last = asked;
                }
                if known || last.elapsed() > FORGOTTEN {
                    about.push(session.clone());
                } else if last.elapsed() > PATIENCE {
                    self.seats.lock().unwrap().values_mut().filter(|s| s.ticket.session == *session).for_each(|s| s.rests = true);
                }
            }
            self.keep_only(asked, &about, &sessions.into_iter().collect());
        }
    }

    async fn watch_seats(self: S) {
        let mut heard = HashMap::new();
        loop {
            tokio::time::sleep(ASK_EVERY).await;
            self.look(&mut heard).await;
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
fn wrapper(ticket: &Ticket, app: Option<&str>) -> Page {
    let nonce = secret();
    let body = format!(
        r#"<!doctype html><html lang="en"><meta charset="utf-8"><title>activity</title><style>html,body,iframe{{margin:0;width:100%;height:100%;border:0;display:block;overflow:hidden;background:#0a0b12}}</style><iframe id="f" src="/?frame_id={}&amp;instance_id={}&amp;platform={}"></iframe><script nonce="{nonce}">
{}
</script></html>"#,
        &secret()[..16],
        ticket.session.chars().filter(char::is_ascii_alphanumeric).collect::<String>(),
        if app.is_some() { "web" } else { "desktop" },
        apps::messenger(app),
    );
    let csp = format!("default-src 'none'; script-src 'nonce-{nonce}'; style-src 'unsafe-inline'; frame-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors {}; webrtc 'block'; sandbox allow-scripts allow-same-origin allow-forms", app.unwrap_or("'none'"));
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
        let Ok(app) = s.apps.opens(h) else { return plain(StatusCode::FORBIDDEN, "not in this frame") };
        let set = |id: &str| forward::seat_cookie(id, app.is_some());
        let Some(set) = parts.uri.query().and_then(|q| q.strip_prefix("ticket=")).and_then(|t| s.sit(t, app.clone())).map(|id| set(&id)) else {
            return plain(StatusCode::FORBIDDEN, "this ticket is used or too old");
        };
        let mut r = page(StatusCode::SEE_OTHER, "text/plain; charset=utf-8", "", "default-src 'none'; sandbox");
        r.headers_mut().insert("location", HeaderValue::from_static("/.zrzur/frame"));
        r.headers_mut().insert("set-cookie", HeaderValue::from_str(&set).expect("plain text"));
        return r;
    }
    let Some((ticket, app)) = s.seat(h) else { return plain(StatusCode::FORBIDDEN, "no seat in this session") };
    let framed = app.as_deref().map(|app| format!(" {app}"));
    if framed.is_some() && !apps::from_the_page(&parts.method, h, &s.origin, path == "/.zrzur/frame") {
        return plain(StatusCode::FORBIDDEN, "foreign origin");
    }
    if path == "/.zrzur/frame" {
        return wrapper(&ticket, app.as_deref());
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
    let csp = format!("default-src 'none'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; font-src 'self'; connect-src 'self' {ws}; base-uri 'none'; form-action 'self'; frame-ancestors 'self'{}; webrtc 'block'; sandbox allow-scripts allow-same-origin allow-forms", framed.unwrap_or_default());
    let mut page = page(StatusCode::OK, kind, body, &csp);
    with_live_connections(&mut page, &ws);
    page
}

async fn play(s: S, who: Ticket, ws: WebSocket) {
    let (mut out, mut inp) = ws.split();
    let (tx, mut rx) = post();
    let me = secret();
    {
        // the seat may have gone since the page asked
        let mut seats = s.seats.lock().unwrap();
        let Some(seat) = seats.values_mut().find(|x| x.ticket.id == who.id && !x.rests) else { return };
        if seat.socket.is_some_and(|t| t.elapsed() < AGAIN) {
            return;
        }
        seat.socket = Some(Instant::now());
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
                Some(v) => match tokio::time::timeout(STALLED, out.send(Message::Text(v.to_string()))).await {
                    Ok(Ok(())) => {}
                    _ => break,
                },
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
    Router::new().fallback(front).with_state(s)
}

/// Whose address was called: a bot's, or ours
async fn front(State(s): State<S>, req: Request) -> Page {
    let host = req.headers().get("host").and_then(|v| v.to_str().ok()).unwrap_or("").to_ascii_lowercase();
    match s.gate.app(&host) {
        Some(app) => s.gate.clone().serve(app, req).await,
        None => serve(State(s), req).await,
    }
}

/// Like `axum::serve`, but nobody holds a connection by sending nothing.
async fn listen(listener: tokio::net::TcpListener, app: Router, head: Duration) -> std::io::Result<()> {
    let room = Arc::new(tokio::sync::Semaphore::new(MAX_CONNECTIONS));
    let mut http = hyper::server::conn::http1::Builder::new();
    http.timer(hyper_util::rt::TokioTimer::new()).header_read_timeout(head).max_buf_size(32 << 10);
    loop {
        let place = room.clone().acquire_owned().await.expect("never closed");
        let Ok((stream, _)) = listener.accept().await else {
            // no more files, or the caller is gone already
            tokio::time::sleep(Duration::from_millis(50)).await;
            continue;
        };
        // a move in a game waits for nothing
        let _ = stream.set_nodelay(true);
        let app = app.clone();
        let answer = hyper::service::service_fn(move |r: hyper::Request<hyper::body::Incoming>| tower::ServiceExt::oneshot(app.clone(), r.map(Body::new)));
        let connection = http.serve_connection(hyper_util::rt::TokioIo::new(forward::patient::Patient::new(stream, 2 * STALLED)), answer).with_upgrades();
        tokio::spawn(async move {
            let _ = connection.await;
            drop(place);
        });
    }
}

/// All it is told. It never sees the platform's configuration: foreign pages
/// are to pass through this program, so it knows no secret but its own key.
struct Own {
    /// the same as `features.room_activities.address` and `.key` of the API
    address: String,
    key: String,
    api: String,
    port: u16,
    /// origins of the app in a browser; empty: only the desktop app
    apps: String,
}

impl Own {
    fn read(value: impl Fn(&str) -> Option<String>) -> Option<Self> {
        let of = |name| value(name).map(|v| v.trim().to_owned()).filter(|v| !v.is_empty());
        let own = Self {
            address: of("ACTIVITIES_ADDRESS")?,
            key: of("ACTIVITIES_KEY")?,
            api: of("ACTIVITIES_API")?,
            port: of("ACTIVITIES_PORT").map_or(Some(14710), |p| p.parse().ok())?,
            apps: of("ACTIVITIES_APPS").unwrap_or_default(),
        };
        let safe = own.address.starts_with("https://{app}.") || own.address.starts_with("http://{app}.localhost");
        (safe && own.key.len() >= 32).then_some(own)
    }
}

#[tokio::main]
async fn main() -> std::io::Result<()> {
    let Some(own) = Own::read(|name| std::env::var(name).ok()) else {
        // stay up and answer nothing, so a restart policy does not spin
        println!("activities are switched off: ACTIVITIES_ADDRESS (https, with {{app}}), ACTIVITIES_API and ACTIVITIES_KEY (32 letters or more) are needed");
        return std::future::pending().await;
    };
    let s = Arc::new(Service::new(&own.address, &own.api, &own.key, Apps::read(&own.apps, &own.address)));
    tokio::spawn(s.clone().watch_seats());
    tokio::spawn(s.clone().run_games());
    tokio::spawn(s.gate.clone().watch_seats());
    let listener = tokio::net::TcpListener::bind(SocketAddr::from((Ipv4Addr::UNSPECIFIED, own.port))).await?;
    listen(listener, router(s), HEAD).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use revolt_activity_ticket::seal_ticket;
    use tower::ServiceExt as _;

    const KEY: &str = "a-key-for-tests-of-32-characters!!";

    fn service() -> S {
        Arc::new(Service::new("http://{app}.localhost:14710", "http://127.0.0.1:9", KEY, Apps::default()))
    }
    fn ticket(id: &str, person: &str) -> Ticket {
        Ticket { app: APP.into(), channel: "c".into(), session: "s".into(), person: person.into(), name: "Lina".into(), id: id.into(), expires: now() + 30, custom_id: None, referrer_id: None }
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
            let connections = r.headers()["connection-allowlist"].to_str().unwrap();
            assert!(connections.starts_with("(response-origin") && !connections.contains("webrtc"), "{p}: {connections}");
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
        let (a, b) = (s.sit(&seal_ticket(KEY, &ticket("1", "7")), None).unwrap(), s.sit(&seal_ticket(KEY, &ticket("2", "8")), None).unwrap());
        let (tx, mut rx) = post();
        s.games.lock().unwrap().entry("s".into()).or_insert_with(Game::new).enter("8", Player::new("Omar".into(), "x".into(), tx));
        let asked = Instant::now() + Duration::from_millis(1);
        s.keep_only(asked, &["s".to_owned()], &HashMap::from([("s".to_owned(), vec!["7".to_owned()])]));
        assert!(s.seats.lock().unwrap().contains_key(&a) && !s.seats.lock().unwrap().contains_key(&b));
        assert!(s.games.lock().unwrap().is_empty());
        while rx.recv().await.is_some() {}
        // someone who came after the question stays for now
        let c = s.sit(&seal_ticket(KEY, &ticket("3", "9")), None).unwrap();
        s.keep_only(asked - Duration::from_secs(1), &["s".to_owned()], &HashMap::new());
        assert!(s.seats.lock().unwrap().contains_key(&c));
    }

    #[tokio::test]
    async fn a_fault_puts_nobody_out() {
        // the API: nobody is in any session, and it can't say about "broken"
        async fn api(body: String) -> axum::Json<Answer> {
            let ask = revolt_activity_ticket::open_ask(KEY, &body, now()).unwrap();
            let failed = ask.sessions.into_iter().map(|(_, s)| s).filter(|s| s == "broken").collect();
            axum::Json(Answer { sessions: vec![], failed })
        }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, Router::new().fallback(axum::routing::any(api))).await });
        let mut s = service();
        let own = Arc::get_mut(&mut s).unwrap();
        own.api = format!("http://{at}");
        let sit = |s: &S, id: &str, session: &str| {
            let mut ticket = ticket(id, "7");
            ticket.session = session.into();
            s.sit(&seal_ticket(KEY, &ticket), None).unwrap()
        };
        let (a, b) = (sit(&s, "1", "broken"), sit(&s, "2", "fine"));
        let here = |s: &S, seat: &str| s.seats.lock().unwrap().contains_key(seat);
        let mut heard = HashMap::new();
        s.look(&mut heard).await;
        assert!(here(&s, &a), "nothing is known about it");
        assert!(!here(&s, &b), "a no counts at once");
        // nobody answers at all
        Arc::get_mut(&mut s).unwrap().api = "http://127.0.0.1:1".into();
        s.look(&mut heard).await;
        assert!(here(&s, &a));
        // not for ever
        *heard.get_mut("broken").unwrap() -= PATIENCE + Duration::from_secs(1);
        s.look(&mut heard).await;
        let may = |s: &S, seat: &str| s.seat(&HeaderMap::from_iter([(axum::http::header::COOKIE, format!("{COOKIE}={seat}").parse().unwrap())])).is_some();
        assert!(here(&s, &a) && !may(&s, &a));
        // the API is back and names them: the same seat counts again
        s.keep_only(Instant::now(), &["broken".to_owned()], &HashMap::from([("broken".to_owned(), vec!["7".to_owned()])]));
        assert!(may(&s, &a));
        *heard.get_mut("broken").unwrap() -= FORGOTTEN;
        s.look(&mut heard).await;
        assert!(!here(&s, &a));
    }

    #[tokio::test]
    async fn half_a_request_is_closed() {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = listener.local_addr().unwrap();
        tokio::spawn(listen(listener, router(service()), Duration::from_millis(300)));
        let mut slow = vec![];
        for _ in 0..200 {
            let mut c = tokio::net::TcpStream::connect(at).await.unwrap();
            c.write_all(b"GET / HTTP/1.1\r\nhost: draw").await.unwrap();
            slow.push(c);
        }
        let closed = async {
            for c in &mut slow {
                let _ = c.read_to_end(&mut vec![]).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(5), closed).await.expect("closed by the service");
        let mut c = tokio::net::TcpStream::connect(at).await.unwrap();
        c.write_all(b"GET / HTTP/1.1\r\nhost: draw.localhost:14710\r\nconnection: close\r\n\r\n").await.unwrap();
        let mut said = String::new();
        c.read_to_string(&mut said).await.unwrap();
        assert!(said.starts_with("HTTP/1.1 403"), "a whole one is answered: {said}");
    }

    #[test]
    fn four_values_of_its_own() {
        let read = |address: &str, key: &str| {
            Own::read(|name| match name {
                "ACTIVITIES_ADDRESS" => Some(address.into()),
                "ACTIVITIES_KEY" => Some(key.into()),
                "ACTIVITIES_API" => Some("http://api:14702".into()),
                _ => None,
            })
        };
        assert_eq!(read("https://{app}.pages.example", KEY).unwrap().port, 14710);
        assert!(read("http://{app}.localhost:14710", KEY).is_some());
        for (address, key) in [("http://{app}.pages.example", KEY), ("https://pages.example", KEY), ("", KEY), ("https://{app}.pages.example", "short")] {
            assert!(read(address, key).is_none(), "{address}");
        }
    }

    #[test]
    fn one_seat_per_person() {
        let s = service();
        let a = s.sit(&seal_ticket(KEY, &ticket("1", "7")), None).unwrap();
        let b = s.sit(&seal_ticket(KEY, &ticket("2", "7")), None).unwrap();
        let seats = s.seats.lock().unwrap();
        assert!(!seats.contains_key(&a) && seats.contains_key(&b));
    }
}
