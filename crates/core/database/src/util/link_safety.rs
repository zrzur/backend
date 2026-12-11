//! Zrzur Shield: links to known scam and phishing sites are refused, in
//! every channel, for everyone (`features.link_safety`).
//!
//! crond downloads the lists of `sources` every `refresh_hours` and keeps
//! the domains in Redis: one set for each list, replaced only by a good
//! download, and their union, which messages are checked against. A small
//! built-in list (`assets/link_safety_seed.txt`) is always checked too, so
//! the best-known sites are refused before the first download and when
//! Redis can't be reached.
//!
//! A link is refused when its host, or a domain above it, is on a list.
//! zrzur.com, zrzur.cc and the domains of `allow` (and everything under
//! them) never are, whatever a list says.

use std::collections::hash_map::DefaultHasher;
use std::collections::HashSet;
use std::hash::{Hash, Hasher};
use std::sync::LazyLock;
use std::time::Duration;

use redis_kiss::{get_connection, redis};
use revolt_result::{create_error, Result};

use super::automod::link_hosts;

/// Never refused, with everything under them
const NEVER_BLOCKED: [&str; 2] = ["zrzur.com", "zrzur.cc"];

/// The set messages are checked against: the union of the downloaded lists
pub const DOMAINS_KEY: &str = "link_safety:domains";

/// A download may take this long
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(10);
/// and be this big
const DOWNLOAD_MAX_BYTES: usize = 20 * 1024 * 1024;
/// Domains written to Redis in one command
const CHUNK: usize = 10_000;

/// Says honestly who is calling
const USER_AGENT: &str = "Zrzur-Shield/1.0 (+https://zrzur.com/bot)";

static SEED: LazyLock<HashSet<String>> =
    LazyLock::new(|| parse_domains(include_str!("../../assets/link_safety_seed.txt")));

/// One entry of a list as a domain: lower case, without a scheme, path,
/// port or final dot; `None` for a note or anything that isn't a host name
fn clean_domain(entry: &str) -> Option<String> {
    let entry = entry.trim().trim_matches('"').to_lowercase();
    if entry.is_empty() || entry.starts_with(['#', '!', '[']) {
        return None;
    }
    let rest = entry.split_once("://").map(|(_, rest)| rest).unwrap_or(&entry);
    let host = rest
        .split(|c: char| c == '/' || c == '?' || c == '#' || c.is_whitespace())
        .next()
        .unwrap_or_default();
    let host = host.rsplit('@').next().unwrap_or_default();
    let host = host.split(':').next().unwrap_or_default();
    let host = host.trim_start_matches("*.").trim_end_matches('.');
    let valid = host.len() <= 253
        && host.contains('.')
        && !host.starts_with(['.', '-'])
        && !host.contains("..")
        && host
            .chars()
            .all(|c| c.is_alphanumeric() || c == '-' || c == '.' || c == '_');
    valid.then(|| host.to_string())
}

/// The domains of a list: JSON (`{"domains": [...]}` or a list of strings)
/// or plain text with one domain on each line
pub fn parse_domains(body: &str) -> HashSet<String> {
    let trimmed = body.trim_start();
    if trimmed.starts_with(['{', '[']) {
        if let Ok(value) = serde_json::from_str::<serde_json::Value>(trimmed) {
            let entries = match &value {
                serde_json::Value::Array(entries) => Some(entries),
                serde_json::Value::Object(object) => object.get("domains").and_then(|d| d.as_array()),
                _ => None,
            };
            return entries
                .into_iter()
                .flatten()
                .filter_map(|entry| entry.as_str())
                .filter_map(clean_domain)
                .collect();
        }
    }
    body.lines().filter_map(clean_domain).collect()
}

/// `host` and the domains above it, down to two labels:
/// a.b.evil.io, b.evil.io, evil.io
fn candidates(host: &str) -> Vec<&str> {
    let mut out = vec![host];
    let mut rest = host;
    while let Some((_, parent)) = rest.split_once('.') {
        if !parent.contains('.') {
            break;
        }
        out.push(parent);
        rest = parent;
    }
    out
}

