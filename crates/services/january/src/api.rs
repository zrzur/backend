use axum::{
    Json, Router, extract::Query, middleware::from_fn, response::IntoResponse, routing::get,
};
use reqwest::header;
use revolt_config::config;
use revolt_models::v0::Embed;
use revolt_result::{Result, create_error};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::{limits, requests::Request};

pub static CACHE_CONTROL: &str = "public, max-age=600, immutable";

pub async fn router() -> Router {
    Router::new()
        .route("/", get(root))
        .route("/proxy", get(proxy).layer(from_fn(limits::per_address)))
        .route(
            "/embed",
            get(embed)
                .layer(from_fn(limits::embed_key))
                .layer(from_fn(limits::embed_per_address)),
        )
}

/// Successful root response
#[derive(Serialize, Debug, ToSchema)]
pub struct RootResponse {
    january: &'static str,
    version: &'static str,
}

/// Capture crate version from Cargo
static CRATE_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Root response from service
#[utoipa::path(
    get,
    path = "/",
    responses(
        (status = 200, description = "Echo response", body = RootResponse)
    )
)]
async fn root() -> Json<RootResponse> {
    Json(RootResponse {
        january: "Hello, I am a media proxy server!",
        version: CRATE_VERSION,
    })
}

#[derive(Deserialize)]
struct UrlQuery {
    url: String,
}

#[derive(Deserialize)]
struct ProxyQuery {
    url: String,
    /// Ticket from `POST /auth/session/proxy_ticket`
    t: Option<String>,
}

/// Proxy a given URL and load media
#[utoipa::path(
    get,
    path = "/proxy",
    responses(
        (status = 200, description = "Requested media file", body = Vec<u8>)
    ),
    params(
        ("url" = String, Query, description = "URL to fetch"),
        ("t" = Option<String>, Query, description = "Media proxy ticket")
    ),
)]
async fn proxy(Query(ProxyQuery { url, t }): Query<ProxyQuery>) -> Result<impl IntoResponse> {
    let config = config().await;
    if config.january.require_proxy_ticket
        && !limits::proxy_ticket_is_valid(&config.january.proxy_key, t.as_deref(), limits::now())
    {
        return Err(create_error!(NotAuthenticated));
    }

    Request::proxy_file(&url)
        .await
        .map(|(content_type, data)| (media_headers(content_type), data))
}

/// Headers of somebody else's bytes: never anything but the media they were
/// sent as, and nothing in them runs when the address is opened as a page
fn media_headers(content_type: String) -> [(header::HeaderName, String); 5] {
    [
        (header::CONTENT_TYPE, content_type),
        (header::CONTENT_DISPOSITION, "inline".to_owned()),
        (header::CACHE_CONTROL, CACHE_CONTROL.to_owned()),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_owned()),
        (
            header::CONTENT_SECURITY_POLICY,
            "default-src 'none'; style-src 'unsafe-inline'; media-src 'self'; img-src 'self'; sandbox".to_owned(),
        ),
    ]
}

/// Generate embed for a given URL
#[utoipa::path(
    get,
    path = "/embed",
    responses(
        (status = 200, description = "Generated embed information", body = Embed)
    ),
    params(
        ("url" = String, Query, description = "URL to fetch")
    ),
    security(
        ("api_key" = [])
    )
)]
async fn embed(
    Query(UrlQuery { url }): Query<UrlQuery>,
    // TypedHeader(Authorization(_bearer)): TypedHeader<Authorization<Bearer>>,
) -> Result<impl IntoResponse> {
    match Request::generate_embed(url).await {
        Ok(Embed::None) => Err(create_error!(NoEmbedData)),
        result => result,
    }
    .map(Json)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn media_of_others_never_runs_as_a_page() {
        let response = (media_headers("image/svg+xml".to_owned()), Vec::<u8>::new()).into_response();
        let headers = response.headers();
        assert_eq!(headers[header::CONTENT_TYPE], "image/svg+xml");
        assert_eq!(headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
        let policy = headers[header::CONTENT_SECURITY_POLICY].to_str().unwrap();
        assert!(policy.starts_with("default-src 'none'") && policy.ends_with("; sandbox"), "{policy}");
        assert!(!policy.contains("script"), "{policy}");
    }
}
