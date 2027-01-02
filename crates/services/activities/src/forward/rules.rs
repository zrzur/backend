//! What may pass, and how. Plain functions without a network: the page and
//! the developer's server are both treated as an attacker.
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use axum::http::{HeaderMap, HeaderValue, StatusCode};
use revolt_activity_ticket::{clean_prefix, clean_target, Place, Target};
use reqwest::Url;

use crate::COOKIE;

/// Of the page's request, these reach the developer. Not here: the person's
/// address in any form, our cookie, `origin`, `referer`, anything of ours.
pub const PASS_ON: [&str; 13] = [
    "accept",
    "accept-encoding",
    "accept-language",
    "authorization",
    "content-length",
    "content-type",
    "if-match",
    "if-modified-since",
    "if-none-match",
    "if-range",
    "range",
    "user-agent",
    "x-requested-with",
];

/// Whether the browser asks for a page, and not for a file of one
pub fn for_a_page(headers: &HeaderMap) -> bool {
    headers.get("sec-fetch-dest").is_some_and(|dest| matches!(dest.as_bytes(), b"iframe" | b"frame" | b"document"))
}

/// The headers of a usual browser on a computer, asking for a page or for a
/// script of one
pub fn as_a_browser(page: bool, now: u64) -> HeaderMap {
    // a new Chromium about every four weeks; 143 came on 2025-12-02
    let version = 143 + now.saturating_sub(1_764_633_600) / (28 * 24 * 60 * 60);
    let agent = format!("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/{version}.0.0.0 Safari/537.36 Edg/{version}.0.0.0");
    let mut headers = HeaderMap::new();
    headers.insert("user-agent", HeaderValue::from_str(&agent).expect("plain text"));
    headers.insert("accept-language", HeaderValue::from_static("en-US,en;q=0.9"));
    headers.insert("accept-encoding", HeaderValue::from_static("gzip, deflate, br, zstd"));
    let accept = if page {
        headers.insert("sec-fetch-dest", HeaderValue::from_static("iframe"));
        "text/html,application/xhtml+xml,application/xml;q=0.9,image/avif,image/webp,image/apng,*/*;q=0.8,application/signed-exchange;v=b3;q=0.7"
    } else {
        "*/*"
    };
    headers.insert("accept", HeaderValue::from_static(accept));
    headers
}

/// What is said about keeping an answer: the developer's words, but never that
/// anybody besides this person's own browser may keep it
pub fn kept_by_nobody_else(theirs: &HeaderMap) -> HeaderValue {
    let theirs = theirs.get_all("cache-control").iter().filter_map(|v| v.to_str().ok()).collect::<Vec<_>>().join(",").to_ascii_lowercase();
    let known = |word: &&str| {
        let name = word.split('=').next().unwrap_or_default();
        let plain = matches!(*word, "no-cache" | "no-store" | "no-transform" | "must-revalidate" | "immutable");
        let seconds = word.split_once('=').is_some_and(|(_, n)| !n.is_empty() && n.len() < 11 && n.bytes().all(|b| b.is_ascii_digit()));
        plain || matches!(name, "max-age" | "stale-while-revalidate" | "stale-if-error") && seconds
    };
    let mut words: Vec<&str> = theirs.split(',').map(str::trim).filter(known).collect();
    if words.is_empty() {
        words.push("no-cache");
    }
    HeaderValue::from_str(&format!("private, {}", words.join(", "))).expect("known words")
}

/// The developer says that this file is the same for everybody. Then it may
/// come from the disk at the next start, where the person has another seat and
/// so another cookie. One that sets a cookie never is.
fn same_for_all(theirs: &HeaderMap) -> bool {
    let said: Vec<String> = theirs
        .get_all("cache-control")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .map(|word| word.trim().to_ascii_lowercase())
        .collect();
    let has = |word: &str| said.iter().any(|s| s == word || s.starts_with(&format!("{word}=")));
    (has("public") || has("immutable")) && !has("private") && !has("no-store") && !theirs.contains_key("set-cookie")
}

