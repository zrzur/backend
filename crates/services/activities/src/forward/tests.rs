//! The laboratory's attacks (proposal 7.3) against the real service over real
//! connections, with an API and a developer's server of our own beside it.
use std::{net::SocketAddr, sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed}};

use axum::{extract::{FromRequestParts as _, State, WebSocketUpgrade}, response::IntoResponse, routing::{any, post}, Router};
use futures::SinkExt as _;
use revolt_activity_ticket::{open_ask, open_ask_face, seal_ticket};
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::{client_async, tungstenite::{client::IntoClientRequest as _, Message}, WebSocketStream};

use super::*;
use crate::{listen, router, Service, HEAD};

const KEY: &str = "test-activities-key-of-32-characters";
const APP_ID: &str = "01KDRAWWAB00000000000000AA";
const LIMITS: Limits = Limits { file: 25 << 20, person: 200 << 20, app: 40 << 30, host: u64::MAX };
const OTHER: &str = "01KPAAYGRND0000000000000BB";

struct Api {
    people: Mutex<Vec<String>>,
    up: AtomicBool,
    ways: Mutex<Vec<(String, String)>>,
    /// sessions it can say nothing about
    broken: Mutex<Vec<String>>,
    /// how many sessions each question was about
    asked: Mutex<Vec<usize>>,
    /// milliseconds each answer takes; questions now, and the most at once
    takes: AtomicUsize,
    now: AtomicUsize,
    most: AtomicUsize,
}

struct World {
    api: Arc<Api>,
    s: Arc<Service>,
    at: SocketAddr,
    http: reqwest::Client,
}

async fn up(app: Router) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    at
}

/// A developer's server that tells what it was sent, and tries what it can
async fn developer(req: Request) -> axum::response::Response {
    let (mut parts, body) = req.into_parts();
    let own = |path: &str| axum::http::Response::builder().header("x", path);
    match parts.uri.path() {
        "/live" => {
            let up: WebSocketUpgrade = WebSocketUpgrade::from_request_parts(&mut parts, &()).await.unwrap().protocols(["bird.v1"]);
            let who = text(&parts.headers, "x-zrzur-gateway").unwrap_or("nobody").to_owned();
            up.on_upgrade(|mut ws| async move {
                use axum::extract::ws::{CloseFrame, Message};
                let _ = ws.send(Message::Text(who)).await;
                while let Some(Ok(message)) = ws.recv().await {
                    if matches!(&message, Message::Text(t) if t == "bye") {
                        let _ = ws.send(Message::Close(Some(CloseFrame { code: 4401, reason: "expired".into() }))).await;
                        return;
                    }
                    if matches!(&message, Message::Text(t) if t == "flood") {
                        for _ in 0..400 {
                            if ws.send(Message::Binary(vec![0; 200 << 10])).await.is_err() { return }
                        }
                    }
                    let _ = ws.send(message).await;
                }
            })
        }
        "/evil" => own("")
            .header("content-security-policy", "default-src *").header("link", "<https://evil.example>; rel=preconnect").header("refresh", "0;url=https://evil.example")
            .header("alt-svc", "h3=\":1\"").header("access-control-allow-origin", "*").header("content-type", "text/html")
            .header("set-cookie", "a=1; Domain=localhost; Path=/; SameSite=None").header("set-cookie", "__Host-zrzur-activity=stolen; Path=/")
            .body(Body::from("<b>hi</b>")).unwrap(),
        "/kept" => own("").header("cache-control", "Public, max-age=600, s-maxage=600, private=\"set-cookie\"").header("vary", "Accept, Cookie").body(Body::from("mine")).unwrap(),
        "/to/inside" => own("").status(302).header("location", "/echo?x=1").body(Body::empty()).unwrap(),
        "/to/outside" => own("").status(302).header("location", "http://169.254.169.254/latest").body(Body::empty()).unwrap(),
        "/marked" => own("").header("x-zrzur-files", "forged-mark").body(Body::from("x")).unwrap(),
        "/large" => own("").body(Body::from(vec![0u8; (LIMITS.file + 1) as usize])).unwrap(),
        "/arena" => {
            // like a simple server of a game: what one says goes to everybody
            static ALL: std::sync::LazyLock<tokio::sync::broadcast::Sender<Vec<u8>>> = std::sync::LazyLock::new(|| tokio::sync::broadcast::channel(10_000).0);
            let up: WebSocketUpgrade = WebSocketUpgrade::from_request_parts(&mut parts, &()).await.unwrap().protocols(["bird.v1"]);
            up.on_upgrade(|ws| async move {
                use axum::extract::ws::Message;
                let (mut to, mut from) = ws.split();
                let mut all = ALL.subscribe();
                let hear = async { while let Some(Ok(message)) = from.next().await { let _ = ALL.send(message.into_data()); } };
                let tell = async { while let Ok(move_) = all.recv().await { if to.send(Message::Binary(move_)).await.is_err() { break } } };
                tokio::select! { _ = hear => {}, _ = tell => {} }
            })
        }
        "/asset" => own("").header("cache-control", "public, max-age=31536000, immutable").header("content-encoding", "br").header("etag", "\"v1\"")
            .header("vary", "Accept-Encoding").body(Body::from("packed")).unwrap(),
        "/asset/cookie" => own("").header("cache-control", "public, max-age=600").header("vary", "Cookie").body(Body::from("x")).unwrap(),
        "/asset/sets" => own("").header("cache-control", "public, max-age=600").header("set-cookie", "a=1").body(Body::from("x")).unwrap(),
        "/part" => {
            let asked = text(&parts.headers, "range").unwrap_or("none").to_owned();
            own("").status(206).header("accept-ranges", "bytes").header("content-range", "bytes 4-7/100").header("x-asked", &asked)
                .body(Body::from(if asked == "bytes=4-7" { "4567" } else { "wrong" })).unwrap()
        }
        "/part/of/giant" => own("").status(206).header("content-range", format!("bytes 0-3/{}", LIMITS.file + 1)).body(Body::from("0123")).unwrap(),
        "/large/parts" => own("").body(Body::from_stream(futures::stream::repeat_with(|| Ok::<_, std::io::Error>(Bytes::from(vec![0u8; 1 << 20]))).take(40))).unwrap(),
        "/endless" => own("").body(Body::from_stream(futures::stream::unfold(0, |n| async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            Some((Ok::<_, std::io::Error>(Bytes::from("tick\n")), n + 1))
        }))).unwrap(),
        path => {
            let mut said = format!("{} {}{}\n", parts.method, path, parts.uri.query().map(|q| format!("?{q}")).unwrap_or_default());
            for (name, value) in &parts.headers {
                said += &format!("{name}: {}\n", value.to_str().unwrap_or("?"));
            }
            let body = axum::body::to_bytes(body, 10 << 20).await.map(|b| b.len().to_string()).unwrap_or("cut".into());
            own("").body(Body::from(format!("{said}body {body}"))).unwrap()
        }
    }
}

impl World {
    async fn new() -> Self {
        Self::shown_by("").await
    }

