use reqwest::{Client, Url};
use revolt_config::config;
use revolt_result::Result;
use std::{sync::LazyLock, time::Duration};

/// A captcha check that hangs must not hold a sign-in forever
const SITEVERIFY_TIMEOUT: Duration = Duration::from_secs(10);

static CLIENT: LazyLock<Client> = LazyLock::new(|| {
    Client::builder()
        .timeout(SITEVERIFY_TIMEOUT)
        .build()
        .unwrap_or_else(|_| Client::new())
});

/// Cloudflare Turnstile's server-side check
const SITEVERIFY_URL: &str = "https://challenges.cloudflare.com/turnstile/v0/siteverify";

#[derive(Serialize, Deserialize)]
struct CaptchaResponse {
    success: bool,
    /// The host name of the page the captcha was solved on
    #[serde(default)]
    hostname: Option<String>,
}

/// The host name of a configured URL (`hosts.app`, `hosts.api`), lowercase
fn host_of(url: &str) -> Option<String> {
    Url::parse(url.trim())
        .ok()?
        .host_str()
        .map(str::to_ascii_lowercase)
}

/// The site a configured host belongs to: `app.zrzur.com` -> `zrzur.com`.
/// A host with two labels or fewer is its own site.
fn site_of(host: &str) -> &str {
    if host.parse::<std::net::IpAddr>().is_ok() || host.matches('.').count() < 2 {
        return host;
    }
    host.split_once('.').map_or(host, |(_, rest)| rest)
}

/// Cloudflare's documented Turnstile test secrets (always pass, always
/// fail, or "token already spent"), used by tests and local development
fn is_test_secret(secret: &str) -> bool {
    ["1x0000000000000000000000000000000AA", "2x0000000000000000000000000000000AA", "3x0000000000000000000000000000000AA"]
        .contains(&secret.trim())
}

/// Whether a captcha solved on `hostname` counts here: it must be on the
/// site of one of `hosts` (the app and API URLs), the site itself or any of
/// its subdomains (the app, the beta app, the website), or on this machine
/// (local development). A response without a host name is accepted, and so
/// is any when no host can be read from the configuration (nothing to
/// compare with).
pub fn hostname_allowed(hostname: Option<&str>, hosts: &[&str]) -> bool {
    let Some(hostname) = hostname.map(str::trim).filter(|name| !name.is_empty()) else {
        return true;
    };
    let hostname = hostname.to_ascii_lowercase();
    if matches!(hostname.as_str(), "localhost" | "127.0.0.1" | "::1") {
        return true;
    }
    let allowed: Vec<String> = hosts.iter().filter_map(|url| host_of(url)).collect();
    allowed.is_empty()
        || allowed.iter().any(|host| {
            let site = site_of(host);
            hostname == *host
                || hostname == site
                || hostname
                    .strip_suffix(site)
                    .is_some_and(|sub| sub.ends_with('.'))
        })
}

/// Verify a Cloudflare Turnstile token. Without a configured secret the check
/// is off (development only: a release start refuses that, see settings).
pub async fn check_captcha(token: Option<&str>) -> Result<()> {
    let config = config().await;
    let secret = config.api.security.captcha.turnstile_secret.as_str();

    if secret.is_empty() {
        return Ok(());
    }

    let Some(token) = token else {
        return Err(create_error!(CaptchaFailed));
    };

    let response = CLIENT
        .post(SITEVERIFY_URL)
        .form(&[("secret", secret), ("response", token)])
        .send()
        .await
        .map_err(|_| create_error!(CaptchaFailed))?
        .json::<CaptchaResponse>()
        .await
        .map_err(|_| create_error!(CaptchaFailed))?;

    let hosts = [config.hosts.app.as_str(), config.hosts.api.as_str()];
    // Cloudflare's published test secrets always answer for "example.com":
    // there is no host to check with them
    let test_secret = is_test_secret(&config.api.security.captcha.turnstile_secret);
    if response.success
        && (test_secret || hostname_allowed(response.hostname.as_deref(), &hosts))
    {
        Ok(())
    } else {
        Err(create_error!(CaptchaFailed))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOSTS: [&str; 2] = ["https://app.zrzur.com", "https://api.zrzur.com/"];

    #[test]
    fn a_captcha_from_the_app_or_api_counts() {
        assert!(hostname_allowed(Some("app.zrzur.com"), &HOSTS));
        assert!(hostname_allowed(Some("API.zrzur.com"), &HOSTS));
        assert!(hostname_allowed(Some(" app.zrzur.com "), &HOSTS));
    }

    #[test]
    fn a_captcha_from_the_same_site_counts() {
        assert!(hostname_allowed(Some("beta.zrzur.com"), &HOSTS));
        assert!(hostname_allowed(Some("zrzur.com"), &HOSTS));
        assert!(hostname_allowed(Some("localhost"), &HOSTS));
    }

    #[test]
    fn a_captcha_from_another_site_does_not() {
        assert!(!hostname_allowed(Some("example.com"), &HOSTS));
        assert!(!hostname_allowed(Some("evilzrzur.com"), &HOSTS));
        assert!(!hostname_allowed(Some("app.zrzur.com.example.com"), &HOSTS));
        assert!(!hostname_allowed(Some("zrzur.com.example.com"), &HOSTS));
    }

    #[test]
    fn without_a_host_name_or_hosts_there_is_nothing_to_compare() {
        assert!(hostname_allowed(None, &HOSTS));
        assert!(hostname_allowed(Some(""), &HOSTS));
        assert!(hostname_allowed(Some("example.com"), &["", "not a url"]));
    }

    #[test]
    fn ports_and_paths_do_not_matter() {
        let hosts = ["http://127.0.0.1:14701", "http://localhost:14702/api"];
        assert!(hostname_allowed(Some("127.0.0.1"), &hosts));
        assert!(hostname_allowed(Some("localhost"), &hosts));
    }

    #[test]
    fn cloudflare_test_secrets_are_known() {
        assert!(is_test_secret("1x0000000000000000000000000000000AA"));
        assert!(!is_test_secret("0x4AAAAAAAreal-looking-secret"));
    }

    #[test]
    fn the_response_may_leave_out_the_host_name() {
        let response: CaptchaResponse = serde_json::from_str(r#"{"success":true}"#).unwrap();
        assert!(response.success && response.hostname.is_none());
        let response: CaptchaResponse =
            serde_json::from_str(r#"{"success":true,"hostname":"app.zrzur.com","action":""}"#)
                .unwrap();
        assert_eq!(response.hostname.as_deref(), Some("app.zrzur.com"));
    }
}