/// Whether `host` is zrzur's own or under a domain of `allow`
fn always_allowed(host: &str, allow: &[String]) -> bool {
    let allow = allow
        .iter()
        .map(|domain| domain.trim().trim_start_matches("*.").to_lowercase());
    NEVER_BLOCKED
        .iter()
        .map(|domain| domain.to_string())
        .chain(allow)
        .any(|domain| !domain.is_empty() && (host == domain || host.ends_with(&format!(".{domain}"))))
}

/// Whether a host is refused by `listed` (a domain on a list), the allow
/// list coming first
pub fn host_blocked(host: &str, allow: &[String], listed: impl Fn(&str) -> bool) -> bool {
    let host = host.trim_end_matches('.').to_lowercase();
    let host = host.rsplit('@').next().unwrap_or_default();
    !host.is_empty() && !always_allowed(host, allow) && candidates(host).into_iter().any(listed)
}

/// Whether a text carries a link
pub fn has_link(content: &str) -> bool {
    !link_hosts(content).is_empty()
}

/// The hosts of the links in a text that are not always allowed, lower case
fn hosts_to_check(content: &str, allow: &[String]) -> Vec<String> {
    let mut hosts: Vec<String> = link_hosts(content)
        .into_iter()
        .map(|host| host.rsplit('@').next().unwrap_or_default().to_string())
        .filter(|host| !host.is_empty() && !always_allowed(host, allow))
        .collect();
    hosts.sort();
    hosts.dedup();
    hosts
}

/// The first of `hosts` that a downloaded list (in Redis) holds; `None`
/// too when Redis can't be asked. Everything it keeps across an `.await`
/// is owned, so the futures of the routes that call it stay `Send`.
async fn listed_in_redis(hosts: Vec<String>) -> Option<String> {
    let mut names: Vec<(String, String)> = vec![];
    for host in &hosts {
        for name in candidates(host) {
            names.push((host.clone(), name.to_string()));
        }
    }
    if names.is_empty() {
        return None;
    }
    let mut pipe = redis::pipe();
    for (_, name) in &names {
        pipe.cmd("SISMEMBER").arg(DOMAINS_KEY).arg(name);
    }
    let mut conn = get_connection().await.ok()?.into_inner();
    let found: Vec<bool> = pipe.query_async(&mut conn).await.ok()?;
    for ((host, _), found) in names.into_iter().zip(found) {
        if found {
            return Some(host);
        }
    }
    None
}

/// The first link host of `texts` that the built-in list holds
fn seed_blocked(hosts: &[String], allow: &[String]) -> Option<String> {
    hosts
        .iter()
        .find(|host| host_blocked(host, allow, |name| SEED.contains(name)))
        .cloned()
}

/// The first link host of `texts` that Zrzur Shield refuses
pub async fn blocked_host(texts: Vec<String>) -> Option<String> {
    let settings = revolt_config::config().await.features.link_safety;
    if !settings.enabled {
        return None;
    }
    let mut hosts: Vec<String> = vec![];
    for text in &texts {
        if text.contains('.') {
            hosts.extend(hosts_to_check(text, &settings.allow));
        }
    }
    if hosts.is_empty() {
        return None;
    }
    if let Some(host) = seed_blocked(&hosts, &settings.allow) {
        return Some(host);
    }
    listed_in_redis(hosts).await
}

/// Refuse a message with a link to a known scam or phishing site
/// (`BlockedLink`): its text, embeds, poll and note, all owned
pub async fn check_links(texts: Vec<String>) -> Result<()> {
    match blocked_host(texts).await {
        Some(domain) => Err(create_error!(BlockedLink { domain })),
        None => Ok(()),
    }
}

/// The texts of a message a sender wrote: its content and everything an
/// embed shows or links to (its links, title, description, author, fields,
/// footer and picture addresses), owned, to go through [`check_links`]
pub fn message_texts(
    content: Option<&str>,
    embeds: &[revolt_models::v0::SendableEmbed],
) -> Vec<String> {
    let mut texts: Vec<String> = content.into_iter().map(str::to_string).collect();
    for embed in embeds {
        for text in [
            &embed.url,
            &embed.title,
            &embed.description,
            &embed.icon_url,
            &embed.image_url,
            &embed.thumbnail_url,
        ]
        .into_iter()
        .flatten()
        {
            texts.push(text.clone());
        }
        if let Some(author) = &embed.author {
            texts.push(author.name.clone());
            texts.extend(author.url.iter().chain(author.icon_url.iter()).cloned());
        }
        for field in embed.fields.iter().flatten() {
            texts.push(field.name.clone());
            texts.push(field.value.clone());
        }
        if let Some(footer) = &embed.footer {
            texts.push(footer.text.clone());
            texts.extend(footer.icon_url.iter().cloned());
        }
    }
    texts
}

