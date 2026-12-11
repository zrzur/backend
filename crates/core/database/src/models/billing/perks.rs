//! Feature limits by Wings level (proposal 0007). Every number is in the
//! config: `[features.billing.free]` and each `[[features.billing.levels]]`
//! entry, by key. With the store closed every server gets level 3. Losing a
//! level never deletes anything; the parts above the level stop working
//! until it is back.
//!
//! A feature adds a key by writing its free value under
//! `[features.billing.free]` and its raised value in the level entry that
//! raises it (Revolt.toml), then reads it with [`server_limits`] and
//! `PerkLimits::{flag, count, size, list, allows}`. Over a limit it answers
//! [`level_required`] (or [`require_perk`] does both).

use revolt_config::{config, PerkLimits, PerkValue};
use revolt_models::v0;
use revolt_result::{Error, Result};

use crate::{server_supercharge_level, Server};

/// The limits a server has right now, with the level they come from
pub async fn server_limits(server: &Server) -> (usize, PerkLimits) {
    let level = server_supercharge_level(server).await;
    config().await.features.billing.server_limits(level)
}

/// The limits as the clients read them, with the perks the server chose,
/// the active ones, the catalog and how its Wings are split (proposal 0025)
pub async fn server_perks(server: &Server) -> v0::ServerPerks {
    let (level, limits) = server_limits(server).await;
    let top = top_limits().await;
    let mut perks = perks_of(level, &limits, &top);
    let billing = config().await.features.billing;
    let active = crate::server_active_perks(server).await;
    let count = server
        .supercharge
        .as_ref()
        .map(|state| state.count)
        .unwrap_or_default();
    let used: usize = if billing.available() {
        active
            .iter()
            .filter_map(|perk| billing.perk_wings(perk))
            .sum()
    } else {
        0
    };
    let used = (used as u32).min(count);
    perks.chosen = server.perks.clone();
    perks.active = active;
    perks.catalog = billing
        .perk_prices()
        .into_iter()
        .map(|price| v0::ServerPerkInfo {
            badges: v0::server_perk_badges(&price.id)
                .into_iter()
                .map(|badge| badge.to_string())
                .collect(),
            wings: price.wings as u32,
            id: price.id,
        })
        .collect();
    perks.wings = v0::ServerWingsSplit {
        count,
        used,
        free: count - used,
    };
    perks
}

/// The limits at the highest level (level 3, or the top configured one)
pub async fn top_limits() -> PerkLimits {
    let billing = config().await.features.billing;
    billing.limits_at(billing.levels.len().max(3))
}

fn values(limits: &PerkLimits) -> std::collections::BTreeMap<String, v0::PerkValue> {
    limits
        .0
        .iter()
        .map(|(key, value)| {
            let value = match value {
                PerkValue::Flag(on) => v0::PerkValue::Flag(*on),
                PerkValue::Count(n) => v0::PerkValue::Count(*n),
                PerkValue::List(items) => v0::PerkValue::List(items.clone()),
            };
            (key.clone(), value)
        })
        .collect()
}

/// The client form of a set of limits, with the highest level's
pub fn perks_of(level: usize, limits: &PerkLimits, top: &PerkLimits) -> v0::ServerPerks {
    v0::ServerPerks {
        level: level as u32,
        limits: values(limits),
        top: values(top),
        chosen: vec![],
        active: vec![],
        catalog: vec![],
        wings: Default::default(),
    }
}

/// `LevelRequired` for a feature: the lowest level whose limits pass
/// `allowed` (the highest level when none does)
pub async fn level_required(feature: &str, allowed: impl Fn(&PerkLimits) -> bool) -> Error {
    let billing = config().await.features.billing;
    let level = billing
        .level_allowing(allowed)
        .unwrap_or_else(|| billing.levels.len().max(3));
    create_error!(LevelRequired {
        level,
        feature: feature.to_string()
    })
}

/// Ok when the server's limits pass `allowed`, else `LevelRequired` for
/// `feature`
pub async fn require_perk(
    server: &Server,
    feature: &str,
    allowed: impl Fn(&PerkLimits) -> bool,
) -> Result<()> {
    let (_, limits) = server_limits(server).await;
    if allowed(&limits) {
        Ok(())
    } else {
        Err(level_required(feature, allowed).await)
    }
}
