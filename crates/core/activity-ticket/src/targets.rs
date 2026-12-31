//! Which addresses an activity of a bot may forward to. The API checks them
//! when an owner saves them, the service again when it forwards: one rule for
//! both. Only the written form is checked here; what a name resolves to is
//! checked where the connection is made.
use url::{Host, Url};

use hmac::Mac as _;

use crate::mac;

/// Names that never belong to a public host
const INSIDE: &[&str] = &[
    "alt", "arpa", "corp", "example", "home", "internal", "intranet", "invalid", "lan", "local", "localdomain",
    "localhost", "onion", "private", "test",
];
const LONGEST: usize = 512;

/// A checked address: `https://host[/folder]`, or a local one in development
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub https: bool,
    pub host: String,
    pub port: u16,
    /// "" or "/folder", without a slash at the end
    pub path: String,
}

impl Target {
    /// On this computer (only with `allow_local_targets`)
    pub fn is_local(&self) -> bool {
        matches!(self.host.as_str(), "localhost" | "127.0.0.1")
    }

    pub fn address(&self) -> String {
        let port = if self.port == if self.https { 443 } else { 80 } { String::new() } else { format!(":{}", self.port) };
        format!("{}://{}{port}{}", if self.https { "https" } else { "http" }, self.host, self.path)
    }
}

/// Plain folder names only: nothing encoded, no dots that climb
fn plain_path(path: &str) -> bool {
    path.split('/').skip(1).all(|part| {
        !part.is_empty()
            && part.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~'))
            && !part.bytes().all(|b| b == b'.')
    })
}

fn plain_host(host: &str) -> bool {
    let labels: Vec<&str> = host.split('.').collect();
    host.len() <= 253
        && labels.len() >= 2
        && labels.iter().all(|l| {
            (1..=63).contains(&l.len())
                && !l.starts_with('-')
                && !l.ends_with('-')
                && l.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
        && labels.last().is_some_and(|l| !INSIDE.contains(l) && !l.bytes().all(|b| b.is_ascii_digit()))
}

/// Read an address an owner typed. `local` lets `http(s)://localhost:<port>`
/// and `127.0.0.1` through, for work on one computer.
pub fn clean_target(raw: &str, local: bool) -> Option<Target> {
    let raw = raw.trim();
    if raw.len() > LONGEST || raw.contains(['\\', '%', '?', '#', '@']) || raw.chars().any(char::is_control) {
        return None;
    }
    let full = if raw.contains("://") { raw.to_owned() } else { format!("https://{raw}") };
    // read before the parser resolves the dots away
    let written = full.split_once("://")?.1;
    let written = written.find('/').map_or("", |at| &written[at..]).trim_end_matches('/');
    let url = Url::parse(&full).ok()?;
    let https = url.scheme() == "https";
    let host = match url.host()? {
        Host::Domain(name) => name.trim_end_matches('.').to_ascii_lowercase(),
        Host::Ipv4(ip) if ip.octets() == [127, 0, 0, 1] => "127.0.0.1".to_owned(),
        _ => return None,
    };
    let target = Target { https, port: url.port_or_known_default()?, path: written.to_owned(), host };
    if !plain_path(written) || (!https && url.scheme() != "http") {
        return None;
    }
    let good = if target.is_local() { local } else { https && target.port == 443 && plain_host(&target.host) };
    // a folder is meant, not one file
    let file = written.rsplit('/').next().is_some_and(|last| last.contains('.'));
    (good && !file).then_some(target)
}

/// A path in the activity's own address: "/" or "/a/b". Ours stay ours.
pub fn clean_prefix(raw: &str) -> Option<String> {
    let raw = raw.trim();
    if raw == "/" {
        return Some("/".to_owned());
    }
    let path = raw.trim_end_matches('/');
    let first = path.strip_prefix('/')?.split('/').next()?;
    (path.len() <= 100 && plain_path(path) && !first.starts_with('.')).then(|| path.to_owned())
}

/// The line that proves a host belongs to the owner of this bot. Always the
/// same, so it can stay in place while the owner moves from host to host.
pub fn host_proof(key: &str, app: &str, owner: &str) -> String {
    let tag = mac(key, "zrzur-activity-host-v1", &format!("{app}:{owner}")).finalize().into_bytes();
    let code: String = tag[..20].iter().map(|b| format!("{b:02x}")).collect();
    format!("zrzur-verification={code}")
}

#[cfg(test)]
mod tests {
    use super::*;


    fn read(raw: &str) -> Option<String> {
        clean_target(raw, false).map(|t| t.address())
    }

    #[test]
    fn public_hosts_only() {
        for (raw, want) in [
            ("https://draw.example.org", "https://draw.example.org"),
            ("draw.example.org/", "https://draw.example.org"),
            ("HTTPS://Draw.Example.ORG:443/v1/", "https://draw.example.org/v1"),
        ] {
            assert_eq!(read(raw).as_deref(), Some(want), "{raw}");
        }
        for raw in [
            "", "https://", "http://draw.example.org", "ftp://draw.example.org", "https://draw.example.org:8443",
            "https://localhost", "http://localhost:3000", "https://127.0.0.1", "https://2130706433", "https://0x7f.1",
            "https://0177.0.0.1", "https://[::1]", "https://[::ffff:127.0.0.1]", "https://10.0.0.1", "https://169.254.169.254",
            "https://metadata.google.internal", "https://printer.local", "https://a.localhost", "https://intranet",
            "https://user:pw@draw.example.org", "https://draw.example.org/../x", "https://draw.example.org/%2e%2e/x",
            "https://draw.example.org/a//b", "https://draw.example.org/?a=1", "https://draw.example.org/#x",
            "https://draw.example.org\\@evil.org", "https://draw.example.org/index.html", "https://1.2.3.4.5",
            "https://draw.example.org/a\nb",
        ] {
            assert_eq!(read(raw), None, "{raw}");
        }
    }

    #[test]
    fn this_computer_only_when_allowed() {
        for raw in ["http://localhost:3000", "http://127.0.0.1:3000/app", "https://localhost:8443"] {
            assert!(clean_target(raw, false).is_none());
            let target = clean_target(raw, true).unwrap();
            assert!(target.is_local());
            assert_eq!(target.address(), raw);
        }
        for raw in ["http://192.168.0.1:80", "http://localhost.evil.org", "http://127.0.0.2:80", "http://[::1]:80"] {
            assert!(clean_target(raw, true).is_none(), "{raw}");
        }
    }

    #[test]
    fn prefixes() {
        assert_eq!(clean_prefix("/").as_deref(), Some("/"));
        assert_eq!(clean_prefix(" /api/v1/ ").as_deref(), Some("/api/v1"));
        for raw in ["", "api", "//", "/a//b", "/../a", "/a/..", "/.zrzur", "/.zrzur/x", "/.proxy", "/a%2fb", "/a?b", "/a b", "/ä"] {
            assert_eq!(clean_prefix(raw), None, "{raw}");
        }
    }

    #[test]
    fn a_proof_belongs_to_one_bot_and_owner() {
        let key = "a-key-for-tests-of-32-characters!!";
        let one = host_proof(key, "bot", "owner");
        assert_eq!(one, host_proof(key, "bot", "owner"));
        assert!(one != host_proof(key, "bot2", "owner") && one != host_proof(key, "bot", "owner2"));
        assert_eq!(one.len(), "zrzur-verification=".len() + 40);
    }
}
