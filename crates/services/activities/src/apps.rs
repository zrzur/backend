//! The app in a browser: it shows an activity in a frame of its page, so our
//! page there stands on another site than the one the person is on. Which
//! apps may do that is set by the host; none is, unless it says so, and then
//! everything is as in the desktop app alone.
//!
//! A seat remembers the app that opened it. In a frame the cookie has to be
//! `SameSite=None`, which would let any site ask in the person's name: what
//! `Lax` refused is refused here instead ([`from_the_page`]).
use axum::http::{HeaderMap, Method};
use reqwest::Url;

/// The origins of `ACTIVITIES_APPS`
#[derive(Default)]
pub struct Apps(Vec<String>);

fn word<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|value| value.to_str().ok())
}

/// `https://app.example`, or one of this computer over http. It goes into
/// headers and into a script: nothing but the letters of a name may be in it.
fn origin_of(app: &str) -> Option<String> {
    let url = Url::parse(app).ok()?;
    let host = url.host_str()?;
    let here = host == "localhost" || host == "127.0.0.1" || host.ends_with(".localhost");
    let good = (url.scheme() == "https" || url.scheme() == "http" && here)
        && host.bytes().all(|b| b.is_ascii_alphanumeric() || b"-.".contains(&b))
        && url.username().is_empty()
        && url.password().is_none()
        && url.path() == "/"
        && url.query().is_none()
        && url.fragment().is_none();
    good.then(|| url.origin().ascii_serialization())
}

impl Apps {
    /// `list`: origins with spaces or commas between them. `address`: where
    /// activities are; no page there may show another one in a frame.
    pub fn read(list: &str, address: &str) -> Self {
        let zone = address.split_once("{app}").map_or("", |(_, zone)| zone).split([':', '/']).next().unwrap_or("").to_ascii_lowercase();
        let mut apps = vec![];
        for app in list.split([',', ' ', '\n', '\t']).filter(|app| !app.is_empty()) {
            let origin = origin_of(app).filter(|origin| {
                let host = origin.split("://").nth(1).and_then(|host| host.split(':').next()).unwrap_or("");
                zone.is_empty() || !host.ends_with(&zone)
            });
            match origin {
                Some(origin) if !apps.contains(&origin) => apps.push(origin),
                Some(_) => {}
                None => println!("ACTIVITIES_APPS: {app:?} is left out: https://name of the app, without a path, and not below the activities' own domain"),
            }
        }
        Self(apps)
    }

    /// The app in whose frame a seat is asked for; none: the desktop app,
    /// which opens the page itself. An error: a frame of somebody else, who
    /// could put a person into a seat of their own.
    pub fn opens(&self, headers: &HeaderMap) -> Result<Option<String>, ()> {
        if self.0.is_empty() || word(headers, "sec-fetch-dest") != Some("iframe") {
            return Ok(None);
        }
        let from = word(headers, "referer").and_then(|from| Url::parse(from).ok()).ok_or(())?.origin().ascii_serialization();
        self.0.iter().find(|app| **app == from).cloned().map(Some).ok_or(())
    }
}

/// How the cookie of a page in a frame is kept: by the browser for this app
/// alone, and sent there at all
pub const IN_A_FRAME: &str = "SameSite=None; Partitioned";

/// Whether a request of a seat in a frame comes from the activity's own page.
/// `frame`: our page around it, which the app itself opens; who may show it
/// is said there. `own`: the activity's origin.
pub fn from_the_page(method: &Method, headers: &HeaderMap, own: &str, frame: bool) -> bool {
    let origin = headers.get("origin");
    let ours = origin.is_some_and(|origin| origin.as_bytes() == own.as_bytes());
    if headers.contains_key("upgrade") {
        // browsers say the origin of every socket, and not all of them more
        return ours;
    }
    if frame && method == Method::GET {
        return word(headers, "sec-fetch-dest") == Some("iframe");
    }
    let reads = matches!(*method, Method::GET | Method::HEAD);
    word(headers, "sec-fetch-site") == Some("same-origin") && (ours || reads && origin.is_none())
}

