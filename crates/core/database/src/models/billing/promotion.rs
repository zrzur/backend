//! Paid Discover placement: boosts that guarantee a place in the list and
//! the top row. Nothing here applies while billing is unavailable.

use std::collections::HashMap;

use iso8601_timestamp::Timestamp;
use redis_kiss::{
    get_connection,
    redis::{ExistenceCheck, SetExpiry, SetOptions},
    AsyncCommands,
};
use revolt_config::{config, FeaturesBilling};
use revolt_permissions::{calculate_server_permissions, ChannelPermission};
use revolt_result::{ErrorType, Result};

use crate::{
    epoch_ms, util::permissions::DatabasePermissionQuery, BillingOrder, Database,
    DiscoverPromotion, DiscoverRequestStatus, DiscoverRequestType, DiscoverWaitlistEntry,
    PromotionStat, PROMOTED_KIND,
};

/// What a server has running on Discover
#[derive(Default, Clone, Debug)]
pub struct ServerPromotion {
    /// Biggest running boost and when it ends
    pub boost: Option<(String, i64)>,
    /// Top-row place
    pub promoted: Option<DiscoverPromotion>,
}

/// Running promotions by server, as `viewer` sees them (`None`: signed
/// out). Empty while billing is unavailable, and on a production server
/// running the sandbox for everyone but its testers: test places never
/// show to the public.
pub async fn active_promotions(
    db: &Database,
    viewer: Option<&str>,
) -> Result<HashMap<String, ServerPromotion>> {
    let config = config().await;
    let billing = config.features.billing;
    let mut map: HashMap<String, ServerPromotion> = HashMap::new();
    if !billing.promotions_shown_to(config.production, viewer) {
        return Ok(map);
    }

    for item in db
        .fetch_active_promotions(epoch_ms(Timestamp::now_utc()))
        .await?
    {
        // sandbox places never show on a live server, nor live ones on a test server
        if !billing.counts(item.test) {
            continue;
        }
        let entry = map.entry(item.server_id.clone()).or_default();
        if item.kind == PROMOTED_KIND {
            if entry
                .promoted
                .as_ref()
                .is_none_or(|current| current.ends_at < item.ends_at)
            {
                entry.promoted = Some(item);
            }
        } else if let Some(rank) = billing.discover.boost_rank(&item.kind) {
            // only the biggest boost counts
            let bigger = entry.boost.as_ref().is_none_or(|(kind, _)| {
                billing.discover.boost_rank(kind).unwrap_or(0) < rank
            });
            if bigger {
                entry.boost = Some((item.kind.clone(), item.ends_at));
            }
        }
    }
    Ok(map)
}

/// Places of a tier (`Promoted` for the top row) per kind of listing
pub async fn promotion_capacity(kind: &str) -> usize {
    let billing = config().await.features.billing;
    if kind == PROMOTED_KIND {
        billing.discover.promoted_slots
    } else {
        billing.discover.boost_capacity(kind)
    }
}

/// Places taken right now, by tier, for servers or bots. Places are shared
/// by sandbox and live purchases, so both count; a place whose listing left
/// Discover doesn't (it is ended and refunded by `end_unlisted_promotions`).
pub async fn taken_places(db: &Database, target_kind: &str) -> Result<HashMap<String, usize>> {
    let mut taken: HashMap<String, usize> = HashMap::new();
    for item in db
        .fetch_active_promotions(epoch_ms(Timestamp::now_utc()))
        .await?
    {
        if item.target_kind == target_kind && target_listed(db, target_kind, &item.server_id).await? {
            *taken.entry(item.kind).or_default() += 1;
        }
    }
    Ok(taken)
}

