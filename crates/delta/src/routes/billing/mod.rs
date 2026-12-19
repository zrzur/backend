//! The member subscription, feathers (server supercharges), gifts and
//! Discover promotion.
//!
//! Everything bought goes through orders (`orders.rs`), paid at a payment
//! provider's hosted checkout and confirmed by the provider
//! (`webhook.rs`). Staff tools are in `admin.rs`. Billing modes and the
//! live gate are in `revolt_config::BillingMode`: with billing off every
//! route here except the plan listing refuses, and while live payments are
//! not open nobody can start a purchase. Staff grants are the exception:
//! while `grants` is on, what someone was given can be seen and placed
//! (overview, badge, placing feathers, a server's level) with the store
//! off; nothing can be bought, gifted, cancelled or resumed.

use std::collections::HashMap;

use iso8601_timestamp::Timestamp;
use revolt_config::{config, FeaturesBilling, FeaturesLimits};
use revolt_database::{
    audit, catalog, soundboard_limit, sync_subscription, sync_wings_target, Database, User,
    WingsTarget, GIFT_MONTHS,
};
use revolt_models::v0;
use revolt_result::{create_error, Result};
use revolt_rocket_okapi::revolt_okapi::openapi3::OpenApi;
use rocket::{serde::json::Json, Route, State};
use validator::Validate;

mod admin;
mod gifts;
mod orders;
mod promote;
mod webhook;

#[cfg(test)]
mod tests;

pub fn routes() -> (Vec<Route>, OpenApi) {
    let (mut routes, mut spec) = openapi_get_routes_spec![
        orders::create_order,
        orders::pay_order,
        orders::fetch_order,
        orders::cancel_order,
        orders::withdraw_order,
        orders::list_orders,
        orders::billing_portal,
        gifts::list_gifts,
        gifts::lookup_gift,
        gifts::redeem_gift_from_body,
        gifts::fetch_gift,
        gifts::redeem_gift,
        promote::promotion_status,
        promote::bot_promotion_status,
        admin::summary,
        admin::orders,
        admin::order,
        admin::audit_log,
        admin::refund,
        admin::deliver,
        admin::webhooks,
        admin::retry_webhook,
        admin::reconcile_now,
        admin::issues,
        admin::grant,
        plans,
        overview,
        edit_plus,
        apply_supercharge,
        edit_supercharge,
        server_supercharges,
        team_supercharges,
        entitlements
    ];
    // signed by the provider, not a client route: kept out of the API docs
    routes.extend(rocket::routes![webhook::provider_webhook]);
    // gift codes in the path: still served for one release, marked
    // deprecated in the API docs (the code now goes in the body)
    for (path, method) in gifts::DEPRECATED_PATHS {
        if let Some(item) = spec.paths.get_mut(path) {
            let operation = match method {
                "get" => item.get.as_mut(),
                _ => item.post.as_mut(),
            };
            if let Some(operation) = operation {
                operation.deprecated = true;
            }
        }
    }
    (routes, spec)
}

fn validated<T: Validate>(data: T) -> Result<T> {
    data.validate().map_err(|error| revolt_database::util::validation::validation_failed(&error))?;
    Ok(data)
}

/// Billing settings, if purchases can be made
async fn billing() -> Result<FeaturesBilling> {
    let billing = config().await.features.billing;
    if billing.available() {
        Ok(billing)
    } else {
        Err(create_error!(FeatureDisabled {
            feature: "billing".to_string()
        }))
    }
}

/// Billing settings, if perks can apply: the store is on, or staff grants
/// work while it is off, or the person has Plus with the Zrzur Staff badge.
/// For seeing and placing what someone has, never for buying.
async fn perks(user: &User) -> Result<FeaturesBilling> {
    let billing = config().await.features.billing;
    if billing.perks_on() || user.staff_plus().await {
        Ok(billing)
    } else {
        Err(create_error!(FeatureDisabled {
            feature: "billing".to_string()
        }))
    }
}