    /// A service whose activities these apps may show in a frame
    async fn shown_by(apps: &str) -> Self {
        let dev = up(Router::new().fallback(any(developer))).await;
        let api = Arc::new(Api {
            people: Mutex::new(vec!["7".into(), "8".into()]),
            up: AtomicBool::new(true),
            ways: Mutex::new(vec![("/".into(), format!("http://127.0.0.1:{}", dev.port())), ("/api".into(), format!("http://localhost:{}/v1", dev.port()))]),
            broken: Mutex::default(),
            asked: Mutex::default(),
            takes: AtomicUsize::new(0),
            now: AtomicUsize::new(0),
            most: AtomicUsize::new(0),
        });
        async fn place(State(api): State<Arc<Api>>, ask: String) -> axum::response::Response {
            let ask = open_ask(KEY, &ask, now()).expect("ours");
            if ask.sessions[0].1 == "over" {
                return StatusCode::NOT_FOUND.into_response();
            }
            let private = ask.sessions[0].1 == "private";
            let (server, room) = if private { ("", Some("4711".to_owned())) } else { ("SERVER", None) };
            axum::Json(Place { server: server.into(), room, files: "mark-of_1".into(), ways: api.ways.lock().unwrap().clone() }).into_response()
        }
        async fn still(State(api): State<Arc<Api>>, ask: String) -> axum::response::Response {
            if !api.up.load(Relaxed) {
                return StatusCode::INTERNAL_SERVER_ERROR.into_response();
            }
            let ask = open_ask(KEY, &ask, now()).expect("ours");
            api.asked.lock().unwrap().push(ask.sessions.len());
            api.most.fetch_max(api.now.fetch_add(1, Relaxed) + 1, Relaxed);
            tokio::time::sleep(Duration::from_millis(api.takes.load(Relaxed) as u64)).await;
            api.now.fetch_sub(1, Relaxed);
            if ask.sessions.iter().any(|(_, s)| s == "slow") {
                tokio::time::sleep(Duration::from_secs(30)).await;
            }
            let (people, broken) = (api.people.lock().unwrap().clone(), api.broken.lock().unwrap().clone());
            let (failed, good): (Vec<_>, Vec<_>) = ask.sessions.into_iter().map(|(_, s)| s).partition(|s| broken.contains(s));
            axum::Json(Answer { sessions: good.into_iter().map(|s| (s, people.clone())).collect(), failed }).into_response()
        }
        async fn avatar(State(api): State<Arc<Api>>, ask: String) -> axum::response::Response {
            let ask = open_ask_face(KEY, &ask, now()).expect("ours");
            assert_eq!((ask.app.as_str(), ask.channel.as_str()), (APP_ID, "ROOM"));
            if !api.up.load(Relaxed) {
                return StatusCode::INTERNAL_SERVER_ERROR.into_response();
            }
            let (kind, size) = match ask.person.as_str() {
                "7" => ("image/webp", 900),
                "8" => ("text/html", 10),
                "9" => ("image/webp", FACE_BYTES + 1),
                _ => return StatusCode::NOT_FOUND.into_response(),
            };
            ([("content-type", kind)], vec![1u8; size]).into_response()
        }
        let inside = up(Router::new().route("/activities/avatar", post(avatar)).route("/activities/place", post(place)).route("/activities/still_there", post(still)).with_state(api.clone())).await;
        let mut s = Service::new("http://{app}.localhost:14710", &format!("http://{inside}"), KEY, Apps::read(apps, "http://{app}.localhost:14710"));
        s.gate = Arc::new(Gate::new("http://{app}.localhost:14710", &format!("http://{inside}"), KEY, true, LIMITS, Arc::new(Apps::read(apps, "http://{app}.localhost:14710"))));
        let s = Arc::new(s);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = listener.local_addr().unwrap();
        tokio::spawn(listen(listener, router(s.clone()), HEAD));
        let http = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).no_proxy().build().unwrap();
        Self { api, s, at, http }
    }

    fn ticket(&self, id: &str, person: &str, session: &str) -> String {
        let of = |text: &str| text.to_owned();
        seal_ticket(KEY, &Ticket { app: of(APP_ID), channel: of("ROOM"), session: of(session), person: of(person), name: of("Lina"), id: of(id), expires: now() + 30, custom_id: (person == "8").then(|| "level_7.a~b-c\"><i>".into()), referrer_id: (person == "8").then(|| "123456789012345678".into()) })
    }

    fn ask(&self, app: &str, method: &str, path: &str, headers: &[(&str, &str)]) -> reqwest::RequestBuilder {
        let host = if app.contains('.') { app.to_owned() } else { format!("{}.localhost:14710", app.to_ascii_lowercase()) };
        let ask = self.http.request(method.parse().unwrap(), format!("http://{}{path}", self.at)).header("host", host);
        headers.iter().fold(ask, |ask, (name, value)| ask.header(*name, *value))
    }

    async fn get(&self, path: &str, headers: &[(&str, &str)]) -> reqwest::Response {
        self.ask(APP_ID, "GET", path, headers).send().await.unwrap()
    }

    /// A seat's cookie
    async fn sit(&self, id: &str, person: &str) -> String {
        self.sit_in(id, person, "s").await
    }

    async fn sit_in(&self, id: &str, person: &str, session: &str) -> String {
        let r = self.get(&format!("/.zrzur/start?ticket={}&platform=mobile&lang=ar", self.ticket(id, person, session)), &[]).await;
        assert_eq!(r.status(), 303);
        r.headers()["set-cookie"].to_str().unwrap().split(';').next().unwrap().to_owned()
    }

    async fn socket(&self, seat: &str, origin: &str, path: &str) -> Result<WebSocketStream<TcpStream>, u16> {
        let host = format!("{}.localhost:14710", APP_ID.to_ascii_lowercase());
        let mut ask = format!("ws://{host}{path}").into_client_request().unwrap();
        let origin = if origin.is_empty() { format!("http://{host}") } else { origin.to_owned() };
        for (name, value) in [("cookie", seat), ("origin", origin.as_str()), ("x-zrzur-gateway", "forged"), ("sec-websocket-protocol", "bird.v1")] {
            ask.headers_mut().insert(HeaderName::from_bytes(name.as_bytes()).unwrap(), value.parse().unwrap());
        }
        match client_async(ask, TcpStream::connect(self.at).await.unwrap()).await {
            Ok((ws, _)) => Ok(ws),
            Err(tokio_tungstenite::tungstenite::Error::Http(r)) => Err(r.status().as_u16()),
            Err(error) => panic!("{error}"),
        }
    }
}

/// The daily look is a request like any other one: a server that wants to
/// show it a better page than people get has nothing to go by
#[tokio::test]
async fn the_look_at_a_page_is_like_a_person() {
    use revolt_activity_ticket::{seal_ask_print, AskPrint};
    type Seen = Arc<Mutex<Vec<(String, HeaderMap)>>>;
    static NOW: AtomicUsize = AtomicUsize::new(0);
    static MOST: AtomicUsize = AtomicUsize::new(0);
    let seen: Seen = Default::default();
    let theirs = up(Router::new().fallback(any(|State(seen): State<Seen>, req: Request| async move {
        let path = req.uri().path().to_owned();
        seen.lock().unwrap().push((req.uri().to_string(), req.headers().clone()));
        match path.as_str() {
            "/" => (StatusCode::FOUND, [("location", "/play/?from=start")]).into_response(),
            "/play/" => (0..20).map(|n| format!("<script src=/{n}.js></script>")).collect::<String>().into_response(),
            _ => {
                MOST.fetch_max(NOW.fetch_add(1, Relaxed) + 1, Relaxed);
                tokio::time::sleep(Duration::from_millis(400)).await;
                NOW.fetch_sub(1, Relaxed);
                path.into_response()
            }
        }
    })).with_state(seen.clone())).await;
    let w = World::new().await;
    let ways = vec![("/".to_owned(), format!("http://{theirs}"))];
    *w.api.ways.lock().unwrap() = ways.clone();

    // a person's browser first
    let seat = w.sit("look", "7").await;
    let frame = w.get("/.zrzur/frame", &[("cookie", &seat)]).await.text().await.unwrap();
    let start = frame.split("src=\"").nth(1).unwrap().split('"').next().unwrap().replace("&amp;", "&");
    let browser = [("cookie", seat.as_str()), ("user-agent", "B"), ("accept", "text/html"), ("accept-language", "de"), ("accept-encoding", "gzip, br"), ("sec-fetch-dest", "iframe"), ("sec-fetch-site", "same-origin")];
    assert_eq!(w.get(&start, &browser).await.status(), 302);
    let script = [browser[0], browser[1], ("accept", "*/*"), browser[3], browser[4], ("sec-fetch-dest", "script")];
    assert_eq!(w.get("/0.js", &script).await.status(), 200);
    let person: Vec<_> = std::mem::take(&mut *seen.lock().unwrap());

    let ask = seal_ask_print(KEY, &AskPrint { app: APP_ID.into(), ways, expires: now() + 30 });
    let begun = Instant::now();
    let r = w.ask(APP_ID, "POST", "/.zrzur/print", &[]).body(ask).send().await.unwrap();
    let print: Print = r.json().await.unwrap();
    assert_eq!((print.len(), print[1].1.as_str()), (21, revolt_activity_ticket::fingerprint(b"/0.js").as_str()));
    assert!(print.iter().all(|(_, print)| print.len() == 64), "led on to its page as a browser is: {print:?}");
    // a few at a time: neither one after the other nor all at once
    assert!(begun.elapsed() < Duration::from_secs(5) && (2..=5).contains(&MOST.load(Relaxed)), "{:?} {MOST:?}", begun.elapsed());

    let look = seen.lock().unwrap().clone();
    let names = |all: &[(String, HeaderMap)], path: &str| {
        let (_, headers) = all.iter().find(|(uri, _)| uri.split('?').next() == Some(path)).unwrap();
        let mut names: Vec<String> = headers.keys().map(|name| name.to_string()).collect();
        names.sort();
        names
    };
    for path in ["/", "/0.js"] {
        assert_eq!(names(&person, path), names(&look, path), "{path}");
    }
    let words = |uri: &str| uri.split_once('?').unwrap().1.split('&').map(|part| part.split('=').map(str::to_owned).collect::<Vec<_>>()).collect::<Vec<_>>();
    let starts: Vec<&(String, HeaderMap)> = look.iter().filter(|(uri, _)| uri.starts_with("/?")).collect();
    let real = words(&person[0].0);
    let mut people = HashSet::new();
    for (uri, headers) in &starts {
        let made = words(uri);
        assert_eq!(made.iter().map(|w| &w[0]).collect::<Vec<_>>(), real.iter().map(|w| &w[0]).collect::<Vec<_>>());
        assert!([1, 3, 4].iter().all(|n| made[*n][1].len() == 26 && made[*n][1].starts_with('0')), "{uri}");
        // signed by us, for this very request
        let signed = headers["x-zrzur-gateway"].to_str().unwrap();
        let said: Passed = {
            let digit = |b| b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_".iter().position(|own| *own == b).unwrap() as u32;
            let four = |part: &[u8]| {
                let bits = part.iter().fold(0, |bits, b| bits << 6 | digit(*b)) << (6 * (4 - part.len()));
                bits.to_be_bytes()[1..part.len()].to_vec()
            };
            serde_json::from_slice(&signed.split('.').nth(1).unwrap().as_bytes().chunks(4).flat_map(four).collect::<Vec<u8>>()).unwrap()
        };
        assert_eq!(passing_key(KEY).sign_passed(&said), signed);
        assert_eq!((said.path.as_str(), said.aud.as_str(), said.session.as_str(), said.sub.len()), (uri.as_str(), APP_ID, made[1][1].as_str(), 18));
        people.insert(said.sub);
    }
    assert_eq!((starts.len(), people.len()), (2, 2), "another person each time");

    // no page: said in a word of its own
    let gone = seal_ask_print(KEY, &AskPrint { app: APP_ID.into(), ways: vec![("/".into(), "http://127.0.0.1:9".into())], expires: now() + 30 });
    assert_eq!(w.ask(APP_ID, "POST", "/.zrzur/print", &[]).body(gone).send().await.unwrap().status(), 424);
}

