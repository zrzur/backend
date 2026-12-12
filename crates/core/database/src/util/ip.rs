//! The address a request came from.
//!
//! A forwarding header is only a claim by whoever sent it. It is believed in
//! two cases only: `CF-Connecting-IP` when the server is configured to sit
//! behind Cloudflare (`api.security.trust_cloudflare`, where the origin takes
//! requests from Cloudflare alone and Cloudflare sets the header itself) and
//! the connection comes from our own proxy (a header sent straight to the
//! API from the internet counts for nothing, even then), and
//! the last `X-Forwarded-For` entry (the one our own reverse proxy wrote)
//! when the connection comes from a private or loopback address, which is
//! where a reverse proxy in front of the API runs. Everything else is
//! counted by the address that connected.

use std::net::{IpAddr, Ipv6Addr};

/// Whether a connection from `address` is one from our own proxy (the same
/// host or the private network of the deployment), whose forwarding header
/// can be believed
pub fn is_our_proxy(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(v4) => v4.is_private() || v4.is_loopback() || v4.is_link_local(),
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => v4.is_private() || v4.is_loopback() || v4.is_link_local(),
            None => {
                v6 == Ipv6Addr::LOCALHOST
                    || matches!(v6.segments()[0] & 0xfe00, 0xfc00)
                    || matches!(v6.segments()[0] & 0xffc0, 0xfe80)
            }
        },
    }
}

/// Choose the client address from the connecting address and the forwarding
/// headers. `forwarded_for` holds the values of every `X-Forwarded-For` line.
pub fn choose_client_address(
    peer: Option<IpAddr>,
    cloudflare: Option<&str>,
    forwarded_for: &[&str],
    trust_cloudflare: bool,
) -> String {
    let parse = |value: &str| value.trim().parse::<IpAddr>().ok();

    // Cloudflare's header passes through our proxy; a test client has no
    // peer at all
    if trust_cloudflare && peer.is_none_or(is_our_proxy) {
        if let Some(address) = cloudflare.and_then(parse) {
            return address.to_string();
        }
    }
    if peer.is_some_and(is_our_proxy) {
        // the last entry is the one our own proxy added; what stands before
        // it was sent by the client and counts for nothing
        if let Some(address) = forwarded_for
            .last()
            .and_then(|line| line.rsplit(',').next())
            .and_then(parse)
        {
            return address.to_string();
        }
    }
    peer.map(|address| address.to_string()).unwrap_or_default()
}

#[cfg(feature = "rocket-impl")]
pub mod rocket {
    use revolt_config::config;
    use rocket::Request;

    /// The address that connected (never read from a header)
    pub fn to_ip(request: &'_ Request<'_>) -> String {
        request
            .remote()
            .map(|x| x.ip().to_string())
            .unwrap_or_default()
    }

    /// Find the actual IP of the client
    pub async fn to_real_ip(request: &'_ Request<'_>) -> String {
        let forwarded: Vec<&str> = request.headers().get("X-Forwarded-For").collect();
        super::choose_client_address(
            request.remote().map(|x| x.ip()),
            request.headers().get_one("CF-Connecting-IP"),
            &forwarded,
            config().await.api.security.trust_cloudflare,
        )
    }
}

#[cfg(feature = "axum-impl")]
pub mod axum {
    use axum::{
        extract::ConnectInfo,
        http::request::Parts,
    };
    use revolt_config::config;
    use std::net::SocketAddr;

    pub fn to_ip(parts: &Parts) -> String {
        parts
            .extensions
            .get::<ConnectInfo<SocketAddr>>()
            .map(|info| info.ip().to_string())
            .unwrap_or_default()
    }

    /// Find the actual IP of the client
    pub async fn to_real_ip(parts: &Parts) -> String {
        let forwarded: Vec<&str> = parts
            .headers
            .get_all("X-Forwarded-For")
            .iter()
            .filter_map(|value| value.to_str().ok())
            .collect();
        super::choose_client_address(
            parts
                .extensions
                .get::<ConnectInfo<SocketAddr>>()
                .map(|info| info.ip()),
            parts
                .headers
                .get("CF-Connecting-IP")
                .and_then(|value| value.to_str().ok()),
            &forwarded,
            config().await.api.security.trust_cloudflare,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::choose_client_address as choose;
    use std::net::IpAddr;

    fn ip(text: &str) -> Option<IpAddr> {
        text.parse().ok()
    }

    #[test]
    fn a_header_from_a_stranger_counts_for_nothing() {
        // a client on the open internet picks its own header
        assert_eq!(choose(ip("203.0.113.9"), None, &["198.51.100.1"], false), "203.0.113.9");
        assert_eq!(choose(ip("203.0.113.9"), Some("198.51.100.1"), &["198.51.100.2"], false), "203.0.113.9");
        // even behind Cloudflare: straight to the API, not through our proxy
        assert_eq!(choose(ip("203.0.113.9"), Some("198.51.100.1"), &[], true), "203.0.113.9");
    }

    #[test]
    fn our_own_proxy_is_believed_for_the_last_entry_only() {
        assert_eq!(choose(ip("172.18.0.5"), None, &["198.51.100.4"], false), "198.51.100.4");
        // the client wrote the first entry, the proxy the last
        assert_eq!(choose(ip("172.18.0.5"), None, &["192.0.2.1, 198.51.100.4"], false), "198.51.100.4");
        assert_eq!(choose(ip("172.18.0.5"), None, &["192.0.2.1", "198.51.100.4"], false), "198.51.100.4");
        assert_eq!(choose(ip("127.0.0.1"), None, &["not an address"], false), "127.0.0.1");
        assert_eq!(choose(ip("172.18.0.5"), None, &[], false), "172.18.0.5");
        assert_eq!(choose(None, None, &["198.51.100.4"], false), "");
    }

    #[test]
    fn behind_cloudflare_its_header_wins_and_a_bad_one_is_ignored() {
        assert_eq!(choose(ip("172.18.0.5"), Some("2001:db8::1"), &["198.51.100.4"], true), "2001:db8::1");
        assert_eq!(choose(ip("172.18.0.5"), Some("junk"), &["198.51.100.4"], true), "198.51.100.4");
        // without the setting the header is only a header
        assert_eq!(choose(ip("172.18.0.5"), Some("2001:db8::1"), &[], false), "172.18.0.5");
    }
}