fn not_bot(user: &User) -> Result<()> {
    if user.bot.is_some() {
        Err(create_error!(IsBot))
    } else {
        Ok(())
    }
}

/// What a plan allows; `reminders` and `voice_clips` come from their own
/// features, since they are not part of the upload and call limits
fn plan_limits(limits: &FeaturesLimits, reminders: usize, voice_clips: u32) -> v0::PlanLimits {
    v0::PlanLimits {
        servers: limits.servers as u32,
        reminders: reminders as u32,
        voice_clips,
        message_length: limits.message_length as u32,
        attachments: limits
            .file_upload_size_limit
            .get("attachments")
            .copied()
            .unwrap_or_default() as u64,
        bots: limits.bots as u32,
        video_resolution: limits.video_resolution,
        video_framerate: limits.video_framerate,
    }
}

/// # Plans
///
/// Prices and perks of Plus and supercharges. `available` is false when
/// purchases can't be made.
#[openapi(tag = "Billing")]
#[get("/plans")]
pub async fn plans(
    db: &State<Database>,
    user: User,
    country: crate::util::request_country::RequestCountry,
) -> Result<Json<v0::BillingPlans>> {
    let config = config().await;
    // prices by country (P7-06): what this buyer would pay now
    let (country, percent) = crate::util::request_country::buyer_share(db, &user.id, &country).await;
    let share = |amount: u32| revolt_database::scaled(amount, percent);
    let billing = &config.features.billing;
    let free = &config.features.limits.default;
    let plus = config.features.limits.roles.get("plus").unwrap_or(free);
    let saved = &config.features.saved_reminders;
    // (free, Plus); none while reminders are off
    let reminders = if saved.enabled {
        (saved.max_active, saved.max_active_plus.max(saved.max_active))
    } else {
        (0, 0)
    };
    let capture = &config.features.voice_capture;
    // (free, Plus); none while voice clips are off
    let clips = if config.features.voice_clips_enabled {
        (capture.clips_per_month, capture.clips_per_month_plus)
    } else {
        (0, 0)
    };

    // a sandbox on production is open only to its testers
    let mode = billing.mode_for(config.production, &user.id);
    // Zrzur Staff see the whole store while it is closed to everyone else
    // (nothing can be bought: checkout follows the mode)
    let preview = !mode.active() && user.staff_plus().await;
    Ok(Json(v0::BillingPlans {
        available: mode.active() || preview,
        perks_available: billing.perks_on() || preview,
        checkout_available: mode.checkout_open(),
        mode: mode.name().to_string(),
        // the preferred provider (kept for older apps)
        provider: if mode.uses_provider() {
            billing
                .ready_provider_names()
                .first()
                .map(|name| name.to_string())
                .unwrap_or_default()
        } else if mode.active() {
            "test".to_string()
        } else {
            String::new()
        },
        providers: if mode.uses_provider() {
            billing
                .ready_provider_names()
                .into_iter()
                .map(str::to_string)
                .collect()
        } else if mode.active() {
            vec!["test".to_string()]
        } else {
            vec![]
        },
        portal_available: mode.uses_provider(),
        products: if mode.active() || preview {
            catalog(billing)
                .into_iter()
                .map(|mut product| {
                    // gifts and Discover places: always the base price
                    if revolt_database::regional_share_applies(&product.id) {
                        product.price = share(product.price);
                    }
                    product
                })
                .collect()
        } else {
            vec![]
        },
        test_mode: mode.active() && !mode.live(),
        currency: billing.currency.clone(),
        plus_price: share(billing.plus_price),
        plus_yearly_price: if billing.plus_yearly_price == 0 {
            0
        } else {
            share(billing.plus_yearly_price)
        },
        supercharge_price: share(billing.supercharge_price),
        gift_plus_price: billing.plus_price,
        gift_supercharge_price: billing.supercharge_price,
        country,
        price_percent: percent,
        plus_free_supercharges: billing.plus_free_supercharges as u32,
        free_server_emoji: billing.server_emoji(0, config.features.limits.global.server_emoji)
            as u32,
        free_soundboard_sounds: soundboard_limit(0) as u32,
        gift_months: GIFT_MONTHS.to_vec(),
        hq_lounge: !billing.hq_server.is_empty() && !billing.plus_role.is_empty(),
        free: plan_limits(free, reminders.0, clips.0),
        plus: plan_limits(plus, reminders.1, clips.1),
        levels: billing
            .levels
            .iter()
            .enumerate()
            .map(|(i, level)| v0::SuperchargeLevelInfo {
                level: i as u32 + 1,
                supercharges: level.supercharges as u32,
                server_emoji: level.server_emoji as u32,
                attachments: level.attachments as u64,
                voice_bitrate: level.voice_bitrate,
                video_resolution: level.video_resolution,
                video_framerate: level.video_framerate,
                vanity_invite: level.vanity_invite,
                soundboard_sounds: soundboard_limit(i + 1) as u32,
            })
            .collect(),
    }))
}