/// Whether a server or bot is shown on Discover right now: a server that
/// is listed and open to join, a bot that is listed and public. A paid
/// place for anything else would show nothing.
pub async fn target_listed(db: &Database, target_kind: &str, target_id: &str) -> Result<bool> {
    let listed = if target_kind == "bot" {
        db.fetch_bot(target_id)
            .await
            .map(|bot| bot.discoverable && bot.public)
    } else {
        db.fetch_server(target_id).await.map(|server| server.is_listed())
    };
    match listed {
        Ok(listed) => Ok(listed),
        Err(error) if matches!(error.error_type, ErrorType::NotFound) => Ok(false),
        Err(error) => Err(error),
    }
}

/// Whether a promotion bought by `buyer_id` may still run: the listing is
/// on Discover and the buyer may still pay for it (can manage the server,
/// owns the bot), as when the order was made
pub async fn promotion_still_allowed(
    db: &Database,
    target_kind: &str,
    target_id: &str,
    buyer_id: &str,
) -> Result<bool> {
    if !target_listed(db, target_kind, target_id).await? {
        return Ok(false);
    }
    if target_kind == "bot" {
        return Ok(db.fetch_bot(target_id).await?.owner == buyer_id);
    }
    let server = db.fetch_server(target_id).await?;
    let user = match db.fetch_user(buyer_id).await {
        Ok(user) => user,
        Err(error) if matches!(error.error_type, ErrorType::NotFound) => return Ok(false),
        Err(error) => return Err(error),
    };
    let mut query = DatabasePermissionQuery::new(db, &user).server(&server);
    Ok(calculate_server_permissions(&mut query)
        .await
        .has_channel_permission(ChannelPermission::ManageServer))
}

