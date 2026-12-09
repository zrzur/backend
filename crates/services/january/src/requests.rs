use encoding_rs::{Encoding, UTF_8_INIT};
use lazy_static::lazy_static;
use mime::Mime;
use regex::Regex;
use reqwest::{
    Client, Response,
    dns::{Addrs, Name, Resolve},
    header::{self, CONTENT_TYPE},
    redirect,
};
use revolt_config::{config, report_internal_error};
use revolt_files::{create_thumbnail, decode_image, image_size_vec, is_valid_image, video_size};
use revolt_models::v0::{Embed, Image, ImageSize, Video};
use revolt_result::{Error, Result, create_error};
use std::net::{IpAddr, SocketAddr};
use std::{
    io::{Cursor, Write},
    str::FromStr,
    time::Duration,
};
use tokio::sync::OwnedSemaphorePermit;
use url::{Host, Url};

use crate::limits::{
    DECODES, FETCH_BUDGET, FETCHES, MAX_BODY_BYTES, QUEUE_WAIT, client_slot, read_capped, wait_for,
};
use crate::specialty;

lazy_static! {
    /// Request client
    static ref CLIENT: Client = reqwest::Client::builder()
        .dns_resolver(CachedDnsResolver {})
        .timeout(Duration::from_secs(10)) // TODO config
        .connect_timeout(Duration::from_secs(5)) // TODO config
        .redirect(redirect::Policy::none())
        .build()
        .expect("reqwest Client");

    /// Spoof User Agent as Discord
    static ref RE_USER_AGENT_SPOOFING_AS_DISCORD: Regex = Regex::new("^(?:(?:old\\.|new\\.|www\\.)reddit)\\.com|klipy\\.com").expect("valid regex");

    /// Regex for matching new Reddit URLs
    static ref RE_URL_NEW_REDDIT: Regex = Regex::new("^(?:(?:new\\.|www\\.)?reddit).com").expect("valid regex");

    /// Regex for matching twitter URLs (and fixers)
    static ref RE_URL_TWITTER: Regex = Regex::new("^(?:(?:https?:)?//)?(?:(?:www|mobile)\\.)?(?:(?:vx|fx)?twitter|(?:fixv|fixup|girlcock|stupidpenis|hotyurise)?x)\\.com/(?:[^/?#]+/){1,2}status/(\\d+)(?:/[^?#]*)?(?:\\?(?:[^#]*?&)?lang=([A-Za-z\\-]{2,10})(?:[&#]|$))?").expect("valid regex");

    /// Regex for matching YouTube Shorts URLs
    pub static ref RE_URL_YOUTUBE_SHORTS: Regex = Regex::new("^(?:(?:https?:)?//)?(?:(?:www\\.)?youtube\\.com)/shorts/([a-zA-Z0-9_-]+)").expect("valid regex");

    /// Regex for matching YouTube URLs
    pub static ref RE_URL_YOUTUBE: Regex = Regex::new("^(?:(?:https?:)?//)?(?:(?:www|m)\\.)?(?:(?:youtube\\.com|youtu\\.be))(?:/(?:[\\w\\-]+\\?v=|embed/|v/|shorts/)?)([\\w\\-]+)(?:(?:&t|&start)=([\\d]+))?(?:\\S+)?$").unwrap();

    /// Url for YouTube oembed
    pub static ref OEMBED_URL: Url = Url::parse("https://www.youtube.com/oembed").unwrap();

    /// Cache for proxy results
    static ref PROXY_CACHE: moka::future::Cache<String, Result<(String, Vec<u8>)>> = moka::future::Cache::builder()
        .weigher(|_key, value: &Result<(String, Vec<u8>)>| -> u32 {
            std::mem::size_of::<Result<(String, Vec<u8>)>>() as u32 + if let Ok((url, vec)) = value {
                url.len().try_into().unwrap_or(u32::MAX) +
                vec.len().try_into().unwrap_or(u32::MAX)
            } else {
                std::mem::size_of::<Error>() as u32
            }
        })
        // TODO config
        .max_capacity(512 * 1024 * 1024) // Cache up to 512MiB in memory
        .time_to_live(Duration::from_secs(60)) // For up to 1 minute
        .build();

    /// Cache for embed results
    static ref EMBED_CACHE: moka::future::Cache<String, Embed> = moka::future::Cache::builder()
        // TODO config
        .max_capacity(10_000) // Cache up to 10k embeds
        .time_to_live(Duration::from_secs(60)) // For up to 1 minute
        .build();

    static ref DNS_CACHE: moka::future::Cache<String, Vec<SocketAddr>> = moka::future::Cache::builder()
        .max_capacity(10_000)
        .time_to_idle(Duration::from_secs(30))
        .build();
}