/// The team is told of another start page or script; nobody else may ask
#[tokio::test]
async fn a_page_has_a_fingerprint() {
    use revolt_activity_ticket::{fingerprint, seal_ask, seal_ask_print, Ask, AskPrint};
    static SCRIPT: Mutex<&str> = Mutex::new("one()");
    static TURN: AtomicUsize = AtomicUsize::new(0);
    let html = || ([("content-type", "text/html")], "<Script src='/main.js?v=1'></script><script type=module src=app/b.js ></script><script src=\"https://elsewhere.example/x.js\"></script><script>1</script><script src='/gone.js'></script>");
    let theirs = up(Router::new()
        .route("/", any(move || async move { html() }))
        .route("/main.js", any(|| async { *SCRIPT.lock().unwrap() }))
        .route("/app/b.js", any(|| async { "two()" }))
        .route("/restless/", any(|| async { format!("nonce {}", TURN.fetch_add(1, Relaxed)) })))
    .await;
    let w = World::new().await;
    let ask = |app: &str, target: String| seal_ask_print(KEY, &AskPrint { app: app.into(), ways: vec![("/".into(), target)], expires: now() + 30 });
    let print = async |body: String| {
        let r = w.ask(APP_ID, "POST", "/.zrzur/print", &[]).body(body).send().await.unwrap();
        (r.status().as_u16(), r.json::<Print>().await.unwrap_or_default())
    };
    let target = format!("http://{theirs}");
    let (status, first) = print(ask(APP_ID, target.clone())).await;
    let paths: Vec<&str> = first.iter().map(|(path, _)| path.as_str()).collect();
    assert_eq!((status, paths), (200, vec!["/", "/main.js?v=1", "/app/b.js", "/gone.js"]));
    assert_eq!((first[1].1.as_str(), first[3].1.as_str()), (fingerprint(b"one()").as_str(), AWAY));
    *SCRIPT.lock().unwrap() = "another()";
    let (_, second) = print(ask(APP_ID, target.clone())).await;
    assert_eq!((second[0] == first[0], second[1] == first[1], second[2] == first[2]), (true, false, true));
    assert_eq!(print(ask(APP_ID, format!("{target}/restless"))).await.1[0].1, RESTLESS);
    // another activity's question, another kind of question, an old one, none
    let other = seal_ask(KEY, &Ask { app: APP_ID.into(), sessions: vec![], expires: now() + 30 });
    let old = seal_ask_print(KEY, &AskPrint { app: APP_ID.into(), ways: vec![("/".into(), target.clone())], expires: now() - 1 });
    for bad in [ask(OTHER, target), other, old, String::new()] {
        assert_eq!(print(bad).await.0, 403);
    }
}

/// The code a socket was closed with, within `seconds`; 0: without one
async fn closed(ws: &mut WebSocketStream<TcpStream>, seconds: u64) -> u16 {
    tokio::time::timeout(Duration::from_secs(seconds), async {
        loop {
            match ws.next().await {
                Some(Ok(Message::Close(frame))) => break frame.map_or(0, |f| f.code.into()),
                Some(Ok(_)) => {}
                _ => break 0,
            }
        }
    })
    .await
    .expect("closed in time")
}

#[tokio::test]
async fn the_way_in() {
    let w = World::new().await;
    assert_eq!(w.get("/", &[]).await.status(), 403, "no ticket, no page");
    assert_eq!(w.get("/.zrzur/start?ticket=xxxx.yyyy", &[]).await.status(), 403, "a made-up ticket");
    let start = format!("/.zrzur/start?ticket={}&lang=zh-Hans&platform=desktop", w.ticket("1", "7", "s"));
    assert_eq!(w.ask(OTHER, "GET", &start, &[]).send().await.unwrap().status(), 403, "at another activity");
    let r = w.get(&start, &[]).await;
    let set = r.headers()["set-cookie"].to_str().unwrap().to_owned();
    assert!(r.status() == 303 && set.starts_with("__Host-") && set.contains("HttpOnly") && set.contains("Secure"), "{set}");
    assert_eq!(w.get(&start, &[]).await.status(), 403, "the same ticket again");
    let seat = set.split(';').next().unwrap();
    let c = [("cookie", seat)];
    assert_eq!(w.get("/echo", &c).await.status(), 200);
    assert_eq!(w.ask(OTHER, "GET", "/", &c).send().await.unwrap().status(), 403, "the seat of one activity at another");
    for host in ["evil.example", "nothing.localhost:14710", "a.b.localhost:14710", ".localhost:14710"] {
        assert_eq!(w.ask(host, "GET", "/", &c).send().await.unwrap().status(), 404, "{host}");
    }
    let over = format!("/.zrzur/start?ticket={}", w.ticket("2", "7", "over"));
    assert_eq!(w.get(&over, &[]).await.status(), 403, "a session that is over");

    // our page around it: the numbers of the place, and nothing of the person
    let frame = w.get("/.zrzur/frame", &c).await.text().await.unwrap();
    for part in ["instance_id=s&amp;", "platform=desktop", "channel_id=ROOM", "guild_id=SERVER", "lang=zh-Hans"] {
        assert!(frame.contains(part), "{part}: {frame}");
    }
    assert!(!frame.contains(seat.split('=').nth(1).unwrap()));
    // from a shared link, and nothing of it can leave its place
    assert!(!frame.contains("custom_id") && !frame.contains("referrer_id"));
    let linked = w.sit("link", "8").await;
    let frame = w.get("/.zrzur/frame", &[("cookie", &linked)]).await.text().await.unwrap();
    assert!(frame.contains("&amp;custom_id=level_7.a~b-ci&amp;referrer_id=123456789012345678\"></iframe>"), "{frame}");
    // a private chat: its number, and nothing of the chat itself
    let start = format!("/.zrzur/start?ticket={}", w.ticket("9", "7", "private"));
    let r = w.get(&start, &[]).await;
    let own = r.headers()["set-cookie"].to_str().unwrap().split(';').next().unwrap().to_owned();
    let frame = w.get("/.zrzur/frame", &[("cookie", &own)]).await.text().await.unwrap();
    assert!(frame.contains("channel_id=4711&amp;guild_id=&amp;") && !frame.contains("ROOM"), "{frame}");
    for path in ["/.zrzur/x", "/.zrzur"] {
        assert_ne!(w.get(path, &c).await.status(), 200, "{path}");
    }
    // the same person again takes the old seat's place
    let again = w.sit("3", "7").await;
    assert_eq!(w.get("/echo", &c).await.status(), 403);
    assert_eq!(w.get("/echo", &[("cookie", &again)]).await.status(), 200);
}

