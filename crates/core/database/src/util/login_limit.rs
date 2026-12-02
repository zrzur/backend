//! Wrong passwords, counted per e-mail address (normalised) whether or not
//! an account has that address, so the answers never tell which addresses
//! are registered.
//!
//! - Fewer than [`LOGIN_STEP_UP_AFTER`] wrong passwords: nothing changes.
//! - From then on, with a captcha configured, every attempt for the address
//!   needs a solved captcha, from anywhere. The owner can always sign in;
//!   a script has to solve a captcha per guess.
//! - Without a captcha, the address waits after each further wrong password
//!   from the same network (IPv4 /24, IPv6 /64): one minute, then two,
//!   four, ... up to an hour. Someone guessing from elsewhere does not make
//!   the owner wait at home.
//! - The counts are forgotten [`LOGIN_FAILURE_WINDOW`] seconds after the
//!   last wrong password, after a right one, and after a password reset.
//!
//!
//! Wrong passwords are also counted per client address (as the rest of the
//! API sees it: an IPv4 address, or an IPv6 /64), for any e-mail, so trying
//! many e-mail addresses from one place is slowed down too:
//!
//! - [`LOGIN_IP_CAPTCHA_AFTER`] wrong passwords within
//!   [`LOGIN_IP_CAPTCHA_WINDOW`] seconds of each other: with a captcha
//!   configured, every sign-in from that address needs a solved captcha.
//! - [`LOGIN_IP_REFUSE_AFTER`] wrong passwords within an hour (counted from
//!   the first): no sign-in by password from that address until the hour is
//!   over (429 with the wait), captcha or not.
//! - A right password does not clear these counts. An empty or loopback
//!   address (no client address known) is not counted: it would be everyone.
//!
//! Keys hold an HMAC-SHA256 of the address (and network) under
//! `files.encryption_key`, never the address. Counting is one atomic step
//! (MULTI: increment and expiry together), and decisions use the count the
//! increment returned.
//!
//! Needs Redis, like the two-factor limit. When it is unreachable a broken
//! cache must not lock people out of their accounts: with a captcha
//! configured every sign-in by password needs one, without one the check is
//! skipped (the per-address rate limit still applies).

use hmac::{Hmac, Mac};
use redis_kiss::{get_connection, redis};
use revolt_config::config;
use sha2::Sha256;

/// Wrong passwords for one address before the step-up starts
pub const LOGIN_STEP_UP_AFTER: i64 = 10;
/// Seconds a wrong password is remembered after the last one
pub const LOGIN_FAILURE_WINDOW: u64 = 15 * 60;
/// First wait without a captcha, in seconds; it doubles each time
pub const LOGIN_PAUSE_FIRST: u64 = 60;
/// Longest wait without a captcha, in seconds
pub const LOGIN_PAUSE_MAX: u64 = 60 * 60;
/// Wrong passwords from one client address, for any e-mail, after which
/// its sign-ins need a captcha (when the server has one)
pub const LOGIN_IP_CAPTCHA_AFTER: i64 = 5;
/// Seconds those are remembered after the last one
pub const LOGIN_IP_CAPTCHA_WINDOW: u64 = 15 * 60;
/// Wrong passwords from one client address within
/// [`LOGIN_IP_REFUSE_WINDOW`] after which its sign-ins are refused
pub const LOGIN_IP_REFUSE_AFTER: i64 = 30;
/// Seconds of the refusal window, counted from its first wrong password
pub const LOGIN_IP_REFUSE_WINDOW: u64 = 60 * 60;

/// What a sign-in attempt for an address must get past first
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoginGate {
    /// Nothing extra
    Open,
    /// A solved captcha
    Captcha,
    /// Nothing gets through from this network for this many more seconds
    Paused(u64),
    /// Too many wrong passwords from this client address, for any e-mail:
    /// refused for this many more seconds (429)
    Refused(u64),
}

/// The network a client address counts as: IPv4 (also IPv4 written as
/// IPv6) by its /24, IPv6 by its /64. Anything else stays as it is.
pub fn network_of(ip: &str) -> String {
    match ip.trim().parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(v4)) => {
            let o = v4.octets();
            format!("{}.{}.{}.0/24", o[0], o[1], o[2])
        }
        Ok(std::net::IpAddr::V6(v6)) => match v6.to_ipv4_mapped() {
            Some(v4) => network_of(&v4.to_string()),
            None => {
                let s = v6.segments();
                format!("{:x}:{:x}:{:x}:{:x}::/64", s[0], s[1], s[2], s[3])
            }
        },
        Err(_) => ip.trim().to_string(),
    }
}