/// The provider that runs the subscription an order started
async fn provider_of_order(
    db: &Database,
    order_id: Option<&str>,
) -> Result<Box<dyn revolt_database::PaymentProvider>> {
    let order = db
        .fetch_order(order_id.ok_or_else(|| create_error!(NotFound))?)
        .await?;
    let billing = config().await.features.billing;
    revolt_database::provider_named(&billing, &order.provider).ok_or_else(|| {
        create_error!(FeatureDisabled {
            feature: "billing".to_string()
        })
    })
}

pub(crate) async fn overview_of(db: &Database, user_id: &str) -> Result<v0::BillingOverview> {
    let user = db.fetch_user(user_id).await?;
    let mut supercharges = db.fetch_supercharges_by_user(user_id).await?;
    supercharges.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(v0::BillingOverview {
        plus: db
            .fetch_plus_subscription(user_id)
            .await?
            .map(|sub| sub.into()),
        hide_badge: user.plus.as_ref().is_some_and(|plus| plus.hide_badge),
        staff: user.staff_plus().await,
        supercharges,
    })
}

/// # Your subscriptions
///
/// Your Plus subscription and supercharges.
#[openapi(tag = "Billing")]
#[get("/@me")]
pub async fn overview(db: &State<Database>, user: User) -> Result<Json<v0::BillingOverview>> {
    perks(&user).await?;
    not_bot(&user)?;
    Ok(Json(overview_of(db, &user.id).await?))
}

/// # Change Plus
///
/// Cancel or resume renewal, or hide the badge.
#[openapi(tag = "Billing")]
#[patch("/plus", data = "<data>")]
pub async fn edit_plus(
    db: &State<Database>,
    mut user: User,
    data: Json<v0::DataEditPlus>,
) -> Result<Json<v0::BillingOverview>> {
    perks(&user).await?;
    not_bot(&user)?;
    let data = data.into_inner();

    if let Some(cancel) = data.cancel_at_period_end {
        // renewal is part of the store
        billing().await?;
        let mut sub = db
            .fetch_plus_subscription(&user.id)
            .await?
            .ok_or_else(|| create_error!(NotFound))?;
        // gifts end on their own
        if !matches!(sub.source, v0::PlusSource::Purchase) {
            return Err(create_error!(InvalidOperation));
        }
        let was_cancelled = sub.cancel_at_period_end;
        match sub.provider_subscription_id.clone() {
            // the provider renews it: stop or resume renewal there, then
            // take on what the provider says
            Some(provider_id) => {
                let provider = provider_of_order(db, sub.order_id.as_deref()).await?;
                provider.set_cancel_at_period_end(&provider_id, cancel).await?;
                sync_subscription(db, provider.as_ref(), &provider_id).await?;
            }
            None => {
                sub.cancel_at_period_end = cancel;
                db.save_plus_subscription(&sub).await?;
            }
        }
        audit(
            db,
            &user.id,
            if cancel { "plus.cancel" } else { "plus.resume" },
            sub.order_id.as_deref(),
            Some(&user.id),
            None,
        )
        .await;
        if cancel && !was_cancelled {
            let end = revolt_database::epoch_ms(sub.current_period_end);
            revolt_database::util::mail::billing::feather_cancelled(db, &user.id, end).await;
        }
    }

    if let Some(hidden) = data.hide_badge {
        revolt_database::set_plus_badge_hidden(db, &mut user, hidden).await?;
    }

    Ok(Json(overview_of(db, &user.id).await?))
}

