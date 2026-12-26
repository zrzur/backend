//! WebSockets of an activity's page. One message at a time in each
//! direction and nothing in a queue: who does not take a message in time is
//! cut, so a stalled side costs one message of memory and not more.
use std::{sync::Arc, time::{Duration, Instant}};

use axum::{
    extract::{ws, FromRequestParts as _, WebSocketUpgrade},
    http::{request::Parts, Method, StatusCode},
};
use futures::{Sink, SinkExt as _, StreamExt as _};
use tokio_tungstenite::{
    tungstenite::{
        handshake::{client::generate_key, derive_accept_key},
        protocol::{frame::coding::CloseCode, CloseFrame, Role, WebSocketConfig},
        Message,
    },
    WebSocketStream,
};

use super::{Gate, Guest, STALLED};
use crate::{plain, Page};

const MAX_MESSAGE: usize = 256 << 10;
/// Messages a second and at once, from the page: a game that sends every
/// picture of a fast screen (144) passes, a flood does not
const PACE: (f32, f32) = (150., 300.);
/// and to it: many people's moves come together there
const PACE_BACK: (f32, f32) = (2000., 4000.);
/// Nothing heard, not even an answer to our question
const SILENT: Duration = Duration::from_secs(75);
const PING: Duration = Duration::from_secs(25);

struct Pace {
    pace: (f32, f32),
    left: f32,
    last: Instant,
}

impl Pace {
    fn new(pace: (f32, f32)) -> Self {
        Self { pace, left: pace.1, last: Instant::now() }
    }

    fn one_more(&mut self) -> bool {
        self.left = (self.left + self.last.elapsed().as_secs_f32() * self.pace.0).min(self.pace.1) - 1.;
        self.last = Instant::now();
        self.left >= 0.
    }
}

type Closing = Option<(u16, String)>;

fn why(code: u16, reason: &str) -> Closing {
    Some((code, reason.to_owned()))
}

async fn give<S: Sink<M> + Unpin, M>(to: &mut S, message: M) -> bool {
    matches!(tokio::time::timeout(STALLED, to.send(message)).await, Ok(Ok(())))
}

pub async fn open(gate: Arc<Gate>, guest: Guest, url: reqwest::Url, parts: &mut Parts) -> Page {
    let headers = parts.headers.clone();
    let up = match WebSocketUpgrade::from_request_parts(parts, &()).await {
        Ok(up) => up.max_message_size(MAX_MESSAGE).max_frame_size(MAX_MESSAGE).max_write_buffer_size(2 * MAX_MESSAGE),
        Err(_) => return plain(StatusCode::BAD_REQUEST, "a socket is expected"),
    };
    let Ok(place) = guest.sockets.clone().try_acquire_owned() else { return plain(StatusCode::TOO_MANY_REQUESTS, "too many sockets") };

    let key = generate_key();
    let mut ask = gate.headers(&guest.ticket, &Method::GET, &url, &headers);
    ask.remove("accept-encoding");
    ask.remove("content-length");
    for (name, value) in [("connection", "Upgrade"), ("upgrade", "websocket"), ("sec-websocket-version", "13"), ("sec-websocket-key", key.as_str())] {
        ask.insert(name, value.parse().expect("plain text"));
    }
    if let Some(protocols) = headers.get("sec-websocket-protocol") {
        ask.insert("sec-websocket-protocol", protocols.clone());
    }
    if !gate.names.find(&guest.ticket.app, url.host_str().unwrap_or_default()).await {
        return plain(StatusCode::BAD_GATEWAY, "the activity's server has no address");
    }
    let sent = tokio::time::timeout(Duration::from_secs(10), gate.outside.get(url).headers(ask).send()).await;
    let no = || plain(StatusCode::BAD_GATEWAY, "the activity's server does not answer");
    let Ok(Ok(answer)) = sent else { return no() };
    let accepted = answer.headers().get("sec-websocket-accept").is_some_and(|v| v.as_bytes() == derive_accept_key(key.as_bytes()).as_bytes());
    if answer.status().as_u16() != 101 || !accepted {
        return no();
    }
    let protocol = answer.headers().get("sec-websocket-protocol").and_then(|v| v.to_str().ok()).map(str::to_owned);
    let Ok(raw) = answer.upgrade().await else { return no() };
    let mut limits = WebSocketConfig::default();
    limits.max_message_size = Some(MAX_MESSAGE);
    limits.max_frame_size = Some(MAX_MESSAGE);
    limits.max_write_buffer_size = 2 * MAX_MESSAGE;
    let developer = WebSocketStream::from_raw_socket(raw, Role::Client, Some(limits)).await;

    let up = if let Some(protocol) = protocol { up.protocols([protocol]) } else { up };
    up.on_upgrade(move |page| async move {
        between(guest, page, developer).await;
        drop(place);
    })
}