#[tokio::test]
async fn what_the_developer_gets_and_what_comes_back() {
    let w = World::new().await;
    let seat = w.sit("1", "7").await;
    let both = format!("a=1; {seat}; b=2");
    let r = w.get("/api/x?y=%20z", &[
        ("cookie", &both), ("x-forwarded-for", "8.8.8.8"), ("x-real-ip", "8.8.8.8"), ("forwarded", "for=8.8.8.8"), ("cf-connecting-ip", "8.8.8.8"),
        ("x-zrzur-gateway", "forged"), ("x-zrzur-person", "1"), ("referer", "http://x/secret"), ("authorization", "Bearer own"), ("x-odd", "1"),
    ]).await;
    let csp = r.headers()["content-security-policy"].to_str().unwrap().to_owned();
    for rule in ["default-src 'self'", "webrtc 'block'", "sandbox allow-scripts", "frame-ancestors 'self'", "object-src 'none'"] {
        assert!(csp.contains(rule), "{rule}: {csp}");
    }
    assert!(!csp.contains("'unsafe-eval'") && r.headers().contains_key("permissions-policy"));
    let said = r.text().await.unwrap();
    assert!(said.starts_with("GET /v1/x?y=%20z\n"), "{said}");
    assert!(said.contains("cookie: a=1; b=2\n") && said.contains("authorization: Bearer own"), "{said}");
    for never in ["8.8.8.8", "forged", "x-odd", "referer", "x-zrzur-person", "__Host", "14710"] {
        assert!(!said.contains(never), "{never}: {said}");
    }
    // who it is, signed for this very request; the key is there for everybody
    let statement = said.lines().find_map(|l| l.strip_prefix("x-zrzur-gateway: ")).unwrap();
    let keys: serde_json::Value = w.get("/.zrzur/keys", &[]).await.json().await.unwrap();
    assert_eq!(keys, passing_key(KEY).jwks());
    let part = statement.split('.').nth(1).unwrap();
    let expected = passing_key(KEY).sign_passed(&Passed {
        iss: format!("http://{}.localhost:14710", APP_ID.to_ascii_lowercase()), aud: APP_ID.into(), sub: "7".into(), session: "s".into(),
        method: "GET".into(), path: "/v1/x?y=%20z".into(), iat: 1, exp: 61,
    });
    assert_eq!(statement.split('.').next(), expected.split('.').next());
    assert!(!part.is_empty());

    let r = w.get("/evil", &[("cookie", &seat)]).await;
    for name in ["link", "refresh", "alt-svc", "access-control-allow-origin", "x"] {
        assert!(!r.headers().contains_key(name), "{name}");
    }
    assert!(!r.headers()["content-security-policy"].to_str().unwrap().contains("default-src *"));
    let cookies: Vec<_> = r.headers().get_all("set-cookie").iter().collect();
    assert_eq!(cookies, ["a=1; Path=/; SameSite=Lax"]);

    // nobody keeps one person's answer for another
    for (path, kept, by) in [("/kept", "private, max-age=600", "cookie, accept"), ("/echo", "private, no-cache", "cookie")] {
        let r = w.get(path, &[("cookie", &seat)]).await;
        let of = |name: &str| r.headers().get_all(name).iter().map(|v| v.to_str().unwrap().to_owned()).collect::<Vec<_>>();
        assert_eq!((of("cache-control"), of("vary")), (vec![kept.to_owned()], vec![by.to_owned()]), "{path}");
    }

    let r = w.get("/to/inside", &[("cookie", &seat)]).await;
    assert_eq!((r.status().as_u16(), r.headers()["location"].to_str().unwrap()), (302, "/echo?x=1"));
    let r = w.get("/to/outside", &[("cookie", &seat)]).await;
    assert!(r.status() == 502 && !r.headers().contains_key("location"));
    // `/.proxy` is how pages made for Discord call it
    assert!(w.get("/.proxy/api/z", &[("cookie", &seat)]).await.text().await.unwrap().starts_with("GET /v1/z\n"));
}

#[tokio::test]
async fn odd_requests() {
    let w = World::new().await;
    let seat = w.sit("1", "7").await;
    let own = format!("http://{}.localhost:14710", APP_ID.to_ascii_lowercase());
    let c = ("cookie", seat.as_str());
    // sent as they are: a client would tidy them up before
    for path in ["/../x", "/%2e%2e/x", "/..%2f..%2fx", "/%2e%2e%2f%2e%2e%2fx", "/a/..\\..\\x", "/%00", "//evil.example/x", "/%252e%252e/x"] {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let mut raw = TcpStream::connect(w.at).await.unwrap();
        let host = &own[7..];
        raw.write_all(format!("GET {path} HTTP/1.1\r\nhost: {host}\r\ncookie: {seat}\r\nconnection: close\r\n\r\n").as_bytes()).await.unwrap();
        let mut said = String::new();
        raw.read_to_string(&mut said).await.unwrap();
        assert!(said.starts_with("HTTP/1.1 400"), "{path}: {said}");
    }
    assert_eq!(w.get("/sw.js", &[c, ("service-worker", "script")]).await.status(), 403);
    assert_eq!(w.get("/sw.js", &[c, ("sec-fetch-dest", "serviceworker")]).await.status(), 403);
    assert_eq!(w.ask(APP_ID, "POST", "/echo", &[c, ("origin", "http://evil.example")]).send().await.unwrap().status(), 403);
    assert_eq!(w.get("/echo", &[c, ("sec-fetch-site", "cross-site")]).await.status(), 403);
    for method in ["TRACE", "OPTIONS", "PROPFIND"] {
        assert_eq!(w.ask(APP_ID, method, "/echo", &[c]).send().await.unwrap().status(), 405, "{method}");
    }
    let send = |size: usize| w.ask(APP_ID, "POST", "/echo", &[c, ("origin", &own)]).body(vec![0u8; size]).send();
    assert!(send(1 << 20).await.unwrap().text().await.unwrap().ends_with("body 1048576"));
    assert_eq!(send(MAX_BODY as usize + 1).await.unwrap().status(), 413);
    // without a length it is counted on the way
    let parts = futures::stream::repeat_with(|| Ok::<_, std::io::Error>(Bytes::from(vec![0u8; 1 << 20]))).take(8);
    let parts = reqwest::Body::wrap(Alone(Mutex::new(Body::from_stream(parts))));
    let r = w.ask(APP_ID, "POST", "/echo", &[c, ("origin", &own)]).body(parts).send().await;
    assert!(r.map_or(true, |r| r.status() != 200), "eight are too many");

    assert_eq!(w.get("/large", &[c]).await.status(), 502);
    let mut r = w.get("/large/parts", &[c]).await;
    let mut got = 0;
    let cut = loop {
        match r.chunk().await {
            Ok(Some(part)) => got += part.len() as u64,
            Ok(None) => break false,
            Err(_) => break true,
        }
    };
    assert!(cut && got <= LIMITS.file, "{got}");
    let r = w.get("/large", &[c]).await;
    assert!(r.text().await.unwrap().contains("larger than 25 MB"), "it says what to do");
    // in pieces it is as large as in one
    assert_eq!(w.get("/part/of/giant", &[c]).await.status(), 502);
}