/// HMAC-SHA256 under the server's `files.encryption_key`, hex, 32 characters
async fn digest(value: &str) -> String {
    let key = config().await.files.encryption_key;
    let mut mac = Hmac::<Sha256>::new_from_slice(key.as_bytes()).expect("any key length");
    mac.update(b"zrzur-login-limit\0");
    mac.update(value.as_bytes());
    hex::encode(&mac.finalize().into_bytes()[..16])
}

/// Wrong passwords for the address, from anywhere (the captcha step-up)
async fn failures_key(email: &str) -> String {
    format!("login:fail:{}", digest(email).await)
}

/// Per-network counts and waits of the address: a hash with one
/// `<network>:n` (count) and `<network>:until` (unix seconds) per network
async fn networks_key(email: &str) -> String {
    format!("login:net:{}", digest(email).await)
}

async fn network_field(network: &str) -> String {
    digest(&format!("net\0{network}")).await
}

/// Whether wrong passwords from this client address are counted for it.
/// Not when the address is unknown (empty) or loopback: that is everyone.
pub fn counts_client_address(ip: &str) -> bool {
    let ip = ip.trim();
    match ip.parse::<std::net::IpAddr>() {
        Ok(address) => !address.is_loopback(),
        Err(_) => !ip.is_empty(),
    }
}

/// Wrong passwords from the client address, any e-mail (the captcha step)
async fn address_failures_key(ip: &str) -> String {
    format!("login:ip:{}", digest(&format!("ip\0{}", ip.trim())).await)
}

/// Wrong passwords from the client address in the hour (the refusal)
async fn address_hour_key(ip: &str) -> String {
    format!("login:iph:{}", digest(&format!("ip\0{}", ip.trim())).await)
}

/// The gate a client address sets, whatever the e-mail, from its counts:
/// wrong passwords in the last minutes, wrong passwords in the hour and the
/// seconds left of that hour
pub fn address_gate(recent: i64, hour: i64, hour_left: i64, captcha: bool) -> LoginGate {
    if hour >= LOGIN_IP_REFUSE_AFTER {
        let left = if hour_left > 0 { hour_left as u64 } else { LOGIN_IP_REFUSE_WINDOW };
        return LoginGate::Refused(left);
    }
    if captcha && recent >= LOGIN_IP_CAPTCHA_AFTER {
        return LoginGate::Captcha;
    }
    LoginGate::Open
}

/// What to do when the counts can't be read: a captcha when there is one
fn unreadable(captcha: bool) -> LoginGate {
    if captcha {
        LoginGate::Captcha
    } else {
        LoginGate::Open
    }
}

/// The wait after the `count`-th wrong password, without a captcha
pub fn pause_after(count: i64) -> Option<u64> {
    if count < LOGIN_STEP_UP_AFTER {
        return None;
    }
    let doublings = (count - LOGIN_STEP_UP_AFTER).min(16) as u32;
    Some((LOGIN_PAUSE_FIRST << doublings).min(LOGIN_PAUSE_MAX))
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or_default()
}

/// The gate for `email` (normalised) asked from `ip`. `captcha` is whether
/// the server has a captcha configured.
pub async fn login_gate(email: &str, ip: &str, captcha: bool) -> LoginGate {
    let Ok(conn) = get_connection().await else {
        return unreadable(captcha);
    };
    let mut conn = conn.into_inner();
    let field = network_field(&network_of(ip)).await;
    let hour_key = address_hour_key(ip).await;
    let (count, until, recent, hour, hour_left): (
        Option<i64>,
        Option<u64>,
        Option<i64>,
        Option<i64>,
        i64,
    ) = match redis::pipe()
        .get(failures_key(email).await)
        .hget(networks_key(email).await, format!("{field}:until"))
        .get(address_failures_key(ip).await)
        .get(&hour_key)
        .ttl(&hour_key)
        .query_async(&mut conn)
        .await
    {
        Ok(values) => values,
        Err(_) => return unreadable(captcha),
    };
    if counts_client_address(ip) {
        match address_gate(recent.unwrap_or(0), hour.unwrap_or(0), hour_left, captcha) {
            LoginGate::Open => {}
            gate => return gate,
        }
    }
    if captcha {
        if count.unwrap_or(0) >= LOGIN_STEP_UP_AFTER {
            return LoginGate::Captcha;
        }
        return LoginGate::Open;
    }
    match until {
        Some(until) if until > now() => LoginGate::Paused(until - now()),
        _ => LoginGate::Open,
    }
}