/// # Place a supercharge
///
/// Put one of your supercharges (Wings) on a server you're in, or give it to
/// a team you're in (exactly one of `server` and `team`): the one you name,
/// else one that isn't placed. New supercharges are bought with an order.
#[openapi(tag = "Billing")]
#[post("/supercharges", data = "<data>")]
pub async fn apply_supercharge(
    db: &State<Database>,
    user: User,
    data: Json<v0::DataApplySupercharge>,
) -> Result<Json<v0::BillingOverview>> {
    perks(&user).await?;
    not_bot(&user)?;
    let data = validated(data.into_inner())?;

    let target = match (&data.server, &data.team) {
        (Some(server), None) => {
            let server = db.fetch_server(server).await?;
            db.fetch_member(&server.id, &user.id)
                .await
                .map_err(|_| create_error!(NotFound))?;
            WingsTarget::Server(server.id)
        }
        (None, Some(team)) => {
            if !config().await.features.teams.enabled {
                return Err(create_error!(TeamsDisabled));
            }
            let team = db.fetch_team(team).await?;
            db.fetch_team_membership(&team.id, &user.id)
                .await
                .map_err(|_| create_error!(NotFound))?;
            WingsTarget::Team(team.id)
        }
        _ => return Err(create_error!(InvalidOperation)),
    };

    let mine = db.fetch_supercharges_by_user(&user.id).await?;
    let item = match &data.supercharge {
        Some(id) => mine
            .into_iter()
            .find(|item| &item.id == id)
            .ok_or_else(|| create_error!(NotFound))?,
        None => mine
            .into_iter()
            .find(|item| WingsTarget::of(item).is_none())
            .ok_or_else(|| create_error!(NotFound))?,
    };

    let previous = WingsTarget::of(&item);
    if previous.as_ref() != Some(&target) {
        // someone else moved it meanwhile (another tab): nothing changes
        if !db
            .move_supercharge(&item.id, &user.id, previous.as_ref(), Some(&target))
            .await?
        {
            return Err(create_error!(InvalidOperation));
        }
        sync_wings_target(db, previous.as_ref()).await?;
        sync_wings_target(db, Some(&target)).await?;
    }

    Ok(Json(overview_of(db, &user.id).await?))
}

/// # Change a supercharge
///
/// Take it off its server, or cancel or resume renewal of a bought one.
#[openapi(tag = "Billing")]
#[patch("/supercharges/<id>", data = "<data>")]
pub async fn edit_supercharge(
    db: &State<Database>,
    user: User,
    id: &str,
    data: Json<v0::DataEditSupercharge>,
) -> Result<Json<v0::BillingOverview>> {
    perks(&user).await?;
    not_bot(&user)?;
    let data = data.into_inner();

    let mut item = db.fetch_supercharge(id).await?;
    if item.user_id != user.id {
        return Err(create_error!(NotFound));
    }

    if let Some(cancel) = data.cancel_at_period_end {
        billing().await?;
        if item.source != v0::SuperchargeSource::Purchase {
            return Err(create_error!(InvalidOperation));
        }
        match item.provider_subscription_id.clone() {
            // every feather of that purchase renews together at the provider
            Some(provider_id) => {
                let provider = provider_of_order(db, item.order_id.as_deref()).await?;
                provider.set_cancel_at_period_end(&provider_id, cancel).await?;
                sync_subscription(db, provider.as_ref(), &provider_id).await?;
            }
            None => {
                item.cancel_at_period_end = cancel;
                db.save_supercharge(&item).await?;
            }
        }
        audit(
            db,
            &user.id,
            if cancel { "feather.cancel" } else { "feather.resume" },
            item.order_id.as_deref(),
            Some(&user.id),
            None,
        )
        .await;
    }

    if data.unplace == Some(true) {
        if let Some(place) = WingsTarget::of(&item) {
            if db
                .move_supercharge(&item.id, &user.id, Some(&place), None)
                .await?
            {
                sync_wings_target(db, Some(&place)).await?;
            }
        }
    }

    Ok(Json(overview_of(db, &user.id).await?))
}