#[tokio::test]
async fn pictures_of_people() {
    let w = World::new().await;
    let r = w.ask(APP_ID, "GET", "/.zrzur/avatar/7", &[]).send().await.unwrap();
    assert_eq!(r.status(), 403, "no seat, no picture");
    let cookie = w.sit("t1", "7").await;
    let of = |path: &'static str, more: &[(&str, &str)]| w.ask(APP_ID, "GET", path, more).header("cookie", &cookie).send();
    let r = of("/.zrzur/avatar/7", &[("sec-fetch-site", "same-origin")]).await.unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(r.headers()["content-type"], "image/webp");
    assert_eq!(r.headers()["cache-control"], "private, max-age=300");
    assert_eq!(r.headers()["x-content-type-options"], "nosniff");
    assert_eq!(r.bytes().await.unwrap().len(), 900);
    // no picture, a page instead of one, one that is too large, no number
    for path in ["/.zrzur/avatar/5", "/.zrzur/avatar/8", "/.zrzur/avatar/9", "/.zrzur/avatar/", "/.zrzur/avatar/7/x", "/.zrzur/avatar/01KUSER", "/.zrzur/avatar/123456789012345678901"] {
        assert_eq!(of(path, &[]).await.unwrap().status(), 404, "{path}");
    }
    assert_eq!(of("/.zrzur/avatar/7", &[("sec-fetch-site", "cross-site")]).await.unwrap().status(), 403);
    w.api.up.store(false, Relaxed);
    assert_eq!(of("/.zrzur/avatar/7", &[]).await.unwrap().status(), 502);
}

#[tokio::test]
async fn sockets() {
    let w = World::new().await;
    let seat = w.sit("1", "7").await;
    assert_eq!(w.socket(&seat, "http://evil.example", "/live").await.err(), Some(403), "a foreign page");
    assert_eq!(w.socket("a=1", "", "/live").await.err(), Some(403), "no seat");
    assert_eq!(w.socket(&seat, "", "/echo").await.err(), Some(502), "no socket there");
    let mut ws = w.socket(&seat, "", "/live").await.unwrap();
    let Some(Ok(Message::Text(who))) = ws.next().await else { panic!("the developer's word") };
    assert!(who.matches('.').count() == 2 && who != "forged", "{who}");
    ws.send(Message::Text("hello".into())).await.unwrap();
    assert!(matches!(ws.next().await, Some(Ok(Message::Text(t))) if t == "hello"));
    ws.send(Message::Binary(vec![1, 2])).await.unwrap();
    assert!(matches!(ws.next().await, Some(Ok(Message::Binary(b))) if b == [1, 2]));

    let mut more = vec![];
    for _ in 0..3 {
        more.push(w.socket(&seat, "", "/live").await.unwrap());
    }
    assert_eq!(w.socket(&seat, "", "/live").await.err(), Some(429), "at most four");
    // the developer's reason arrives, and the place is free again
    ws.send(Message::Text("bye".into())).await.unwrap();
    assert_eq!(closed(&mut ws, 3).await, 4401);
    tokio::time::sleep(Duration::from_millis(200)).await;
    let mut ws = w.socket(&seat, "", "/live").await.unwrap();
    for _ in 0..1000 {
        if ws.send(Message::Text("{}".into())).await.is_err() { break }
    }
    closed(&mut ws, 4).await;
    let mut giant = more.pop().unwrap();
    let _ = giant.send(Message::Text("x".repeat(400_000))).await;
    closed(&mut giant, 4).await;
}

#[tokio::test]
async fn who_leaves_is_out_with_everything() {
    let w = World::new().await;
    let (a, b) = (w.sit("1", "7").await, w.sit("2", "8").await);
    let mut ws = w.socket(&a, "", "/live").await.unwrap();
    let mut other = w.socket(&b, "", "/live").await.unwrap();
    let mut endless = w.get("/endless", &[("cookie", &a)]).await;
    assert!(endless.chunk().await.unwrap().is_some());
    w.s.gate.look().await;
    assert_eq!(w.get("/echo", &[("cookie", &a)]).await.status(), 200);

    *w.api.people.lock().unwrap() = vec!["8".into()];
    w.s.gate.look().await;
    assert_eq!(closed(&mut ws, 3).await, 1008);
    assert_eq!(w.get("/echo", &[("cookie", &a)]).await.status(), 403);
    let ended = tokio::time::timeout(Duration::from_secs(3), async { while let Ok(Some(_)) = endless.chunk().await {} }).await;
    assert!(ended.is_ok(), "a running answer ends too");
    let _ = other.next().await;
    other.send(Message::Text("still here".into())).await.unwrap();
    assert!(matches!(other.next().await, Some(Ok(Message::Text(t))) if t == "still here"));

    // no answer is not a no at once, and a no after a while
    w.api.up.store(false, Relaxed);
    w.s.gate.look().await;
    assert_eq!(w.get("/echo", &[("cookie", &b)]).await.status(), 200);
    for seat in w.s.gate.seats.lock().unwrap().values_mut() {
        seat.heard -= PATIENCE;
    }
    w.s.gate.sweep();
    assert_eq!(w.get("/echo", &[("cookie", &b)]).await.status(), 503);
}

/// The API was away, for a new version of it for example: nothing passes in
/// that time, and then the same page goes on with the seat it has
#[tokio::test]
async fn the_api_comes_back_and_the_page_goes_on() {
    let w = World::new().await;
    let (a, b) = (w.sit("1", "7").await, w.sit("2", "8").await);
    let mut ws = w.socket(&a, "", "/live").await.unwrap();
    let away = |by: Duration| {
        for seat in w.s.gate.seats.lock().unwrap().values_mut() {
            seat.heard -= by;
        }
        w.s.gate.sweep();
    };
    w.api.up.store(false, Relaxed);
    away(PATIENCE);
    assert_eq!(closed(&mut ws, 3).await, 1008);
    w.s.gate.look().await;
    assert_eq!(w.get("/echo", &[("cookie", &a)]).await.status(), 503, "no answer means no");
    assert_eq!(w.socket(&a, "", "/live").await.err(), Some(503));

    // 7 may still be here, 8 has left meanwhile
    *w.api.people.lock().unwrap() = vec!["7".into()];
    w.api.up.store(true, Relaxed);
    w.s.gate.look().await;
    assert_eq!(w.get("/echo", &[("cookie", &a)]).await.status(), 200);
    assert_eq!(w.get("/echo", &[("cookie", &b)]).await.status(), 403);
    let mut ws = w.socket(&a, "", "/live").await.expect("the same seat");

    // and whoever leaves later is out as always
    *w.api.people.lock().unwrap() = vec![];
    w.s.gate.look().await;
    assert_eq!(closed(&mut ws, 3).await, 1008);
    assert_eq!(w.get("/echo", &[("cookie", &a)]).await.status(), 403);

    // not for ever
    let c = w.sit("3", "9").await;
    away(FORGOTTEN);
    assert_eq!(w.get("/echo", &[("cookie", &c)]).await.status(), 403);
}

#[tokio::test]
async fn enough_is_enough() {
    let w = World::new().await;
    let seat = w.sit("1", "7").await;
    let ask = |seat: String, n: usize| {
        let w = &w;
        async move {
            let one = |_| async { w.get("/echo", &[("cookie", &seat)]).await.status().as_u16() };
            futures::stream::iter(0..n).map(one).buffer_unordered(20).collect::<Vec<_>>().await
        }
    };
    let codes = ask(seat, REQUESTS[0] as usize + 100).await;
    assert_eq!(codes.iter().filter(|c| **c == 429).count(), 100);
    let again = w.sit("2", "7").await;
    assert_eq!(ask(again, 1).await, [429], "opening it again gives nothing new");
    let other = w.sit("3", "8").await;
    assert_eq!(ask(other, 1).await, [200], "somebody else is not concerned");
    assert!(!Spent::new((10, 100)).take(1, 101));
}

/// What one person is refused is not taken from the session and the activity
#[tokio::test]
async fn one_person_does_not_use_up_what_others_have() {
    let w = World::new().await;
    let (_greedy, other) = (w.sit("1", "7").await, w.sit("2", "8").await);
    let purse = w.s.gate.seats.lock().unwrap().values().find(|s| s.guest.ticket.person == "7").unwrap().guest.purse.clone();
    let good = (0..REQUESTS[2] + 1000).filter(|_| purse.take(1, 0)).count();
    assert_eq!(good as u32, REQUESTS[0]);
    // and far more bytes than the whole session may have
    let good = (0..LIMITS.session() / (1 << 20) + 100).filter(|_| purse.take(0, 1 << 20)).count();
    assert_eq!(good as u64, LIMITS.person >> 20);
    assert_eq!(w.get("/echo", &[("cookie", &other)]).await.status(), 200);
}