/// Take a place of a tier for a server or bot, or add time to the one it
/// already has. Returns false when every place is taken.
pub async fn claim_promotion(
    db: &Database,
    target_kind: &str,
    target_id: &str,
    kind: &str,
    buyer_id: &str,
    days: u32,
    test: bool,
    order_id: &str,
) -> Result<bool> {
    let now_ms = epoch_ms(Timestamp::now_utc());
    let add_ms = days as i64 * 86_400_000;
    let capacity = promotion_capacity(kind).await;

    // the place it already holds, if any
    let current = db
        .fetch_active_promotions(now_ms)
        .await?
        .into_iter()
        .find(|item| {
            item.server_id == target_id
                && item.kind == kind
                && item.target_kind == target_kind
                && item.test == test
        })
        .map(|item| item.id);
    let candidates: Vec<String> = match current {
        Some(id) => vec![id],
        None => (0..capacity)
            .map(|n| crate::promotion_slot_id(target_kind, kind, n))
            .collect(),
    };

    for id in candidates {
        if db
            .purchase_promotion(crate::PromotionPurchase {
                id: &id,
                kind,
                target_kind,
                server_id: target_id,
                buyer_id,
                now_ms,
                add_ms,
                test,
                only_if_free: true,
                order_id,
            })
            .await?
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Start whoever waits in line while places are free, first come first
/// served. Entries for listings that left Discover are dropped (the place
/// would only show nothing).
pub async fn process_waitlist(db: &Database) -> Result<()> {
    let billing = config().await.features.billing;
    if !billing.available() {
        return Ok(());
    }
    let now = epoch_ms(Timestamp::now_utc());
    // whoever waited longer than promised gets their money back instead
    let max_wait = billing.discover.max_wait_days as i64 * DAY_MS;
    // places of listings that left Discover free up first
    if let Err(error) = end_unlisted_promotions(db).await {
        log::warn!("discover: ending places of unlisted listings failed: {error:?}");
    }
    let mut kept = vec![];
    for entry in db.fetch_waitlist().await? {
        if now - entry.created_at >= max_wait {
            if refund_entry(db, &entry, "no Discover place within the promised wait").await {
                continue;
            }
        } else if !promotion_still_allowed(db, &entry.target_kind, &entry.target_id, &entry.buyer_id)
            .await?
        {
            // nothing of it was used: all of it back, and out of the line
            if !refund_entry(db, &entry, "the listing left Discover while waiting").await {
                log::warn!("discover waitlist: {} waits for a refund", entry.order_id);
            }
            // never placed while it isn't listed
            continue;
        }
        kept.push(entry);
    }

    let mut full: Vec<(String, String)> = vec![];
    for entry in kept {
        let key = (entry.target_kind.clone(), entry.kind.clone());
        if full.contains(&key) {
            continue;
        }
        if claim_promotion(
            db,
            &entry.target_kind,
            &entry.target_id,
            &entry.kind,
            &entry.buyer_id,
            entry.days,
            entry.test,
            &entry.order_id,
        )
        .await?
        {
            db.delete_waitlist_entry(&entry.id).await?;
        } else {
            // everyone behind waits too
            full.push(key);
        }
    }
    Ok(())
}

/// Refund in full a paid place still waiting in line (its turn didn't come
/// within `max_wait_days`, or its listing left Discover); its line entry
/// goes with it. A refund the provider refuses is tried again at most once
/// an hour. True when it is done.
async fn refund_entry(db: &Database, entry: &DiscoverWaitlistEntry, reason: &str) -> bool {
    if let Ok(mut redis) = get_connection().await {
        let key = format!("discover:late-refund:{}", entry.order_id);
        let first: Option<String> = redis
            .set_options(
                &key,
                1,
                SetOptions::default()
                    .conditional_set(ExistenceCheck::NX)
                    .with_expiration(SetExpiry::EX(60 * 60)),
            )
            .await
            .unwrap_or(None);
        if first.is_none() {
            return false;
        }
    }
    match crate::request_refund(
        db,
        &entry.order_id,
        None,
        Some(true),
        "system",
        reason,
    )
    .await
    {
        Ok(_) => {
            // the refund takes the line entry back; make sure it's gone
            let _ = db.delete_waitlist_entry(&entry.id).await;
            true
        }
        Err(error) => {
            log::warn!(
                "discover waitlist: refund of {} failed: {error:?}",
                entry.order_id
            );
            false
        }
    }
}

const DAY_MS: i64 = 86_400_000;

/// End the places of servers and bots that are no longer shown on Discover
/// (taken off by moderators or a safety action, withdrawn, locked, set to
/// approval, made private), so they stop taking places. The unused share
/// of every order still on the place is refunded, unless the owner took
/// their own listing off (`refund_on_unlisting`). A refund that fails is
/// left as a billing issue for staff; the place ends either way.
pub async fn end_unlisted_promotions(db: &Database) -> Result<()> {
    let billing = config().await.features.billing;
    let now = epoch_ms(Timestamp::now_utc());
    for item in db.fetch_active_promotions(now).await? {
        if target_listed(db, &item.target_kind, &item.server_id).await? {
            continue;
        }
        let refund = refund_on_unlisting(db, &item).await?;
        if !db.end_promotion(&item.id, now).await? {
            // ended meanwhile (another worker): it refunds
            continue;
        }
        let mut orders = vec![];
        for order_id in &item.orders {
            if let Ok(order) = db.fetch_order(order_id).await {
                orders.push(order);
            }
        }
        for (order, amount) in unused_shares(&orders, &billing, item.ends_at, now) {
            crate::audit(
                db,
                "system",
                "discover.place_ended",
                Some(&order.id),
                Some(&order.user_id),
                Some(format!(
                    "listing left Discover; unused {amount} {}{}",
                    order.currency,
                    if refund { "" } else { ", not refunded (owner's own unlisting)" }
                )),
            )
            .await;
            if !refund || amount == 0 {
                continue;
            }
            if let Err(error) = crate::request_refund(
                db,
                &order.id,
                Some(amount),
                Some(false),
                "system",
                "the listing left Discover: unused share",
            )
            .await
            {
                log::warn!("discover: refund of {} failed: {error:?}", order.id);
                crate::save_issue(
                    db,
                    "discover_unlisted_refund",
                    Some(&order),
                    format!(
                        "the listing left Discover; refund {amount} {} by hand ({:?})",
                        order.currency, error.error_type
                    ),
                    false,
                )
                .await;
            }
        }
    }
    Ok(())
}

/// Whether the unused share of a place is refunded when its listing leaves
/// Discover: always when moderators or a safety action took it off; not
/// when the owner took their own listing off and is the one who paid
/// (their own withdrawal from Discover). A bot is only ever bought by its
/// owner.
async fn refund_on_unlisting(db: &Database, item: &DiscoverPromotion) -> Result<bool> {
    let request_type = if item.target_kind == "bot" {
        DiscoverRequestType::Bot
    } else {
        DiscoverRequestType::Server
    };
    if let Ok(request) = db
        .fetch_discover_request_by_item_id(request_type, &item.server_id)
        .await
    {
        if matches!(request.status, DiscoverRequestStatus::Removed(_)) {
            return Ok(true);
        }
    }
    let owner = if item.target_kind == "bot" {
        db.fetch_bot(&item.server_id).await.ok().map(|bot| bot.owner)
    } else {
        db.fetch_server(&item.server_id).await.ok().map(|server| server.owner)
    };
    Ok(match owner {
        // gone: deleting frees the place on its own (nothing reaches here)
        None => false,
        Some(owner) => owner != item.buyer_id,
    })
}

/// The unused share of each order whose time is on a place that ends at
/// `ends_at`, worked out at `now`: the orders' days were added one after
/// the other, so the last order owns the last days. Amounts are what is
/// left to refund of each order, pro rata, rounded down.
pub fn unused_shares<'a>(
    orders: &'a [BillingOrder],
    billing: &FeaturesBilling,
    ends_at: i64,
    now: i64,
) -> Vec<(&'a BillingOrder, u32)> {
    let mut cursor = ends_at;
    let mut shares = vec![];
    for order in orders.iter().rev() {
        let period = crate::promotion_days_of(&order.product, billing).max(1) as i64 * DAY_MS;
        let start = cursor - period;
        cursor = start;
        let remaining = order.amount.saturating_sub(order.amount_refunded);
        shares.push((order, crate::withdrawal_refund(remaining, period, start, now)));
    }
    shares.reverse();
    shares
}

/// When a purchase made now would start (milliseconds), first come first
/// served: `frees_at` is when each place of the tier frees up (`now` or
/// earlier for a free one) and `line_days` the days bought by everyone
/// already waiting, in order. `None`: the tier has no places at all.
pub fn projected_start(frees_at: &[i64], line_days: &[u32], now: i64) -> Option<i64> {
    if frees_at.is_empty() {
        return None;
    }
    let mut places: Vec<i64> = frees_at.iter().map(|at| (*at).max(now)).collect();
    for days in line_days {
        let (index, start) = places
            .iter()
            .copied()
            .enumerate()
            .min_by_key(|(_, at)| *at)?;
        places[index] = start + *days as i64 * DAY_MS;
    }
    places.into_iter().min()
}

/// When a purchase of a tier for this server or bot would start if bought
/// now (milliseconds). Adding time to a place it already holds starts at
/// once. `None`: the tier has no places on sale.
pub async fn projected_start_of(
    db: &Database,
    target_kind: &str,
    target_id: &str,
    kind: &str,
) -> Result<Option<i64>> {
    let billing = config().await.features.billing;
    let now = epoch_ms(Timestamp::now_utc());
    let capacity = promotion_capacity(kind).await;
    if capacity == 0 {
        return Ok(None);
    }
    // places are shared by sandbox and live purchases
    let mut held: HashMap<String, DiscoverPromotion> = HashMap::new();
    for item in db.fetch_active_promotions(now).await? {
        if item.kind == kind
            && item.target_kind == target_kind
            && target_listed(db, target_kind, &item.server_id).await?
        {
            held.insert(item.id.clone(), item);
        }
    }
    let test = billing.new_test_flag();
    if held
        .values()
        .any(|item| item.server_id == target_id && item.test == test)
    {
        return Ok(Some(now));
    }
    // only the numbered places are ever handed out (see claim_promotion)
    let frees_at: Vec<i64> = (0..capacity)
        .map(|n| {
            held.get(&crate::promotion_slot_id(target_kind, kind, n))
                .map(|item| item.ends_at)
                .unwrap_or(now)
        })
        .collect();
    let line_days: Vec<u32> = db
        .fetch_waitlist()
        .await?
        .into_iter()
        .filter(|entry| entry.target_kind == target_kind && entry.kind == kind)
        .map(|entry| entry.days)
        .collect();
    Ok(projected_start(&frees_at, &line_days, now))
}

/// Where a server or bot stands in line, by tier: (position from 1, people
/// in line for that tier)
pub async fn waitlist_positions(
    db: &Database,
    target_kind: &str,
    target_id: &str,
) -> Result<(HashMap<String, (usize, usize)>, HashMap<String, usize>)> {
    let mut mine: HashMap<String, (usize, usize)> = HashMap::new();
    let mut lengths: HashMap<String, usize> = HashMap::new();
    for entry in db.fetch_waitlist().await? {
        if entry.target_kind != target_kind {
            continue;
        }
        let length = lengths.entry(entry.kind.clone()).or_default();
        *length += 1;
        if entry.target_id == target_id {
            mine.entry(entry.kind.clone()).or_insert((*length, 0));
        }
    }
    for (kind, (_, total)) in mine.iter_mut() {
        *total = lengths.get(kind).copied().unwrap_or_default();
    }
    Ok((mine, lengths))
}

/// Count a view, click or join for a server in the top row. Each person
/// counts once a day per kind, so reloading doesn't inflate the numbers.
pub async fn record_promotion_event(
    db: &Database,
    server_id: &str,
    user_id: &str,
    stat: PromotionStat,
) -> Result<()> {
    let Some(promoted) = active_promotions(db, Some(user_id))
        .await?
        .remove(server_id)
        .and_then(|promotion| promotion.promoted)
    else {
        return Ok(());
    };

    // without the dedupe store nothing is counted rather than overcounted
    let Ok(mut redis) = get_connection().await else {
        return Ok(());
    };
    let key = format!("promo:{}:{}:{}:{}", stat.field(), promoted.id, promoted.started_at, user_id);
    let first: Option<String> = redis
        .set_options(
            &key,
            1,
            SetOptions::default()
                .conditional_set(ExistenceCheck::NX)
                .with_expiration(SetExpiry::EX(60 * 60 * 24)),
        )
        .await
        .unwrap_or(None);
    if first.is_some() {
        db.increment_promotion_stat(&promoted.id, stat).await?;
    }
    Ok(())
}

fn browser_day_key(days_ago: i64) -> String {
    let day = epoch_ms(Timestamp::now_utc()) / 86_400_000 - days_ago;
    format!("discover:browsers:{day}")
}

/// Remember that a signed-in person browsed Discover today
pub async fn note_discover_browser(user_id: &str) {
    let Ok(mut redis) = get_connection().await else {
        return;
    };
    let key = browser_day_key(0);
    let _: std::result::Result<(), _> = redis.pfadd(&key, user_id).await;
    let _: std::result::Result<(), _> = redis.expire(&key, 60 * 60 * 24 * 8).await;
}

/// Different signed-in people who browsed Discover in the last 7 days
pub async fn weekly_discover_browsers() -> u64 {
    let Ok(mut redis) = get_connection().await else {
        return 0;
    };
    let keys: Vec<String> = (0..7).map(browser_day_key).collect();
    redis.pfcount(keys).await.unwrap_or(0)
}

/// How far the paid top row turns this hour: every place leads the row
/// equally often, and everyone sees the same order within an hour (no
/// profiling, nothing personal). `len` places, `now` in milliseconds.
pub fn top_row_turn(len: usize, now: i64) -> usize {
    if len == 0 {
        return 0;
    }
    (now.max(0) / 3_600_000) as usize % len
}

#[cfg(test)]
mod line_tests {
    use super::{projected_start, DAY_MS};

    const NOW: i64 = 1_000 * DAY_MS;

    #[test]
    fn no_places_means_nothing_on_sale() {
        assert_eq!(projected_start(&[], &[], NOW), None);
        assert_eq!(projected_start(&[], &[7, 7], NOW), None);
    }

    #[test]
    fn a_free_place_starts_now() {
        assert_eq!(projected_start(&[NOW - 5, NOW + DAY_MS], &[], NOW), Some(NOW));
    }

    #[test]
    fn full_places_start_when_the_first_frees_up() {
        let frees = [NOW + 3 * DAY_MS, NOW + DAY_MS];
        assert_eq!(projected_start(&frees, &[], NOW), Some(NOW + DAY_MS));
    }

    #[test]
    fn everyone_in_line_goes_first() {
        // 4 free places, 1000 people waiting for 7 days each: 250 rounds
        let frees = [NOW; 4];
        let line = vec![7u32; 1000];
        assert_eq!(projected_start(&frees, &line, NOW), Some(NOW + 250 * 7 * DAY_MS));
        // 2 places, three waiting for 1, 3 and 7 days
        let start = projected_start(&[NOW, NOW], &[1, 3, 7], NOW).unwrap();
        // first place: 1 day then 7 days; second: 3 days -> next at day 3
        assert_eq!(start, NOW + 3 * DAY_MS);
    }
}

#[cfg(test)]
mod top_row_tests {
    use super::top_row_turn;

    #[test]
    fn every_place_leads_in_turn() {
        assert_eq!(top_row_turn(0, 123), 0);
        let hour = 3_600_000;
        let leads: Vec<usize> = (0..8).map(|h| top_row_turn(4, h * hour + 5)).collect();
        assert_eq!(leads, vec![0, 1, 2, 3, 0, 1, 2, 3]);
        // the same within an hour
        assert_eq!(top_row_turn(3, 10 * hour), top_row_turn(3, 10 * hour + hour - 1));
    }
}

#[cfg(test)]
mod unlisting_tests {
    use revolt_config::FeaturesBilling;
    use revolt_models::v0::OrderProduct;

    use super::{unused_shares, DAY_MS};
    use crate::BillingOrder;

    fn top_row(id: &str, days: u32, amount: u32) -> BillingOrder {
        BillingOrder::new(
            id.into(),
            "u".into(),
            OrderProduct::DiscoverPromoted {
                server: "s".into(),
                days: Some(days),
            },
            amount,
            "USD".into(),
            "test",
            true,
        )
    }

    fn billing() -> FeaturesBilling {
        let mut billing = FeaturesBilling::default();
        billing.discover.promotion_days = 7;
        billing.discover.top_row = vec![
            revolt_config::TopRowOption { days: 1, price: 100 },
            revolt_config::TopRowOption { days: 7, price: 700 },
        ];
        billing
    }

    #[test]
    fn the_last_order_owns_the_last_days() {
        let b = billing();
        let now = 100 * DAY_MS;
        // 7 days bought, then 1 more: ends 8 days after the start
        let orders = vec![top_row("first", 7, 700), top_row("second", 1, 100)];
        // two days in: 5 of the first order's 7 days and all of the second left
        let shares = unused_shares(&orders, &b, now + 6 * DAY_MS, now);
        let amounts: Vec<(&str, u32)> =
            shares.iter().map(|(order, amount)| (order.id.as_str(), *amount)).collect();
        assert_eq!(amounts, vec![("first", 500), ("second", 100)]);
        // seven and a half days in: only half of the second order is left
        let shares = unused_shares(&orders, &b, now + DAY_MS / 2, now);
        assert_eq!(shares[0].1, 0);
        assert_eq!(shares[1].1, 50);
        // money already given back isn't given twice
        let mut partly = top_row("partly", 7, 700);
        partly.amount_refunded = 350;
        let shares = unused_shares(std::slice::from_ref(&partly), &b, now + 7 * DAY_MS, now);
        assert_eq!(shares[0].1, 350);
    }
}
