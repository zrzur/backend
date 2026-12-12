//! Gift links (P7-14). A gift link is bought like anything else, as an
//! order (`OrderProduct::GiftCode`); once paid it becomes a code. Whoever
//! has the link can see what it gives and redeem it once.

use revolt_config::config;
use revolt_database::{redeem_gift_code, Database, User};
use revolt_models::v0;
use revolt_result::{create_error, Result};
use rocket::{serde::json::Json, State};

use super::{not_bot, perks};

/// # Your gift links
///
/// The gift links you bought, newest first, with who redeemed them.
#[openapi(tag = "Billing")]
#[get("/gifts")]
pub async fn list_gifts(db: &State<Database>, user: User) -> Result<Json<Vec<v0::GiftCode>>> {
    not_bot(&user)?;
    perks(&user).await?;
    let app = config().await.hosts.app;
    Ok(Json(
        db.fetch_gift_codes_by_buyer(&user.id, 100)
            .await?
            .into_iter()
            .map(|code| code.into_model(&user.id, &app))
            .collect(),
    ))
}

/// # Look at a gift link
///
/// What a gift link gives, who bought it and whether it can still be
/// redeemed.
#[openapi(tag = "Billing")]
#[get("/gifts/<code>")]
pub async fn fetch_gift(db: &State<Database>, user: User, code: &str) -> Result<Json<v0::GiftCode>> {
    not_bot(&user)?;
    perks(&user).await?;
    if !revolt_database::looks_like_gift_code(code) {
        return Err(create_error!(NotFound));
    }
    let gift = db
        .fetch_gift_code(code)
        .await?
        .ok_or_else(|| create_error!(NotFound))?;
    Ok(Json(gift.into_model(&user.id, &config().await.hosts.app)))
}

/// # Redeem a gift link
///
/// Feather time goes on top of what you have; Wings come unplaced, ready to
/// put on a server or a team. A link works once.
#[openapi(tag = "Billing")]
#[post("/gifts/<code>/redeem")]
pub async fn redeem_gift(db: &State<Database>, user: User, code: &str) -> Result<Json<v0::GiftCode>> {
    // under the buyer's order lock, as an order: two Wings links redeemed
    // at once must not pass the Wings limit together
    let lock = crate::util::redis_lock::take_strict(format!("billing-order:{}", user.id), 10).await?;
    let redeemed = redeem_gift_code(db, &user, code).await;
    crate::util::redis_lock::release(lock).await;
    let gift = redeemed?;
    Ok(Json(gift.into_model(&user.id, &config().await.hosts.app)))
}