#[tokio::test]
async fn a_fault_is_not_a_no() {
    let w = World::new().await;
    let (a, b) = (w.sit_in("1", "7", "s1").await, w.sit_in("2", "7", "s2").await);
    let status = async |seat: &str| w.get("/echo", &[("cookie", seat)]).await.status().as_u16();
    // the API can say nothing about one session: that one stays for now, and
    // a real no in the other one counts
    *w.api.broken.lock().unwrap() = vec!["s1".into()];
    *w.api.people.lock().unwrap() = vec!["8".into()];
    w.s.gate.look().await;
    assert_eq!((status(&a).await, status(&b).await), (200, 403));
    // but not for ever
    for seat in w.s.gate.seats.lock().unwrap().values_mut() {
        seat.heard -= PATIENCE;
    }
    w.s.gate.look().await;
    w.s.gate.sweep();
    assert_eq!(status(&a).await, 503);
}

#[tokio::test]
async fn a_slow_answer_holds_up_nobody_else() {
    let w = World::new().await;
    // more than one question's worth, and one that takes for ever
    let mut seats = vec![];
    for i in 0..45 {
        seats.push(w.sit_in(&format!("t{i}"), "7", &format!("s{i}")).await);
    }
    w.s.gate.look().await;
    let mut asked = std::mem::take(&mut *w.api.asked.lock().unwrap());
    asked.sort();
    assert_eq!(asked, [5, 20, 20]);
    let slow = w.sit_in("x", "7", "slow").await;
    w.s.gate.seats.lock().unwrap().retain(|_, s| s.guest.ticket.session == "slow");
    let gate = w.s.gate.clone();
    tokio::spawn(async move { gate.look().await });
    tokio::time::sleep(Duration::from_millis(100)).await;
    let quick = w.sit_in("y", "7", "quick").await;
    *w.api.people.lock().unwrap() = vec![];
    // the next round comes while the first one still waits, and does not ask
    // the slow one again
    let started = Instant::now();
    w.s.gate.look().await;
    assert!(started.elapsed() < Duration::from_secs(1));
    assert_eq!(w.get("/echo", &[("cookie", &quick)]).await.status(), 403);
    assert_eq!(w.get("/echo", &[("cookie", &slow)]).await.status(), 200);
    assert_eq!(*w.api.asked.lock().unwrap(), [1, 1]);
}

/// A large activity is asked about in equal pieces of work, four at a time
#[tokio::test]
async fn many_people_are_asked_about_in_parts() {
    let w = World::new().await;
    for session in 0..24 {
        for person in 0..60 {
            w.sit_in(&format!("t{session}-{person}"), &format!("{person}"), &format!("s{session}")).await;
        }
    }
    w.api.takes.store(50, Relaxed);
    w.s.gate.look().await;
    // 180 people each
    assert_eq!(*w.api.asked.lock().unwrap(), [3; 8]);
    assert_eq!(w.api.most.load(Relaxed), 4);
}

/// The developer sends and the page takes nothing: cut, and nothing is kept
#[tokio::test]
async fn a_page_that_takes_nothing_is_cut() {
    let w = World::new().await;
    let seat = w.sit("1", "7").await;
    let mut ws = w.socket(&seat, "", "/live").await.unwrap();
    ws.send(Message::Text("flood".into())).await.unwrap();
    let guest = w.s.gate.seats.lock().unwrap().values().next().unwrap().guest.clone();
    assert_eq!(guest.sockets.available_permits(), MAX_SOCKETS - 1);
    let free = async { while guest.sockets.available_permits() < MAX_SOCKETS { tokio::time::sleep(Duration::from_millis(200)).await } };
    tokio::time::timeout(STALLED + Duration::from_secs(8), free).await.expect("cut");
    drop(ws);
}

/// What a second start needs: files that stay on the disk, parts of a file,
/// and packed ones as they are
#[tokio::test]
async fn large_games_load_quickly() {
    let w = World::new().await;
    let seat = w.sit("1", "7").await;
    let of = |r: &reqwest::Response, name: &str| r.headers().get(name).map(|v| v.to_str().unwrap().to_owned()).unwrap_or_default();
    let r = w.get("/asset", &[("cookie", &seat), ("accept-encoding", "br, gzip")]).await;
    assert_eq!(of(&r, "cache-control"), "private, max-age=31536000, immutable");
    assert_eq!((of(&r, "vary"), of(&r, "content-encoding"), of(&r, "etag")), ("accept-encoding".into(), "br".into(), "\"v1\"".into()));
    assert_eq!(r.bytes().await.unwrap(), "packed", "never unpacked on the way");
    // the developer's own word about cookies counts, and one that sets one
    for path in ["/asset/cookie", "/asset/sets", "/kept", "/echo"] {
        assert!(of(&w.get(path, &[("cookie", &seat)]).await, "vary").contains("cookie"), "{path}");
    }
    let r = w.get("/part", &[("cookie", &seat), ("range", "bytes=4-7")]).await;
    assert_eq!((r.status().as_u16(), of(&r, "content-range"), of(&r, "accept-ranges")), (206, "bytes 4-7/100".into(), "bytes".into()));
    assert_eq!(r.text().await.unwrap(), "4567");
    // what is about one person never stays
    for path in ["/.zrzur/frame", "/.zrzur/keys", "/.zrzur/start?ticket=x.y"] {
        assert!(of(&w.get(path, &[("cookie", &seat)]).await, "cache-control").contains("no-store"), "{path}");
    }
}

/// Which files an app may keep: said on our own page alone, never by a
/// developer. The test version beside a published activity shares nothing
#[tokio::test]
async fn files_are_kept_by_version() {
    let w = World::new().await;
    let start = async |channel: &str, id: &str| {
        let ticket = seal_ticket(KEY, &Ticket { app: APP_ID.into(), channel: channel.into(), session: "s".into(), person: "7".into(), name: "Lina".into(), id: id.into(), expires: now() + 30, custom_id: None, referrer_id: None });
        let r = w.get(&format!("/.zrzur/start?ticket={ticket}"), &[]).await;
        assert_eq!(r.status(), 303);
        let cleared = r.headers().get("clear-site-data").map(|v| v.to_str().unwrap().to_owned());
        (r.headers()["set-cookie"].to_str().unwrap().split(';').next().unwrap().to_owned(), cleared)
    };
    let (seat, cleared) = start("ROOM", "one").await;
    assert_eq!(cleared, None);
    let of = |r: &reqwest::Response, name: &str| r.headers().get(name).map(|v| v.to_str().unwrap().to_owned());
    assert_eq!(of(&w.get("/.zrzur/frame", &[("cookie", &seat)]).await, "x-zrzur-files").as_deref(), Some("mark-of_1"));
    for path in ["/marked", "/asset", "/echo", "/.zrzur/x"] {
        assert_eq!(of(&w.get(path, &[("cookie", &seat)]).await, "x-zrzur-files"), None, "{path}");
    }
    assert!(of(&w.get("/asset", &[("cookie", &seat)]).await, "cache-control").unwrap().contains("max-age"));

    let (seat, cleared) = start("ROOM~APP", "two").await;
    assert_eq!(cleared.as_deref(), Some("\"cache\""));
    let r = w.get("/asset", &[("cookie", &seat)]).await;
    assert_eq!((r.status().as_u16(), of(&r, "cache-control").as_deref()), (200, Some("no-store")));
}

/// A game may hold the mouse and read the controller. Nothing else opened.
#[tokio::test]
async fn the_mouse_and_nothing_else() {
    let w = World::new().await;
    let seat = w.sit("1", "7").await;
    for path in ["/.zrzur/frame", "/echo", "/evil"] {
        let r = w.get(path, &[("cookie", &seat)]).await;
        let csp = r.headers()["content-security-policy"].to_str().unwrap();
        let sandbox = csp.split("sandbox ").nth(1).unwrap().split(';').next().unwrap().trim();
        assert_eq!(sandbox, "allow-scripts allow-same-origin allow-forms allow-pointer-lock", "{path}");
        assert!(csp.contains("webrtc 'block'") && !csp.contains('*') && !csp.contains("https:"), "{path}: {csp}");
        // what browsers really go by: no direct connection, no other address
        let connections = r.headers()["connection-allowlist"].to_str().unwrap();
        assert!(connections.starts_with("(response-origin") && !connections.contains("webrtc") && connections.matches("://").count() <= 1, "{path}: {connections}");
        let policy = r.headers()["permissions-policy"].to_str().unwrap();
        let open: Vec<_> = policy.split(", ").filter(|p| !p.ends_with("=()")).collect();
        assert_eq!(open, ["autoplay=(self)", "gamepad=(self)"], "{path}");
        for closed in ["fullscreen=()", "keyboard-lock=()", "camera=()", "microphone=()", "display-capture=()"] {
            assert!(policy.contains(closed), "{closed}");
        }
        for name in ["cross-origin-embedder-policy", "document-policy"] {
            assert!(!r.headers().contains_key(name), "{name}");
        }
    }
    // our own activity needs neither
    let r = w.ask("draw.localhost:14710", "GET", "/", &[]).send().await.unwrap();
    let said = format!("{:?}", r.headers());
    assert!(!said.contains("allow-pointer-lock") && !said.contains("gamepad=(self)"), "{said}");
}