/// The answer is another one for another person, unless its developer says it
/// is not
pub fn by_person(theirs: &HeaderMap) -> HeaderValue {
    let own = if same_for_all(theirs) { "" } else { "cookie" };
    let theirs = theirs.get_all("vary").iter().filter_map(|v| v.to_str().ok()).collect::<Vec<_>>().join(",").to_ascii_lowercase();
    let name = |word: &&str| !word.is_empty() && *word != own && word.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'*'));
    let mut words: Vec<&str> = Some(own).filter(|own| !own.is_empty()).into_iter().collect();
    words.extend(theirs.split(',').map(str::trim).filter(name));
    // never empty: a header without a word is an odd one
    if words.is_empty() {
        words.push("accept-encoding");
    }
    HeaderValue::from_str(&words.join(", ")).expect("names of headers")
}

/// Of a part of a file: how large the whole file is
pub fn whole(theirs: &HeaderMap) -> Option<u64> {
    theirs.get("content-range")?.to_str().ok()?.rsplit('/').next()?.trim().parse().ok()
}

/// Of the developer's answer, these reach the page. Nothing that could make
/// the browser connect elsewhere or loosen our rules is here.
pub const PASS_BACK: [&str; 10] = [
    "accept-ranges",
    "content-encoding",
    "content-language",
    "content-length",
    "content-range",
    "content-type",
    "etag",
    "expires",
    "last-modified",
    "retry-after",
];

/// Ranges a request of this service may never reach. The same list as
/// `revolt_config::net`, which is not used here: this service must not know
/// the platform's configuration.
pub fn is_public_ip(ip: &IpAddr) -> bool {
    const V4: &[(Ipv4Addr, u32)] = &[
        (Ipv4Addr::new(0, 0, 0, 0), 8),
        (Ipv4Addr::new(10, 0, 0, 0), 8),
        (Ipv4Addr::new(100, 64, 0, 0), 10),
        (Ipv4Addr::new(127, 0, 0, 0), 8),
        (Ipv4Addr::new(169, 254, 0, 0), 16),
        (Ipv4Addr::new(172, 16, 0, 0), 12),
        (Ipv4Addr::new(192, 0, 0, 0), 24),
        (Ipv4Addr::new(192, 0, 2, 0), 24),
        (Ipv4Addr::new(192, 168, 0, 0), 16),
        (Ipv4Addr::new(198, 18, 0, 0), 15),
        (Ipv4Addr::new(198, 51, 100, 0), 24),
        (Ipv4Addr::new(203, 0, 113, 0), 24),
        (Ipv4Addr::new(224, 0, 0, 0), 4),
        (Ipv4Addr::new(240, 0, 0, 0), 4),
    ];
    let v4 = |ip: Ipv4Addr| !V4.iter().any(|(net, bits)| u32::from(ip) >> (32 - bits) == u32::from(*net) >> (32 - bits));
    match ip {
        IpAddr::V4(ip) => v4(*ip),
        // only what is really given out (2000::/3), and of that nothing that
        // carries an IPv4 address (6to4, Teredo) or is for examples
        IpAddr::V6(ip) => {
            let s = Ipv6Addr::segments(ip);
            s[0] >> 13 == 1 && s[0] != 0x2002 && !(s[0] == 0x2001 && (s[1] == 0 || s[1] == 0xdb8))
        }
    }
}