/// The part of our page that passes messages on, between the page `f` and
/// the app
pub fn messenger(app: Option<&str>) -> String {
    let Some(app) = app else {
        return "const app=window.chrome&&window.chrome.webview,f=document.getElementById('f');
addEventListener('message',e=>{if(e.source===f.contentWindow&&e.origin===location.origin&&app)app.postMessage(JSON.stringify(e.data))});
if(app)app.addEventListener('message',e=>f.contentWindow.postMessage(e.data,location.origin));"
            .to_owned();
    };
    format!(
        "const app='{app}',f=document.getElementById('f');
addEventListener('message',e=>{{
if(e.source===f.contentWindow&&e.origin===location.origin)parent.postMessage(JSON.stringify(e.data),app);
else if(e.source===parent&&e.origin===app)f.contentWindow.postMessage(e.data,location.origin);
}});"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const ZONE: &str = "https://{app}.pages.example";

    fn of(pairs: &[(&'static str, &str)]) -> HeaderMap {
        pairs.iter().map(|(name, value)| (name.parse().unwrap(), value.parse().unwrap())).collect::<Vec<(axum::http::HeaderName, _)>>().into_iter().collect()
    }

    #[test]
    fn only_whole_names_of_apps() {
        let read = |list: &str| Apps::read(list, ZONE).0;
        assert_eq!(read("https://app.zrzur.example, https://BETA.zrzur.example/ http://localhost:5173\nhttps://app.zrzur.example"), ["https://app.zrzur.example", "https://beta.zrzur.example", "http://localhost:5173"]);
        assert!(read("").is_empty() && read(" , ").is_empty());
        for bad in [
            "*", "https://*", "https://*.zrzur.example", "app.zrzur.example", "http://app.zrzur.example", "https://app.zrzur.example/x", "https://app.zrzur.example?x", "https://u@app.zrzur.example",
            "https:", "null", "'self'", "https://a.example;script-src", "https://a.example'", "data:text/html,x", "tauri://localhost", "https://draw.pages.example", "https://x.y.pages.example:444", "http://localhost.evil.example",
        ] {
            assert!(read(bad).is_empty(), "{bad}");
        }
        assert!(Apps::read("http://draw.localhost:1", "http://{app}.localhost:14710").0.is_empty());
        assert_eq!(Apps::read("http://localhost:1", "http://{app}.localhost:14710").0.len(), 1);
    }

    #[test]
    fn who_opens_a_seat() {
        let apps = Apps::read("https://a.example https://b.example", ZONE);
        let from = |referer: &str| apps.opens(&of(&[("sec-fetch-dest", "iframe"), ("referer", referer)]));
        assert_eq!(from("https://b.example/"), Ok(Some("https://b.example".into())));
        for bad in ["https://evil.example/", "https://a.example.evil.example/", "http://a.example/", "https://a.example:444/", "https://a.example@evil.example/", "x"] {
            assert_eq!(from(bad), Err(()), "{bad}");
        }
        assert_eq!(apps.opens(&of(&[("sec-fetch-dest", "iframe")])), Err(()), "a frame that does not say whose it is");
        assert_eq!(apps.opens(&of(&[("sec-fetch-dest", "document"), ("referer", "https://a.example/")])), Ok(None), "the desktop app");
        assert_eq!(Apps::default().opens(&of(&[("sec-fetch-dest", "iframe"), ("referer", "https://evil.example/")])), Ok(None), "as ever while nothing is set");
    }

    #[test]
    fn what_lax_refused() {
        let own = "https://draw.pages.example";
        let may = |method: Method, headers: &[(&'static str, &str)]| from_the_page(&method, &of(headers), own, false);
        assert!(may(Method::GET, &[("sec-fetch-site", "same-origin")]));
        assert!(may(Method::POST, &[("sec-fetch-site", "same-origin"), ("origin", own)]));
        assert!(may(Method::GET, &[("upgrade", "websocket"), ("origin", own)]), "Chrome says no more than this of a socket");
        for site in ["cross-site", "same-site", "none", ""] {
            assert!(!may(Method::GET, &[("sec-fetch-site", site)]), "{site}");
            assert!(!may(Method::POST, &[("sec-fetch-site", site), ("origin", own)]), "{site}");
        }
        assert!(!may(Method::GET, &[]), "a browser that does not say it");
        for method in [Method::POST, Method::PUT, Method::PATCH, Method::DELETE] {
            assert!(!may(method, &[("sec-fetch-site", "same-origin")]), "who changes something says where from");
        }
        for origin in ["https://evil.example", "https://bird.pages.example", "null", "https://app.zrzur.example"] {
            assert!(!may(Method::POST, &[("sec-fetch-site", "same-origin"), ("origin", origin)]), "{origin}");
            assert!(!may(Method::GET, &[("sec-fetch-site", "same-origin"), ("origin", origin)]), "{origin}");
            assert!(!may(Method::GET, &[("upgrade", "websocket"), ("sec-fetch-site", "same-origin"), ("origin", origin)]), "{origin}");
        }
        assert!(!may(Method::GET, &[("upgrade", "websocket"), ("sec-fetch-site", "same-origin")]));
        // our page around it is opened by the app, from another site
        let frame = |headers: &[(&'static str, &str)]| from_the_page(&Method::GET, &of(headers), own, true);
        assert!(frame(&[("sec-fetch-dest", "iframe"), ("sec-fetch-site", "cross-site")]));
        assert!(!frame(&[("sec-fetch-dest", "empty"), ("sec-fetch-site", "cross-site")]) && !frame(&[("sec-fetch-dest", "document")]) && !frame(&[]));
    }
}