/// Count one wrong password (or unknown address) for `email` from `ip`
pub async fn count_login_failure(email: &str, ip: &str, captcha: bool) {
    let Ok(conn) = get_connection().await else {
        return;
    };
    let mut conn = conn.into_inner();
    if counts_client_address(ip) {
        let recent = address_failures_key(ip).await;
        let hour = address_hour_key(ip).await;
        // the hour starts with its first wrong password: SET NX gives the
        // key its expiry only when it is new, INCR keeps it
        let _: Result<(), _> = redis::pipe()
            .atomic()
            .incr(&recent, 1i64)
            .ignore()
            .expire(&recent, LOGIN_IP_CAPTCHA_WINDOW as usize)
            .ignore()
            .cmd("SET")
            .arg(&hour)
            .arg(0i64)
            .arg("EX")
            .arg(LOGIN_IP_REFUSE_WINDOW)
            .arg("NX")
            .ignore()
            .incr(&hour, 1i64)
            .ignore()
            .query_async(&mut conn)
            .await;
    }
    let failures = failures_key(email).await;
    let networks = networks_key(email).await;
    let field = network_field(&network_of(ip)).await;
    // the counts outlive the longest wait, so the next wrong password
    // after a wait waits longer
    let keep = (LOGIN_FAILURE_WINDOW + LOGIN_PAUSE_MAX) as usize;
    let counted: Result<(i64, i64, i64, i64), _> = redis::pipe()
        .atomic()
        .incr(&failures, 1i64)
        .expire(&failures, LOGIN_FAILURE_WINDOW as usize)
        .hincr(&networks, format!("{field}:n"), 1i64)
        .expire(&networks, keep)
        .query_async(&mut conn)
        .await;
    let Ok((_, _, from_here, _)) = counted else {
        return;
    };
    if captcha {
        return;
    }
    if let Some(pause) = pause_after(from_here) {
        let _: Result<(), _> = redis::cmd("HSET")
            .arg(&networks)
            .arg(format!("{field}:until"))
            .arg(now() + pause)
            .query_async(&mut conn)
            .await;
    }
}