/// A path of a request, or nothing if it is an odd one: steps up, hidden in
/// any writing, would leave the developer's folder.
pub fn good_path(path: &str) -> bool {
    let bytes = path.as_bytes();
    let mut plain = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at] == b'%' {
            let Some(code) = path.get(at + 1..at + 3).and_then(|hex| u8::from_str_radix(hex, 16).ok()) else { return false };
            plain.push(code);
            at += 3;
        } else {
            plain.push(bytes[at]);
            at += 1;
        }
    }
    path.starts_with('/')
        && path.len() <= 4096
        && !path.starts_with("//")
        && !plain.iter().any(|b| *b < 0x20 || *b == 0x7f)
        && !path.contains('\\')
        // `%252e` is still an encoded dot for a server that decodes twice
        && !String::from_utf8_lossy(&plain).split(['/', '\\']).any(|part| {
            let part = part.to_ascii_lowercase().replace("%2e", ".");
            // `..;x` is a step up for some servers
            matches!(part.split(';').next(), Some("." | ".."))
        })
}

/// One of the developer's addresses, checked by the same rule as at the API
#[derive(Clone, Debug)]
pub struct Way {
    pub prefix: String,
    pub target: Target,
}

/// The longest path first. Nothing at all if one of them is not good.
pub fn ways(place: &Place, local: bool) -> Option<Vec<Way>> {
    let mut ways = place
        .ways
        .iter()
        .map(|(prefix, target)| Some(Way { prefix: clean_prefix(prefix)?, target: clean_target(target, local)? }))
        .collect::<Option<Vec<_>>>()?;
    ways.sort_by_key(|way| std::cmp::Reverse(way.prefix.len()));
    (!ways.is_empty()).then_some(ways)
}