#[test]
fn the_host_sets_the_limits() {
    let of = |file: &'static str| Limits::read(move |name| (name == "ACTIVITIES_FILE_MB").then(|| file.to_owned()));
    assert_eq!((of("50").file, of("50").person, of("50").app), (50 << 20, 1 << 30, 20 << 30));
    // nonsense switches nothing off
    for odd in ["", "0", "-1", "all", "99999999999"] {
        assert_eq!(of(odd).file, 200 << 20, "{odd}");
    }
    // one room never uses up what its activity has, whatever the host sets
    assert_eq!(of("50").session(), 5 << 30);
    for (person, app) in [("1024", "20"), ("102400", "1"), ("1", "102400"), ("2048", "1"), ("102400", "102400"), ("no", "0")] {
        let odd = Limits::read(|name| match name {
            "ACTIVITIES_PERSON_MB" => Some(person.to_owned()),
            "ACTIVITIES_APP_GB" => Some(app.to_owned()),
            _ => None,
        });
        assert!(odd.session() > 0 && odd.session() <= odd.app / 4, "{person} MB, {app} GB");
    }
    // the whole host: only if it says so
    let host = |gb: &'static str| Limits::read(move |name| (name == "ACTIVITIES_HOST_GB").then(|| gb.to_owned())).host;
    assert_eq!((host("100"), host(""), host("0"), host("no")), (100 << 30, u64::MAX, u64::MAX, u64::MAX));
}

/// Two activities, each far below its own limit: together too much
#[tokio::test]
async fn the_whole_host_has_a_limit() {
    let host = Arc::new(Spent::new((u32::MAX, 10)));
    let purse = || Purse([0; 3].map(|_| Arc::new(Spent::new((100, 100)))).into_iter().chain([host.clone()]).collect::<Vec<_>>().try_into().ok().unwrap());
    let (one, two) = (purse(), purse());
    assert!(one.take(1, 6) && !two.take(1, 6) && !one.take(1, 0));
}

/// Bytes of memory of this program
fn memory() -> u64 {
    let said = std::fs::read_to_string("/proc/self/statm").unwrap_or_default();
    said.split(' ').nth(1).and_then(|n| n.parse::<u64>().ok()).unwrap_or(0) * 4096
}

/// A hundred who read a large file slowly: nothing of it is kept here, and
/// others notice nothing
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_hundred_slow_readers() {
    let w = World::new().await;
    let mut slow = vec![];
    let before = memory();
    for n in 0..100 {
        let seat = w.sit_in(&format!("t{n}"), &format!("{}", n + 100), &format!("s{}", n / 20)).await;
        let mut r = w.get("/large/parts", &[("cookie", &seat)]).await;
        assert!(r.chunk().await.unwrap().is_some());
        slow.push(r);
    }
    tokio::time::sleep(Duration::from_secs(2)).await;
    let grown = memory().saturating_sub(before) >> 20;
    let other = w.sit("o", "7").await;
    let mut took = vec![];
    for _ in 0..200 {
        let started = Instant::now();
        assert_eq!(w.get("/echo", &[("cookie", &other)]).await.status(), 200);
        took.push(started.elapsed());
    }
    took.sort();
    println!("100 slow readers of 40 MB: {grown} MB more, both ends and the test in it; an answer for somebody else {:?}, slowest {:?}", took[100], took[199]);
    // 4000 if it was kept
    assert!(grown < 600, "{grown} MB");
    assert!(took[100] < Duration::from_millis(100));
}

/// What we add to a move of a game: 24 people, each 30 a second, everybody
/// hears everybody
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn moves_arrive_at_once() {
    let w = World::new().await;
    let direct = w.api.ways.lock().unwrap()[0].1.replace("http://", "");
    let mut seats = vec![];
    for n in 0..24 {
        seats.push(w.sit(&format!("t{n}"), &format!("{}", n + 100)).await);
    }
    let mut middle = vec![];
    for ours in [false, true] {
        let mut players = vec![];
        for seat in &seats {
            players.push(if ours {
                w.socket(seat, "", "/arena").await.unwrap()
            } else {
                let mut ask = format!("ws://{direct}/arena").into_client_request().unwrap();
                ask.headers_mut().insert("sec-websocket-protocol", "bird.v1".parse().unwrap());
                let stream = TcpStream::connect(&direct).await.unwrap();
                stream.set_nodelay(true).unwrap();
                client_async(ask, stream).await.unwrap().0
            });
        }
        let zero = Instant::now();
        let mut all = vec![];
        for (n, player) in players.into_iter().enumerate() {
            all.push(tokio::spawn(async move {
                let (mut to, mut from) = player.split();
                let say = async {
                    tokio::time::sleep(Duration::from_micros(n as u64 * 1380)).await;
                    let mut beat = tokio::time::interval(Duration::from_nanos(33_333_333));
                    for _ in 0..150 {
                        beat.tick().await;
                        let mut one = vec![0u8; 80];
                        one[..8].copy_from_slice(&(zero.elapsed().as_micros() as u64).to_le_bytes());
                        to.send(Message::Binary(one)).await.expect("not cut off");
                    }
                    std::future::pending::<()>().await
                };
                let hear = async {
                    let mut took = vec![];
                    while took.len() < 24 * 150 {
                        let Some(Ok(Message::Binary(one))) = from.next().await else { panic!("cut off after {}", took.len()) };
                        took.push(zero.elapsed().as_micros() as u64 - u64::from_le_bytes(one[..8].try_into().unwrap()));
                    }
                    took
                };
                tokio::select! { _ = say => unreachable!(), took = tokio::time::timeout(Duration::from_secs(20), hear) => took.expect("all of them") }
            }));
        }
        let mut took = vec![];
        for one in all {
            took.extend(one.await.unwrap());
        }
        took.sort();
        let at = |part: f64| took[((took.len() - 1) as f64 * part) as usize];
        println!("{}: {} moves, median {} us, 99 of 100 under {} us, slowest {} us", if ours { "through us" } else { "direct" }, took.len(), at(0.5), at(0.99), at(1.));
        middle.push(at(0.5));
    }
    // where even the direct way takes long, the computer is busy with something
    // else: then we may add as much as it takes itself
    assert!(middle[1].saturating_sub(middle[0]) < middle[0].max(5_000), "{middle:?}");
}

#[tokio::test]
async fn never_to_an_address_inside() {
    use reqwest::dns::Resolve as _;
    // a name that leads inside gives no address to connect to
    let names = Names::new(false);
    assert!(!names.find("a", "localhost").await);
    assert!(names.resolve("localhost".parse().unwrap()).await.is_err());
    assert!(Names::new(true).resolve("localhost".parse().unwrap()).await.is_ok());
    let w = World::new().await;
    for (n, bad) in ["http://10.0.0.1", "https://127.0.0.2", "https://db.internal", "http://birds.org"].into_iter().enumerate() {
        *w.api.ways.lock().unwrap() = vec![("/".into(), bad.into())];
        let start = format!("/.zrzur/start?ticket={}", w.ticket(&n.to_string(), "7", "s"));
        assert_eq!(w.get(&start, &[]).await.status(), 502, "{bad}");
    }
    // local ones only while our own address is local too
    assert!(!Gate::new("https://{app}.birds-apps.com", "http://api", KEY, true, LIMITS, Arc::default()).local);
    let public = Gate::new("https://{app}.birds-apps.com", "http://api", KEY, true, LIMITS, Arc::default());
    assert_eq!(public.app(&format!("{}.birds-apps.com", APP_ID.to_ascii_lowercase())).as_deref(), Some(APP_ID));
    assert_eq!(public.app("draw.birds-apps.com"), None, "our own activity is not a bot's");
    assert!(public.origin(APP_ID).starts_with("https://01k"));
}