/// Whether the proxy may connect to this address (the list every service shares)
fn ip_is_allowed(ip: &IpAddr) -> bool {
    revolt_config::net::is_public_ip(ip)
}

#[derive(Clone)]
pub struct IPRequest {
    url: Url,
    ip: IpAddr,
    pub blocked: bool,
}

impl From<IPRequest> for Url {
    fn from(value: IPRequest) -> Self {
        let mut url = value.url.clone();
        url.set_host(Some(&value.ip.to_string()))
            .map(|_| url)
            .unwrap_or(value.url)
    }
}

struct CachedDnsResolver {}

impl reqwest::dns::Resolve for CachedDnsResolver {
    fn resolve(&self, name: Name) -> reqwest::dns::Resolving {
        Box::pin(async move {
            {
                if let Some(addrs) = DNS_CACHE.get(&name.as_str().to_string()).await {
                    let resp: Addrs = Box::new(addrs.clone().into_iter());
                    return Ok(resp);
                }
            }

            let mut lookup = name.as_str().to_string();
            if !lookup.contains(":") {
                lookup += ":0";
            }

            let fallback: Vec<SocketAddr> = tokio::net::lookup_host(&lookup)
                .await
                .map_err(|e| -> Box<dyn std::error::Error + Send + Sync> { Box::new(e) })?
                // never hand out a blocked address, whatever asked for it
                // (also closes DNS rebinding between the check and the request)
                .filter(|addr| ip_is_allowed(&addr.ip()))
                .collect();

            if fallback.is_empty() {
                return Err(Box::new(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "address not allowed",
                ))
                    as Box<dyn std::error::Error + Send + Sync>);
            }

            {
                DNS_CACHE
                    .insert(name.as_str().to_string().clone(), fallback.clone())
                    .await;
                let addrs: Addrs = Box::new(fallback.clone().into_iter());
                Ok(addrs)
            }
        })
    }
}

/// Information about a successful request
pub struct Request {
    pub response: Response,
    pub mime: Mime,
    /// Place among the downloads running at once, kept until the body is read
    permit: OwnedSemaphorePermit,
    /// The caller's own share of those places
    client: Option<OwnedSemaphorePermit>,
}

/// The places a downloaded body counts against, kept while it is in memory
pub struct Held {
    _fetch: OwnedSemaphorePermit,
    _client: Option<OwnedSemaphorePermit>,
}

/// Whether an answer may be remembered for the next caller of the same URL.
/// What the file is (too big, not an image) stays true for a minute; a full
/// queue or a connection that broke says nothing about the file.
fn is_cacheable<T>(result: &Result<T>) -> bool {
    match result {
        Ok(_) => true,
        Err(error) => !matches!(
            error.error_type,
            revolt_result::ErrorType::ProxyError | revolt_result::ErrorType::InternalError
        ),
    }
}

/// Run decoding or probing away from the threads that answer requests, one of
/// [`crate::limits::MAX_DECODES`] at a time. The place goes with the work into
/// the blocking task, so a request that is dropped doesn't free it early.
async fn blocking_decode<T, F>(work: F) -> Result<T>
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    let permit = wait_for(&DECODES, QUEUE_WAIT).await?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        work()
    })
    .await
    .map_err(|_| create_error!(ProxyError))
}

