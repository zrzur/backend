//! Paid Discover placement for servers and bots: boosts and the top row.
//! Bought with orders (`orders.rs`); this shows where a listing stands,
//! the places left in each tier and the line for full tiers.
//!
//! Only people who can manage a server (or own a bot) may see its numbers
//! or pay for it, and only listings moderators approved for Discover can be
//! promoted, so paying never skips moderation. A listing that stops being
//! listed (locked, taken off Discover, deleted) stops showing and frees its
//! place: a paid order still waiting in line is refunded in full, a running
//! place ends with its unused share refunded, unless the owner took their
//! own listing off (`revolt_database::end_unlisted_promotions`).

use iso8601_timestamp::Timestamp;
use revolt_config::{config, BillingMode};
use revolt_database::{
    active_promotions, epoch_ms, from_epoch_ms, projected_start_of, promotion_capacity,
    taken_places,
    waitlist_positions, weekly_discover_browsers, Database, User, PROMOTED_KIND,
};
use revolt_models::v0;
use revolt_result::{create_error, Result};
use rocket::{serde::json::Json, State};

use super::orders::{listed_own_bot, managed_server};
use crate::routes::discover::listing::{ranked_bots, ranked_servers};

/// What is being promoted
struct Target {
    kind: &'static str,
    id: String,
    approved: bool,
    /// members (servers) or servers it is in (bots)
    size: u32,
    min_size: u32,
}

/// `preview`: a Zrzur Staff member looking while the store is closed to
/// everyone else (shown as available; checkout follows the mode)
async fn status_of(
    db: &Database,
    target: Target,
    mode: BillingMode,
    preview: bool,
    viewer: &str,
) -> Result<v0::DiscoverPromotionStatus> {
    let billing = config().await.features.billing;
    let discover = &billing.discover;
    let now = epoch_ms(Timestamp::now_utc());
    let latest = now + discover.max_wait_days as i64 * 86_400_000;

    let ranked_ids: Vec<String> = if target.kind == "bot" {
        ranked_bots(db, None, Some(viewer)).await?.into_iter().map(|card| card.id).collect()
    } else {
        ranked_servers(db, None, Some(viewer)).await?.into_iter().map(|card| card.id).collect()
    };
    let rank = ranked_ids
        .iter()
        .position(|id| id == &target.id)
        .map(|index| index as u32 + 1);
    let fallback = ranked_ids.len() as u32 + 1;

    let mine = active_promotions(db, Some(viewer))
        .await?
        .remove(&target.id)
        .unwrap_or_default();
    let taken = taken_places(db, target.kind).await?;
    let (positions, lengths) = waitlist_positions(db, target.kind, &target.id).await?;

    let mut boosts = vec![];
    for tier in &discover.boosts {
        let starts_at = projected_start_of(db, target.kind, &target.id, &tier.kind).await?;
        boosts.push(v0::DiscoverBoostOffer {
            starts_at: starts_at.map(from_epoch_ms),
            too_long: starts_at.is_some_and(|at| at > latest),
            kind: tier.kind.clone(),
            price: tier.price,
            guarantee: tier.guarantee as u32,
            projected_rank: rank.unwrap_or(fallback).min(tier.guarantee as u32),
            capacity: promotion_capacity(&tier.kind).await as u32,
            taken: taken.get(&tier.kind).copied().unwrap_or_default() as u32,
            waiting: lengths.get(&tier.kind).copied().unwrap_or_default() as u32,
            position: positions.get(&tier.kind).map(|(position, _)| *position as u32),
        });
    }

    let promoted_taken = taken.get(PROMOTED_KIND).copied().unwrap_or_default();
    let promoted_starts_at = projected_start_of(db, target.kind, &target.id, PROMOTED_KIND).await?;
    Ok(v0::DiscoverPromotionStatus {
        promoted_starts_at: promoted_starts_at.map(from_epoch_ms),
        promoted_too_long: promoted_starts_at.is_some_and(|at| at > latest),
        max_wait_days: discover.max_wait_days,
        target_kind: target.kind.to_string(),
        available: mode.active() || preview,
        checkout_available: mode.checkout_open(),
        test_mode: mode.active() && !mode.live(),
        currency: billing.currency.clone(),
        days: discover.promotion_days,
        approved: target.approved,
        listed: rank.is_some(),
        rank,
        member_count: target.size,
        min_members: target.min_size,
        boost: mine.boost.as_ref().map(|(kind, ends_at)| v0::DiscoverActiveBoost {
            kind: kind.clone(),
            ends_at: from_epoch_ms(*ends_at),
        }),
        boosts,
        promoted: mine
            .promoted
            .filter(|item| item.ends_at > now)
            .map(|item| v0::DiscoverPromotedStats {
                started_at: from_epoch_ms(item.started_at),
                ends_at: from_epoch_ms(item.ends_at),
                views: item.views.max(0) as u64,
                clicks: item.clicks.max(0) as u64,
                joins: item.joins.max(0) as u64,
            }),
        promoted_price: discover
            .top_row_option(None)
            .map(|option| option.price)
            .unwrap_or(discover.promoted_price),
        promoted_durations: discover
            .top_row_options()
            .into_iter()
            .map(|option| v0::PromotionDuration {
                days: option.days,
                price: option.price,
            })
            .collect(),
        promoted_slots: discover.promoted_slots as u32,
        promoted_open: discover.promoted_slots.saturating_sub(promoted_taken) as u32,
        promoted_waiting: lengths.get(PROMOTED_KIND).copied().unwrap_or_default() as u32,
        promoted_position: positions
            .get(PROMOTED_KIND)
            .map(|(position, _)| *position as u32),
        weekly_browsers: if billing.available() || preview {
            weekly_discover_browsers().await
        } else {
            0
        },
    })
}

