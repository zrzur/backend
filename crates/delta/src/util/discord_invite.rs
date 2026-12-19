//! Verified Server, verified elsewhere on Discord (K36): Discord's public
//! invite lookup, `GET https://discord.com/api/v10/invites/<code>?with_counts=true`,
//! read without any token. Only the server's id, name, description and
//! features are kept from the answer.
//!
//! The invite code comes from the applicant, so the call assumes the worst:
//! - the code is letters, digits and hyphens only (`discord_invite_code`),
//!   and the address is fixed: https to discord.com, no redirects, no proxy,
//!   no cookies or headers beyond a user agent;
//! - 5 s for the whole call, the answer capped at 64 KiB;
//! - six lookups per person in ten minutes, counted in Redis with the
//!   API's rate limiter so every API instance shares one count (this
//!   instance alone counts when Redis is unreachable), and an answer is
//!   reused for 30 seconds (one invite, many tries), so nobody can use
//!   Zrzur to hammer Discord.
//!
//! Nothing here logs the invite or the description.

use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant},
};

use revolt_database::DiscordGuildSeen;
use serde::Deserialize;

const TIMEOUT: Duration = Duration::from_secs(5);
const ANSWER_MAX: usize = 64 * 1024;
const CACHE_FOR: Duration = Duration::from_secs(30);
const CACHE_MAX: usize = 512;
const PER_USER: usize = 6;
const PER_USER_WINDOW: Duration = Duration::from_secs(10 * 60);

/// Why a lookup gave no server
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LookupError {
    /// Discord knows no such invite (or it expired)
    NotFound,
    /// Discord could not be read now (timeout, error, too big, not JSON)
    Unavailable,
    /// This person looked up too many invites lately
    TooMany,
}

impl LookupError {
    /// The validation error the apps show
    pub fn code(&self) -> &'static str {
        match self {
            LookupError::NotFound => "discord_invite_not_found",
            LookupError::Unavailable => "discord_unavailable",
            LookupError::TooMany => "discord_too_many_checks",
        }
    }
}

#[derive(Deserialize)]
struct Invite {
    guild: Option<Guild>,
}

#[derive(Deserialize)]
struct Guild {
    id: String,
    name: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    features: Vec<String>,
}

/// What an answer of the invite lookup says: the server, or why not
pub fn parse_answer(status: u16, body: &[u8]) -> Result<DiscordGuildSeen, LookupError> {
    match status {
        200 => {}
        // unknown or expired invite
        404 => return Err(LookupError::NotFound),
        _ => return Err(LookupError::Unavailable),
    }
    if body.len() > ANSWER_MAX {
        return Err(LookupError::Unavailable);
    }
    let invite: Invite = serde_json::from_slice(body).map_err(|_| LookupError::Unavailable)?;
    // an invite to a group DM has no server
    let guild = invite.guild.ok_or(LookupError::NotFound)?;
    Ok(DiscordGuildSeen {
        id: guild.id,
        name: guild.name,
        description: guild.description,
        features: guild.features,
    })
}

/// Who looked up how often, and the answers of the last seconds
#[derive(Default)]
pub struct Limits {
    tries: HashMap<String, Vec<Instant>>,
    answers: HashMap<String, (Instant, Result<DiscordGuildSeen, LookupError>)>,
}

impl Limits {
    /// Counts a try of `user`; false once they reached the limit
    pub fn allow(&mut self, user: &str, now: Instant) -> bool {
        if self.tries.len() > 10_000 {
            self.tries.retain(|_, times| times.iter().any(|at| now.duration_since(*at) < PER_USER_WINDOW));
        }
        let times = self.tries.entry(user.to_string()).or_default();
        times.retain(|at| now.duration_since(*at) < PER_USER_WINDOW);
        if times.len() >= PER_USER {
            return false;
        }
        times.push(now);
        true
    }

    pub fn cached(&self, code: &str, now: Instant) -> Option<Result<DiscordGuildSeen, LookupError>> {
        self.answers
            .get(code)
            .filter(|(at, _)| now.duration_since(*at) < CACHE_FOR)
            .map(|(_, answer)| answer.clone())
    }

    pub fn remember(&mut self, code: &str, answer: Result<DiscordGuildSeen, LookupError>, now: Instant) {
        // a failure to reach Discord is not remembered: the next try asks again
        if answer == Err(LookupError::Unavailable) {
            return;
        }
        if self.answers.len() >= CACHE_MAX {
            self.answers.retain(|_, (at, _)| now.duration_since(*at) < CACHE_FOR);
            if self.answers.len() >= CACHE_MAX {
                self.answers.clear();
            }
        }
        self.answers.insert(code.to_string(), (now, answer));
    }
}