/// Make the preview of a remote image, one of [`crate::limits::MAX_DECODES`]
/// at a time and away from the threads that answer requests
async fn thumbnail(bytes: Vec<u8>, mime: Mime) -> Result<Vec<u8>> {
    let runtime = tokio::runtime::Handle::current();
    blocking_decode(move || -> Result<Vec<u8>> {
        let image = decode_image(&mut Cursor::new(&bytes), mime.as_ref())?;
        Ok(runtime.block_on(create_thumbnail(image, "attachments")))
    })
    .await?
}

/// Whether these bytes are a GIF the decoder can read
async fn gif_is_valid(bytes: Vec<u8>) -> Result<Option<Vec<u8>>> {
    blocking_decode(move || {
        is_valid_image(&mut Cursor::new(&bytes), "image/gif").then_some(bytes)
    })
    .await
}

/// The size of a video and the bytes it was probed from
type Probed = ((i64, i64), Vec<u8>);

/// The size of a video, probed from a copy of the bytes on disk
async fn probe_video(bytes: Vec<u8>) -> Result<Option<Probed>> {
    blocking_decode(move || -> Result<Option<Probed>> {
        let mut file = report_internal_error!(tempfile::NamedTempFile::new())?;
        report_internal_error!(file.write_all(&bytes))?;
        Ok(video_size(&file).map(|size| (size, bytes)))
    })
    .await?
}

impl Request {
    /// Read the body, at most [`MAX_BODY_BYTES`], and give up the download place
    pub async fn read_body(self) -> Result<Vec<u8>> {
        self.read_body_held().await.map(|(body, _held)| body)
    }

    /// Read the body, at most [`MAX_BODY_BYTES`], and keep the download place
    /// for as long as the caller keeps the returned [`Held`]: a body that waits
    /// for its decode is still one of the bodies the download limit counts
    pub async fn read_body_held(self) -> Result<(Vec<u8>, Held)> {
        let Request {
            response,
            permit,
            client,
            ..
        } = self;
        let body = read_capped(response, MAX_BODY_BYTES).await?;
        Ok((
            body,
            Held {
                _fetch: permit,
                _client: client,
            },
        ))
    }

    /// Proxy a given URL
    pub async fn proxy_file(url: &str) -> Result<(String, Vec<u8>)> {
        if let Some(hit) = PROXY_CACHE.get(url).await {
            hit
        } else {
            let request = Request::new_from_str(url).await?;
            let mime = request.mime.clone();

            if matches!(mime.type_(), mime::IMAGE | mime::VIDEO) {
                // the download place is kept until the body is decoded
                let bytes = request.read_body_held().await;

                let result = match bytes {
                    Ok((bytes, _held)) => {
                        if matches!(mime.type_(), mime::IMAGE) {
                            if matches!(mime.subtype(), mime::GIF) {
                                match gif_is_valid(bytes).await {
                                    Ok(Some(bytes)) => Ok(("image/gif".to_owned(), bytes)),
                                    Ok(None) => Err(create_error!(FileTypeNotAllowed)),
                                    Err(err) => Err(err),
                                }
                            } else {
                                thumbnail(bytes, mime.clone())
                                    .await
                                    .map(|data| ("image/webp".to_owned(), data))
                            }
                        } else {
                            match probe_video(bytes).await {
                                Ok(Some((_, bytes))) => Ok((mime.to_string(), bytes)),
                                Ok(None) => Err(create_error!(FileTypeNotAllowed)),
                                Err(err) => Err(err),
                            }
                        }
                    }
                    Err(err) => Err(err),
                };

                if is_cacheable(&result) {
                    PROXY_CACHE.insert(url.to_owned(), result.clone()).await;
                }
                result
            } else {
                Err(create_error!(FileTypeNotAllowed))
            }
        }
    }

    /// Fetch metadata for an image
    pub async fn fetch_image_metadata(
        url: &str,
        request: Option<Request>,
        size: ImageSize,
    ) -> Result<Option<Image>> {
        if let Some(hit) = EMBED_CACHE.get(url).await {
            match hit {
                Embed::Image(img) => Ok(Some(img)),
                _ => Ok(None),
            }
        } else {
            let request = if let Some(request) = request {
                request
            } else {
                let request = Request::new_from_str(url).await?;
                if matches!(request.mime.type_(), mime::IMAGE) {
                    request
                } else {
                    return Err(create_error!(FileTypeNotAllowed));
                }
            };

            let mime = request.mime.clone();
            if let Some((width, height)) =
                image_size_vec(&request.read_body().await?, mime.as_ref())
            {
                Ok(Some(Image {
                    url: url.to_owned(),
                    width,
                    height,
                    size,
                }))
            } else {
                Ok(None)
            }
        }
    }

