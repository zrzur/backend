//! Payments: the order state machine, checkout with a provider, trusted
//! verification, delivery exactly once, refunds, disputes, webhooks and
//! reconciliation.
//!
//! Rules kept everywhere here:
//! - Prices come from the server's catalog; nothing the browser sends is
//!   trusted except which product and how many.
//! - An order only becomes Paid after the provider's API confirms it
//!   (a webhook only says "look again"), with amount, currency, order,
//!   customer and live/test mode matching.
//! - Status moves are single conditional database updates
//!   (`OrderStatus::can_move_to`), so two callers can't both win.
//! - Delivery takes a lease and every grant is keyed by the order, so
//!   retries and duplicate events never deliver twice.
//! - Nothing here ever creates a payment or refund on its own; refunds
//!   only happen when staff ask (`request_refund`).

use iso8601_timestamp::{Duration, Timestamp};
use revolt_config::{config, FeaturesBilling};
use revolt_models::v0::{
    self, CatalogProduct, GiftItem, OrderKind, OrderProduct, OrderStatus, PlusSource,
    ProductBilling, SubscriptionStatus, SuperchargeSource, UserFlags,
};
use revolt_result::{create_error, ErrorType, Result};
use ulid::Ulid;

use crate::{
    billing_month, claim_promotion, epoch_ms, from_epoch_ms, provider_named, provider_settings,
    ready_providers, sync_server_supercharge, EventKind, WebhookHeaders,
    sync_user_plus, BillingAuditEntry, BillingCustomer, BillingOrder, BillingWebhookEvent,
    CheckoutLine, CheckoutMode, CheckoutPaymentStatus, CheckoutRequest, CheckoutSession,
    CheckoutStatus, Database, DiscoverWaitlistEntry, Fulfilment, OrderChanges, OrderSearch,
    PaymentProvider, PlusSubscription, ProviderRef, ProviderSubscription, ReconciliationIssue,
    Supercharge, WebhookEventStatus, PROMOTED_KIND,
};

/// Actor id of automatic steps in the audit log
pub const SYSTEM_ACTOR: &str = "system";

/// Gift lengths in months
pub const GIFT_MONTHS: [u32; 3] = [1, 3, 12];

const MONTH_MS: i64 = 30 * 86_400_000;
const DAY_MS: i64 = 86_400_000;
const YEAR_MS: i64 = 365 * DAY_MS;
/// How long one delivery attempt may take before another may start
const FULFILMENT_LEASE_MS: i64 = 5 * 60_000;
/// Deliveries tried before staff are asked to look
pub const MAX_FULFILMENT_ATTEMPTS: u32 = 8;
const WEBHOOK_LEASE_MS: i64 = 2 * 60_000;
const MAX_WEBHOOK_ATTEMPTS: u32 = 12;
/// Issue: a subscription that must not charge again could not be stopped
/// at the provider; `reconcile` tries again
const RENEWAL_NOT_STOPPED: &str = "renewal_not_stopped";

fn now_ms() -> i64 {
    epoch_ms(Timestamp::now_utc())
}

/// Record something in the billing audit log (never fails the caller)
pub async fn audit(
    db: &Database,
    actor: &str,
    action: &str,
    order_id: Option<&str>,
    user_id: Option<&str>,
    detail: Option<String>,
) {
    let entry = BillingAuditEntry {
        id: Ulid::new().to_string(),
        actor_id: actor.to_string(),
        action: action.to_string(),
        order_id: order_id.map(String::from),
        user_id: user_id.map(String::from),
        detail,
        created_at: Timestamp::now_utc(),
    };
    if let Err(error) = db.insert_billing_audit(&entry).await {
        log::error!("billing: audit {action} not saved: {error:?}");
    }
}

// --- catalog ---

/// Server-side price of an order
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Priced {
    pub product_id: String,
    pub unit_amount: u32,
    pub quantity: u32,
    pub monthly: bool,
    pub name: String,
}

impl Priced {
    pub fn amount(&self) -> Result<u32> {
        self.unit_amount
            .checked_mul(self.quantity)
            .filter(|amount| *amount > 0)
            .ok_or_else(|| create_error!(InvalidOperation))
    }
}

/// Display name of a Discover promotion tier (internal kinds stay Boost / SuperBoost / MegaBoost)
fn discover_tier_label(kind: &str) -> &str {
    match kind {
        "Boost" => "Featured",
        "SuperBoost" => "Spotlight",
        "MegaBoost" => "Headline",
        other => other,
    }
}

fn boost_product_id(kind: &str) -> String {
    format!("discover.{}", kind.to_ascii_lowercase())
}

/// Catalog id of a top-row length: `discover.top_row` for the longest
/// (what older apps buy), `discover.top_row.<days>d` for the others
fn top_row_product_id(discover: &revolt_config::DiscoverPromotionConfig, days: u32) -> String {
    if discover.top_row_option(None).is_some_and(|longest| longest.days == days) {
        "discover.top_row".to_string()
    } else {
        format!("discover.top_row.{days}d")
    }
}

/// Days a Discover order buys: the top-row length chosen, else the boost
/// length
pub fn promotion_days_of(product: &OrderProduct, billing: &FeaturesBilling) -> u32 {
    match product {
        OrderProduct::DiscoverPromoted { days, .. } | OrderProduct::BotPromoted { days, .. } => billing
            .discover
            .top_row_option(*days)
            .map(|option| option.days)
            .unwrap_or(billing.discover.promotion_days),
        _ => billing.discover.promotion_days,
    }
}

/// Everything that can be bought, with server-set prices
pub fn catalog(billing: &FeaturesBilling) -> Vec<CatalogProduct> {
    let currency = billing.currency.clone();
    let days = billing.discover.promotion_days;
    let mut products = vec![
        CatalogProduct {
            id: "plus".to_string(),
            billing: ProductBilling::Monthly,
            price: billing.plus_price,
            currency: currency.clone(),
            days: None,
            max_quantity: 1,
        },
        CatalogProduct {
            id: "plus.year".to_string(),
            billing: ProductBilling::OneTime,
            price: billing.plus_yearly_price,
            currency: currency.clone(),
            days: Some(365),
            max_quantity: 1,
        },
        CatalogProduct {
            id: "plus.gift".to_string(),
            billing: ProductBilling::OneTime,
            price: billing.plus_price,
            currency: currency.clone(),
            days: Some(30),
            max_quantity: *GIFT_MONTHS.iter().max().unwrap_or(&1),
        },
        CatalogProduct {
            id: "feather".to_string(),
            billing: ProductBilling::Monthly,
            price: billing.supercharge_price,
            currency: currency.clone(),
            days: None,
            max_quantity: billing.max_supercharges_per_user as u32,
        },
    ];
    for tier in &billing.discover.boosts {
        products.push(CatalogProduct {
            id: boost_product_id(&tier.kind),
            billing: ProductBilling::OneTime,
            price: tier.price,
            currency: currency.clone(),
            days: Some(days),
            max_quantity: 1,
        });
    }
    for option in billing.discover.top_row_options() {
        products.push(CatalogProduct {
            id: top_row_product_id(&billing.discover, option.days),
            billing: ProductBilling::OneTime,
            price: option.price,
            currency: currency.clone(),
            days: Some(option.days),
            max_quantity: 1,
        });
    }
    products.retain(|product| product.price > 0);
    products
}

/// Price of a product from the catalog. Checks only what the product
/// itself allows (quantity, gift length, tier); who may buy it is checked
/// by the caller.
pub fn price_of(product: &OrderProduct, billing: &FeaturesBilling) -> Result<Priced> {
    let boost = |kind: &str| -> Result<Priced> {
        let tier = billing
            .discover
            .boosts
            .iter()
            .find(|tier| tier.kind == kind)
            .ok_or_else(|| create_error!(InvalidOperation))?;
        Ok(Priced {
            product_id: boost_product_id(kind),
            unit_amount: tier.price,
            quantity: 1,
            monthly: false,
            name: format!(
                "Zrzur Discover {} ({} days)",
                discover_tier_label(&tier.kind),
                billing.discover.promotion_days
            ),
        })
    };
    let top_row = |days: &Option<u32>| -> Result<Priced> {
        let option = billing
            .discover
            .top_row_option(*days)
            .ok_or_else(|| create_error!(InvalidOperation))?;
        Ok(Priced {
            product_id: top_row_product_id(&billing.discover, option.days),
            unit_amount: option.price,
            quantity: 1,
            monthly: false,
            name: format!("Zrzur Discover top row ({} days, promoted)", option.days),
        })
    };

    let priced = match product {
        OrderProduct::Plus => Priced {
            product_id: "plus".to_string(),
            unit_amount: billing.plus_price,
            quantity: 1,
            monthly: true,
            name: "Zrzur Plus".to_string(),
        },
        OrderProduct::PlusYear => {
            if billing.plus_yearly_price == 0 {
                return Err(create_error!(InvalidOperation));
            }
            Priced {
                product_id: "plus.year".to_string(),
                unit_amount: billing.plus_yearly_price,
                quantity: 1,
                monthly: false,
                name: "Zrzur Plus (one year)".to_string(),
            }
        }
        OrderProduct::PlusGift { months, .. } => {
            if !GIFT_MONTHS.contains(months) {
                return Err(create_error!(InvalidOperation));
            }
            Priced {
                product_id: "plus.gift".to_string(),
                unit_amount: billing.plus_price,
                quantity: *months,
                monthly: false,
                name: format!("Zrzur Plus gift ({months} months)"),
            }
        }
        OrderProduct::Supercharge { quantity, .. } => {
            let quantity = quantity.unwrap_or(1);
            if quantity == 0 || quantity as usize > billing.max_supercharges_per_user {
                return Err(create_error!(FailedValidation {
                    error: "quantity".to_string()
                }));
            }
            Priced {
                product_id: "feather".to_string(),
                unit_amount: billing.supercharge_price,
                quantity,
                monthly: true,
                name: "Zrzur Feathers".to_string(),
            }
        }
        OrderProduct::GiftCode { item, .. } => gift_price(item, billing)?,
        OrderProduct::DiscoverBoost { kind, .. } | OrderProduct::BotBoost { kind, .. } => {
            boost(kind)?
        }
        OrderProduct::DiscoverPromoted { days, .. } | OrderProduct::BotPromoted { days, .. } => {
            top_row(days)?
        }
    };
    priced.amount()?;
    Ok(priced)
}

/// Prices by country (P7-06): the same product at a share of the base
/// price, in percent. 100 changes nothing.
pub fn at_share(mut priced: Priced, percent: u32) -> Priced {
    if percent < 100 && regional_share_applies(&priced.product_id) {
        priced.unit_amount = crate::scaled(priced.unit_amount, percent);
    }
    priced
}

/// Prices by country apply only to what the buyer uses themselves: Plus
/// and Feathers. Gifts can be passed on and Discover places are seen
/// everywhere, so they always cost the base price (else bought in the
/// cheapest country and resold).
pub fn regional_share_applies(product_id: &str) -> bool {
    matches!(product_id, "plus" | "plus.year" | "feather")
}

/// Price of a gift link: the same as buying it for yourself, months times
/// the monthly price (and times the Wings' count)
pub fn gift_price(item: &GiftItem, billing: &FeaturesBilling) -> Result<Priced> {
    match item {
        GiftItem::Plus { months } => {
            if !GIFT_MONTHS.contains(months) {
                return Err(create_error!(InvalidOperation));
            }
            Ok(Priced {
                product_id: "gift.plus".to_string(),
                unit_amount: billing.plus_price,
                quantity: *months,
                monthly: false,
                name: format!("Zrzur Feather gift link ({months} months)"),
            })
        }
        GiftItem::Wings { count, months } => {
            if !GIFT_MONTHS.contains(months) {
                return Err(create_error!(InvalidOperation));
            }
            if *count == 0 || *count as usize > billing.max_supercharges_per_user {
                return Err(create_error!(FailedValidation {
                    error: "count".to_string()
                }));
            }
            Ok(Priced {
                product_id: "gift.wings".to_string(),
                unit_amount: billing.supercharge_price,
                quantity: count * months,
                monthly: false,
                name: format!("Zrzur Wings gift link ({count} for {months} months)"),
            })
        }
    }
}

/// How long a gift of so many months lasts (milliseconds): a year is a
/// whole year, like a year of Plus; shorter ones are 30 days a month
pub fn gift_length_ms(months: u32) -> i64 {
    match months {
        12 => YEAR_MS,
        months => MONTH_MS * months as i64,
    }
}

/// How long a gift lasts once redeemed (milliseconds)
pub fn gift_period_ms(item: &GiftItem) -> i64 {
    match item {
        GiftItem::Plus { months } | GiftItem::Wings { months, .. } => gift_length_ms(*months),
    }
}

/// Months of the gift an order bought, if it bought one
fn gift_months(product: &OrderProduct) -> Option<u32> {
    match product {
        OrderProduct::PlusGift { months, .. }
        | OrderProduct::GiftCode {
            item: GiftItem::Plus { months } | GiftItem::Wings { months, .. },
            ..
        } => Some(*months),
        _ => None,
    }
}