/// Everything of these answers, one after the other: what changes every time
/// is written as `#`
async fn all_of(w: &World) -> String {
    let own = "draw.localhost:14710";
    let of_ours = Ticket { app: "draw".into(), channel: "ROOM".into(), session: "s".into(), person: "7".into(), name: "Lina".into(), id: "own".into(), expires: now() + 30, custom_id: None, referrer_id: None };
    let mut all = String::new();
    for (app, ticket) in [(own, seal_ticket(KEY, &of_ours)), (APP_ID, w.ticket("bot", "7", "s"))] {
        let mut seat = String::new();
        let start = format!("/.zrzur/start?ticket={ticket}");
        for path in [start.as_str(), start.as_str(), "/.zrzur/frame", "/", "/evil", "/style.css", "/none", "/.zrzur/x"] {
            let dest = if path.starts_with("/.zrzur") { "document" } else { "iframe" };
            let r = w.ask(app, "GET", path, &[("cookie", &seat), ("sec-fetch-dest", dest), ("sec-fetch-site", if dest == "document" { "none" } else { "same-origin" })]).send().await.unwrap();
            if let Some(set) = r.headers().get("set-cookie").filter(|_| path == start) {
                seat = set.to_str().unwrap().split(';').next().unwrap().to_owned();
            }
            let mut lines: Vec<_> = r.headers().iter().filter(|(name, _)| *name != "date").map(|(name, value)| format!("{name}: {}", value.to_str().unwrap())).collect();
            lines.sort();
            all += &format!("== {app} {} {}\n{}\n", path.split('?').next().unwrap(), r.status().as_u16(), lines.join("\n"));
            if path == "/.zrzur/frame" {
                all += &format!("\n{}\n", r.text().await.unwrap());
            }
        }
    }
    let mut masked = String::new();
    for part in all.split_inclusive(|c: char| !c.is_ascii_hexdigit()) {
        let hex = part.trim_end_matches(|c: char| !c.is_ascii_hexdigit());
        masked += &if matches!(hex.len(), 16 | 48) { format!("#{}", &part[hex.len()..]) } else { part.to_owned() };
    }
    masked
}

/// `as_ever.txt` was written by the service as it was before a browser could
/// show an activity: nothing set, nothing different, to the last letter.
/// Since then one line more for every answer: `connection-allowlist`
#[tokio::test]
async fn without_an_app_everything_is_as_ever() {
    assert_eq!(all_of(&World::new().await).await, include_str!("as_ever.txt").replace("\r\n", "\n"));
    // and the desktop app gets the same where a browser may show it too
    assert_eq!(all_of(&World::shown_by(WEB).await).await, include_str!("as_ever.txt").replace("\r\n", "\n"));
}

const WEB: &str = "http://localhost:5173";

impl World {
    /// A seat in a frame of the app in a browser
    async fn frame(&self, app: &str, ticket: &str, referer: &str) -> reqwest::Response {
        self.ask(app, "GET", &format!("/.zrzur/start?ticket={ticket}"), &[("sec-fetch-dest", "iframe"), ("sec-fetch-site", "cross-site"), ("referer", referer)]).send().await.unwrap()
    }
}

#[tokio::test]
async fn in_a_frame_of_the_app() {
    let w = World::shown_by(&format!("{WEB} https://app.example")).await;
    let ours = |id: &str| seal_ticket(KEY, &Ticket { app: "draw".into(), channel: "ROOM".into(), session: "s".into(), person: "7".into(), name: "Lina".into(), id: id.into(), expires: now() + 30, custom_id: None, referrer_id: None });
    for (app, first, second) in [("draw.localhost:14710", ours("a"), ours("b")), (APP_ID, w.ticket("a", "7", "s"), w.ticket("b", "7", "s"))] {
        for bad in ["http://evil.example/", "http://localhost:5174/", "http://localhost:5173.evil.example/"] {
            let r = w.frame(app, &first, bad).await;
            assert!(r.status() == 403 && !r.headers().contains_key("set-cookie"), "{bad}");
        }
        // it did not cost the ticket
        let r = w.frame(app, &first, "http://localhost:5173/").await;
        assert_eq!(r.status(), 303);
        let set = r.headers()["set-cookie"].to_str().unwrap().to_owned();
        assert!(set.starts_with("__Host-zrzur-activity=") && set.ends_with("; Path=/; Secure; HttpOnly; SameSite=None; Partitioned"), "{set}");
        let seat = set.split(';').next().unwrap().to_owned();
        let c = ("cookie", seat.as_str());
        let ask = async |method: &str, path: &str, headers: &[(&str, &str)]| w.ask(app, method, path, &[&[c], headers].concat()).send().await.unwrap();

        let r = ask("GET", "/.zrzur/frame", &[("sec-fetch-dest", "iframe"), ("sec-fetch-site", "cross-site")]).await;
        let csp = r.headers()["content-security-policy"].to_str().unwrap().to_owned();
        assert!(csp.contains(&format!("; frame-ancestors {WEB};")) && !csp.contains("app.example") && !csp.contains('*'), "only the app that opened it: {csp}");
        let body = r.text().await.unwrap();
        for part in [format!("const app='{WEB}'"), "parent.postMessage(JSON.stringify(e.data),app)".into(), "e.source===parent&&e.origin===app".into()] {
            assert!(body.contains(&part), "{part}: {body}");
        }
        assert!(!body.contains("webview") && !body.contains(seat.split('=').nth(1).unwrap()));
        // a page of ours may be told `web`; those of developers know two words
        assert_eq!(body.contains("platform=web"), app != APP_ID);

        let r = ask("GET", "/", &[("sec-fetch-dest", "iframe"), ("sec-fetch-site", "same-origin")]).await;
        assert_eq!(r.status(), 200);
        assert!(r.headers()["content-security-policy"].to_str().unwrap().contains(&format!("; frame-ancestors 'self' {WEB};")));

        // another site with the person's seat
        for site in ["cross-site", "same-site", "none"] {
            for path in ["/", "/style.css", "/echo", "/.zrzur/avatar/7"] {
                assert_eq!(ask("GET", path, &[("sec-fetch-site", site), ("sec-fetch-dest", "iframe")]).await.status(), 403, "{site} {path}");
            }
        }
        assert_eq!(ask("GET", "/", &[]).await.status(), 403);
        assert_eq!(ask("GET", "/.zrzur/frame", &[("sec-fetch-dest", "document"), ("sec-fetch-site", "none")]).await.status(), 403);
        for headers in [&[("sec-fetch-site", "same-origin")][..], &[("sec-fetch-site", "cross-site"), ("origin", WEB)], &[("sec-fetch-site", "same-origin"), ("origin", "null")]] {
            assert!(matches!(ask("POST", "/echo", headers).await.status().as_u16(), 403 | 405), "{headers:?}");
        }
        // a seat taken again in the desktop app is one of the desktop app
        let r = w.ask(app, "GET", &format!("/.zrzur/start?ticket={second}"), &[("sec-fetch-dest", "document")]).send().await.unwrap();
        assert!(r.headers()["set-cookie"].to_str().unwrap().ends_with("; SameSite=Lax"));
        assert_eq!(ask("GET", "/", &[("sec-fetch-site", "same-origin")]).await.status(), 403, "the old one is gone");
    }
}

#[tokio::test]
async fn a_developers_page_in_a_frame() {
    let w = World::shown_by(WEB).await;
    let r = w.frame(APP_ID, &w.ticket("1", "7", "s"), "http://localhost:5173/").await;
    let seat = r.headers()["set-cookie"].to_str().unwrap().split(';').next().unwrap().to_owned();
    let own = format!("http://{}.localhost:14710", APP_ID.to_ascii_lowercase());
    let (c, site) = (("cookie", seat.as_str()), ("sec-fetch-site", "same-origin"));
    let r = w.get("/evil", &[c, site]).await;
    let cookies: Vec<_> = r.headers().get_all("set-cookie").iter().collect();
    assert_eq!(cookies, ["a=1; Path=/; Secure; SameSite=None; Partitioned"], "never wider than its own address, and never ours");
    assert_eq!(w.ask(APP_ID, "POST", "/echo", &[c, site, ("origin", &own)]).send().await.unwrap().status(), 200);
    // sockets: only with its own origin, whatever else is said
    assert!(w.socket(&seat, "", "/live").await.is_ok());
    for origin in [WEB, "http://evil.example", "null", "http://draw.localhost:14710"] {
        assert_eq!(w.socket(&seat, origin, "/live").await.err(), Some(403), "{origin}");
    }
}