    /// Fetch metadata for an video
    pub async fn fetch_video_metadata(
        url: &str,
        request: Option<Request>,
    ) -> Result<Option<Video>> {
        if let Some(hit) = EMBED_CACHE.get(url).await {
            match hit {
                Embed::Video(vid) => Ok(Some(vid)),
                _ => Ok(None),
            }
        } else {
            let request = if let Some(request) = request {
                request
            } else {
                let request = Request::new_from_str(url).await?;
                if matches!(request.mime.type_(), mime::VIDEO) {
                    request
                } else {
                    return Err(create_error!(FileTypeNotAllowed));
                }
            };

            let (bytes, _held) = request.read_body_held().await?;
            if let Some(((width, height), _)) = probe_video(bytes).await? {
                Ok(Some(Video {
                    url: url.to_owned(),
                    width: width as usize,
                    height: height as usize,
                }))
            } else {
                Ok(None)
            }
        }
    }

    /// Generate embed for a given URL
    pub async fn generate_embed(mut url: String) -> Result<Embed> {
        // Re-map certain links for better metadata generation
        if RE_URL_NEW_REDDIT.is_match(&url) {
            url = RE_URL_NEW_REDDIT
                // Reddit has a bunch of clickbait-y marketing on the new URLs, so we use the old site instead
                .replace(&url, "https://old.reddit.com")
                .to_string();
        }

        // Re-map Youtube Shorts to regular Youtube links
        if let Some(captures) = RE_URL_YOUTUBE_SHORTS.captures(&url) {
            if let Some(video_id) = captures.get(1) {
                url = format!("https://youtube.com/watch?v={}", video_id.as_str());
            }
        }

        // Generate the actual embed
        if let Some(hit) = EMBED_CACHE.get(&url).await {
            Ok(hit)
        } else if RE_URL_YOUTUBE.is_match(&url) {
            let mut yt_url = OEMBED_URL.clone();
            yt_url.set_query(Some(&format!("url={url}")));

            let request = Request::new(yt_url).await?;
            let embed = specialty::SpecialtySitesGenerator::youtube(&url, request).await?;

            EMBED_CACHE.insert(url.to_owned(), embed.clone()).await;

            Ok(embed)
        } else if let Some(match_) = RE_URL_TWITTER.captures(&url) {
            let id = &match_[1];
            let lang = match_.get(2).map(|e| e.as_str().to_string());
            let embed = specialty::SpecialtySitesGenerator::twitter(id, lang).await?;

            EMBED_CACHE.insert(url.to_owned(), embed.clone()).await;

            Ok(embed)
        } else {
            let request = Request::new_from_str(&url).await?;
            let embed = match (request.mime.type_(), request.mime.subtype()) {
                (_, mime::HTML) => {
                    let content_type = request
                        .response
                        .headers()
                        .get(header::CONTENT_TYPE)
                        .and_then(|value| value.to_str().ok())
                        .and_then(|value| value.parse::<Mime>().ok());

                    let header_charset = content_type
                        .as_ref()
                        .and_then(|mime| mime.get_param("charset").map(|charset| charset.as_str().to_string()));

                    let bytes = request.read_body().await?;

                    // the header's charset, else the page's own <meta charset>
                    let encoding_name = header_charset
                        .or_else(|| meta_charset(&bytes))
                        .unwrap_or_else(|| "utf-8".to_string());
                    let encoding =
                        Encoding::for_label(encoding_name.as_bytes()).unwrap_or(&UTF_8_INIT);

                    let (text, _, _) = encoding.decode(&bytes);

                    crate::website_embed::create_website_embed(&url, &text)
                        .await
                        .map(Embed::Website)
                        .unwrap_or_default()
                }
                (mime::IMAGE, _) => {
                    Request::fetch_image_metadata(&url, Some(request), ImageSize::Large)
                        .await
                        .map(|res| res.map(Embed::Image).unwrap_or_default())
                        .unwrap_or_default()
                }
                (mime::VIDEO, _) => Request::fetch_video_metadata(&url, Some(request))
                    .await
                    .map(|res| res.map(Embed::Video).unwrap_or_default())
                    .unwrap_or_default(),
                _ => Embed::None,
            };

            EMBED_CACHE.insert(url.to_owned(), embed.clone()).await;
            Ok(embed)
        }
    }

