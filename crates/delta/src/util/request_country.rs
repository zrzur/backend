//! Prices by country (P7-06): the country a request comes from, as
//! Cloudflare says it (`CF-IPCountry`). Believed only when the server is
//! set up to sit behind Cloudflare (`api.security.trust_cloudflare`), the
//! same rule as for the client address; otherwise there is none.

use revolt_config::config;
use revolt_database::{Database, OrderSearch};
use revolt_models::v0::OrderStatus;
use revolt_rocket_okapi::{
    r#gen::OpenApiGenerator,
    request::{OpenApiFromRequest, RequestHeaderInput},
    OpenApiError,
};
use rocket::request::{FromRequest, Outcome, Request};

pub struct RequestCountry(pub Option<String>);

#[async_trait]
impl<'r> FromRequest<'r> for RequestCountry {
    type Error = ();

    async fn from_request(req: &'r Request<'_>) -> Outcome<Self, Self::Error> {
        // as for the client address: only through our own proxy (a test
        // client has no peer)
        let trusted = config().await.api.security.trust_cloudflare
            && req
                .remote()
                .is_none_or(|peer| revolt_database::util::ip::is_our_proxy(peer.ip()));
        Outcome::Success(RequestCountry(
            req.headers()
                .get_one("CF-IPCountry")
                .filter(|_| trusted)
                .and_then(revolt_database::country_code),
        ))
    }
}

impl OpenApiFromRequest<'_> for RequestCountry {
    fn from_request_input(
        _gen: &mut OpenApiGenerator,
        _name: String,
        _required: bool,
    ) -> Result<RequestHeaderInput, OpenApiError> {
        Ok(RequestHeaderInput::None)
    }
}

/// The billing country of a person's last paid order that was not given
/// back or disputed, if a provider took one
pub async fn billing_country(db: &Database, user_id: &str) -> Option<String> {
    db.search_orders(
        &OrderSearch {
            user_id: Some(user_id.to_string()),
            ..Default::default()
        },
        50,
    )
    .await
    .ok()?
    .into_iter()
    .filter(|order| {
        order.paid_at.is_some()
            && matches!(order.status, OrderStatus::Paid | OrderStatus::PartiallyRefunded)
    })
    .max_by_key(|order| order.paid_at)
    .and_then(|order| order.billing_country)
}

/// Where a buyer is and the share of the base price they pay
pub async fn buyer_share(db: &Database, user_id: &str, request: &RequestCountry) -> (Option<String>, u32) {
    let regional = config().await.features.billing.regional;
    if !regional.enabled {
        return (None, 100);
    }
    let billing = billing_country(db, user_id).await;
    revolt_database::buyer_price(db, &regional, billing.as_deref(), request.0.as_deref()).await
}
