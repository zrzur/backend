//! Paid Discover placement: boosts that guarantee a place in the list and
//! the top row. Nothing here applies while billing is unavailable.

use std::collections::HashMap;

use iso8601_timestamp::Timestamp;
use redis_kiss::{
    get_connection,
    redis::{ExistenceCheck, SetExpiry, SetOptions},
    AsyncCommands,
};
use revolt_config::config;
use revolt_result::Result;

use crate::{
    epoch_ms, Database, DiscoverPromotion, DiscoverWaitlistEntry, PromotionStat, PROMOTED_KIND,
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

/// Places taken right now, by tier, for servers or bots
pub async fn taken_places(db: &Database, target_kind: &str) -> Result<HashMap<String, usize>> {
    let billing = config().await.features.billing;
    let mut taken: HashMap<String, usize> = HashMap::new();
    for item in db
        .fetch_active_promotions(epoch_ms(Timestamp::now_utc()))
        .await?
    {
        if item.target_kind == target_kind && billing.counts(item.test) {
            *taken.entry(item.kind).or_default() += 1;
        }
    }
    Ok(taken)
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
            item.server_id == target_id && item.kind == kind && item.target_kind == target_kind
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
    let mut kept = vec![];
    for entry in db.fetch_waitlist().await? {
        if now - entry.created_at >= max_wait && refund_late_entry(db, &entry).await {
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

/// Refund in full a paid place whose turn didn't come within
/// `max_wait_days`; its line entry goes with it. A refund the provider
/// refuses is tried again at most once an hour. True when it is done.
async fn refund_late_entry(db: &Database, entry: &DiscoverWaitlistEntry) -> bool {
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
        "no Discover place within the promised wait",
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
    let held: HashMap<String, DiscoverPromotion> = db
        .fetch_active_promotions(now)
        .await?
        .into_iter()
        .filter(|item| {
            item.kind == kind && item.target_kind == target_kind && billing.counts(item.test)
        })
        .map(|item| (item.id.clone(), item))
        .collect();
    if held.values().any(|item| item.server_id == target_id) {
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
        .filter(|entry| {
            entry.target_kind == target_kind && entry.kind == kind && billing.counts(entry.test)
        })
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