    /// Send a new request to a service
    pub async fn new(url: Url) -> Result<Request> {
        url.host_str().ok_or(create_error!(ProxyError))?;
        // the caller's own share first, so a caller over its share waits on
        // itself and not in the line of everybody else
        let client = client_slot().await?;
        let permit = wait_for(&FETCHES, QUEUE_WAIT).await?;

        // looking up the name, connecting and redirects are all inside the
        // time the places are held
        tokio::time::timeout(FETCH_BUDGET, Request::connect(url, permit, client))
            .await
            .map_err(|_| create_error!(ProxyError))?
    }

    /// Check the address, send the request and follow redirects
    async fn connect(
        url: Url,
        permit: OwnedSemaphorePermit,
        client: Option<OwnedSemaphorePermit>,
    ) -> Result<Request> {
        let mut url = url;
        let url_host_str = url.host_str().ok_or(create_error!(ProxyError))?.to_string();

        let mut blocker = Request::url_is_blacklisted(&url).await?;

        if blocker.blocked {
            return Err(create_error!(InvalidOperation));
        }

        let mut redirect_count = 0;

        loop {
            let response = CLIENT
                .get(url.clone())
                .header(
                    "User-Agent",
                    if RE_USER_AGENT_SPOOFING_AS_DISCORD.is_match(&url_host_str) {
                        "Mozilla/5.0 (compatible; Discordbot/2.0; +https://discordapp.com)"
                    } else {
                        "Mozilla/5.0 (compatible; January/2.0; +https://zrzur.com)"
                    },
                )
                .header("Accept-Language", "en-US,en;q=0.5")
                .send()
                .await
                .map_err(|_| create_error!(ProxyError))?;

            if response.status().is_redirection() {
                redirect_count += 1;

                if redirect_count > 5 {
                    return Err(create_error!(ProxyError));
                }
                if let Some(location) = response.headers().get("location") {
                    let location = location.to_str().map_err(|_| create_error!(ProxyError))?;
                    url = redirect_target(&url, location)?;

                    blocker = Request::url_is_blacklisted(&url).await?;

                    if blocker.blocked {
                        return Err(create_error!(InvalidOperation));
                    }

                    continue;
                } else {
                    return Err(create_error!(ProxyError));
                }
            }

            if !response.status().is_success() {
                tracing::error!("{:?}", response);
                return Err(create_error!(ProxyError));
            }

            let content_type = response
                .headers()
                .get(CONTENT_TYPE)
                .ok_or(create_error!(ProxyError))?
                .to_str()
                .map_err(|_| create_error!(ProxyError))?;

            let mime: mime::Mime = content_type
                .parse()
                .map_err(|_| create_error!(ProxyError))?;

            return Ok(Request {
                response,
                mime,
                permit,
                client,
            });
        }
    }

    pub async fn new_from_str(url: &str) -> Result<Request> {
        let proper_url = Url::parse(url).map_err(|_| create_error!(ProxyError))?;
        Request::new(proper_url).await
    }

    /// Check if something exists
    pub async fn exists(url: Url) -> bool {
        if let Ok(response) = CLIENT.head(url).send().await {
            response.status().is_success()
        } else {
            false
        }
    }

    pub async fn exists_from_str(url: &str) -> Result<bool> {
        let proper_url = Url::parse(url).map_err(|_| create_error!(ProxyError))?;
        Ok(Request::exists(proper_url).await)
    }