static LIMITS: Mutex<Option<Limits>> = Mutex::new(None);

fn with_limits<T>(f: impl FnOnce(&mut Limits) -> T) -> T {
    let mut guard = LIMITS.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    f(guard.get_or_insert_with(Limits::default))
}

/// The rate limiter's bucket of one person's lookups
fn lookup_bucket(user: &str) -> u64 {
    revolt_ratelimits::ratelimiter::bucket_key(user, ("discord_invite_lookup", None))
}

/// Counts one lookup of `user` against [`PER_USER`] in [`PER_USER_WINDOW`],
/// in Redis through the API's rate limiter, so the limit holds across every
/// API instance. When Redis can't be reached, this instance counts alone
/// (never unlimited).
pub async fn allow_lookup(user: &str) -> bool {
    match redis_kiss::get_connection().await {
        Ok(conn) => {
            let since_epoch = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default();
            revolt_ratelimits::ratelimiter::Ratelimiter::count_at(
                &mut conn.into_inner(),
                since_epoch,
                lookup_bucket(user),
                PER_USER as u32,
                PER_USER_WINDOW,
            )
            .await
            .is_ok()
        }
        Err(_) => with_limits(|limits| limits.allow(user, Instant::now())),
    }
}

/// The Discord server behind invite `code` (already checked by
/// `discord_invite_code`), for `user`. Tests never reach the network: they
/// get what `set_test_invite` set, or "not found".
pub async fn lookup(user: &str, code: &str) -> Result<DiscordGuildSeen, LookupError> {
    let now = Instant::now();
    if !allow_lookup(user).await {
        return Err(LookupError::TooMany);
    }
    // tests change the answer of one invite between tries
    if !cfg!(test) {
        if let Some(answer) = with_limits(|limits| limits.cached(code, now)) {
            return answer;
        }
    }
    #[cfg(test)]
    let answer = test_invite(code).map_or(Err(LookupError::NotFound), |(status, body)| parse_answer(status, body.as_bytes()));
    #[cfg(not(test))]
    let answer = fetch(code).await;
    with_limits(|limits| limits.remember(code, answer.clone(), Instant::now()));
    answer
}

#[cfg_attr(test, allow(dead_code))]
fn client() -> &'static reqwest::Client {
    static CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .https_only(true)
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .timeout(TIMEOUT)
            .connect_timeout(Duration::from_secs(3))
            .user_agent("Zrzur-Verification/1 (+https://zrzur.com)")
            .build()
            .expect("reqwest Client")
    })
}

#[cfg_attr(test, allow(dead_code))]
async fn fetch(code: &str) -> Result<DiscordGuildSeen, LookupError> {
    let url = format!("https://discord.com/api/v10/invites/{code}?with_counts=true");
    let Ok(mut response) = client().get(url).send().await else {
        return Err(LookupError::Unavailable);
    };
    let status = response.status().as_u16();
    let mut body = Vec::new();
    loop {
        match tokio::time::timeout(TIMEOUT, response.chunk()).await {
            Ok(Ok(Some(chunk))) => {
                body.extend_from_slice(&chunk);
                if body.len() > ANSWER_MAX {
                    return Err(LookupError::Unavailable);
                }
            }
            Ok(Ok(None)) => break,
            _ => return Err(LookupError::Unavailable),
        }
    }
    parse_answer(status, &body)
}

#[cfg(test)]
static TEST_INVITES: Mutex<Option<HashMap<String, (u16, String)>>> = Mutex::new(None);

/// Tests: what the lookup of invite `code` answers (status and body)
#[cfg(test)]
pub fn set_test_invite(code: &str, status: u16, body: &str) {
    TEST_INVITES
        .lock()
        .unwrap()
        .get_or_insert_with(Default::default)
        .insert(code.to_string(), (status, body.to_string()));
}