fn source_key(url: &str) -> String {
    let mut hasher = DefaultHasher::new();
    url.hash(&mut hasher);
    format!("link_safety:source:{:x}", hasher.finish())
}

/// One list, or why not
async fn download(client: &reqwest::Client, url: &str) -> std::result::Result<String, String> {
    let mut response = client.get(url).send().await.map_err(|e| e.to_string())?;
    if !response.status().is_success() {
        return Err(format!("status {}", response.status()));
    }
    if response
        .content_length()
        .is_some_and(|length| length > DOWNLOAD_MAX_BYTES as u64)
    {
        return Err("too large".to_string());
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|e| e.to_string())? {
        if body.len() + chunk.len() > DOWNLOAD_MAX_BYTES {
            return Err("too large".to_string());
        }
        body.extend_from_slice(&chunk);
    }
    String::from_utf8(body).map_err(|_| "not text".to_string())
}

/// Put one list's domains in Redis in place of what it held before
async fn store(key: &str, domains: &HashSet<String>) -> redis::RedisResult<()> {
    let mut conn = get_connection()
        .await
        .map_err(|_| redis::RedisError::from((redis::ErrorKind::IoError, "no connection")))?
        .into_inner();
    let next = format!("{key}:next");
    redis::cmd("DEL").arg(&next).query_async::<_, ()>(&mut conn).await?;
    let domains: Vec<&String> = domains.iter().collect();
    for chunk in domains.chunks(CHUNK) {
        redis::cmd("SADD")
            .arg(&next)
            .arg(chunk)
            .query_async::<_, ()>(&mut conn)
            .await?;
    }
    redis::cmd("RENAME").arg(&next).arg(key).query_async::<_, ()>(&mut conn).await
}

/// Download every list and update the set messages are checked against.
/// A list that can't be had (or holds nothing) keeps what it held before.
/// Returns how many lists were updated and how many domains are listed.
pub async fn refresh(sources: &[String]) -> Result<(usize, usize)> {
    let internal = || create_error!(InternalError);
    let client = reqwest::Client::builder()
        .timeout(DOWNLOAD_TIMEOUT)
        .user_agent(USER_AGENT)
        .redirect(reqwest::redirect::Policy::limited(3))
        .build()
        .map_err(|_| internal())?;
    let mut updated = 0;
    for url in sources {
        let domains = match download(&client, url).await {
            Ok(body) => parse_domains(&body),
            Err(error) => {
                log::warn!("link safety: {url} can't be downloaded ({error}); keeping the last list");
                continue;
            }
        };
        if domains.is_empty() {
            log::warn!("link safety: {url} holds no domains; keeping the last list");
            continue;
        }
        match store(&source_key(url), &domains).await {
            Ok(()) => updated += 1,
            Err(error) => log::warn!("link safety: {url} can't be stored ({error})"),
        }
    }

    let mut conn = get_connection().await.map_err(|_| internal())?.into_inner();
    let keys: Vec<String> = sources.iter().map(|url| source_key(url.as_str())).collect();
    let total: usize = if keys.is_empty() {
        redis::cmd("DEL")
            .arg(DOMAINS_KEY)
            .query_async::<_, ()>(&mut conn)
            .await
            .map_err(|_| internal())?;
        0
    } else {
        // built beside the live set, then swapped in, so a check never sees
        // half a list
        let next = format!("{DOMAINS_KEY}:next");
        let count: usize = redis::cmd("SUNIONSTORE")
            .arg(&next)
            .arg(&keys)
            .query_async(&mut conn)
            .await
            .map_err(|_| internal())?;
        if count > 0 {
            redis::cmd("RENAME")
                .arg(&next)
                .arg(DOMAINS_KEY)
                .query_async::<_, ()>(&mut conn)
                .await
                .map_err(|_| internal())?;
        }
        count
    };
    Ok((updated, total))
}