    pub async fn url_is_blacklisted(url: &Url) -> Result<IPRequest> {
        let mut resolved_address: Option<IpAddr> = None;

        // web pages and files only: another port could be used to probe
        // services on public hosts (review 2026-12-06, lower 6)
        if !url_port_is_allowed(url) {
            return Err(create_error!(InvalidOperation));
        }

        if let Some(host) = url.host() {
            match host {
                Host::Ipv4(ipv4) => {
                    if !ip_is_allowed(&IpAddr::V4(ipv4)) {
                        return Err(create_error!(InvalidOperation));
                    }
                    resolved_address = Some(ipv4.into());
                }
                Host::Ipv6(ipv6) => {
                    if !ip_is_allowed(&IpAddr::V6(ipv6)) {
                        return Err(create_error!(InvalidOperation));
                    }
                    resolved_address = Some(ipv6.into());
                }
                Host::Domain(domain) => {
                    let domain = domain.to_string();

                    let config = config().await;

                    // First step: TLDs and blocked domains
                    if !domain.contains(".") // lazily block TLDs
                        || config.january.blocked_domains.iter().any(|x| x == &domain)
                    {
                        return Err(create_error!(InvalidOperation));
                    }

                    // Second step: resolve the IP and check the blocklist
                    let resolver = CachedDnsResolver {};
                    if let Ok(resolved_ips) = resolver
                        .resolve(Name::from_str(&domain).map_err(|_| create_error!(ProxyError))?)
                        .await
                    {
                        for resolved in resolved_ips {
                            resolved_address = Some(resolved.ip()); // last resolved ip will be the one we hit as a consequence of this for loop.
                            if !ip_is_allowed(&resolved.ip()) {
                                return Err(create_error!(InvalidOperation));
                            }
                        }
                    } else {
                        return Err(create_error!(ProxyError));
                    }
                }
            }
        } else {
            return Err(create_error!(ProxyError));
        };

        if resolved_address.is_none() {
            return Err(create_error!(InvalidOperation));
        }

        Ok(IPRequest {
            url: url.clone(),
            ip: resolved_address.unwrap(),
            blocked: false,
        })
    }
}

/// Only http and https on their usual ports (80 and 443)
fn url_port_is_allowed(url: &Url) -> bool {
    matches!(url.scheme(), "http" | "https")
        && matches!(url.port_or_known_default(), Some(80 | 443))
}

/// Where a redirect goes: an absolute Location, or one relative to the page
/// that sent it ("/ar/"). Only http and https; every hop is still checked
/// against the address blocklist by the caller.
fn redirect_target(from: &Url, location: &str) -> Result<Url> {
    let target = from.join(location).map_err(|_| create_error!(ProxyError))?;
    match target.scheme() {
        "http" | "https" => Ok(target),
        _ => Err(create_error!(InvalidOperation)),
    }
}