async fn between<T>(guest: Guest, page: ws::WebSocket, developer: WebSocketStream<T>)
where
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let (mut to_page, mut from_page) = page.split();
    let (mut to_developer, mut from_developer) = developer.split();
    let mut here = guest.here.clone();
    let purse = &guest.purse;

    let there = async {
        let mut pace = Pace::new(PACE);
        loop {
            let message = match tokio::time::timeout(SILENT, from_page.next()).await {
                Ok(Some(Ok(message))) => message,
                Ok(Some(Err(_))) => break why(1009, "not a good message"),
                _ => break None,
            };
            if !pace.one_more() {
                break why(1008, "too fast");
            }
            let message = match message {
                ws::Message::Text(text) => Message::Text(text),
                ws::Message::Binary(bytes) => Message::Binary(bytes),
                ws::Message::Close(frame) => break frame.map(|f| (f.code, f.reason.into_owned())),
                _ => continue,
            };
            if !purse.take(0, message.len() as u64) {
                break why(1008, "too much");
            }
            if !give(&mut to_developer, message).await {
                break why(1013, "the activity's server is too slow");
            }
        }
    };
    let back = async {
        let mut pace = Pace::new(PACE_BACK);
        let mut ping = tokio::time::interval_at(tokio::time::Instant::now() + PING, PING);
        loop {
            let message = tokio::select! {
                message = from_developer.next() => message,
                _ = ping.tick() => {
                    if !give(&mut to_page, ws::Message::Ping(vec![])).await {
                        break None;
                    }
                    continue;
                }
            };
            let Some(Ok(message)) = message else { break why(1014, "the activity's server is gone") };
            if !pace.one_more() {
                break why(1008, "too fast");
            }
            let message = match message {
                Message::Text(text) => ws::Message::Text(text),
                Message::Binary(bytes) => ws::Message::Binary(bytes),
                Message::Close(frame) => break frame.map(|f| (f.code.into(), f.reason.into_owned())),
                _ => continue,
            };
            let size = match &message {
                ws::Message::Text(text) => text.len(),
                ws::Message::Binary(bytes) => bytes.len(),
                _ => 0,
            };
            if !purse.take(0, size as u64) {
                break why(1008, "too much");
            }
            if !give(&mut to_page, message).await {
                break None;
            }
        }
    };
    let closing = tokio::select! {
        closing = there => closing,
        closing = back => closing,
        // the seat is gone
        _ = here.changed() => why(1008, "the session is over"),
    };
    // numbers that only stand for "no number" may not be sent
    let closing = closing.filter(|(code, _)| (1000..5000).contains(code) && !matches!(code, 1004 | 1005 | 1006 | 1015));
    let frame = closing.as_ref().map(|(code, reason)| ws::CloseFrame { code: *code, reason: reason.clone().into() });
    let other = closing.map(|(code, reason)| CloseFrame { code: CloseCode::from(code), reason: reason.into() });
    let _ = tokio::time::timeout(Duration::from_secs(2), async {
        futures::join!(to_page.send(ws::Message::Close(frame)), to_developer.send(Message::Close(other)))
    })
    .await;
}