/// # Discover promotion of a server
///
/// Where a server stands on Discover, the places left in each tier and the
/// line for full ones. For people who can manage the server.
#[openapi(tag = "Billing")]
#[get("/discover/<id>")]
pub async fn promotion_status(
    db: &State<Database>,
    user: User,
    id: &str,
) -> Result<Json<v0::DiscoverPromotionStatus>> {
    if user.bot.is_some() {
        return Err(create_error!(IsBot));
    }
    let server = managed_server(db, &user, id).await?;
    let billing = config().await.features.billing;
    let target = Target {
        kind: "server",
        id: server.id.clone(),
        approved: server.discoverable,
        size: server.get_approximate_member_count(db).await as u32,
        min_size: if billing.available() {
            billing.discover.min_members as u32
        } else {
            0
        },
    };
    // a sandbox on production is open only to its testers
    let mode = billing.mode_for(config().await.production, &user.id);
    let preview = !mode.active() && user.staff_plus().await;
    Ok(Json(status_of(db, target, mode, preview, &user.id).await?))
}

/// # Discover promotion of a bot
///
/// The same as for servers, for a bot you own.
#[openapi(tag = "Billing")]
#[get("/discover/bots/<id>")]
pub async fn bot_promotion_status(
    db: &State<Database>,
    user: User,
    id: &str,
) -> Result<Json<v0::DiscoverPromotionStatus>> {
    if user.bot.is_some() {
        return Err(create_error!(IsBot));
    }
    // owner check first, approval is shown rather than refused
    let bot = db.fetch_bot(id).await?;
    if bot.owner != user.id {
        return Err(create_error!(NotFound));
    }
    let approved = listed_own_bot(db, &user, id).await.is_ok();
    let target = Target {
        kind: "bot",
        id: bot.id.clone(),
        approved,
        size: db.fetch_server_count(&bot.id).await.unwrap_or(0) as u32,
        min_size: 0,
    };
    let config = config().await;
    let mode = config.features.billing.mode_for(config.production, &user.id);
    let preview = !mode.active() && user.staff_plus().await;
    Ok(Json(status_of(db, target, mode, preview, &user.id).await?))
}