#[cfg(test)]
mod tests {
    use super::{candidates, clean_domain, host_blocked, hosts_to_check, parse_domains, SEED};

    fn on_list<'a>(list: &'a [&'a str]) -> impl Fn(&str) -> bool + 'a {
        move |name| list.iter().any(|item| *item == name)
    }

    #[test]
    fn a_host_and_the_domains_above_it_are_matched() {
        assert_eq!(candidates("a.b.evil.io"), vec!["a.b.evil.io", "b.evil.io", "evil.io"]);
        assert_eq!(candidates("evil.io"), vec!["evil.io"]);
        let list = ["evil.io", "only.this.net"];
        assert!(host_blocked("evil.io", &[], on_list(&list)));
        assert!(host_blocked("login.evil.io", &[], on_list(&list)));
        assert!(host_blocked("EVIL.IO.", &[], on_list(&list)));
        assert!(host_blocked("only.this.net", &[], on_list(&list)));
        assert!(host_blocked("a.only.this.net", &[], on_list(&list)));
        // a domain above a listed one is not refused, nor a look-alike
        assert!(!host_blocked("this.net", &[], on_list(&list)));
        assert!(!host_blocked("notevil.io", &[], on_list(&list)));
        assert!(!host_blocked("evil.io.example.com", &[], on_list(&list)));
    }

    #[test]
    fn zrzur_and_the_allow_list_are_never_refused() {
        let list = ["zrzur.com", "cdn.zrzur.cc", "zrzur.cc", "sites.google.com", "google.com"];
        for host in ["zrzur.com", "app.zrzur.com", "zrzur.cc", "cdn.zrzur.cc"] {
            assert!(!host_blocked(host, &[], on_list(&list)), "{host}");
        }
        let allow = vec!["google.com".to_string()];
        assert!(!host_blocked("sites.google.com", &allow, on_list(&list)));
        assert!(host_blocked("sites.google.com", &[], on_list(&list)));
        // a look-alike of an allowed domain is not allowed
        let list = ["zrzur.com.evil.io", "google.com-login.io"];
        assert!(host_blocked("zrzur.com.evil.io", &allow, on_list(&list)));
        assert!(host_blocked("google.com-login.io", &allow, on_list(&list)));
    }

    #[test]
    fn hosts_are_read_out_of_a_message() {
        let allow = vec!["discord.com".to_string()];
        assert_eq!(
            hosts_to_check(
                "see https://user@Evil.io:8080/x and https://discord.com/x https://zrzur.com",
                &allow
            ),
            vec!["evil.io"]
        );
    }

    #[test]
    fn both_list_formats_are_read() {
        let text = "# a note\n\nevil.io\nLOGIN.Bad.net.\nhttp://phish.org/path?x=1\n\
            not a domain\n%20mandrillapp.com\n10.0.0.1\n";
        let domains = parse_domains(text);
        for domain in ["evil.io", "login.bad.net", "phish.org", "10.0.0.1"] {
            assert!(domains.contains(domain), "{domain}");
        }
        assert_eq!(domains.len(), 4, "{domains:?}");

        let json = r#"{ "domains": ["free-nitro.example", "Steam-Gift.example", 7, ""] }"#;
        let domains = parse_domains(json);
        assert_eq!(domains.len(), 2, "{domains:?}");
        assert!(domains.contains("steam-gift.example"));

        let array = r#"["a.example", "b.example"]"#;
        assert_eq!(parse_domains(array).len(), 2);

        assert_eq!(clean_domain("*.evil.io").as_deref(), Some("evil.io"));
        assert_eq!(clean_domain("localhost"), None);
    }

    #[test]
    fn the_built_in_list_is_read_and_never_names_an_allowed_site() {
        assert!(SEED.len() > 50);
        assert!(SEED.contains("101nitro.com"));
        let allow: Vec<String> = ["discord.com", "steamcommunity.com", "google.com"]
            .into_iter()
            .map(str::to_string)
            .collect();
        for domain in SEED.iter() {
            assert!(!super::always_allowed(domain, &allow), "{domain}");
        }
    }
}