/// How long what an order bought lasts for the person who has it. For a
/// gift that was given: as long as it was given for then, not as long as
/// one given today.
async fn given_period_ms(
    db: &Database,
    order: &BillingOrder,
    billing: &FeaturesBilling,
) -> Result<i64> {
    let Some(months) = gift_months(&order.product) else {
        return Ok(service_period_ms(&order.product, billing));
    };
    // as it is now: it may have been given since `order` was read
    let order = db.fetch_order(&order.id).await?;
    if let Some(given) = order.gift_ms {
        return Ok(given);
    }
    let given = match &order.product {
        OrderProduct::GiftCode { .. } => db
            .fetch_gift_code_by_order(&order.id)
            .await?
            .is_some_and(|code| code.redeemed_by.is_some()),
        _ => order.fulfilment == Fulfilment::Done,
    };
    Ok(if given {
        // before lengths were kept: 30 days a month, a year too
        MONTH_MS * months as i64
    } else {
        gift_length_ms(months)
    })
}

/// Who receives what an order buys
pub fn beneficiary(order: &BillingOrder) -> &str {
    match &order.product {
        OrderProduct::PlusGift { user, .. } => user,
        _ => &order.user_id,
    }
}

// --- checkout ---

/// The member's customer at the provider, made once
pub async fn ensure_customer(
    db: &Database,
    provider: &dyn PaymentProvider,
    user_id: &str,
) -> Result<String> {
    let id = format!("{}:{}:{}", provider.name(), provider.livemode(), user_id);
    if let Some(customer) = db.fetch_billing_customer(&id).await? {
        return Ok(customer.customer_id);
    }
    // the provider call is idempotent per member, so a race makes one
    let customer_id = provider.create_customer(user_id).await?;
    let customer = BillingCustomer {
        id: id.clone(),
        user_id: user_id.to_string(),
        provider: provider.name().to_string(),
        livemode: provider.livemode(),
        customer_id: customer_id.clone(),
        created_at: now_ms(),
    };
    if !db.insert_billing_customer(&customer).await? {
        if let Some(existing) = db.fetch_billing_customer(&id).await? {
            return Ok(existing.customer_id);
        }
    }
    Ok(customer_id)
}

/// Return addresses: built from `hosts.app`, carrying only the order id
pub fn return_urls(app: &str, order_id: &str) -> (String, String) {
    let base = app.trim_end_matches('/');
    (
        format!("{base}/?billing_order={order_id}&billing_return=success"),
        format!("{base}/?billing_order={order_id}&billing_return=cancel"),
    )
}

/// Open a hosted checkout for a new order (Created → Pending). A failure
/// leaves the order Created, so trying again (same idempotency key) can
/// still open it.
pub async fn open_checkout(
    db: &Database,
    provider: &dyn PaymentProvider,
    billing: &FeaturesBilling,
    order: &BillingOrder,
) -> Result<BillingOrder> {
    if order.status != OrderStatus::Created {
        return db.fetch_order(&order.id).await;
    }
    let config = config().await;
    let customer_id = ensure_customer(db, provider, &order.user_id).await?;
    let percent = order.price_percent.unwrap_or(100);
    let priced = at_share(price_of(&order.product, billing)?, percent);
    // the order was priced when made; never charge anything else
    if priced.amount()? != order.amount || priced.quantity != order.quantity {
        return Err(create_error!(InvalidOperation));
    }

    let minutes = billing.provider.checkout_minutes.clamp(30, 1440) as i64;
    let expires_at = order.created_at / 1000 + minutes * 60;
    let (success_url, cancel_url) = return_urls(&config.hosts.app, &order.id);
    // each provider has its own price (Stripe) or plan (PayPal) ids
    let settings = provider_settings(billing, provider.name());
    let price_id = match &order.product {
        OrderProduct::Plus => settings.map(|entry| entry.plus_price_id.clone()),
        OrderProduct::Supercharge { .. } => settings.map(|entry| entry.supercharge_price_id.clone()),
        _ => None,
    }
    .filter(|id| !id.is_empty())
    // a provider price is the base price: a country's share goes inline
    .filter(|_| percent >= 100);

    let session = provider
        .create_checkout(&CheckoutRequest {
            order_id: order.id.clone(),
            user_id: order.user_id.clone(),
            customer_id: customer_id.clone(),
            mode: if priced.monthly {
                CheckoutMode::Subscription
            } else {
                CheckoutMode::Payment
            },
            line: CheckoutLine {
                price_id,
                unit_amount: priced.unit_amount,
                currency: order.currency.to_lowercase(),
                name: priced.name.clone(),
                quantity: priced.quantity,
            },
            success_url,
            cancel_url,
            expires_at,
            collect_address: billing.regional.enabled && billing.regional.collect_billing_address,
        })
        .await?;

    if session.livemode != provider.livemode() || session.url.is_none() {
        log::error!("billing: checkout for {} came back unusable", order.id);
        return Err(create_error!(ProxyError));
    }

    db.move_order(
        &order.id,
        OrderStatus::Pending,
        &OrderChanges {
            provider_checkout_id: Some(session.id.clone()),
            checkout_url: session.url.clone(),
            checkout_expires_at: Some(session.expires_at * 1000),
            provider_customer_id: Some(customer_id),
            ..Default::default()
        },
    )
    .await?;
    audit(
        db,
        &order.user_id,
        "checkout.opened",
        Some(&order.id),
        Some(&order.user_id),
        Some(format!("{} {}", priced.product_id, session.id)),
    )
    .await;
    db.fetch_order(&order.id).await
}

/// Why a checkout session can't be accepted for an order (None: it can)
pub fn session_mismatch(
    order: &BillingOrder,
    session: &CheckoutSession,
    livemode: bool,
) -> Option<&'static str> {
    if order.provider_checkout_id.as_deref() != Some(session.id.as_str()) {
        return Some("session");
    }
    if session.client_reference_id.as_deref() != Some(order.id.as_str())
        || session.order_id.as_deref() != Some(order.id.as_str())
    {
        return Some("order");
    }
    if session.livemode != livemode || order.test == livemode {
        return Some("livemode");
    }
    if order.provider_customer_id.is_some() && session.customer != order.provider_customer_id {
        return Some("customer");
    }
    if session.status != CheckoutStatus::Complete
        || session.payment_status != CheckoutPaymentStatus::Paid
    {
        return Some("unpaid");
    }
    if session.currency.as_deref() != Some(order.currency.to_lowercase().as_str()) {
        return Some("currency");
    }
    let subtotal = session.amount_subtotal.or(session.amount_total);
    if subtotal != Some(order.amount as i64) {
        return Some("amount");
    }
    // taxes may add to the total; nothing may take from it (no discounts
    // are offered)
    if session.amount_total.is_some_and(|total| total < order.amount as i64) {
        return Some("discount");
    }
    let monthly = matches!(
        order.product,
        OrderProduct::Plus | OrderProduct::Supercharge { .. }
    );
    if monthly != session.subscription.is_some() {
        return Some("mode");
    }
    None
}

