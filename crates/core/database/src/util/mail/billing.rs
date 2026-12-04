//! The emails about payments and Feather. The approved texts are about
//! Feather (the member subscription), so these go out for Feather orders
//! only. Each one is best effort: the payment is already recorded.

use futures::future::BoxFuture;
use revolt_config::config;
use revolt_models::v0::OrderProduct;

use super::{account::mail_for, date, date_short, money, months, now_ms, phrase, phrase_with, send, Mail};
use crate::{BillingOrder, Database};

/// The address of a person's account
async fn address_of(db: &Database, user_id: &str) -> Option<String> {
    db.fetch_account(user_id).await.ok().map(|account| account.email)
}

/// When the person's running Feather ends (or renews), in milliseconds
async fn feather_end(db: &Database, user_id: &str) -> Option<i64> {
    db.fetch_plus_subscription(user_id)
        .await
        .ok()
        .flatten()
        .map(|subscription| crate::epoch_ms(subscription.current_period_end))
}

async fn subscriptions_url() -> String {
    let app = config().await.hosts.app;
    format!("{app}/settings/subscriptions")
}

/// Send `mail` to `user_id`'s address
async fn deliver(db: &Database, user_id: &str, mail: Mail) {
    if let Some(address) = address_of(db, user_id).await {
        send(address, mail).await;
    }
}

/// A delivered order: a receipt for a bought Feather, and for a gift the
/// news to the person who received it. A simulated payment (test mode)
/// charged nothing, so it gets no receipt.
pub fn order_delivered<'a>(db: &'a Database, order: &'a BillingOrder) -> BoxFuture<'a, ()> {
    Box::pin(async move {
        match &order.product {
            OrderProduct::Plus if !order.test => {
                let mail = mail_for(db, &order.user_id, "receipt").await;
                let language = mail.language();
                let paid = order.paid_at.unwrap_or_else(now_ms);
                let mail = mail
                    .row("item", phrase(language, "item_feather"))
                    .row("amount", money(language, order.amount as i64, &order.currency))
                    .row("paid", date(language, paid))
                    .row("order", order.id.clone())
                    .button_url(subscriptions_url().await);
                deliver(db, &order.user_id, mail).await;
            }
            OrderProduct::PlusGift { user, months: length, note } => {
                let giver = super::account::person(db, &order.user_id).await.name;
                let mail = mail_for(db, user, "gift-received").await;
                let language = mail.language();
                let length = months(language, *length as i64);
                let note = note.as_deref().map(str::trim).unwrap_or_default();
                let gift_note = if note.is_empty() {
                    String::new()
                } else {
                    phrase_with(language, "gift_note", &[("giver", giver.as_str()), ("note", note)])
                };
                let pre_key = if note.is_empty() { "gift_pre" } else { "gift_pre_note" };
                let gift_pre = phrase_with(language, pre_key, &[("giver", giver.as_str()), ("months", length.as_str())]);
                let end = feather_end(db, user).await.map(|end| date(language, end)).unwrap_or_default();
                let mail = mail
                    .var("giver", giver)
                    .var("months", length)
                    .var("end", end)
                    .var("gift_note", gift_note)
                    .var("gift_pre", gift_pre)
                    .button_url(config().await.hosts.app);
                deliver(db, user, mail).await;
            }
            _ => {}
        }
    })
}

/// A monthly Feather payment went through
pub fn renewal_paid<'a>(db: &'a Database, order: &'a BillingOrder) -> BoxFuture<'a, ()> {
    Box::pin(async move {
        if !matches!(order.product, OrderProduct::Plus) || order.test {
            return;
        }
        let mail = mail_for(db, &order.user_id, "renewal").await;
        let language = mail.language();
        let paid = order.paid_at.unwrap_or_else(now_ms);
        let next = feather_end(db, &order.user_id).await.map(|end| date(language, end)).unwrap_or_default();
        let mail = mail
            .row("item", phrase(language, "item_feather"))
            .row("amount", money(language, order.amount as i64, &order.currency))
            .row("paid", date(language, paid))
            .row("next", next)
            .row("order", order.id.clone())
            .button_url(subscriptions_url().await);
        deliver(db, &order.user_id, mail).await;
    })
}

/// A monthly Feather payment failed: when Feather ends if it keeps failing
pub fn renewal_failed<'a>(db: &'a Database, order: &'a BillingOrder) -> BoxFuture<'a, ()> {
    Box::pin(async move {
        if !matches!(order.product, OrderProduct::Plus) || order.test {
            return;
        }
        let Some(end) = feather_end(db, &order.user_id).await else {
            return;
        };
        let mail = mail_for(db, &order.user_id, "payment-failed").await;
        let language = mail.language();
        let mail = mail
            .var("amount", money(language, order.amount as i64, &order.currency))
            .var("end", date(language, end))
            .button_url(subscriptions_url().await);
        deliver(db, &order.user_id, mail).await;
    })
}

/// The person cancelled their Feather: they keep it until `end_ms`
pub fn feather_cancelled<'a>(db: &'a Database, user_id: &'a str, end_ms: i64) -> BoxFuture<'a, ()> {
    Box::pin(async move {
        let mail = mail_for(db, user_id, "feather-cancelled").await;
        let language = mail.language();
        let mail = mail.var("end", date(language, end_ms)).var("end_short", date_short(language, end_ms));
        deliver(db, user_id, mail).await;
    })
}

/// The person's Feather has ended
pub fn feather_ended<'a>(db: &'a Database, user_id: &'a str) -> BoxFuture<'a, ()> {
    Box::pin(async move {
        let mail = mail_for(db, user_id, "feather-ended").await.button_url(subscriptions_url().await);
        deliver(db, user_id, mail).await;
    })
}