/// # Server supercharges
///
/// A server's level and who is supercharging it. Members only.
#[openapi(tag = "Billing")]
#[get("/servers/<id>")]
pub async fn server_supercharges(
    db: &State<Database>,
    user: User,
    id: &str,
) -> Result<Json<v0::ServerSuperchargeInfo>> {
    let server = db.fetch_server(id).await?;
    db.fetch_member(&server.id, &user.id)
        .await
        .map_err(|_| create_error!(NotFound))?;
    let billing = config().await.features.billing;
    let items = revolt_database::counted_supercharges(db, &server.id).await?;
    // the level counts only the Wings the active perks do not use
    let (_, used) = revolt_database::split_server_wings(&server, items.len()).await;
    let level = billing.level_for(items.len().saturating_sub(used));
    Ok(Json(supercharge_info(&items, level)))
}

/// # Team Wings
///
/// A team's Wings level and who gives it Wings (proposal 0008). Members of
/// the team only.
#[openapi(tag = "Billing")]
#[get("/teams/<id>")]
pub async fn team_supercharges(
    db: &State<Database>,
    user: User,
    id: &str,
) -> Result<Json<v0::ServerSuperchargeInfo>> {
    let team = db.fetch_team(id).await?;
    db.fetch_team_membership(&team.id, &user.id)
        .await
        .map_err(|_| create_error!(NotFound))?;
    let config = config().await;
    let items = revolt_database::counted_at(db, &WingsTarget::Team(team.id.clone())).await?;
    let level = config
        .features
        .teams
        .level_for(&config.features.billing, items.len());
    Ok(Json(supercharge_info(&items, level)))
}

/// The count, level and who gives the Wings that count on a place
fn supercharge_info(items: &[revolt_database::Supercharge], level: usize) -> v0::ServerSuperchargeInfo {
    let mut by_user: HashMap<String, (u32, Timestamp)> = HashMap::new();
    for item in items {
        let entry = by_user
            .entry(item.user_id.clone())
            .or_insert((0, item.created_at));
        entry.0 += 1;
        if item.created_at < entry.1 {
            entry.1 = item.created_at;
        }
    }
    let mut superchargers: Vec<v0::ServerSupercharger> = by_user
        .into_iter()
        .map(|(user_id, (count, since))| v0::ServerSupercharger {
            user_id,
            count,
            since,
        })
        .collect();
    superchargers.sort_by(|a, b| a.since.cmp(&b.since));
    v0::ServerSuperchargeInfo {
        count: items.len() as u32,
        level: level as u32,
        superchargers,
    }
}

/// # What you may do
///
/// Your limits right now, from your plan and (when `server` is given and
/// you're a member) that server's Feather level. Answers while the store
/// is off too: then it is the free plan, Plus given by staff or with the
/// Zrzur Staff badge, and levels from given Feathers.
#[openapi(tag = "Billing")]
#[get("/entitlements?<server>")]
pub async fn entitlements(
    db: &State<Database>,
    user: User,
    server: Option<String>,
) -> Result<Json<v0::Entitlements>> {
    if let Some(server) = &server {
        db.fetch_member(server, &user.id)
            .await
            .map_err(|_| create_error!(NotFound))?;
    }
    Ok(Json(
        revolt_database::entitlements(db, &user, server.as_deref()).await?,
    ))
}