/// What follows `prefix` in `path`, if it is that folder or in it
fn below<'a>(prefix: &str, path: &'a str) -> Option<&'a str> {
    if prefix.is_empty() || prefix == "/" {
        return Some(path);
    }
    path.strip_prefix(prefix).filter(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// Where a good path of the activity leads to
pub fn lead(ways: &[Way], path: &str, query: Option<&str>) -> Option<Url> {
    // pages made for Discord call their server under this name
    let path = below("/.proxy", path).filter(|rest| !rest.is_empty()).unwrap_or(path);
    let (way, rest) = ways.iter().find_map(|way| Some((way, below(&way.prefix, path)?)))?;
    let mut url = Url::parse(&format!("{}{rest}", way.target.address())).ok()?;
    url.set_query(query);
    // whatever the reader of addresses made of it: the same server and folder
    let inside = url.scheme() == if way.target.https { "https" } else { "http" }
        && url.host_str() == Some(&way.target.host)
        && url.port_or_known_default() == Some(way.target.port)
        && below(&way.target.path, url.path()).is_some();
    inside.then_some(url)
}

/// The scripts a page names, as paths in the activity's address: at most 20.
/// Those from other places never run, so they are left out.
pub fn scripts(html: &str) -> Vec<String> {
    let base = Url::parse("http://activity.invalid/").expect("an address");
    let small = html.to_ascii_lowercase();
    let mut found: Vec<String> = vec![];
    let mut from = 0;
    while let Some(at) = small[from..].find("<script").map(|at| from + at) {
        let end = small[at..].find('>').map_or(small.len(), |end| at + end);
        from = end;
        let Some(src) = small[at..end].find("src").map(|src| at + src + 3) else { continue };
        let Some(value) = html[src..end].trim_start().strip_prefix('=').map(str::trim_start) else { continue };
        let value = match value.chars().next() {
            Some(quote @ ('"' | '\'')) => value[1..].split(quote).next(),
            _ => value.split_whitespace().next(),
        };
        let to = value.filter(|value| !value.is_empty()).and_then(|value| base.join(value).ok());
        let Some(to) = to.filter(|to| to.origin() == base.origin()) else { continue };
        let path = to.query().map_or_else(|| to.path().to_owned(), |query| format!("{}?{query}", to.path()));
        if found.len() < 20 && !found.contains(&path) {
            found.push(path);
        }
    }
    found
}

/// The path in the activity's address for where the developer sends the
/// page, if that is one of its own servers
pub fn lead_back(ways: &[Way], from: &Url, location: &str) -> Option<String> {
    let to = from.join(location).ok()?;
    let port = to.port_or_known_default()?;
    let way = ways.iter().find(|way| {
        to.scheme() == if way.target.https { "https" } else { "http" }
            && to.host_str() == Some(&way.target.host)
            && port == way.target.port
            && below(&way.target.path, to.path()).is_some()
    })?;
    let rest = below(&way.target.path, to.path())?;
    let path = format!("{}{}", way.prefix.trim_end_matches('/'), if rest.is_empty() { "/" } else { rest });
    let path = if let Some(query) = to.query() { format!("{path}?{query}") } else { path };
    // never something the browser reads as another host
    (good_path(path.split('?').next()?) && !path.starts_with("/.zrzur") && path.bytes().all(|b| (0x21..0x7f).contains(&b))).then_some(path)
}

/// The page's own cookies, without ours
pub fn other_cookies(headers: &HeaderMap) -> String {
    let all = headers.get_all("cookie").iter().filter_map(|v| v.to_str().ok()).flat_map(|v| v.split(';')).map(str::trim);
    all.filter(|c| !c.is_empty() && !ours(c)).collect::<Vec<_>>().join("; ")
}

fn ours(cookie: &str) -> bool {
    cookie.split('=').next().unwrap_or("").trim().to_ascii_lowercase().starts_with("__host-zrzur")
}

/// A developer's cookie stays on the activity's own address and can't
/// replace ours. `framed`: the page is in a frame of the app in a browser
pub fn own_cookie(cookie: &str, framed: bool) -> Option<String> {
    let mut parts = cookie.split(';').map(str::trim);
    let first = parts.next()?;
    if !first.contains('=') || first.starts_with('=') || ours(first) || first.len() > 4096 {
        return None;
    }
    let kept = parts.filter(|part| {
        let name = part.split('=').next().unwrap_or("").trim().to_ascii_lowercase();
        // said once, below, where it has to be there
        matches!(name.as_str(), "path" | "max-age" | "expires" | "httponly") || name == "secure" && !framed
    });
    let same_site: &[&str] = if framed { &["Secure", crate::apps::IN_A_FRAME] } else { &["SameSite=Lax"] };
    Some(std::iter::once(first).chain(kept).chain(same_site.iter().copied()).collect::<Vec<_>>().join("; "))
}

/// One header with a number, or none: two lengths are an attack
pub fn length(headers: &HeaderMap) -> Result<Option<u64>, StatusCode> {
    let mut all = headers.get_all("content-length").iter();
    let Some(first) = all.next() else { return Ok(None) };
    let number = first.to_str().ok().filter(|v| v.bytes().all(|b| b.is_ascii_digit())).and_then(|v| v.parse().ok());
    if all.next().is_some() || headers.contains_key("transfer-encoding") {
        return Err(StatusCode::BAD_REQUEST);
    }
    number.map(Some).ok_or(StatusCode::BAD_REQUEST)
}

/// What the page may do: talk to its own address and nothing else. `app`: who
/// shows it in a frame, besides our own page around it
pub fn page_rules(host: &str, secure: bool, app: Option<&str>) -> String {
    let app = app.map(|app| format!(" {app}")).unwrap_or_default();
    let ws = if secure { "wss" } else { "ws" };
    format!(
        "default-src 'self'; script-src 'self' 'unsafe-inline' 'wasm-unsafe-eval' blob:; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; \
         font-src 'self' data:; media-src 'self' data: blob:; connect-src 'self' {ws}://{host} data: blob:; frame-src 'self' blob:; worker-src 'self' blob:; \
         manifest-src 'none'; object-src 'none'; base-uri 'self'; form-action 'self'; frame-ancestors 'self'{app}; webrtc 'block'; \
         sandbox allow-scripts allow-same-origin allow-forms allow-pointer-lock"
    )
}

pub fn seat_cookie(id: &str, framed: bool) -> String {
    format!("{COOKIE}={id}; Path=/; Secure; HttpOnly; {}", if framed { crate::apps::IN_A_FRAME } else { "SameSite=Lax" })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn place(ways: &[(&str, &str)]) -> Place {
        Place { server: "s".into(), room: None, files: String::new(), ways: ways.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect() }
    }
    fn led(path: &str) -> Option<String> {
        let ways = ways(&place(&[("/", "https://a.birds.org/game"), ("/api", "https://api.birds.org"), ("/api/v2", "https://b.birds.org/x")]), false).unwrap();
        lead(&ways, path, Some("q=1")).map(|url| url.to_string())
    }

    #[test]
    fn paths_lead_where_the_owner_said() {
        assert_eq!(led("/").unwrap(), "https://a.birds.org/game/?q=1");
        assert_eq!(led("/x/y.js").unwrap(), "https://a.birds.org/game/x/y.js?q=1");
        assert_eq!(led("/api").unwrap(), "https://api.birds.org/?q=1");
        assert_eq!(led("/api/v1/z").unwrap(), "https://api.birds.org/v1/z?q=1");
        assert_eq!(led("/api/v2/z").unwrap(), "https://b.birds.org/x/z?q=1");
        assert_eq!(led("/apis").unwrap(), "https://a.birds.org/game/apis?q=1", "whole names only");
        assert_eq!(led("/.proxy/api/v1").unwrap(), "https://api.birds.org/v1?q=1");
        assert_eq!(led("/@evil.example/").unwrap(), "https://a.birds.org/game/@evil.example/?q=1");
    }

    #[test]
    fn odd_paths_are_refused() {
        for bad in [
            "", "x", "//evil.example/x", "/../a", "/a/..", "/a/./b", "/%2e%2e/a", "/%2E./a", "/..%2f..%2fa", "/%2e%2e%2f%2e%2e%2fa", "/a/..\\..\\b",
            "/..%5c..%5ca", "/%00", "/a%0d%0ab", "/%", "/%zz", "/%2", "/%252e%252e/a", "/..;/a", "/a%7f",
        ] {
            assert!(!good_path(bad), "{bad}");
        }
        for good in ["/", "/a.b/c..d", "/%20x", "/a%2Fb", "/...", "/.well-known/x", "/%D8%B7.png", "/x;y=1/z"] {
            assert!(good_path(good), "{good}");
        }
        // even if one came through, the address would not leave the folder
        assert_eq!(led("/../secret"), None);
        assert_eq!(led("/%2e%2e/secret"), None);
    }

    #[test]
    fn bad_places_lead_nowhere() {
        for bad in ["http://birds.org", "https://10.0.0.1", "https://birds.org:8080", "http://localhost:1", "https://u@birds.org", "ftp://birds.org", "https://db.internal"] {
            assert!(ways(&place(&[("/", bad)]), false).is_none(), "{bad}");
        }
        assert!(ways(&place(&[("/", "http://127.0.0.1:4180")]), true).is_some());
        assert!(ways(&place(&[("/.zrzur", "https://birds.org")]), false).is_none());
        assert!(ways(&place(&[]), true).is_none());
    }

    #[test]
    fn sent_on_only_inside() {
        let ways = ways(&place(&[("/", "https://a.birds.org/game"), ("/api", "https://api.birds.org")]), false).unwrap();
        let from = Url::parse("https://a.birds.org/game/x/y").unwrap();
        let back = |to: &str| lead_back(&ways, &from, to);
        assert_eq!(back("z?a=1").as_deref(), Some("/x/z?a=1"));
        assert_eq!(back("/game").as_deref(), Some("/"));
        assert_eq!(back("https://api.birds.org/v1#x").as_deref(), Some("/api/v1"));
        for bad in [
            "https://evil.example/", "//evil.example/", "/other", "http://a.birds.org/game", "https://a.birds.org:444/game", "javascript:alert(1)",
            "data:text/html,x", "/game//evil.example", "/game/.zrzur/start?ticket=x", "http://169.254.169.254/", "https://a.birds.org.evil.example/game",
        ] {
            assert_eq!(back(bad), None, "{bad}");
        }
    }

    #[test]
    fn cookies() {
        assert_eq!(own_cookie("a=1; Domain=zrzur.example; Path=/; SameSite=None; Partitioned", false).as_deref(), Some("a=1; Path=/; SameSite=Lax"));
        for bad in ["__Host-zrzur-activity=x", "__HOST-zrzur-activity =x", "a", "=__Host-zrzur-activity=x"] {
            assert_eq!(own_cookie(bad, true).or(own_cookie(bad, false)), None, "{bad}");
        }
        let framed = |cookie| own_cookie(cookie, true);
        assert_eq!(framed("a=1; Domain=pages.example; Path=/; secure; HttpOnly; SameSite=Strict").as_deref(), Some("a=1; Path=/; HttpOnly; Secure; SameSite=None; Partitioned"));
        assert_eq!(framed("a=1").as_deref(), Some("a=1; Secure; SameSite=None; Partitioned"), "kept for this app alone, never without that");
        let mut headers = HeaderMap::new();
        headers.insert("cookie", "a=1; __Host-zrzur-activity=S; b=2".parse().unwrap());
        assert_eq!((crate::cookie(&headers), other_cookies(&headers).as_str()), (Some("S"), "a=1; b=2"));
    }

    #[test]
    fn no_dangerous_header_passes() {
        for name in [
            "content-security-policy", "connection-allowlist", "connection-allowlist-report-only", "report-to", "nel", "link", "alt-svc", "refresh", "location", "service-worker-allowed", "www-authenticate", "clear-site-data",
            "reporting-endpoints", "set-cookie", "access-control-allow-origin", "permissions-policy", "referrer-policy", "sourcemap", "strict-transport-security",
        ] {
            assert!(!PASS_BACK.contains(&name), "{name}");
        }
        for name in ["x-forwarded-for", "forwarded", "x-real-ip", "cf-connecting-ip", "cookie", "x-zrzur-gateway", "origin", "referer", "host", "connection"] {
            assert!(!PASS_ON.contains(&name), "{name}");
        }
    }

    #[test]
    fn two_lengths_are_refused() {
        let mut headers = HeaderMap::new();
        assert_eq!(length(&headers), Ok(None));
        headers.append("content-length", "5".parse().unwrap());
        assert_eq!(length(&headers), Ok(Some(5)));
        headers.append("content-length", "6".parse().unwrap());
        assert!(length(&headers).is_err());
        headers.remove("content-length");
        headers.insert("content-length", "+5".parse().unwrap());
        assert!(length(&headers).is_err());
        headers.insert("content-length", "5".parse().unwrap());
        headers.insert("transfer-encoding", "chunked".parse().unwrap());
        assert!(length(&headers).is_err());
    }

    #[test]
    fn never_inside() {
        for ip in [
            "0.0.0.0", "10.0.0.1", "100.64.0.1", "127.0.0.1", "169.254.169.254", "172.31.255.255", "192.168.1.1", "198.19.0.1", "203.0.113.1", "224.0.0.1",
            "255.255.255.255", "::", "::1", "::ffff:127.0.0.1", "::ffff:8.8.8.8", "::7f00:1", "64:ff9b::7f00:1", "100::1", "2001:db8::1", "2001::1", "2002:7f00:1::",
            "fc00::1", "fe80::1", "fec0::1", "ff02::1",
        ] {
            assert!(!is_public_ip(&ip.parse().unwrap()), "{ip}");
        }
        for ip in ["1.1.1.1", "100.128.0.1", "172.32.0.1", "2606:4700:4700::1111", "2a00:1450:4001::1", "2001:4860:4860::8888"] {
            assert!(is_public_ip(&ip.parse().unwrap()), "{ip}");
        }
    }
}