/// What checking an order with the provider found
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckoutOutcome {
    Paid,
    StillOpen,
    Closed,
    Rejected(&'static str),
}

/// Ask the provider about an order's checkout and act on the answer. This
/// is the only way a provider order becomes Paid.
pub async fn verify_checkout(
    db: &Database,
    provider: &dyn PaymentProvider,
    order_id: &str,
) -> Result<CheckoutOutcome> {
    let order = db.fetch_order(order_id).await?;
    let Some(session_id) = order.provider_checkout_id.clone() else {
        return Ok(CheckoutOutcome::StillOpen);
    };
    if order.provider != provider.name() {
        return Err(create_error!(InvalidOperation));
    }
    // a checkout is completed (PayPal: captured) only for an order still
    // open here: a cancelled or expired order is never charged
    let session = if order.status.is_open() {
        provider.complete_checkout(&session_id).await?
    } else {
        provider.fetch_checkout(&session_id).await?
    };

    if session.status == CheckoutStatus::Expired {
        if db
            .move_order(
                &order.id,
                OrderStatus::Cancelled,
                &OrderChanges {
                    failure: Some("expired".to_string()),
                    ..Default::default()
                },
            )
            .await?
        {
            audit(db, SYSTEM_ACTOR, "order.expired", Some(&order.id), Some(&order.user_id), None)
                .await;
        }
        return Ok(CheckoutOutcome::Closed);
    }
    if session.status == CheckoutStatus::Open {
        return Ok(CheckoutOutcome::StillOpen);
    }

    if let Some(reason) = session_mismatch(&order, &session, provider.livemode()) {
        if reason == "unpaid" {
            // completed but the money is still on its way (bank transfers)
            db.move_order(&order.id, OrderStatus::Processing, &OrderChanges::default())
                .await?;
            return Ok(CheckoutOutcome::StillOpen);
        }
        log::error!("billing: checkout {} refused for {}: {reason}", session.id, order.id);
        audit(
            db,
            SYSTEM_ACTOR,
            "checkout.rejected",
            Some(&order.id),
            Some(&order.user_id),
            Some(reason.to_string()),
        )
        .await;
        save_issue(
            db,
            "checkout_mismatch",
            Some(&order),
            format!("checkout {} does not match the order: {reason}", session.id),
            false,
        )
        .await;
        return Ok(CheckoutOutcome::Rejected(reason));
    }

    if order.status != OrderStatus::Paid {
        let moved = db
            .move_order(
                &order.id,
                OrderStatus::Paid,
                &OrderChanges {
                    paid_at: Some(now_ms()),
                    provider_payment_id: session.payment_intent.clone(),
                    provider_subscription_id: session.subscription.clone(),
                    provider_invoice_id: session.invoice.clone(),
                    billing_country: session.country.clone(),
                    ..Default::default()
                },
            )
            .await?;
        if moved {
            regional_check(db, &order, session.country.as_deref()).await;
            audit(
                db,
                SYSTEM_ACTOR,
                "order.paid",
                Some(&order.id),
                Some(&order.user_id),
                Some(format!("{} {}", order.amount, order.currency)),
            )
            .await;
        }
    }
    attach_documents(db, provider, &order.id).await;
    if let Err(error) = fulfil_order(db, &order.id).await {
        // paid stays paid; the worker tries again
        log::warn!("billing: delivering {} failed: {error:?}", order.id);
    }
    Ok(CheckoutOutcome::Paid)
}

/// Prices by country (P7-06): a price given for one country but paid with
/// a billing address in a dearer one is kept (the money is in), and staff
/// see it as an issue to look at
async fn regional_check(db: &Database, order: &BillingOrder, billing_country: Option<&str>) {
    let percent = order.price_percent.unwrap_or(100);
    let Some(country) = billing_country.and_then(crate::country_code) else {
        return;
    };
    if percent >= 100 {
        return;
    }
    let regional = config().await.features.billing.regional;
    let due = regional.percent(crate::tier_of(db, &country).await);
    if due > percent {
        save_issue(
            db,
            "regional_price_country",
            Some(order),
            format!(
                "priced at {percent}% for {} but paid with a billing address in {country} ({due}%)",
                order.country.as_deref().unwrap_or("?")
            ),
            false,
        )
        .await;
    }
}

/// Store receipt and invoice links of a paid order (best effort)
async fn attach_documents(db: &Database, provider: &dyn PaymentProvider, order_id: &str) {
    let Ok(order) = db.fetch_order(order_id).await else {
        return;
    };
    let mut changes = OrderChanges::default();
    if let Some(invoice_id) = &order.provider_invoice_id {
        if let Ok(invoice) = provider.fetch_invoice(invoice_id).await {
            changes.invoice_url = invoice.hosted_invoice_url;
            if order.provider_payment_id.is_none() {
                changes.provider_payment_id = invoice.payment_intent;
            }
        }
    }
    let payment_id = changes
        .provider_payment_id
        .clone()
        .or(order.provider_payment_id.clone());
    if let Some(payment_id) = payment_id {
        if let Ok(payment) = provider.fetch_payment(&payment_id).await {
            changes.receipt_url = payment.receipt_url;
        }
    }
    let _ = db.update_order(order_id, &changes).await;
}

// --- delivery ---

/// Deliver a paid order, once. Safe to call any number of times and from
/// several places at once.
pub async fn fulfil_order(db: &Database, order_id: &str) -> Result<()> {
    let now = now_ms();
    if !db
        .claim_fulfilment(order_id, now, now + FULFILMENT_LEASE_MS)
        .await?
    {
        return Ok(());
    }
    let order = db.fetch_order(order_id).await?;
    if order.revoked {
        // the money was returned before the delivery took its turn (the
        // order reads Paid until the refund is booked): nothing to give
        db.finish_fulfilment(order_id, true, None).await?;
        return Ok(());
    }
    if order.kind == OrderKind::Renewal {
        // a renewal extends what the purchase gave (`sync_subscription`);
        // delivering it would give a second set
        db.finish_fulfilment(order_id, true, None).await?;
        return Ok(());
    }
    let result = grant(db, &order).await;
    // and a refund that came while this ran: what was just given is taken
    // back at once (revoke looks again after it flags the order, so one of
    // the two always sees what the other did)
    if result.is_ok() {
        if let Ok(fresh) = db.fetch_order(order_id).await {
            if fresh.revoked {
                take_back(db, &fresh, false).await?;
                db.finish_fulfilment(order_id, true, None).await?;
                return Ok(());
            }
        }
    }
    match &result {
        Ok(()) => {
            db.finish_fulfilment(order_id, true, None).await?;
            audit(
                db,
                SYSTEM_ACTOR,
                "order.delivered",
                Some(order_id),
                Some(beneficiary(&order)),
                None,
            )
            .await;
            // delivered once (the claim above): the receipt or gift email
            crate::util::mail::billing::order_delivered(db, &order).await;
        }
        Err(error) => {
            let reason = format!("{:?}", error.error_type);
            db.finish_fulfilment(order_id, false, Some(reason.clone()))
                .await?;
            audit(
                db,
                SYSTEM_ACTOR,
                "order.delivery_failed",
                Some(order_id),
                Some(beneficiary(&order)),
                Some(reason.clone()),
            )
            .await;
            if order.provider == "test" {
                // simulated payments: nothing was charged, so nothing waits
                db.move_order(
                    order_id,
                    OrderStatus::Refunded,
                    &OrderChanges {
                        failure: Some(reason),
                        amount_refunded: Some(order.amount),
                        ..Default::default()
                    },
                )
                .await?;
            } else if order.fulfilment_attempts + 1 >= MAX_FULFILMENT_ATTEMPTS {
                save_issue(
                    db,
                    "paid_not_delivered",
                    Some(&order),
                    format!("delivery keeps failing: {reason}; refund or deliver by hand"),
                    false,
                )
                .await;
            }
        }
    }
    result
}

/// Period end of a provider subscription (falls back to a month from now
/// when the provider can't be asked)
async fn provider_period_end(order: &BillingOrder) -> (i64, Option<ProviderSubscription>) {
    let fallback = now_ms() + MONTH_MS;
    let Some(sub_id) = &order.provider_subscription_id else {
        return (fallback, None);
    };
    let billing = config().await.features.billing;
    let Some(provider) = provider_named(&billing, &order.provider) else {
        return (fallback, None);
    };
    match provider.fetch_subscription(sub_id).await {
        Ok(sub) if sub.current_period_end > 0 => (sub.current_period_end * 1000, Some(sub)),
        _ => (fallback, None),
    }
}

/// Give what an order paid for. Every step is keyed by the order, so
/// running it again changes nothing.
async fn grant(db: &Database, order: &BillingOrder) -> Result<()> {
    let billing = config().await.features.billing;
    let now = Timestamp::now_utc();
    match &order.product {
        OrderProduct::Plus => {
            let (period_end, provider_sub) = if order.provider == "test" {
                (epoch_ms(now + billing_month()), None)
            } else {
                provider_period_end(order).await
            };
            let status = provider_sub
                .as_ref()
                .map(|sub| subscription_status(&sub.status))
                .unwrap_or_default();
            if status == SubscriptionStatus::Canceled {
                // cancelled before delivery (e.g. refunded meanwhile)
                return Ok(());
            }

            let mut extra_ms = 0;
            let mut applied = vec![order.id.clone()];
            if let Some(existing) = db.fetch_plus_subscription(&order.user_id).await? {
                if existing.order_id.as_deref() == Some(order.id.as_str()) {
                    return sync_user_plus(db, &order.user_id).await;
                }
                if existing.provider_subscription_id.is_some() {
                    // a second paid subscription: staff refund one
                    return Err(create_error!(InvalidOperation));
                }
                // a gift or grant running: its remaining time goes on top
                extra_ms = (epoch_ms(existing.current_period_end) - epoch_ms(now)).max(0);
                applied.extend(existing.applied_orders.clone());
                db.end_plus_subscription(&existing).await?;
            }
            let subscription = PlusSubscription {
                id: order.user_id.clone(),
                user_id: order.user_id.clone(),
                started_at: now,
                current_period_end: from_epoch_ms(period_end + extra_ms),
                cancel_at_period_end: provider_sub
                    .as_ref()
                    .is_some_and(|sub| sub.cancel_at_period_end),
                source: PlusSource::Purchase,
                test: order.test,
                ended: false,
                status,
                provider_subscription_id: order.provider_subscription_id.clone(),
                order_id: Some(order.id.clone()),
                applied_orders: applied,
                extra_ms,
            };
            if let Err(error) = db.insert_plus_subscription(&subscription).await {
                // a parallel delivery of this order got there first
                let existing = db.fetch_plus_subscription(&order.user_id).await?;
                if existing.and_then(|sub| sub.order_id).as_deref() != Some(order.id.as_str()) {
                    return Err(error);
                }
            }
            sync_user_plus(db, &order.user_id).await
        }
        OrderProduct::PlusYear => {
            add_plus_for_order(
                db,
                &order.user_id,
                &order.id,
                YEAR_MS,
                PlusSource::Prepaid,
                order.test,
            )
            .await?;
            sync_user_plus(db, &order.user_id).await
        }
        OrderProduct::PlusGift { user: to, months, note } => {
            let add_ms = gift_length_ms(*months);
            let note = note
                .as_ref()
                .map(|note| note.trim().to_string())
                .filter(|note| !note.is_empty());
            add_plus_for_order(
                db,
                to,
                &order.id,
                add_ms,
                PlusSource::Gift {
                    from: order.user_id.clone(),
                    note,
                },
                order.test,
            )
            .await?;
            sync_user_plus(db, to).await
        }
        OrderProduct::GiftCode { item, note } => {
            // the code is made once per order; what it gives is given when
            // someone redeems it
            if db.fetch_gift_code_by_order(&order.id).await?.is_some() {
                return Ok(());
            }
            let note = note
                .as_ref()
                .map(|note| note.trim().to_string())
                .filter(|note| !note.is_empty());
            db.insert_gift_code(&crate::GiftCode {
                id: crate::new_gift_code(),
                order_id: order.id.clone(),
                from: order.user_id.clone(),
                item: item.clone(),
                note,
                created_at: now_ms(),
                redeemed_by: None,
                redeemed_at: None,
                revoked: false,
                test: order.test,
            })
            .await
            .map(|_| ())
        }
        OrderProduct::Supercharge {
            server,
            team,
            quantity,
        } => {
            let quantity = quantity.unwrap_or(1).max(1);
            let period_end = if order.provider == "test" {
                epoch_ms(now + billing_month())
            } else {
                provider_period_end(order).await.0
            };
            // still a member? otherwise they wait unplaced in their list
            let placed = match team {
                Some(team) => db.fetch_team_membership(team, &order.user_id).await.is_ok(),
                None => db.fetch_member(server, &order.user_id).await.is_ok(),
            };
            for n in 0..quantity {
                db.ensure_supercharge(&Supercharge {
                    id: format!("{}:{n}", order.id),
                    user_id: order.user_id.clone(),
                    server_id: (placed && team.is_none()).then(|| server.clone()),
                    team_id: placed.then(|| team.clone()).flatten(),
                    source: SuperchargeSource::Purchase,
                    created_at: now,
                    current_period_end: Some(from_epoch_ms(period_end)),
                    cancel_at_period_end: false,
                    test: order.test,
                    order_id: Some(order.id.clone()),
                    provider_subscription_id: order.provider_subscription_id.clone(),
                })
                .await?;
            }
            if placed {
                match team {
                    Some(team) => crate::sync_team_wings(db, team).await?,
                    None => sync_server_supercharge(db, server).await?,
                }
            }
            Ok(())
        }
        OrderProduct::DiscoverBoost { server, kind } => {
            place_or_queue(db, order, "server", server, kind, &billing).await
        }
        OrderProduct::DiscoverPromoted { server, .. } => {
            place_or_queue(db, order, "server", server, PROMOTED_KIND, &billing).await
        }
        OrderProduct::BotBoost { bot, kind } => {
            place_or_queue(db, order, "bot", bot, kind, &billing).await
        }
        OrderProduct::BotPromoted { bot, .. } => {
            place_or_queue(db, order, "bot", bot, PROMOTED_KIND, &billing).await
        }
    }
}

/// Add an order's Plus time for someone: onto their running Plus, or as a
/// new fixed-time Plus
async fn add_plus_for_order(
    db: &Database,
    user_id: &str,
    order_id: &str,
    add_ms: i64,
    source: PlusSource,
    test: bool,
) -> Result<()> {
    if db.fetch_user(user_id).await.is_err() {
        return Err(create_error!(UnknownUser));
    }
    for _ in 0..2 {
        let sub = db.fetch_plus_subscription(user_id).await?;
        if sub
            .as_ref()
            .is_some_and(|sub| sub.applied_orders.iter().any(|id| id == order_id))
        {
            return Ok(());
        }
        if matches!(source, PlusSource::Gift { .. }) {
            // kept before it is given: taking it back takes exactly this
            db.update_order(
                order_id,
                &OrderChanges {
                    gift_ms: Some(add_ms),
                    ..Default::default()
                },
            )
            .await?;
        }
        if let Some(sub) = sub {
            db.add_plus_time(&sub.id, order_id, add_ms).await?;
            return Ok(());
        }
        let now = Timestamp::now_utc();
        let inserted = db
            .insert_plus_subscription(&PlusSubscription {
                id: user_id.to_string(),
                user_id: user_id.to_string(),
                started_at: now,
                current_period_end: now + Duration::milliseconds(add_ms),
                cancel_at_period_end: false,
                source: source.clone(),
                test,
                ended: false,
                status: SubscriptionStatus::Active,
                provider_subscription_id: None,
                order_id: Some(order_id.to_string()),
                applied_orders: vec![order_id.to_string()],
                extra_ms: 0,
            })
            .await;
        if inserted.is_ok() {
            return Ok(());
        }
        // someone started one meanwhile: add onto that instead
    }
    Err(create_error!(InvalidOperation))
}

/// Take a place of a tier, or wait in line for one (paid already). The
/// line entry's id is the order id, so it can't be added twice.
async fn place_or_queue(
    db: &Database,
    order: &BillingOrder,
    target_kind: &str,
    target_id: &str,
    kind: &str,
    billing: &FeaturesBilling,
) -> Result<()> {
    if db.fetch_promotion_by_order(&order.id).await?.is_some()
        || db
            .fetch_waitlist()
            .await?
            .iter()
            .any(|entry| entry.id == order.id)
    {
        return Ok(());
    }
    // the listing left Discover (or the buyer may no longer pay for it)
    // since the order was made: nothing was used, all of it goes back. A
    // refund that fails fails the delivery, which is tried again.
    if !crate::promotion_still_allowed(db, target_kind, target_id, &order.user_id).await? {
        let current = db.fetch_order(&order.id).await?;
        if current.revoked || current.status == OrderStatus::Refunded {
            // refunded by an earlier attempt
            return Ok(());
        }
        request_refund(
            db,
            &order.id,
            None,
            Some(true),
            SYSTEM_ACTOR,
            "the listing is no longer on Discover",
        )
        .await?;
        return Ok(());
    }
    // places of listings that left Discover free up first (best effort)
    if let Err(error) = crate::end_unlisted_promotions(db).await {
        log::warn!("discover: ending places of unlisted listings failed: {error:?}");
    }
    let days = promotion_days_of(&order.product, billing);
    // first come first served: while anyone waits for this tier a new order
    // joins the back of the line instead of taking a place that just freed
    // up. Adding time to the place this listing already holds skips nothing.
    let holds_place = db
        .fetch_active_promotions(now_ms())
        .await?
        .iter()
        .any(|item| {
            item.server_id == target_id
                && item.kind == kind
                && item.target_kind == target_kind
                && item.test == order.test
        });
    let line_waiting = db
        .fetch_waitlist()
        .await?
        .iter()
        .any(|entry| entry.target_kind == target_kind && entry.kind == kind);
    if (holds_place || !line_waiting)
        && claim_promotion(
            db,
            target_kind,
            target_id,
            kind,
            &order.user_id,
            days,
            order.test,
            &order.id,
        )
        .await?
    {
        return Ok(());
    }
    db.insert_waitlist_entry(&DiscoverWaitlistEntry {
        id: order.id.clone(),
        target_kind: target_kind.to_string(),
        target_id: target_id.to_string(),
        kind: kind.to_string(),
        buyer_id: order.user_id.clone(),
        order_id: order.id.clone(),
        days,
        created_at: now_ms(),
        test: order.test,
    })
    .await
    .or_else(|error| {
        // inserted by a parallel delivery of the same order
        if matches!(error.error_type, revolt_result::ErrorType::DatabaseError { .. }) {
            Ok(())
        } else {
            Err(error)
        }
    })
}

/// Take back what an order gave (refund or lost dispute). Safe to repeat.
pub async fn revoke(db: &Database, order: &BillingOrder, actor: &str, reason: &str) -> Result<()> {
    take_back(db, order, true).await?;
    db.update_order(
        &order.id,
        &OrderChanges {
            revoked: Some(true),
            ..Default::default()
        },
    )
    .await?;
    audit(
        db,
        actor,
        "order.revoked",
        Some(&order.id),
        Some(beneficiary(order)),
        Some(reason.to_string()),
    )
    .await;
    // a delivery of this order that was running while the above read what
    // there was to take back may have added to it since: look again now that
    // the order is flagged (a delivery that ends after this sees the flag
    // and takes back what it gave itself)
    take_back(db, order, false).await
}

/// End what an order gave. `cancel_at_provider` also stops the provider's
/// subscription (once is enough).
async fn take_back(db: &Database, order: &BillingOrder, cancel_at_provider: bool) -> Result<()> {
    let billing = config().await.features.billing;
    let now = Timestamp::now_utc();

    match &order.product {
        OrderProduct::Plus => {
            let sub = match &order.provider_subscription_id {
                Some(id) => db.fetch_plus_by_provider_subscription(id).await?,
                None => db
                    .fetch_plus_subscription(&order.user_id)
                    .await?
                    .filter(|sub| sub.order_id.as_deref() == Some(order.id.as_str())),
            };
            if cancel_at_provider {
                // no more charges for a subscription that was refunded
                stop_renewal(db, order).await;
            }
            if let Some(sub) = sub {
                end_plus_keeping_gifts(db, &sub, true).await?;
            }
            sync_user_plus(db, &order.user_id).await?;
        }
        OrderProduct::PlusGift { .. } | OrderProduct::PlusYear => {
            let (to, remove_ms) = match &order.product {
                OrderProduct::PlusGift { user, .. } => {
                    (user.as_str(), given_period_ms(db, order, &billing).await?)
                }
                _ => (order.user_id.as_str(), YEAR_MS),
            };
            if let Some(sub) = db.fetch_plus_subscription(to).await? {
                if sub.order_id.as_deref() == Some(order.id.as_str())
                    && sub.applied_orders.len() <= 1
                    && sub.provider_subscription_id.is_none()
                {
                    // the gift was all of it
                    db.end_plus_subscription(&sub).await?;
                } else if db.remove_plus_time(&sub.id, &order.id, remove_ms).await? {
                    if let Some(after) = db.fetch_plus_subscription(to).await? {
                        if after.current_period_end <= now && after.provider_subscription_id.is_none()
                        {
                            db.end_plus_subscription(&after).await?;
                        }
                    }
                }
            }
            sync_user_plus(db, to).await?;
        }
        OrderProduct::Supercharge { .. } => {
            let mut items = db.fetch_supercharges_by_order(&order.id).await?;
            if let Some(id) = &order.provider_subscription_id {
                items.extend(db.fetch_supercharges_by_provider_subscription(id).await?);
                if cancel_at_provider {
                    stop_renewal(db, order).await;
                }
            }
            items.sort_by(|a, b| a.id.cmp(&b.id));
            items.dedup_by(|a, b| a.id == b.id);
            for item in items {
                db.delete_supercharge(&item.id).await?;
                crate::sync_supercharge_place(db, &item).await?;
            }
        }
        OrderProduct::GiftCode { item, .. } => {
            // nobody can redeem it any more; what was redeemed is taken back
            let Some(code) = db.revoke_gift_code_of_order(&order.id).await? else {
                return Ok(());
            };
            if let Some(to) = &code.redeemed_by {
                take_back_gift(db, order, item, to).await?;
            }
        }
        OrderProduct::DiscoverBoost { .. }
        | OrderProduct::DiscoverPromoted { .. }
        | OrderProduct::BotBoost { .. }
        | OrderProduct::BotPromoted { .. } => {
            db.delete_waitlist_entry(&order.id).await?;
            if let Some(promotion) = db.fetch_promotion_by_order(&order.id).await? {
                let remove_ms = promotion_days_of(&order.product, &billing) as i64 * DAY_MS;
                db.remove_promotion_time(&promotion.id, &order.id, remove_ms)
                    .await?;
            }
        }
    }

    Ok(())
}

/// Stop the subscription an order started, so nothing is charged for it
/// again. Returns whether it is stopped; if not (provider out of reach, or
/// its keys are not on this process) staff see an issue and `reconcile`
/// tries again until it is.
pub async fn stop_renewal(db: &Database, order: &BillingOrder) -> bool {
    let Some(id) = &order.provider_subscription_id else {
        return true;
    };
    let billing = config().await.features.billing;
    let stopped = match provider_named(&billing, &order.provider) {
        Some(provider) if order.test != provider.livemode() => {
            match provider.cancel_subscription_now(id).await {
                Ok(_) => true,
                // no such subscription (any more): nothing charges
                Err(error) if matches!(error.error_type, ErrorType::NotFound) => true,
                Err(error) => {
                    log::warn!("billing: stopping {id} failed: {error:?}");
                    // ended already?
                    provider
                        .fetch_subscription(id)
                        .await
                        .is_ok_and(|sub| subscription_status(&sub.status) == SubscriptionStatus::Canceled)
                }
            }
        }
        // a sandbox subscription without its sandbox charges nobody
        _ => order.test,
    };
    if !stopped {
        save_issue(
            db,
            RENEWAL_NOT_STOPPED,
            Some(order),
            format!(
                "{} subscription {id} could not be stopped and may charge again; tried again by itself, else cancel it at the provider",
                order.provider
            ),
            false,
        )
        .await;
    }
    stopped
}

/// End a Plus period but keep the time others paid for on top of it (gifts,
/// a prepaid year): it goes on as a fixed-time Plus of its own. Time staff
/// gave on top is kept only with `keep_grants`. Returns whether any was
/// kept.
async fn end_plus_keeping_gifts(
    db: &Database,
    sub: &PlusSubscription,
    keep_grants: bool,
) -> Result<bool> {
    let billing = config().await.features.billing;
    let now = Timestamp::now_utc();
    let mut applied = vec![];
    let mut bought_ms = 0;
    let mut kept: Option<(PlusSource, bool)> = None;
    for id in &sub.applied_orders {
        if sub.order_id.as_ref() == Some(id) {
            // the period that ends
            continue;
        }
        if id.starts_with(GRANT_PREFIX) {
            if keep_grants {
                applied.push(id.clone());
                kept.get_or_insert((PlusSource::Grant, sub.test));
            }
            continue;
        }
        let Ok(order) = db.fetch_order(id).await else {
            continue;
        };
        let source = match &order.product {
            OrderProduct::PlusGift { note, .. }
            | OrderProduct::GiftCode { item: GiftItem::Plus { .. }, note } => PlusSource::Gift {
                from: order.user_id.clone(),
                note: note.clone(),
            },
            OrderProduct::PlusYear => PlusSource::Prepaid,
            _ => continue,
        };
        applied.push(id.clone());
        bought_ms += given_period_ms(db, &order, &billing).await?;
        kept = Some((source, order.test));
    }
    // what is left after the ended period; never more than was added to it
    let left = epoch_ms(sub.current_period_end) - epoch_ms(now);
    let keep_ms = left.min(if keep_grants { sub.extra_ms } else { bought_ms });

    db.end_plus_subscription(sub).await?;
    let Some((source, test)) = kept.filter(|_| keep_ms > 0) else {
        return Ok(false);
    };
    db.insert_plus_subscription(&PlusSubscription {
        id: sub.user_id.clone(),
        user_id: sub.user_id.clone(),
        started_at: now,
        current_period_end: now + Duration::milliseconds(keep_ms),
        cancel_at_period_end: false,
        source,
        test,
        ended: false,
        status: SubscriptionStatus::Active,
        provider_subscription_id: None,
        order_id: applied.first().cloned(),
        applied_orders: applied,
        extra_ms: 0,
    })
    .await?;
    Ok(true)
}

/// Take back what a redeemed gift link gave `to` (the order was refunded):
/// its Plus time, or its Wings
async fn take_back_gift(db: &Database, order: &BillingOrder, item: &GiftItem, to: &str) -> Result<()> {
    let now = Timestamp::now_utc();
    match item {
        GiftItem::Plus { .. } => {
            let billing = config().await.features.billing;
            let remove_ms = given_period_ms(db, order, &billing).await?;
            if let Some(sub) = db.fetch_plus_subscription(to).await? {
                if sub.order_id.as_deref() == Some(order.id.as_str())
                    && sub.applied_orders.len() <= 1
                    && sub.provider_subscription_id.is_none()
                {
                    db.end_plus_subscription(&sub).await?;
                } else if db
                    .remove_plus_time(&sub.id, &order.id, remove_ms)
                    .await?
                {
                    if let Some(after) = db.fetch_plus_subscription(to).await? {
                        if after.current_period_end <= now && after.provider_subscription_id.is_none()
                        {
                            db.end_plus_subscription(&after).await?;
                        }
                    }
                }
            }
            sync_user_plus(db, to).await
        }
        GiftItem::Wings { .. } => {
            for item in db.fetch_supercharges_by_order(&order.id).await? {
                db.delete_supercharge(&item.id).await?;
                crate::sync_supercharge_place(db, &item).await?;
            }
            Ok(())
        }
    }
}

/// Redeem a gift link for `user`: Feather time on top of what they have,
/// or Wings that come unplaced. The code is taken in one step first, so two
/// people (or two tabs) can't both redeem it; if what it gives can't be
/// given, the code is given back.
pub async fn redeem_gift_code(db: &Database, user: &crate::User, code: &str) -> Result<crate::GiftCode> {
    let billing = config().await.features.billing;
    if !billing.perks_on() {
        return Err(create_error!(FeatureDisabled {
            feature: "billing".to_string()
        }));
    }
    if user.bot.is_some() {
        return Err(create_error!(IsBot));
    }
    if !crate::looks_like_gift_code(code) {
        return Err(create_error!(NotFound));
    }
    let gift = db
        .fetch_gift_code(code)
        .await?
        .ok_or_else(|| create_error!(NotFound))?;
    if gift.revoked || gift.redeemed_by.is_some() {
        return Err(create_error!(GiftCodeUsed));
    }
    // sandbox gifts only work where sandbox purchases count
    if !billing.counts(gift.test) {
        return Err(create_error!(InvalidOperation));
    }
    if let GiftItem::Wings { count, .. } = &gift.item {
        let held = db.fetch_supercharges_by_user(&user.id).await?.len();
        if held + *count as usize > billing.max_supercharges_per_user {
            return Err(create_error!(TooManySupercharges {
                max: billing.max_supercharges_per_user
            }));
        }
    }
    let now = now_ms();
    if !db.claim_gift_code(code, &user.id, now).await? {
        return Err(create_error!(GiftCodeUsed));
    }
    let given = give_gift(db, &gift, &user.id).await;
    if let Err(error) = given {
        db.release_gift_code(code, &user.id).await?;
        return Err(error);
    }
    // refunded while it was being given: the refund may have looked before
    // there was anything to take back
    if db.fetch_gift_code(code).await?.is_some_and(|code| code.revoked) {
        let order = db.fetch_order(&gift.order_id).await?;
        take_back_gift(db, &order, &gift.item, &user.id).await?;
        return Err(create_error!(GiftCodeUsed));
    }
    audit(
        db,
        &user.id,
        "gift.redeemed",
        Some(&gift.order_id),
        Some(&user.id),
        Some(format!("from {}", gift.from)),
    )
    .await;
    Ok(crate::GiftCode {
        redeemed_by: Some(user.id.clone()),
        redeemed_at: Some(now),
        ..gift
    })
}

/// Give what a gift link holds; keyed by its order, so giving it twice
/// changes nothing
async fn give_gift(db: &Database, gift: &crate::GiftCode, to: &str) -> Result<()> {
    match &gift.item {
        GiftItem::Plus { .. } => {
            add_plus_for_order(
                db,
                to,
                &gift.order_id,
                gift_period_ms(&gift.item),
                PlusSource::Gift {
                    from: gift.from.clone(),
                    note: gift.note.clone(),
                },
                gift.test,
            )
            .await?;
            sync_user_plus(db, to).await
        }
        GiftItem::Wings { count, .. } => {
            let now = Timestamp::now_utc();
            let length = gift_period_ms(&gift.item);
            db.update_order(
                &gift.order_id,
                &OrderChanges {
                    gift_ms: Some(length),
                    ..Default::default()
                },
            )
            .await?;
            let ends = now + Duration::milliseconds(length);
            for n in 0..*count {
                db.ensure_supercharge(&Supercharge {
                    id: format!("{}:{n}", gift.order_id),
                    user_id: to.to_string(),
                    server_id: None,
                    team_id: None,
                    source: SuperchargeSource::Gift,
                    created_at: now,
                    current_period_end: Some(ends),
                    cancel_at_period_end: false,
                    test: gift.test,
                    order_id: Some(gift.order_id.clone()),
                    provider_subscription_id: None,
                })
                .await?;
            }
            Ok(())
        }
    }
}

// --- subscriptions ---

/// Our status for a provider subscription status
pub fn subscription_status(status: &str) -> SubscriptionStatus {
    match status {
        "active" | "trialing" => SubscriptionStatus::Active,
        "past_due" | "unpaid" | "paused" => SubscriptionStatus::PastDue,
        "incomplete" => SubscriptionStatus::Incomplete,
        _ => SubscriptionStatus::Canceled,
    }
}

/// Perks end at the provider's period end; while a renewal is retried
/// they last at most the grace period past the period that was paid for.
/// The paid period ends where the provider's current (unpaid) period
/// starts, so syncing again never stretches the grace.
pub fn effective_period_end(
    status: SubscriptionStatus,
    provider_end_ms: i64,
    period_start_ms: i64,
    grace_days: u32,
) -> i64 {
    match status {
        SubscriptionStatus::Active | SubscriptionStatus::Canceled => provider_end_ms,
        SubscriptionStatus::PastDue | SubscriptionStatus::Incomplete => {
            provider_end_ms.min(period_start_ms + grace_days as i64 * DAY_MS)
        }
    }
}

/// Take on the provider's current view of a subscription (Plus or
/// feathers). Fetching instead of trusting the event makes old or
/// repeated events harmless.
pub async fn sync_subscription(
    db: &Database,
    provider: &dyn PaymentProvider,
    subscription_id: &str,
) -> Result<Option<String>> {
    let sub = provider.fetch_subscription(subscription_id).await?;
    if sub.livemode != provider.livemode() {
        return Ok(None);
    }
    let billing = config().await.features.billing;
    let status = subscription_status(&sub.status);
    let provider_end = sub.current_period_end * 1000;
    // unknown start: no grace beyond now (fail closed)
    let provider_start = if sub.current_period_start > 0 {
        sub.current_period_start * 1000
    } else {
        now_ms()
    };
    let order = db
        .fetch_order_by_provider(ProviderRef::Subscription, &sub.id)
        .await?;

    let plus = db.fetch_plus_by_provider_subscription(&sub.id).await?;
    let has_plus = plus.is_some();
    if let Some(plus) = plus {
        if status == SubscriptionStatus::Canceled {
            if !end_plus_keeping_gifts(db, &plus, true).await? {
                crate::util::mail::billing::feather_ended(db, &plus.user_id).await;
            }
            audit(
                db,
                SYSTEM_ACTOR,
                "plus.ended",
                plus.order_id.as_deref(),
                Some(&plus.user_id),
                Some(sub.status.clone()),
            )
            .await;
        } else {
            let end = effective_period_end(
                status,
                provider_end,
                provider_start,
                billing.provider.past_due_grace_days,
            );
            db.set_plus_provider_state(&plus.id, status, end, sub.cancel_at_period_end)
                .await?;
        }
        sync_user_plus(db, &plus.user_id).await?;
    }

    let feathers = db
        .fetch_supercharges_by_provider_subscription(&sub.id)
        .await?;
    if feathers.is_empty() && !has_plus {
        if let (SubscriptionStatus::Active, true, Some(order)) =
            (status, provider_end > now_ms(), &order)
        {
            give_back_lapsed(db, order).await?;
        }
    } else if !feathers.is_empty() {
        if status == SubscriptionStatus::Canceled {
            for item in feathers {
                db.delete_supercharge(&item.id).await?;
                crate::sync_supercharge_place(db, &item).await?;
            }
        } else {
            let end = effective_period_end(
                status,
                provider_end,
                provider_start,
                billing.provider.past_due_grace_days,
            );
            db.set_supercharges_provider_state(&sub.id, end, sub.cancel_at_period_end)
                .await?;
        }
    }

    Ok(order.map(|order| order.id))
}

/// The provider says a subscription is paid, but nothing of it is left
/// here: it lapsed (a renewal paid only after the grace period, or news of
/// it that came late). The money was taken, so what it pays for is given
/// again. Never for something refunded, disputed or not delivered yet.
async fn give_back_lapsed(db: &Database, order: &BillingOrder) -> Result<()> {
    if order.fulfilment != Fulfilment::Done
        || !matches!(order.status, OrderStatus::Paid | OrderStatus::PartiallyRefunded)
    {
        return Ok(());
    }
    // the purchase and every renewal of it
    let payments = db
        .search_orders(
            &OrderSearch {
                reference: order.provider_subscription_id.clone(),
                ..Default::default()
            },
            500,
        )
        .await?;
    if payments.iter().any(|payment| payment.revoked) {
        return Ok(());
    }
    let deleted = db
        .fetch_user(&order.user_id)
        .await?
        .flags
        .is_some_and(|flags| flags & UserFlags::Deleted as i32 != 0);
    if deleted {
        // nobody left to give it to: stop charging instead
        stop_renewal(db, order).await;
        return Ok(());
    }
    if let Err(error) = grant(db, order).await {
        // e.g. they bought Plus again meanwhile: two run at the provider
        save_issue(
            db,
            "paid_not_delivered",
            Some(order),
            format!(
                "a renewal was paid after the perks ended and can't be given again: {:?}; refund it and stop the subscription",
                error.error_type
            ),
            false,
        )
        .await;
        return Ok(());
    }
    audit(
        db,
        SYSTEM_ACTOR,
        "order.given_back",
        Some(&order.id),
        Some(&order.user_id),
        Some("paid at the provider after it had lapsed".to_string()),
    )
    .await;
    Ok(())
}

/// What asking the provider about a subscription that looks overdue found
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverdueCheck {
    /// Our copy is now the provider's view
    Synced,
    /// The provider can't answer right now
    OutOfReach,
    /// No such subscription, or its provider doesn't run here any more
    Gone,
}

/// Ask the provider before ending something it renews: the renewal may
/// have been paid without us hearing of it (lost webhooks, store closed)
pub async fn check_overdue(
    db: &Database,
    order_id: Option<&str>,
    subscription_id: &str,
) -> Result<OverdueCheck> {
    let Some(order_id) = order_id else {
        return Ok(OverdueCheck::Gone);
    };
    let order = match db.fetch_order(order_id).await {
        Ok(order) => order,
        Err(error) if matches!(error.error_type, ErrorType::NotFound) => {
            return Ok(OverdueCheck::Gone)
        }
        Err(error) => return Err(error),
    };
    let billing = config().await.features.billing;
    let Some(provider) = provider_named(&billing, &order.provider)
        .filter(|provider| order.test != provider.livemode())
    else {
        return Ok(OverdueCheck::Gone);
    };
    Ok(
        match sync_subscription(db, provider.as_ref(), subscription_id).await {
            Ok(_) => OverdueCheck::Synced,
            Err(error) if matches!(error.error_type, ErrorType::NotFound) => OverdueCheck::Gone,
            Err(_) => OverdueCheck::OutOfReach,
        },
    )
}

/// Order a provider object belongs to: by our metadata, else by its id
async fn order_for_subscription(
    db: &Database,
    provider: &dyn PaymentProvider,
    subscription_id: &str,
) -> Result<Option<BillingOrder>> {
    if let Some(order) = db
        .fetch_order_by_provider(ProviderRef::Subscription, subscription_id)
        .await?
    {
        return Ok(Some(order));
    }
    let sub = provider.fetch_subscription(subscription_id).await?;
    match sub.order_id {
        Some(order_id) => Ok(db.fetch_order(&order_id).await.ok()),
        None => Ok(None),
    }
}

/// An invoice was paid: the first one confirms a purchase, later ones are
/// renewals recorded once each (id `{provider}:{invoice}`)
pub async fn handle_invoice(
    db: &Database,
    provider: &dyn PaymentProvider,
    invoice_id: &str,
    paid: bool,
) -> Result<Option<String>> {
    let invoice = provider.fetch_invoice(invoice_id).await?;
    if invoice.livemode != provider.livemode() {
        return Ok(None);
    }
    let Some(subscription_id) = invoice.subscription.clone() else {
        return Ok(None);
    };
    let Some(purchase) = order_for_subscription(db, provider, &subscription_id).await? else {
        return Ok(None);
    };

    if invoice.billing_reason.as_deref() == Some("subscription_create") {
        if paid {
            // checkout events can be late or lost: look at the checkout too
            verify_checkout(db, provider, &purchase.id).await?;
        }
        return Ok(Some(purchase.id));
    }

    // events can arrive in any order: a failed try that was paid since is
    // a paid renewal
    let paid = paid || invoice.status.as_deref() == Some("paid");
    let renewal_id = format!("{}:{}", provider.name(), invoice.id);
    if invoice.currency != purchase.currency.to_lowercase() {
        save_issue(
            db,
            "renewal_currency",
            Some(&purchase),
            format!("invoice {} is in {}", invoice.id, invoice.currency),
            false,
        )
        .await;
    }
    let amount = if paid {
        invoice.amount_paid
    } else {
        invoice.amount_due
    };
    let mut renewal = BillingOrder::new(
        renewal_id.clone(),
        purchase.user_id.clone(),
        purchase.product.clone(),
        amount.clamp(0, u32::MAX as i64) as u32,
        purchase.currency.clone(),
        provider.name(),
        purchase.test,
    );
    renewal.kind = OrderKind::Renewal;
    renewal.status = if paid {
        OrderStatus::Paid
    } else {
        OrderStatus::Failed
    };
    renewal.paid_at = paid.then(now_ms);
    renewal.failure = (!paid).then(|| "renewal_payment_failed".to_string());
    renewal.quantity = purchase.quantity;
    renewal.unit_amount = purchase.unit_amount;
    renewal.provider_customer_id = invoice.customer.clone();
    renewal.provider_payment_id = invoice.payment_intent.clone();
    renewal.provider_subscription_id = Some(subscription_id.clone());
    renewal.provider_invoice_id = Some(invoice.id.clone());
    renewal.invoice_url = invoice.hosted_invoice_url.clone();
    // a renewal extends what the purchase gave; nothing new to deliver
    if paid {
        renewal.fulfilment = Fulfilment::Done;
    }
    let inserted = db.insert_order(&renewal).await?;
    // the renewal email goes once: for a new record, or the one paid retry
    let mut tell = inserted;
    if !inserted && paid {
        // a failed attempt was recorded before and the retry succeeded
        tell = db.move_order(
            &renewal_id,
            OrderStatus::Paid,
            &OrderChanges {
                paid_at: Some(now_ms()),
                provider_payment_id: invoice.payment_intent.clone(),
                invoice_url: invoice.hosted_invoice_url.clone(),
                ..Default::default()
            },
        )
        .await?;
        // nothing to deliver: marked done
        fulfil_order(db, &renewal_id).await?;
    }
    audit(
        db,
        SYSTEM_ACTOR,
        if paid { "renewal.paid" } else { "renewal.failed" },
        Some(&renewal_id),
        Some(&purchase.user_id),
        None,
    )
    .await;
    sync_subscription(db, provider, &subscription_id).await?;
    if tell {
        if paid {
            crate::util::mail::billing::renewal_paid(db, &renewal).await;
        } else {
            crate::util::mail::billing::renewal_failed(db, &renewal).await;
        }
    }
    Ok(Some(renewal_id))
}

// --- refunds and disputes ---

/// Take on the provider's refund total for a payment, and take perks back
/// on a full refund
pub async fn sync_refunds(
    db: &Database,
    provider: &dyn PaymentProvider,
    payment_id: &str,
) -> Result<Option<String>> {
    let Some(order) = db
        .fetch_order_by_provider(ProviderRef::Payment, payment_id)
        .await?
    else {
        return Ok(None);
    };
    let payment = provider.fetch_payment(payment_id).await?;
    if payment.livemode != provider.livemode() {
        return Ok(None);
    }
    let refunded = payment.amount_refunded.clamp(0, order.amount as i64) as u32;
    if refunded == 0 || refunded == order.amount_refunded && order.status != OrderStatus::Paid {
        return Ok(Some(order.id));
    }
    let full = refunded >= order.amount;
    let to = if full {
        OrderStatus::Refunded
    } else {
        OrderStatus::PartiallyRefunded
    };
    let changes = OrderChanges {
        amount_refunded: Some(refunded),
        ..Default::default()
    };
    if !db.move_order(&order.id, to, &changes).await? {
        db.update_order(&order.id, &changes).await?;
    }
    audit(
        db,
        SYSTEM_ACTOR,
        if full { "refund.full" } else { "refund.partial" },
        Some(&order.id),
        Some(&order.user_id),
        Some(format!("{refunded} of {} {}", order.amount, order.currency)),
    )
    .await;
    // policy: a full refund takes the perks back; a partial one keeps them
    if full && !order.revoked {
        revoke(db, &order, SYSTEM_ACTOR, "full refund").await?;
    }
    Ok(Some(order.id))
}

/// Staff give money back. Needs a provider order that was paid; asks the
/// provider with a key per order and amount, so a repeated click refunds
/// once.
pub async fn request_refund(
    db: &Database,
    order_id: &str,
    amount: Option<u32>,
    take_back: Option<bool>,
    actor: &str,
    reason: &str,
) -> Result<BillingOrder> {
    let billing = config().await.features.billing;
    let order = db.fetch_order(order_id).await?;
    if !matches!(
        order.status,
        OrderStatus::Paid | OrderStatus::PartiallyRefunded
    ) {
        return Err(create_error!(InvalidOperation));
    }
    let remaining = order.amount.saturating_sub(order.amount_refunded);
    let amount = amount.unwrap_or(remaining);
    if amount == 0 || amount > remaining {
        return Err(create_error!(FailedValidation {
            error: "amount".to_string()
        }));
    }
    audit(
        db,
        actor,
        "refund.requested",
        Some(&order.id),
        Some(&order.user_id),
        Some(format!("{amount} {}: {reason}", order.currency)),
    )
    .await;

    if order.provider == "test" {
        // simulated: nothing to give back at a provider
        let total = order.amount_refunded + amount;
        let full = total >= order.amount;
        db.move_order(
            &order.id,
            if full {
                OrderStatus::Refunded
            } else {
                OrderStatus::PartiallyRefunded
            },
            &OrderChanges {
                amount_refunded: Some(total),
                ..Default::default()
            },
        )
        .await?;
        if full || take_back == Some(true) {
            revoke(db, &order, actor, reason).await?;
        }
        return db.fetch_order(&order.id).await;
    }

    let provider = provider_named(&billing, &order.provider).ok_or_else(|| create_error!(FeatureDisabled {
        feature: "billing".to_string()
    }))?;
    if order.test == provider.livemode() {
        return Err(create_error!(InvalidOperation));
    }
    let payment_id = payment_of(db, provider.as_ref(), &order).await?;
    let key = format!(
        "zrzur-refund-{}-{}-{}",
        order.id, order.amount_refunded, amount
    );
    let refund = provider
        .create_refund(&payment_id, Some(amount), &key)
        .await?;
    audit(
        db,
        actor,
        "refund.created",
        Some(&order.id),
        Some(&order.user_id),
        Some(format!("{} {}", refund.id, refund.status)),
    )
    .await;
    if refund.status == "failed" || refund.status == "canceled" {
        return Err(create_error!(OperationFailed));
    }
    if take_back == Some(true) && !order.revoked {
        revoke(db, &order, actor, reason).await?;
    }
    sync_refunds(db, provider.as_ref(), &payment_id).await?;
    // PayPal gives no total for a partly refunded monthly payment: count
    // what was just given back ourselves
    let total = order.amount_refunded + amount;
    if db.fetch_order(&order.id).await?.amount_refunded < total {
        let changes = OrderChanges {
            amount_refunded: Some(total),
            ..Default::default()
        };
        let to = if total >= order.amount {
            OrderStatus::Refunded
        } else {
            OrderStatus::PartiallyRefunded
        };
        if !db.move_order(&order.id, to, &changes).await? {
            db.update_order(&order.id, &changes).await?;
        }
        let order = db.fetch_order(&order.id).await?;
        if total >= order.amount && !order.revoked {
            revoke(db, &order, actor, reason).await?;
        }
    }
    db.fetch_order(&order.id).await
}

/// The provider's payment of an order. Not every checkout names it, and
/// looking it up right after paying can fail, so it is asked for again.
async fn payment_of(
    db: &Database,
    provider: &dyn PaymentProvider,
    order: &BillingOrder,
) -> Result<String> {
    if let Some(id) = &order.provider_payment_id {
        return Ok(id.clone());
    }
    let mut found = None;
    if let Some(invoice_id) = &order.provider_invoice_id {
        found = provider.fetch_invoice(invoice_id).await?.payment_intent;
    }
    if let (None, Some(checkout_id)) = (&found, &order.provider_checkout_id) {
        found = provider.fetch_checkout(checkout_id).await?.payment_intent;
    }
    let id = found.ok_or_else(|| create_error!(InvalidOperation))?;
    db.update_order(
        &order.id,
        &OrderChanges {
            provider_payment_id: Some(id.clone()),
            ..Default::default()
        },
    )
    .await?;
    Ok(id)
}

/// Days of the withdrawal right for purchases at a distance (EU)
pub const WITHDRAWAL_DAYS: i64 = 14;

/// Until when (milliseconds) the buyer may still withdraw from an order:
/// paid purchases (not renewals) for 14 days after paying, while money is
/// left to give back and what it bought hasn't been taken back
pub fn withdraw_until(order: &BillingOrder, now: i64) -> Option<i64> {
    if order.kind != OrderKind::Purchase
        || !matches!(order.status, OrderStatus::Paid | OrderStatus::PartiallyRefunded)
        || order.revoked
        || order.amount_refunded >= order.amount
    {
        return None;
    }
    let until = order.paid_at? + WITHDRAWAL_DAYS * DAY_MS;
    (until > now).then_some(until)
}

/// How long what an order bought lasts (milliseconds), for working out
/// the share of a withdrawal that was already used
pub fn service_period_ms(product: &OrderProduct, billing: &FeaturesBilling) -> i64 {
    match product {
        OrderProduct::Plus | OrderProduct::Supercharge { .. } => MONTH_MS,
        OrderProduct::PlusGift { months, .. } => gift_length_ms((*months).max(1)),
        OrderProduct::GiftCode { item, .. } => gift_period_ms(item),
        OrderProduct::PlusYear => YEAR_MS,
        _ => promotion_days_of(product, billing).max(1) as i64 * DAY_MS,
    }
}

/// What a withdrawal gives back: what is left to refund, less the share of
/// the service already used since paying (the buyer asked for it to start
/// at once). Rounded down to the minor unit.
pub fn withdrawal_refund(remaining: u32, period_ms: i64, paid_at: i64, now: i64) -> u32 {
    if period_ms <= 0 {
        return 0;
    }
    let used = (now - paid_at).clamp(0, period_ms);
    ((remaining as i128 * (period_ms - used) as i128) / period_ms as i128) as u32
}

/// Withdraw from a purchase (the buyer's own, within 14 days): give back
/// the unused share, take back what it bought and stop any renewal. Kept in
/// the billing audit log.
pub async fn withdraw_order(db: &Database, user_id: &str, order_id: &str) -> Result<BillingOrder> {
    let billing = config().await.features.billing;
    let order = db.fetch_order(order_id).await?;
    if order.user_id != user_id {
        return Err(create_error!(NotFound));
    }
    let now = now_ms();
    if withdraw_until(&order, now).is_none() {
        return Err(create_error!(InvalidOperation));
    }
    let remaining = order.amount.saturating_sub(order.amount_refunded);
    let paid_at = order.paid_at.unwrap_or(now);
    // a Discover place still waiting in line hasn't been used at all
    let waiting = db
        .fetch_waitlist()
        .await?
        .iter()
        .any(|entry| entry.order_id == order.id);
    let amount = if waiting {
        remaining
    } else {
        withdrawal_refund(
            remaining,
            given_period_ms(db, &order, &billing).await?,
            paid_at,
            now,
        )
    };
    audit(
        db,
        user_id,
        "order.withdrawn",
        Some(&order.id),
        Some(user_id),
        Some(format!("{amount} of {remaining} {} given back", order.currency)),
    )
    .await;
    if amount > 0 {
        request_refund(db, &order.id, Some(amount), Some(true), user_id, "withdrawal").await?;
    }
    let order = db.fetch_order(&order.id).await?;
    if !order.revoked {
        revoke(db, &order, user_id, "withdrawal").await?;
    }
    db.fetch_order(&order.id).await
}

/// Take on a dispute's state. Policy: perks are taken back while a
/// dispute is open; a won dispute returns the order to Paid and asks
/// staff to look (perks are not given back automatically).
pub async fn sync_dispute(
    db: &Database,
    provider: &dyn PaymentProvider,
    dispute_id: &str,
) -> Result<Option<String>> {
    let dispute = provider.fetch_dispute(dispute_id).await?;
    if dispute.livemode != provider.livemode() {
        return Ok(None);
    }
    let Some(payment_id) = dispute.payment_intent.clone() else {
        return Ok(None);
    };
    let Some(order) = db
        .fetch_order_by_provider(ProviderRef::Payment, &payment_id)
        .await?
    else {
        return Ok(None);
    };
    let changes = OrderChanges {
        dispute_status: Some(dispute.status.clone()),
        ..Default::default()
    };
    match dispute.status.as_str() {
        "won" | "warning_closed" => {
            if !db.move_order(&order.id, OrderStatus::Paid, &changes).await? {
                db.update_order(&order.id, &changes).await?;
            }
            if order.revoked {
                save_issue(
                    db,
                    "dispute_won",
                    Some(&order),
                    "dispute won: give perks back by hand if wanted".to_string(),
                    false,
                )
                .await;
            }
        }
        "lost" => {
            if !db.move_order(&order.id, OrderStatus::Refunded, &changes).await? {
                db.update_order(&order.id, &changes).await?;
            }
            if !order.revoked {
                revoke(db, &order, SYSTEM_ACTOR, "dispute lost").await?;
            }
        }
        _ => {
            if !db.move_order(&order.id, OrderStatus::Disputed, &changes).await? {
                db.update_order(&order.id, &changes).await?;
            }
            if !order.revoked {
                revoke(db, &order, SYSTEM_ACTOR, "dispute opened").await?;
            }
        }
    }
    audit(
        db,
        SYSTEM_ACTOR,
        "dispute.updated",
        Some(&order.id),
        Some(&order.user_id),
        Some(dispute.status),
    )
    .await;
    Ok(Some(order.id))
}

// --- webhooks ---

/// What became of a webhook event
enum EventOutcome {
    Done(Option<String>),
    Ignored,
}

/// Check, store and queue a webhook. Answers fast: handling happens in
/// `process_webhook_event` (right away when possible, else by the worker).
/// Returns the stored event id when there is something to handle.
pub async fn receive_webhook(
    db: &Database,
    provider_name: &str,
    headers: &WebhookHeaders,
    body: &[u8],
) -> Result<Option<String>> {
    let billing = config().await.features.billing;
    let provider = provider_named(&billing, provider_name).ok_or_else(|| create_error!(NotFound))?;
    let now = now_ms();
    let event = provider.verify_webhook(headers, body, now / 1000).await?;
    let id = format!("{}:{}", provider.name(), event.id);

    // test events never touch a live server, nor live events a test one
    let wrong_mode = event.livemode != provider.livemode();
    let stored = BillingWebhookEvent {
        id: id.clone(),
        provider: provider.name().to_string(),
        event_type: event.event_type.clone(),
        object_id: event.object_id.clone(),
        livemode: event.livemode,
        created: event.created * 1000,
        received_at: now,
        status: if wrong_mode {
            WebhookEventStatus::Ignored
        } else {
            WebhookEventStatus::Received
        },
        attempts: 0,
        next_attempt_at: now,
        lease: None,
        processed_at: None,
        last_error: wrong_mode.then(|| "livemode does not match this server".to_string()),
        order_id: None,
    };
    if !db.insert_webhook_event(&stored).await? {
        // seen before: nothing new (the first copy is handled or queued)
        return Ok(None);
    }
    if wrong_mode {
        log::warn!("billing: webhook {} ignored: wrong livemode", event.id);
        return Ok(None);
    }
    Ok(Some(id))
}

/// Handle one stored event (lease-protected, so only one worker runs it)
pub async fn process_webhook_event(db: &Database, id: &str) -> Result<()> {
    let now = now_ms();
    if !db.claim_webhook_event(id, now, now + WEBHOOK_LEASE_MS).await? {
        return Ok(());
    }
    let Some(event) = db.fetch_webhook_event(id).await? else {
        return Ok(());
    };
    let billing = config().await.features.billing;
    let result = match provider_named(&billing, &event.provider) {
        Some(provider) => handle_event(db, provider.as_ref(), &event).await,
        None => Err(create_error!(FeatureDisabled {
            feature: "billing".to_string()
        })),
    };
    let done_at = now_ms();
    match result {
        Ok(EventOutcome::Done(order_id)) => {
            db.finish_webhook_event(id, WebhookEventStatus::Processed, None, done_at, order_id, done_at)
                .await
        }
        Ok(EventOutcome::Ignored) => {
            db.finish_webhook_event(id, WebhookEventStatus::Ignored, None, done_at, None, done_at)
                .await
        }
        Err(error) => {
            let reason = format!("{:?}", error.error_type);
            let attempts = event.attempts + 1;
            if attempts >= MAX_WEBHOOK_ATTEMPTS {
                log::error!("billing: webhook {id} failed for good: {reason}");
                db.finish_webhook_event(
                    id,
                    WebhookEventStatus::Failed,
                    Some(reason),
                    done_at,
                    None,
                    done_at,
                )
                .await
            } else {
                // 20 s, 40 s, … up to an hour
                let delay = (10_000_i64 << attempts.min(9)).min(3_600_000);
                db.finish_webhook_event(
                    id,
                    WebhookEventStatus::Received,
                    Some(reason),
                    done_at + delay,
                    None,
                    done_at,
                )
                .await
            }
        }
    }
}

async fn handle_event(
    db: &Database,
    provider: &dyn PaymentProvider,
    event: &BillingWebhookEvent,
) -> Result<EventOutcome> {
    let object = event.object_id.as_str();
    if object.is_empty() {
        return Ok(EventOutcome::Ignored);
    }
    let order_of_session = |session_id: String| async move {
        db.fetch_order_by_provider(ProviderRef::Checkout, &session_id)
            .await
    };

    match provider.event_kind(&event.event_type) {
        EventKind::CheckoutChanged => {
            let Some(order) = order_of_session(object.to_string()).await? else {
                return Ok(EventOutcome::Ignored);
            };
            verify_checkout(db, provider, &order.id).await?;
            Ok(EventOutcome::Done(Some(order.id)))
        }
        EventKind::CheckoutFailed => {
            let Some(order) = order_of_session(object.to_string()).await? else {
                return Ok(EventOutcome::Ignored);
            };
            let session = provider.fetch_checkout(object).await?;
            if session.payment_status != CheckoutPaymentStatus::Paid
                && db
                    .move_order(
                        &order.id,
                        OrderStatus::Failed,
                        &OrderChanges {
                            failure: Some("payment_failed".to_string()),
                            ..Default::default()
                        },
                    )
                    .await?
            {
                audit(db, SYSTEM_ACTOR, "order.failed", Some(&order.id), Some(&order.user_id), None)
                    .await;
            }
            Ok(EventOutcome::Done(Some(order.id)))
        }
        EventKind::Payment => {
            let payment = provider.fetch_payment(object).await?;
            if payment.livemode != provider.livemode() {
                return Ok(EventOutcome::Ignored);
            }
            let order = match &payment.order_id {
                Some(order_id) => db.fetch_order(order_id).await.ok(),
                None => {
                    db.fetch_order_by_provider(ProviderRef::Payment, &payment.id)
                        .await?
                }
            };
            let Some(order) = order else {
                return Ok(EventOutcome::Ignored);
            };
            match payment.status.as_str() {
                "succeeded" => {
                    verify_checkout(db, provider, &order.id).await?;
                }
                "processing" => {
                    db.move_order(&order.id, OrderStatus::Processing, &OrderChanges::default())
                        .await?;
                }
                "requires_action" => {
                    db.move_order(
                        &order.id,
                        OrderStatus::RequiresAction,
                        &OrderChanges::default(),
                    )
                    .await?;
                }
                _ => {
                    // the checkout stays open for another try; just note it
                    if order.status.is_open() {
                        db.update_order(
                            &order.id,
                            &OrderChanges {
                                failure: Some("payment_attempt_failed".to_string()),
                                ..Default::default()
                            },
                        )
                        .await?;
                    }
                }
            }
            Ok(EventOutcome::Done(Some(order.id)))
        }
        EventKind::InvoicePaid => {
            Ok(EventOutcome::Done(handle_invoice(db, provider, object, true).await?))
        }
        EventKind::InvoiceFailed => {
            Ok(EventOutcome::Done(handle_invoice(db, provider, object, false).await?))
        }
        EventKind::Subscription => Ok(EventOutcome::Done(
            sync_subscription(db, provider, object).await?,
        )),
        EventKind::ChargeRefund => {
            let Some(payment_id) = provider.fetch_charge_payment(object).await? else {
                return Ok(EventOutcome::Ignored);
            };
            Ok(EventOutcome::Done(sync_refunds(db, provider, &payment_id).await?))
        }
        EventKind::Refund => {
            let refund = provider.fetch_refund(object).await?;
            let Some(payment_id) = refund.payment_intent else {
                return Ok(EventOutcome::Ignored);
            };
            if refund.status == "failed" || refund.status == "canceled" {
                // the bank sent it back: the buyer has nothing yet
                if let Some(order) = db
                    .fetch_order_by_provider(ProviderRef::Payment, &payment_id)
                    .await?
                {
                    save_issue(
                        db,
                        "refund_failed",
                        Some(&order),
                        format!("refund {} did not reach the buyer: pay it back another way", refund.id),
                        false,
                    )
                    .await;
                }
            }
            Ok(EventOutcome::Done(sync_refunds(db, provider, &payment_id).await?))
        }
        EventKind::Dispute => Ok(EventOutcome::Done(
            sync_dispute(db, provider, object).await?,
        )),
        EventKind::Other => Ok(EventOutcome::Ignored),
    }
}

/// Handle events that are due (new ones the receiver couldn't start, and
/// retries)
pub async fn process_due_webhooks(db: &Database) -> Result<()> {
    for event in db.fetch_due_webhook_events(now_ms(), 50).await? {
        if let Err(error) = process_webhook_event(db, &event.id).await {
            log::error!("billing: webhook {}: {error:?}", event.id);
        }
    }
    Ok(())
}

// --- reconciliation ---

/// Remember a difference for staff. The id is per kind and order, so the
/// same difference found again replaces the old entry.
pub async fn save_issue(
    db: &Database,
    kind: &str,
    order: Option<&BillingOrder>,
    detail: String,
    auto_fixed: bool,
) {
    let issue = ReconciliationIssue {
        id: format!(
            "{kind}:{}",
            order.map(|order| order.id.as_str()).unwrap_or("-")
        ),
        kind: kind.to_string(),
        order_id: order.map(|order| order.id.clone()),
        user_id: order.map(|order| order.user_id.clone()),
        detail,
        auto_fixed,
        found_at: Timestamp::now_utc(),
        resolved: auto_fixed,
    };
    if let Err(error) = db.save_reconciliation_issue(&issue).await {
        log::error!("billing: issue {} not saved: {error:?}", issue.id);
    }
}

/// Summary of one reconciliation run
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ReconcileReport {
    pub checked_orders: usize,
    pub delivered_missed_payments: usize,
    pub closed_checkouts: usize,
    pub retried_deliveries: usize,
    pub synced_subscriptions: usize,
    pub errors: usize,
}

/// Compare our orders and subscriptions with the provider. Safe policy
/// only: payments the provider confirms are recorded and delivered (the
/// same path a webhook takes), expired checkouts are closed, and
/// subscription state is copied from the provider. Never creates a payment
/// or refund; everything else becomes an issue for staff.
pub async fn reconcile(db: &Database) -> Result<ReconcileReport> {
    let mut report = ReconcileReport::default();
    let billing = config().await.features.billing;
    let now = now_ms();

    // deliveries that failed or crashed (any provider, test included)
    for order in db
        .fetch_undelivered_orders(now, MAX_FULFILMENT_ATTEMPTS)
        .await?
    {
        report.retried_deliveries += 1;
        if fulfil_order(db, &order.id).await.is_err() {
            report.errors += 1;
        }
    }

    // every provider still running checks its own orders
    let providers = ready_providers(&billing);
    if providers.is_empty() {
        return Ok(report);
    }
    let provider_of = |order: &BillingOrder| {
        providers
            .iter()
            .find(|provider| provider.name() == order.provider && order.test != provider.livemode())
    };

    // subscriptions that must not charge again but couldn't be stopped
    for issue in db.fetch_reconciliation_issues(false, 1000).await? {
        let (RENEWAL_NOT_STOPPED, Some(order_id)) = (issue.kind.as_str(), &issue.order_id) else {
            continue;
        };
        let Ok(order) = db.fetch_order(order_id).await else {
            continue;
        };
        if provider_of(&order).is_none() {
            continue;
        }
        if stop_renewal(db, &order).await {
            save_issue(
                db,
                RENEWAL_NOT_STOPPED,
                Some(&order),
                "stopped at the provider on a later try".to_string(),
                true,
            )
            .await;
        } else {
            report.errors += 1;
        }
    }

    // checkouts still open on our side: the webhook may be late or lost
    for order in db.fetch_open_provider_orders(now - 2 * 60_000, 100).await? {
        let Some(provider) = provider_of(&order) else {
            continue;
        };
        report.checked_orders += 1;
        if order.provider_checkout_id.is_none() {
            // checkout never opened: nothing at the provider to wait for
            if now - order.created_at > 60 * 60_000 {
                db.move_order(
                    &order.id,
                    OrderStatus::Cancelled,
                    &OrderChanges {
                        failure: Some("checkout_not_opened".to_string()),
                        ..Default::default()
                    },
                )
                .await?;
                report.closed_checkouts += 1;
            }
            continue;
        }
        match verify_checkout(db, provider.as_ref(), &order.id).await {
            Ok(CheckoutOutcome::Paid) => {
                report.delivered_missed_payments += 1;
                save_issue(
                    db,
                    "paid_missed_webhook",
                    Some(&order),
                    "payment confirmed by the provider API, delivered".to_string(),
                    true,
                )
                .await;
            }
            Ok(CheckoutOutcome::Closed) => report.closed_checkouts += 1,
            Ok(CheckoutOutcome::StillOpen) => {
                // past its time: close it at the provider so it can't be paid
                if order
                    .checkout_expires_at
                    .is_some_and(|expires| now > expires + 5 * 60_000)
                {
                    if let Some(session_id) = &order.provider_checkout_id {
                        let _ = provider.expire_checkout(session_id).await;
                    }
                    let _ = verify_checkout(db, provider.as_ref(), &order.id).await;
                }
            }
            Ok(CheckoutOutcome::Rejected(_)) => {}
            Err(_) => report.errors += 1,
        }
    }

    // subscriptions: copy the provider's state
    let mut seen = std::collections::HashSet::new();
    for order in db
        .search_orders(
            &OrderSearch {
                status: Some(OrderStatus::Paid),
                ..Default::default()
            },
            500,
        )
        .await?
    {
        let Some(sub_id) = order.provider_subscription_id.clone() else {
            continue;
        };
        let Some(provider) = provider_of(&order) else {
            continue;
        };
        if !seen.insert(sub_id.clone()) {
            continue;
        }
        match sync_subscription(db, provider.as_ref(), &sub_id).await {
            Ok(_) => report.synced_subscriptions += 1,
            Err(_) => report.errors += 1,
        }
    }

    Ok(report)
}

/// Staff give Plus without payment. No order is made (nothing was paid);
/// the grant id keys the added time and the audit log records who, whom,
/// how long and why. Returns the grant id.
pub async fn grant_plus(
    db: &Database,
    actor: &str,
    user_id: &str,
    days: u32,
    reason: &str,
) -> Result<String> {
    let billing = config().await.features.billing;
    // works while the store is off, unless grants are switched off too
    if !billing.perks_on() {
        return Err(create_error!(FeatureDisabled {
            feature: "billing".to_string()
        }));
    }
    if !(1..=366).contains(&days) {
        return Err(create_error!(FailedValidation {
            error: "days".to_string()
        }));
    }
    let user = db.fetch_user(user_id).await?;
    if user.bot.is_some() {
        return Err(create_error!(IsBot));
    }
    let id = format!("{GRANT_PREFIX}{}", Ulid::new());
    add_plus_for_order(
        db,
        user_id,
        &id,
        days as i64 * DAY_MS,
        PlusSource::Grant,
        billing.new_test_flag(),
    )
    .await?;
    sync_user_plus(db, user_id).await?;
    audit(
        db,
        actor,
        "plus.granted",
        Some(&id),
        Some(user_id),
        Some(format!("{days} days: {reason}")),
    )
    .await;
    Ok(id)
}

/// Start of the ids staff grants key their time with
const GRANT_PREFIX: &str = "grant-";

/// Most feathers one grant gives (a full server)
pub const MAX_GRANT_FEATHERS: u32 = 14;

/// Give feathers without payment (staff only, kept in the audit log). They
/// go to `user` (or the owner of `server`), already placed on `server`
/// when one is named, and end after `days`. Returns the grant id, shared
/// by every feather it gave.
pub async fn grant_feathers(
    db: &Database,
    actor: &str,
    user_id: Option<&str>,
    server_id: Option<&str>,
    count: u32,
    days: u32,
    reason: &str,
) -> Result<String> {
    let billing = config().await.features.billing;
    if !billing.perks_on() {
        return Err(create_error!(FeatureDisabled {
            feature: "billing".to_string()
        }));
    }
    if !(1..=366).contains(&days) {
        return Err(create_error!(FailedValidation {
            error: "days".to_string()
        }));
    }
    if !(1..=MAX_GRANT_FEATHERS).contains(&count) {
        return Err(create_error!(FailedValidation {
            error: "count".to_string()
        }));
    }
    let server = match server_id {
        Some(id) => Some(db.fetch_server(id).await?),
        None => None,
    };
    let user_id = match (user_id, &server) {
        (Some(user), _) => user.to_string(),
        (None, Some(server)) => server.owner.clone(),
        (None, None) => {
            return Err(create_error!(FailedValidation {
                error: "user".to_string()
            }))
        }
    };
    let user = db.fetch_user(&user_id).await?;
    if user.bot.is_some() {
        return Err(create_error!(IsBot));
    }
    if let Some(server) = &server {
        // feathers are placed by members only, given ones too
        db.fetch_member(&server.id, &user.id)
            .await
            .map_err(|_| create_error!(NotFound))?;
    }
    let held = db.fetch_supercharges_by_user(&user.id).await?.len();
    if held + count as usize > billing.max_supercharges_per_user {
        return Err(create_error!(TooManySupercharges {
            max: billing.max_supercharges_per_user
        }));
    }

    let id = format!("{GRANT_PREFIX}{}", Ulid::new());
    let now = Timestamp::now_utc();
    let ends = now + Duration::days(days as i64);
    for n in 0..count {
        db.ensure_supercharge(&Supercharge {
            id: format!("{id}:{n}"),
            user_id: user.id.clone(),
            server_id: server.as_ref().map(|server| server.id.clone()),
            team_id: None,
            source: SuperchargeSource::Grant,
            created_at: now,
            current_period_end: Some(ends),
            cancel_at_period_end: false,
            // no money involved: not tied to sandbox or live
            test: false,
            order_id: Some(id.clone()),
            provider_subscription_id: None,
        })
        .await?;
    }
    if let Some(server) = &server {
        sync_server_supercharge(db, &server.id).await?;
    }
    audit(
        db,
        actor,
        "feathers.granted",
        Some(&id),
        Some(&user.id),
        Some(format!(
            "{count} for {days} days{}: {reason}",
            server
                .as_ref()
                .map(|server| format!(" on {}", server.id))
                .unwrap_or_default()
        )),
    )
    .await;
    Ok(id)
}

/// End something staff gave before its time: one feather grant (`grant`),
/// or the person's given Plus. Bought Plus is never ended here (that is a
/// refund).
pub async fn end_grant(
    db: &Database,
    actor: &str,
    user_id: &str,
    grant: Option<&str>,
    reason: &str,
) -> Result<()> {
    match grant {
        Some(grant) => {
            let items: Vec<Supercharge> = db
                .fetch_supercharges_by_user(user_id)
                .await?
                .into_iter()
                .filter(|item| {
                    item.source == SuperchargeSource::Grant
                        && item.order_id.as_deref() == Some(grant)
                })
                .collect();
            if items.is_empty() {
                return Err(create_error!(NotFound));
            }
            let mut places = vec![];
            for item in &items {
                db.delete_supercharge(&item.id).await?;
                if let Some(place) = crate::WingsTarget::of(item) {
                    if !places.contains(&place) {
                        places.push(place);
                    }
                }
            }
            for place in places {
                crate::sync_wings_target(db, Some(&place)).await?;
            }
            audit(
                db,
                actor,
                "feathers.grant_ended",
                Some(grant),
                Some(user_id),
                Some(format!("{}: {reason}", items.len())),
            )
            .await;
        }
        None => {
            let sub = db
                .fetch_plus_subscription(user_id)
                .await?
                .ok_or_else(|| create_error!(NotFound))?;
            if !matches!(sub.source, PlusSource::Grant) {
                return Err(create_error!(InvalidOperation));
            }
            // a gift someone paid for on top of it stays
            end_plus_keeping_gifts(db, &sub, false).await?;
            sync_user_plus(db, user_id).await?;
            audit(
                db,
                actor,
                "plus.grant_ended",
                sub.order_id.as_deref(),
                Some(user_id),
                Some(reason.to_string()),
            )
            .await;
        }
    }
    Ok(())
}

/// Staff view of billing
pub async fn admin_summary(db: &Database) -> Result<v0::BillingAdminSummary> {
    let config = config().await;
    let billing = &config.features.billing;
    Ok(v0::BillingAdminSummary {
        mode: billing.mode().name().to_string(),
        provider: billing.provider.name.clone(),
        live_gate: billing
            .live_gate_report(&config.hosts, &config.features.legal_links)
            .into_iter()
            .map(|(name, passed)| v0::LiveGateCheck {
                name: name.to_string(),
                passed,
            })
            .collect(),
        orders_by_status: db
            .count_orders_by_status()
            .await?
            .into_iter()
            .map(|(status, count)| v0::StatusCount { status, count })
            .collect(),
        webhooks_failed: db.count_webhook_events(WebhookEventStatus::Failed).await?,
        webhooks_pending: db.count_webhook_events(WebhookEventStatus::Received).await?,
        open_issues: db.count_open_reconciliation_issues().await?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use revolt_config::{BoostTier, DiscoverPromotionConfig};

    fn billing() -> FeaturesBilling {
        FeaturesBilling {
            currency: "USD".to_string(),
            plus_price: 499,
            supercharge_price: 299,
            max_supercharges_per_user: 30,
            discover: DiscoverPromotionConfig {
                min_members: 5,
                promotion_days: 7,
                boosts: vec![
                    BoostTier {
                        kind: "Boost".to_string(),
                        price: 149,
                        guarantee: 100,
                        capacity: 0,
                    },
                    BoostTier {
                        kind: "MegaBoost".to_string(),
                        price: 499,
                        guarantee: 20,
                        capacity: 0,
                    },
                ],
                promoted_price: 799,
                promoted_slots: 4,
                top_row: vec![],
                max_wait_days: 14,
            },
            ..Default::default()
        }
    }

    #[test]
    fn prices_come_from_the_catalog() {
        let b = billing();
        assert_eq!(price_of(&OrderProduct::Plus, &b).unwrap().amount().unwrap(), 499);
        let gift = OrderProduct::PlusGift {
            user: "u".into(),
            months: 3,
            note: None,
        };
        assert_eq!(price_of(&gift, &b).unwrap().amount().unwrap(), 1497);
        let feathers = OrderProduct::Supercharge {
            server: "s".into(),
            quantity: Some(4),
            team: None,
        };
        let priced = price_of(&feathers, &b).unwrap();
        assert_eq!((priced.unit_amount, priced.quantity), (299, 4));
        let boost = OrderProduct::DiscoverBoost {
            server: "s".into(),
            kind: "MegaBoost".into(),
        };
        assert_eq!(price_of(&boost, &b).unwrap().amount().unwrap(), 499);
        let top = OrderProduct::BotPromoted { bot: "b".into(), days: None };
        assert_eq!(price_of(&top, &b).unwrap().amount().unwrap(), 799);
    }

    #[test]
    fn refuses_bad_products_and_quantities() {
        let b = billing();
        for months in [0, 2, 13, u32::MAX] {
            let gift = OrderProduct::PlusGift {
                user: "u".into(),
                months,
                note: None,
            };
            assert!(price_of(&gift, &b).is_err(), "{months} months");
        }
        for quantity in [0, 31, u32::MAX] {
            let feathers = OrderProduct::Supercharge {
                server: "s".into(),
                quantity: Some(quantity),
                team: None,
            };
            assert!(price_of(&feathers, &b).is_err(), "{quantity} feathers");
        }
        let unknown = OrderProduct::DiscoverBoost {
            server: "s".into(),
            kind: "FreeBoost".into(),
        };
        assert!(price_of(&unknown, &b).is_err());
        // a product priced at zero can't be bought
        let mut free = billing();
        free.plus_price = 0;
        assert!(price_of(&OrderProduct::Plus, &free).is_err());
    }

    #[test]
    fn a_year_of_plus_is_paid_once_and_always_a_saving() {
        let mut b = billing();
        // not offered without a price
        assert!(price_of(&OrderProduct::PlusYear, &b).is_err());
        b.plus_yearly_price = 4499;
        let priced = price_of(&OrderProduct::PlusYear, &b).unwrap();
        assert_eq!((priced.amount().unwrap(), priced.monthly), (4499, false));
        assert!(priced.unit_amount < 12 * b.plus_price);
        assert!(catalog(&b).iter().any(|p| p.id == "plus.year" && p.days == Some(365)));
        assert_eq!(service_period_ms(&OrderProduct::PlusYear, &b), 365 * DAY_MS);
    }

    #[test]
    fn a_gifted_year_is_a_whole_year() {
        let b = billing();
        for (months, days) in [(1, 30), (3, 90), (12, 365)] {
            let direct = OrderProduct::PlusGift {
                user: "u".into(),
                months,
                note: None,
            };
            assert_eq!(gift_length_ms(months), days * DAY_MS);
            assert_eq!(service_period_ms(&direct, &b), days * DAY_MS);
            for item in [GiftItem::Plus { months }, GiftItem::Wings { count: 2, months }] {
                assert_eq!(gift_period_ms(&item), days * DAY_MS);
                let link = OrderProduct::GiftCode { item, note: None };
                assert_eq!(service_period_ms(&link, &b), days * DAY_MS);
            }
        }
    }

    #[test]
    fn withdrawal_gives_back_the_unused_share() {
        let day = DAY_MS;
        // nothing used yet: everything back
        assert_eq!(withdrawal_refund(499, 30 * day, 0, 0), 499);
        // a third used
        assert_eq!(withdrawal_refund(450, 30 * day, 0, 10 * day), 300);
        // all used, or a clock that went backwards
        assert_eq!(withdrawal_refund(499, 30 * day, 0, 40 * day), 0);
        assert_eq!(withdrawal_refund(499, 30 * day, 10 * day, 0), 499);
        assert_eq!(withdrawal_refund(499, 0, 0, 0), 0);
        // one day of a 3-day top row
        assert_eq!(withdrawal_refund(449, 3 * day, 0, day), 299);
    }

    #[test]
    fn withdrawal_window_is_14_days_after_paying() {
        let mut o = order();
        o.status = OrderStatus::Paid;
        o.paid_at = Some(1_000);
        let until = 1_000 + 14 * DAY_MS;
        assert_eq!(withdraw_until(&o, 1_000), Some(until));
        assert_eq!(withdraw_until(&o, until), None);
        o.kind = OrderKind::Renewal;
        assert_eq!(withdraw_until(&o, 1_000), None);
        o.kind = OrderKind::Purchase;
        o.revoked = true;
        assert_eq!(withdraw_until(&o, 1_000), None);
        o.revoked = false;
        o.amount_refunded = o.amount;
        assert_eq!(withdraw_until(&o, 1_000), None);
        o.amount_refunded = 0;
        o.status = OrderStatus::Pending;
        assert_eq!(withdraw_until(&o, 1_000), None);
    }

    #[test]
    fn top_row_lengths_have_their_own_prices() {
        let mut b = billing();
        b.discover.top_row = vec![
            revolt_config::TopRowOption { days: 7, price: 799 },
            revolt_config::TopRowOption { days: 1, price: 199 },
            revolt_config::TopRowOption { days: 3, price: 449 },
        ];
        let price = |days: Option<u32>| {
            price_of(&OrderProduct::DiscoverPromoted { server: "s".into(), days }, &b)
                .map(|priced| priced.amount().unwrap())
        };
        assert_eq!(price(Some(1)).unwrap(), 199);
        assert_eq!(price(Some(3)).unwrap(), 449);
        assert_eq!(price(Some(7)).unwrap(), 799);
        // the longest when none is asked for; lengths not on offer are refused
        assert_eq!(price(None).unwrap(), 799);
        assert!(price(Some(2)).is_err());
        assert!(price(Some(0)).is_err());
        let days = |days| {
            promotion_days_of(&OrderProduct::BotPromoted { bot: "b".into(), days }, &b)
        };
        assert_eq!((days(Some(1)), days(Some(3)), days(None)), (1, 3, 7));
        let ids: Vec<String> = catalog(&b)
            .into_iter()
            .map(|p| p.id)
            .filter(|id| id.starts_with("discover.top_row"))
            .collect();
        assert_eq!(ids, vec!["discover.top_row.1d", "discover.top_row.3d", "discover.top_row"]);
    }

    #[test]
    fn catalog_lists_every_product_with_stable_ids() {
        let ids: Vec<String> = catalog(&billing()).into_iter().map(|p| p.id).collect();
        assert_eq!(
            ids,
            vec![
                "plus",
                "plus.gift",
                "feather",
                "discover.boost",
                "discover.megaboost",
                "discover.top_row"
            ]
        );
    }

    fn order() -> BillingOrder {
        let mut order = BillingOrder::new(
            "u1-key".into(),
            "u1".into(),
            OrderProduct::Plus,
            499,
            "USD".into(),
            "stripe",
            true,
        );
        order.status = OrderStatus::Pending;
        order.provider_checkout_id = Some("cs_1".into());
        order.provider_customer_id = Some("cus_1".into());
        order
    }

    fn session() -> CheckoutSession {
        CheckoutSession {
            id: "cs_1".into(),
            url: None,
            status: CheckoutStatus::Complete,
            payment_status: CheckoutPaymentStatus::Paid,
            amount_subtotal: Some(499),
            amount_total: Some(499),
            currency: Some("usd".into()),
            customer: Some("cus_1".into()),
            payment_intent: None,
            subscription: Some("sub_1".into()),
            invoice: Some("in_1".into()),
            livemode: false,
            client_reference_id: Some("u1-key".into()),
            order_id: Some("u1-key".into()),
            expires_at: 0,
            country: None,
        }
    }

    #[test]
    fn accepts_matching_session() {
        assert_eq!(session_mismatch(&order(), &session(), false), None);
    }

    #[test]
    fn refuses_sessions_that_do_not_match() {
        let o = order();
        let cases: Vec<(&str, Box<dyn Fn(&mut CheckoutSession)>)> = vec![
            ("session", Box::new(|s| s.id = "cs_other".into())),
            ("order", Box::new(|s| s.client_reference_id = Some("u2-key".into()))),
            ("order", Box::new(|s| s.order_id = None)),
            ("livemode", Box::new(|s| s.livemode = true)),
            ("customer", Box::new(|s| s.customer = Some("cus_attacker".into()))),
            ("unpaid", Box::new(|s| s.payment_status = CheckoutPaymentStatus::Unpaid)),
            (
                "unpaid",
                Box::new(|s| s.payment_status = CheckoutPaymentStatus::NoPaymentRequired),
            ),
            ("unpaid", Box::new(|s| s.status = CheckoutStatus::Open)),
            ("currency", Box::new(|s| s.currency = Some("eur".into()))),
            ("amount", Box::new(|s| s.amount_subtotal = Some(1))),
            ("amount", Box::new(|s| s.amount_subtotal = Some(0))),
            ("discount", Box::new(|s| s.amount_total = Some(100))),
            ("mode", Box::new(|s| s.subscription = None)),
        ];
        for (expected, change) in cases {
            let mut s = session();
            change(&mut s);
            assert_eq!(session_mismatch(&o, &s, false), Some(expected));
        }
        // a sandbox payment never pays a live order
        let mut live_order = order();
        live_order.test = false;
        assert_eq!(session_mismatch(&live_order, &session(), false), Some("livemode"));
    }

    #[test]
    fn taxes_on_top_are_accepted() {
        let mut s = session();
        s.amount_total = Some(594);
        assert_eq!(session_mismatch(&order(), &s, false), None);
    }

    #[test]
    fn grace_period_is_bounded() {
        let day = DAY_MS;
        // active: provider's period
        assert_eq!(
            effective_period_end(SubscriptionStatus::Active, 40 * day, 10 * day, 3),
            40 * day
        );
        // past due: paid period plus grace, never past the provider's end,
        // and the same however often it is synced
        assert_eq!(
            effective_period_end(SubscriptionStatus::PastDue, 40 * day, 10 * day, 3),
            13 * day
        );
        let again = effective_period_end(SubscriptionStatus::PastDue, 40 * day, 10 * day, 3);
        assert_eq!(again, 13 * day);
        assert_eq!(
            effective_period_end(SubscriptionStatus::PastDue, 11 * day, 10 * day, 3),
            11 * day
        );
        assert_eq!(
            effective_period_end(SubscriptionStatus::PastDue, 40 * day, 10 * day, 0),
            10 * day
        );
    }

    #[test]
    fn provider_statuses_map_safely() {
        assert_eq!(subscription_status("active"), SubscriptionStatus::Active);
        assert_eq!(subscription_status("past_due"), SubscriptionStatus::PastDue);
        assert_eq!(subscription_status("incomplete"), SubscriptionStatus::Incomplete);
        assert_eq!(subscription_status("canceled"), SubscriptionStatus::Canceled);
        assert_eq!(subscription_status("incomplete_expired"), SubscriptionStatus::Canceled);
        assert_eq!(subscription_status("something_new"), SubscriptionStatus::Canceled);
    }

    #[test]
    fn return_urls_carry_only_the_order() {
        let (ok, cancel) = return_urls("https://app.zrzur.com/", "u1-abc");
        assert_eq!(ok, "https://app.zrzur.com/?billing_order=u1-abc&billing_return=success");
        assert_eq!(cancel, "https://app.zrzur.com/?billing_order=u1-abc&billing_return=cancel");
    }
}
