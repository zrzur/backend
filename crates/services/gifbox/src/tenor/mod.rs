//! Internal Tenor API wrapper

use std::{sync::Arc, time::Duration};

use lru_time_cache::LruCache;
use reqwest::Client;
use revolt_coalesced::{CoalescionService, CoalescionServiceConfig};
use serde::de::DeserializeOwned;
use tokio::sync::RwLock;

pub mod types;

/// Tenor/GIF proxy base URL. Unset → fail closed (no silent `compat.gifbox.me` fallback).
fn tenor_api_base_url() -> Option<String> {
    std::env::var("GIFBOX_TENOR_BASE_URL")
        .ok()
        .filter(|u| !u.is_empty())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TenorError {
    HttpError,
    /// A query, locale or position longer than any real one
    Invalid,
}

/// Longest search query taken (the KLIPY side refuses over 200 as well)
pub const MAX_QUERY_CHARS: usize = 200;
/// Longest locale tag taken
pub const MAX_LOCALE_CHARS: usize = 32;
/// Longest pagination position taken (Tenor's own are short tokens)
pub const MAX_POSITION_CHARS: usize = 256;
/// Most results asked of Tenor in one page
pub const MAX_LIMIT: u32 = 50;

/// Whether the text a user sent is short enough to cache and forward
fn fits(text: &str, max_chars: usize) -> bool {
    // bytes first: cheap, and a text this long in bytes can still be short in
    // characters, so only count characters when the bytes could pass
    text.len() <= max_chars.saturating_mul(4) && text.chars().count() <= max_chars
}

impl From<TenorError> for revolt_result::Error {
    fn from(error: TenorError) -> Self {
        match error {
            TenorError::Invalid => revolt_result::failed_validation(vec![
                revolt_result::ValidationProblem::new("query", "too_long"),
            ]),
            TenorError::HttpError => revolt_result::create_error!(InternalError),
        }
    }
}

#[derive(Clone)]
pub struct Tenor {
    pub key: Arc<str>,
    pub client: Client,
    pub coalescion: CoalescionService<String>,
    pub cache: Arc<RwLock<LruCache<String, Arc<types::PaginatedMediaResponse>>>>,

    pub categories: Arc<RwLock<LruCache<String, Arc<types::CategoriesResponse>>>>,
    pub featured: Arc<RwLock<LruCache<String, Arc<types::PaginatedMediaResponse>>>>,
}

impl Tenor {
    pub fn new(key: &str) -> Self {
        Self {
            key: Arc::from(key),
            // a hanging upstream must not hold requests (and their slots)
            client: Client::builder()
                .timeout(Duration::from_secs(10))
                .build()
                .expect("http client"),
            // past this many waiting requests the rest are refused, not queued
            coalescion: CoalescionService::from_config(CoalescionServiceConfig {
                max_concurrent: Some(100),
                queue_requests: true,
                max_queue: Some(100),
            }),

            // 1 hour, 1k requests
            cache: Arc::new(RwLock::new(LruCache::with_expiry_duration_and_capacity(
                Duration::from_secs(60 * 60),
                1000,
            ))),

            // 1 day, 1k requests
            categories: Arc::new(RwLock::new(LruCache::with_expiry_duration_and_capacity(
                Duration::from_secs(60 * 60 * 24),
                1000,
            ))),

            // 1 day, 1k requests
            featured: Arc::new(RwLock::new(LruCache::with_expiry_duration_and_capacity(
                Duration::from_secs(60 * 60 * 24),
                1000,
            ))),
        }
    }

    pub async fn request<T: DeserializeOwned>(
        &self,
        path: &str,
        query: &[Option<(&str, &str)>],
    ) -> Result<Arc<T>, TenorError> {
        let Some(base) = tenor_api_base_url() else {
            return Err(TenorError::HttpError);
        };
        let response = self
            .client
            .get(format!("{base}{path}"))
            .query(query)
            .send()
            .await
            .map_err(|e| {
                // the URL carries the Tenor key: never report it
                revolt_config::capture_error(&e.without_url());
                TenorError::HttpError
            })?;

        let text = response.text().await.map_err(|e| {
            revolt_config::capture_error(&e.without_url());
            TenorError::HttpError
        })?;

        serde_json::from_str(&text)
            .map(Arc::new)
            .map_err(|_| TenorError::HttpError)
    }

    pub async fn search(
        &self,
        query: &str,
        locale: &str,
        limit: u32,
        is_category: bool,
        position: &str,
    ) -> Result<Arc<types::PaginatedMediaResponse>, TenorError> {
        if !fits(query, MAX_QUERY_CHARS)
            || !fits(locale, MAX_LOCALE_CHARS)
            || !fits(position, MAX_POSITION_CHARS)
        {
            return Err(TenorError::Invalid);
        }
        let limit = limit.clamp(1, MAX_LIMIT);
        let unique_key = format!("s:{query}:{locale}:{limit}:{is_category}:{position}");

        if self.cache.read().await.contains_key(&unique_key) {
            if let Some(response) = self.cache.write().await.get(&unique_key) {
                return Ok(response.clone());
            }
        }

        let res = self
            .coalescion
            .execute(unique_key.clone(), || async move {
                self.request::<types::PaginatedMediaResponse>(
                    "/search",
                    &[
                        Some(("key", &self.key)),
                        Some(("q", query)),
                        Some(("client_key", "Gifbox")),
                        Some(("media_filter", "webm,tinywebm")),
                        Some(("locale", locale)),
                        Some(("contentfilter", "high")),
                        Some(("limit", &limit.to_string())),
                        (!position.is_empty()).then_some(("pos", position)),
                        is_category.then_some(("component", "categories")),
                    ],
                )
                .await
            })
            .await
            // the queue is full (or the request was dropped)
            .map_err(|_| TenorError::HttpError)?;

        if let Ok(resp) = &*res {
            self.cache.write().await.insert(unique_key, resp.clone());
        }

        (*res).clone()
    }

    pub async fn categories(
        &self,
        locale: &str,
    ) -> Result<Arc<types::CategoriesResponse>, TenorError> {
        if !fits(locale, MAX_LOCALE_CHARS) {
            return Err(TenorError::Invalid);
        }
        let unique_key = format!("c-{locale}");

        if self.categories.read().await.contains_key(&unique_key) {
            if let Some(response) = self.categories.write().await.get(&unique_key) {
                return Ok(response.clone());
            }
        }

        let res = self
            .coalescion
            .execute(unique_key.clone(), || async move {
                self.request::<types::CategoriesResponse>(
                    "/categories",
                    &[
                        Some(("key", &self.key)),
                        Some(("client_key", "Gifbox")),
                        Some(("locale", locale)),
                        Some(("contentfilter", "high")),
                    ],
                )
                .await
            })
            .await
            // the queue is full (or the request was dropped)
            .map_err(|_| TenorError::HttpError)?;

        if let Ok(resp) = &*res {
            self.categories
                .write()
                .await
                .insert(unique_key, resp.clone());
        }

        (*res).clone()
    }

    pub async fn featured(
        &self,
        locale: &str,
        limit: u32,
        position: &str,
    ) -> Result<Arc<types::PaginatedMediaResponse>, TenorError> {
        if !fits(locale, MAX_LOCALE_CHARS) || !fits(position, MAX_POSITION_CHARS) {
            return Err(TenorError::Invalid);
        }
        let limit = limit.clamp(1, MAX_LIMIT);
        let unique_key = format!("f-{locale}-{limit}-{position}");

        if self.featured.read().await.contains_key(&unique_key) {
            if let Some(response) = self.featured.write().await.get(&unique_key) {
                return Ok(response.clone());
            }
        }

        let res = self
            .coalescion
            .execute(unique_key.clone(), || async move {
                self.request::<types::PaginatedMediaResponse>(
                    "/featured",
                    &[
                        Some(("key", &self.key)),
                        Some(("client_key", "Gifbox")),
                        Some(("media_filter", "webm,tinywebm")),
                        Some(("locale", locale)),
                        Some(("contentfilter", "high")),
                        Some(("limit", &limit.to_string())),
                        (!position.is_empty()).then_some(("pos", position)),
                    ],
                )
                .await
            })
            .await
            // the queue is full (or the request was dropped)
            .map_err(|_| TenorError::HttpError)?;

        if let Ok(resp) = &*res {
            self.featured.write().await.insert(unique_key, resp.clone());
        }

        (*res).clone()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };

    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };

    use super::*;

    /// Both tests point the process-wide base URL at their own fixture
    static BASE_URL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    /// A stand-in for Tenor on loopback: counts requests, records the path
    /// and query line of the last one, answers an empty page
    async fn fixture() -> (String, Arc<AtomicUsize>, Arc<std::sync::Mutex<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let count = Arc::new(AtomicUsize::new(0));
        let last = Arc::new(std::sync::Mutex::new(String::new()));
        let (counter, seen) = (count.clone(), last.clone());
        tokio::spawn(async move {
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                let (counter, seen) = (counter.clone(), seen.clone());
                tokio::spawn(async move {
                    let mut request = vec![0u8; 65536];
                    let n = socket.read(&mut request).await.unwrap_or(0);
                    let line = String::from_utf8_lossy(&request[..n])
                        .lines()
                        .next()
                        .unwrap_or_default()
                        .to_string();
                    *seen.lock().unwrap() = line;
                    counter.fetch_add(1, Ordering::SeqCst);
                    let body = r#"{"results":[],"next":""}"#;
                    let _ = socket
                        .write_all(
                            format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                body.len()
                            )
                            .as_bytes(),
                        )
                        .await;
                });
            }
        });
        (base, count, last)
    }

    /// One test body: the base URL comes from a process-wide variable
    #[tokio::test]
    async fn featured_is_cached_and_long_input_never_leaves() {
        let _one_at_a_time = BASE_URL.lock().await;
        let (base, count, last) = fixture().await;
        // SAFETY: the tests that touch this variable take turns (above)
        unsafe { std::env::set_var("GIFBOX_TENOR_BASE_URL", &base) };
        let tenor = Tenor::new("dummy-test-key");

        // the second identical call is answered from the cache
        tenor.featured("en_US", 50, "").await.unwrap();
        tenor.featured("en_US", 50, "").await.unwrap();
        assert_eq!(count.load(Ordering::SeqCst), 1, "featured must be cached");

        // a query of 100 KB is refused before it is cached or forwarded
        let long = "a".repeat(100_000);
        assert_eq!(
            tenor.search(&long, "en_US", 1, false, "").await.unwrap_err(),
            TenorError::Invalid
        );
        assert_eq!(count.load(Ordering::SeqCst), 1);
        assert!(tenor.cache.read().await.is_empty());

        // a normal query still goes through
        tenor.search("wave", "en_US", 1, false, "").await.unwrap();
        assert_eq!(count.load(Ordering::SeqCst), 2);
        assert!(last.lock().unwrap().contains("q=wave"));
        // and exactly at the limit
        let edge = "b".repeat(MAX_QUERY_CHARS);
        tenor.search(&edge, "en_US", 1, false, "").await.unwrap();
        assert_eq!(count.load(Ordering::SeqCst), 3);
    }

    /// The page to continue from is sent when there is one, and a page is
    /// never bigger than Tenor allows
    #[tokio::test]
    async fn position_is_forwarded_and_limit_is_clamped() {
        let _one_at_a_time = BASE_URL.lock().await;
        let (base, _count, last) = fixture().await;
        // SAFETY: the tests that touch this variable take turns (above)
        unsafe { std::env::set_var("GIFBOX_TENOR_BASE_URL", &base) };
        let tenor = Tenor::new("dummy-test-key");

        tenor.search("wave", "en_US", 5000, false, "next-token").await.unwrap();
        let line = last.lock().unwrap().clone();
        assert!(line.contains("pos=next-token"), "{line}");
        assert!(line.contains("limit=50"), "{line}");

        tenor.featured("en_US", 0, "").await.unwrap();
        let line = last.lock().unwrap().clone();
        assert!(!line.contains("pos="), "{line}");
        assert!(line.contains("limit=1"), "{line}");
    }
}