/// The charset a page declares in its own head (`<meta charset="...">` or
/// the http-equiv form), for pages whose server sends no charset
fn meta_charset(body: &[u8]) -> Option<String> {
    lazy_static! {
        static ref RE_META_CHARSET: Regex =
            Regex::new(r#"(?i)<meta[^>]+charset\s*=\s*["']?([a-z0-9_:.-]{2,40})"#)
                .expect("valid regex");
    }
    let head = String::from_utf8_lossy(&body[..body.len().min(4096)]);
    RE_META_CHARSET
        .captures(&head)
        .map(|captures| captures[1].to_string())
}

#[cfg(test)]
mod tests {
    use super::{ip_is_allowed, is_cacheable, meta_charset, redirect_target};
    use std::net::IpAddr;
    use url::Url;

    #[test]
    fn follows_relative_and_absolute_redirects() {
        let from = Url::parse("https://www.dw.com/ar/").unwrap();
        assert_eq!(
            redirect_target(&from, "/ar/%D8%A7/s-9106").unwrap().as_str(),
            "https://www.dw.com/ar/%D8%A7/s-9106"
        );
        assert_eq!(
            redirect_target(&from, "https://example.org/x").unwrap().as_str(),
            "https://example.org/x"
        );
        assert_eq!(
            redirect_target(&from, "next").unwrap().as_str(),
            "https://www.dw.com/ar/next"
        );
        assert!(redirect_target(&from, "javascript:alert(1)").is_err());
        assert!(redirect_target(&from, "file:///etc/passwd").is_err());
    }

    #[test]
    fn reads_the_pages_own_charset() {
        assert_eq!(
            meta_charset(b"<html><head><meta charset=\"windows-1256\">").as_deref(),
            Some("windows-1256")
        );
        assert_eq!(
            meta_charset(
                b"<meta http-equiv=\"Content-Type\" content=\"text/html; charset=ISO-8859-1\">"
            )
            .as_deref(),
            Some("ISO-8859-1")
        );
        assert_eq!(meta_charset(b"<html><head><title>x</title>"), None);
    }

    #[test]
    fn only_the_usual_web_ports() {
        let ok = |url: &str| super::url_port_is_allowed(&url::Url::parse(url).unwrap());
        assert!(ok("https://example.com/a.png"));
        assert!(ok("http://example.com/a.png"));
        assert!(ok("https://example.com:443/a.png"));
        assert!(ok("http://example.com:80/"));
        assert!(!ok("https://example.com:8443/"));
        assert!(!ok("http://example.com:22/"));
        assert!(!ok("http://example.com:6379/"));
        assert!(!ok("ftp://example.com/"));
    }

    fn allowed(ip: &str) -> bool {
        ip_is_allowed(&ip.parse::<IpAddr>().unwrap())
    }

    #[test]
    fn blocks_internal_addresses() {
        for ip in [
            "127.0.0.1",
            "10.1.2.3",
            "172.20.0.5",
            "192.168.1.1",
            "169.254.169.254",
            "100.64.0.1",
            "0.0.0.0",
            "224.0.0.1",
            "::1",
            "::",
            "fe80::1",
            "fd00::1",
            "::ffff:127.0.0.1",
            "64:ff9b::7f00:1",
            "2002:7f00:1::",
            // IPv4-compatible IPv6 (::a.b.c.d)
            "::7f00:1",
            "::a00:1",
            "::ffff:10.0.0.1",
            "::ffff:169.254.169.254",
            "::ffff:8.8.8.8",
            "198.18.0.1",
            "198.51.100.7",
            "203.0.113.9",
            "192.0.0.1",
            "192.0.2.1",
            "240.0.0.1",
            "255.255.255.255",
            "ff02::1",
            "fc00::1",
            "fec0::1",
            "2001:db8::1",
            "100::1",
            "64:ff9b::a9fe:a9fe",
        ] {
            assert!(!allowed(ip), "{ip} must be blocked");
        }
    }

    #[test]
    fn allows_public_addresses() {
        for ip in [
            "1.1.1.1",
            "8.8.8.8",
            "93.184.216.34",
            "2606:4700:4700::1111",
        ] {
            assert!(allowed(ip), "{ip} must be allowed");
        }
    }

    #[test]
    fn a_full_queue_or_a_broken_connection_is_not_remembered() {
        use revolt_result::create_error;
        let mut answer: revolt_result::Result<Vec<u8>> = Ok(vec![1]);
        assert!(is_cacheable(&answer));
        // what the file is stays true for the minute
        answer = Err(create_error!(FileTypeNotAllowed));
        assert!(is_cacheable(&answer));
        answer = Err(create_error!(FileTooLarge { max: 1 }));
        assert!(is_cacheable(&answer));
        // what happened to this one request does not
        answer = Err(create_error!(ProxyError));
        assert!(!is_cacheable(&answer));
        answer = Err(create_error!(InternalError));
        assert!(!is_cacheable(&answer));
    }

    #[tokio::test]
    async fn decoding_waits_for_a_place_and_gives_up() {
        use crate::limits::{DECODES, MAX_DECODES};
        let _all = DECODES
            .clone()
            .acquire_many_owned(MAX_DECODES as u32)
            .await
            .unwrap();
        // GIF and video checks use the same pool as thumbnails now
        let started = std::time::Instant::now();
        let gif = super::gif_is_valid(vec![0u8; 16]).await;
        assert!(matches!(gif, Err(ref e) if matches!(e.error_type, revolt_result::ErrorType::ProxyError)));
        assert!(started.elapsed() >= std::time::Duration::from_secs(4));
    }
}