#[cfg(test)]
fn test_invite(code: &str) -> Option<(u16, String)> {
    TEST_INVITES.lock().unwrap().as_ref().and_then(|answers| answers.get(code).cloned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use revolt_database::{codes_in, discord_invite_code};

    #[test]
    fn an_invite_answer_is_read_and_nothing_else_is() {
        let body = r#"{"type":0,"code":"studio","guild":{"id":"81384788765712384","name":"Studio","description":"Official. zrzur-abcdefghjkmn","features":["COMMUNITY","VERIFIED"],"nsfw_level":0},"approximate_member_count":120000}"#;
        let guild = parse_answer(200, body.as_bytes()).unwrap();
        assert_eq!(guild.id, "81384788765712384");
        assert_eq!(guild.elsewhere(), Some("verified"));
        assert_eq!(codes_in(guild.description.as_deref().unwrap()), vec!["zrzur-abcdefghjkmn"]);
        let partnered = parse_answer(200, br#"{"guild":{"id":"1","name":"P","features":["PARTNERED"]}}"#).unwrap();
        assert_eq!(partnered.elsewhere(), Some("partnered"));
        assert_eq!(partnered.description, None);
        let plain = parse_answer(200, br#"{"guild":{"id":"1","name":"P","features":["COMMUNITY"]}}"#).unwrap();
        assert_eq!(plain.elsewhere(), None);
        // unknown invite, group DM, errors, junk, too big
        assert_eq!(parse_answer(404, br#"{"message":"Unknown Invite","code":10006}"#), Err(LookupError::NotFound));
        assert_eq!(parse_answer(200, br#"{"type":1,"channel":{"id":"1"}}"#), Err(LookupError::NotFound));
        assert_eq!(parse_answer(429, b"{}"), Err(LookupError::Unavailable));
        assert_eq!(parse_answer(200, b"<html>"), Err(LookupError::Unavailable));
        assert_eq!(parse_answer(200, &vec![b' '; ANSWER_MAX + 1]), Err(LookupError::Unavailable));
    }

    #[test]
    fn invite_codes_and_zrzur_codes_are_read_strictly() {
        for (input, code) in [
            ("studio", "studio"),
            (" https://discord.gg/AbC-123 ", "AbC-123"),
            ("discord.gg/AbC123/", "AbC123"),
            ("https://www.discord.com/invite/Studio", "Studio"),
            ("http://discordapp.com/invite/xyz", "xyz"),
        ] {
            assert_eq!(discord_invite_code(input).as_deref(), Some(code), "{input}");
        }
        for bad in [
            "",
            "a",
            "https://evil.example/invite/abc",
            "discord.gg/../users/@me",
            "discord.gg/abc?x=1",
            "abc def",
            "discord.gg/",
            "https://discord.com/api/v10/invites/abc",
            &"a".repeat(33),
        ] {
            assert!(discord_invite_code(bad).is_none(), "{bad}");
        }
        // codes: exact length, readable letters only, at most five
        assert_eq!(codes_in("ZRZUR-ABCDEFGHJKMN!"), vec!["zrzur-abcdefghjkmn"]);
        assert!(codes_in("zrzur-abcdefghjkm").is_empty());
        assert!(codes_in("zrzur-abcdefghjkmnp").is_empty());
        assert!(codes_in("zrzur-abcdefghjk0n").is_empty());
        assert_eq!(codes_in(&"zrzur-abcdefghjkmn ".repeat(9)).len(), 5);
    }

    /// The count lives in Redis: what one API instance counted, another one
    /// sees. Needs the test Redis (as the other Redis tests).
    #[tokio::test]
    async fn the_lookup_limit_is_shared_through_redis() {
        let user = format!("discord-limit-{}", ulid::Ulid::new());
        for _ in 0..PER_USER {
            assert!(allow_lookup(&user).await);
        }
        // a fresh instance's own memory knows nothing of these tries...
        assert!(Limits::default().allow(&user, Instant::now()));
        // ...but the shared count refuses the seventh
        assert!(!allow_lookup(&user).await);
        assert!(allow_lookup(&format!("{user}-other")).await);
        // the instances read one bucket
        let mut conn = redis_kiss::get_connection().await.unwrap().into_inner();
        let since_epoch = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap();
        assert!(revolt_ratelimits::ratelimiter::Ratelimiter::count_at(
            &mut conn,
            since_epoch,
            lookup_bucket(&user),
            PER_USER as u32,
            PER_USER_WINDOW
        )
        .await
        .is_err());
    }

    #[test]
    fn lookups_are_limited_per_person_and_answers_reused_briefly() {
        let mut limits = Limits::default();
        let start = Instant::now();
        for _ in 0..PER_USER {
            assert!(limits.allow("u", start));
        }
        assert!(!limits.allow("u", start));
        assert!(limits.allow("someone else", start));
        assert!(limits.allow("u", start + PER_USER_WINDOW));

        let guild = DiscordGuildSeen { id: "1".into(), name: "S".into(), ..Default::default() };
        limits.remember("abc", Ok(guild.clone()), start);
        assert_eq!(limits.cached("abc", start + Duration::from_secs(5)), Some(Ok(guild)));
        assert_eq!(limits.cached("abc", start + CACHE_FOR), None);
        // Discord being down is never remembered
        limits.remember("down", Err(LookupError::Unavailable), start);
        assert_eq!(limits.cached("down", start), None);
    }
}