/// Forget every count and wait of the address: after a right password, and
/// after a password reset (the owner proved they hold the mailbox)
pub async fn clear_login_failures(email: &str) {
    if let Ok(conn) = get_connection().await {
        let mut conn = conn.into_inner();
        let _: Result<(), _> = redis::cmd("DEL")
            .arg(failures_key(email).await)
            .arg(networks_key(email).await)
            .query_async(&mut conn)
            .await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fresh(name: &str) -> String {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        format!("{name}-{nanos}@example.test")
    }

    /// A /24 of its own for each test (and each run: Redis outlives a run),
    /// so counts per client address don't add up across tests: "10.a.b."
    fn fresh_net() -> String {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .subsec_nanos()
            .wrapping_add(NEXT.fetch_add(7919, std::sync::atomic::Ordering::Relaxed));
        format!("10.{}.{}.", (n >> 8) & 255, n & 255)
    }

    #[test]
    fn the_wait_doubles_from_a_minute_up_to_an_hour() {
        assert_eq!(pause_after(LOGIN_STEP_UP_AFTER - 1), None);
        assert_eq!(pause_after(LOGIN_STEP_UP_AFTER), Some(60));
        assert_eq!(pause_after(LOGIN_STEP_UP_AFTER + 1), Some(120));
        assert_eq!(pause_after(LOGIN_STEP_UP_AFTER + 5), Some(1920));
        assert_eq!(pause_after(LOGIN_STEP_UP_AFTER + 6), Some(3600));
        assert_eq!(pause_after(i64::MAX), Some(3600));
    }

    #[test]
    fn networks_are_a_slash_24_or_a_slash_64() {
        assert_eq!(network_of("203.0.113.7"), "203.0.113.0/24");
        assert_eq!(network_of("::ffff:203.0.113.7"), "203.0.113.0/24");
        assert_eq!(network_of("2001:db8:1:2:3:4:5:6"), "2001:db8:1:2::/64");
        assert_eq!(network_of(""), "");
    }

    #[tokio::test]
    async fn keys_hold_no_address() {
        let email = "someone@example.test";
        for key in [failures_key(email).await, networks_key(email).await] {
            assert!(!key.contains("someone"), "{key}");
            assert_eq!(key.rsplit(':').next().unwrap().len(), 32);
        }
        assert_ne!(digest("a").await, digest("b").await);
    }

    #[tokio::test]
    async fn without_a_captcha_the_tenth_wrong_password_pauses_that_network() {
        let email = fresh("pause");
        let (net, elsewhere) = (fresh_net(), fresh_net());
        let here = format!("{net}7");
        for _ in 0..LOGIN_STEP_UP_AFTER - 1 {
            count_login_failure(&email, &here, false).await;
        }
        assert_eq!(login_gate(&email, &here, false).await, LoginGate::Open);
        count_login_failure(&email, &here, false).await;
        // the same /24 waits
        assert!(matches!(
            login_gate(&email, &format!("{net}99"), false).await,
            LoginGate::Paused(s) if s > 0 && s <= 60
        ));
        // another network does not
        assert_eq!(login_gate(&email, &format!("{elsewhere}7"), false).await, LoginGate::Open);
        clear_login_failures(&email).await;
        assert_eq!(login_gate(&email, &here, false).await, LoginGate::Open);
    }

    #[tokio::test]
    async fn with_a_captcha_the_address_asks_for_one_everywhere_and_never_pauses() {
        let email = fresh("captcha");
        let here = format!("{}7", fresh_net());
        for _ in 0..LOGIN_STEP_UP_AFTER + 3 {
            count_login_failure(&email, &here, true).await;
        }
        let elsewhere = format!("{}7", fresh_net());
        assert_eq!(login_gate(&email, &here, true).await, LoginGate::Captcha);
        assert_eq!(login_gate(&email, &elsewhere, true).await, LoginGate::Captcha);
        // another e-mail from another client address is not affected
        assert_eq!(login_gate(&fresh("other"), &elsewhere, true).await, LoginGate::Open);
        clear_login_failures(&email).await;
        assert_eq!(login_gate(&email, &elsewhere, true).await, LoginGate::Open);
    }

    #[tokio::test]
    async fn counts_from_many_tasks_at_once_are_all_kept() {
        let email = fresh("race");
        let here = format!("{}7", fresh_net());
        let tasks: Vec<_> = (0..LOGIN_STEP_UP_AFTER)
            .map(|_| {
                let (email, here) = (email.clone(), here.clone());
                tokio::spawn(async move { count_login_failure(&email, &here, false).await })
            })
            .collect();
        for task in tasks {
            task.await.unwrap();
        }
        assert!(matches!(
            login_gate(&email, &here, false).await,
            LoginGate::Paused(_)
        ));
        clear_login_failures(&email).await;
    }

    #[test]
    fn unknown_and_loopback_addresses_are_not_counted() {
        assert!(!counts_client_address(""));
        assert!(!counts_client_address(" "));
        assert!(!counts_client_address("127.0.0.1"));
        assert!(!counts_client_address("::1"));
        assert!(counts_client_address("203.0.113.7"));
        assert!(counts_client_address("2001:db8:1:2::/64"));
    }

    #[test]
    fn a_client_address_asks_for_a_captcha_then_is_refused() {
        let below = LOGIN_IP_CAPTCHA_AFTER - 1;
        assert_eq!(address_gate(below, below, 3000, true), LoginGate::Open);
        assert_eq!(address_gate(LOGIN_IP_CAPTCHA_AFTER, 6, 3000, true), LoginGate::Captcha);
        // without a captcha only the refusal is left
        assert_eq!(address_gate(LOGIN_IP_CAPTCHA_AFTER, 6, 3000, false), LoginGate::Open);
        for captcha in [true, false] {
            assert_eq!(
                address_gate(0, LOGIN_IP_REFUSE_AFTER, 1200, captcha),
                LoginGate::Refused(1200)
            );
        }
        // a count without an expiry waits the whole window
        assert_eq!(
            address_gate(0, LOGIN_IP_REFUSE_AFTER, -1, true),
            LoginGate::Refused(LOGIN_IP_REFUSE_WINDOW)
        );
    }

    #[tokio::test]
    async fn many_e_mails_from_one_client_address_ask_for_a_captcha() {
        let here = format!("{}7", fresh_net());
        for _ in 0..LOGIN_IP_CAPTCHA_AFTER {
            count_login_failure(&fresh("spray"), &here, true).await;
        }
        // a new e-mail from there needs one, the same e-mail from elsewhere not
        assert_eq!(login_gate(&fresh("next"), &here, true).await, LoginGate::Captcha);
        let elsewhere = format!("{}7", fresh_net());
        assert_eq!(login_gate(&fresh("next"), &elsewhere, true).await, LoginGate::Open);
    }

    #[tokio::test]
    async fn too_many_wrong_passwords_from_one_client_address_are_refused() {
        let here = format!("{}7", fresh_net());
        for _ in 0..LOGIN_IP_REFUSE_AFTER {
            count_login_failure(&fresh("spray"), &here, false).await;
        }
        assert!(matches!(
            login_gate(&fresh("next"), &here, false).await,
            LoginGate::Refused(s) if s > 0 && s <= LOGIN_IP_REFUSE_WINDOW
        ));
        // a right password elsewhere does not lift it
        clear_login_failures(&fresh("next")).await;
        assert!(matches!(
            login_gate(&fresh("next"), &here, true).await,
            LoginGate::Refused(_)
        ));
    }

    #[tokio::test]
    async fn loopback_is_never_refused() {
        for _ in 0..LOGIN_IP_REFUSE_AFTER {
            count_login_failure(&fresh("local"), "127.0.0.1", false).await;
        }
        assert_eq!(login_gate(&fresh("next"), "127.0.0.1", false).await, LoginGate::Open);
    }
}
