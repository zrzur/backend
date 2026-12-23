//! Keeps users, servers and HQ roles in step with Plus subscriptions and
//! supercharges, and renews or ends them when their period is over.

use iso8601_timestamp::Timestamp;
use revolt_config::config;
use revolt_models::v0::{self, PlusSource, SuperchargeSource};
use revolt_result::Result;
use ulid::Ulid;

use crate::{
    billing_month, events::client::EventV1, Channel, Database, PartialMember, PartialServer, PartialUser,
    Server, Supercharge, User, UserPlus, WingsTarget,
};

/// Supercharge level of a server that counts right now
pub async fn server_supercharge_level(server: &Server) -> usize {
    // the stored level only counts feathers that count right now
    // (`counted_supercharges`); with no perks at all it is 0
    if !config().await.features.billing.perks_on() {
        return 0;
    }
    server
        .supercharge
        .as_ref()
        .map(|state| state.level as usize)
        .unwrap_or_default()
}

/// Attachment size everyone in a server may send (0 without supercharges)
pub async fn server_supercharge_attachments(db: &Database, server_id: &str) -> usize {
    let Ok(server) = db.fetch_server(server_id).await else {
        return 0;
    };
    let level = server_supercharge_level(&server).await;
    config()
        .await
        .features
        .billing
        .perks(level)
        .map(|perks| perks.attachments)
        .unwrap_or_default()
}

/// Attachment size everyone in a channel's server may send (0 outside
/// servers or without supercharges)
pub async fn channel_supercharge_attachments(db: &Database, channel: &Channel) -> usize {
    match channel.server() {
        Some(server_id) => server_supercharge_attachments(db, server_id).await,
        None => 0,
    }
}

/// Stream resolution allowed in a server, if supercharges raise it
pub async fn server_supercharge_video(db: &Database, server_id: &str) -> Option<[u32; 2]> {
    let server = db.fetch_server(server_id).await.ok()?;
    let level = server_supercharge_level(&server).await;
    config()
        .await
        .features
        .billing
        .perks(level)
        .map(|perks| perks.video_resolution)
}

/// Whether one supercharge counts right now. Bought ones count while the
/// store is on and only in their own world (sandbox vs live); while the
/// store is closed (`Disabled`, e.g. during an incident) the live ones
/// people paid for keep counting until their paid period ends, and sandbox
/// ones never do. Given ones count while grants are on, until they end; the
/// ones that come with Plus while their owner's Plus counts (`owner_plus`).
pub fn supercharge_counts(
    billing: &revolt_config::FeaturesBilling,
    item: &Supercharge,
    owner_plus: bool,
    now: Timestamp,
) -> bool {
    match item.source {
        SuperchargeSource::Purchase if billing.available() => billing.counts(item.test),
        // store closed: renewals and lapses aren't processed, so the paid
        // period decides (no period recorded: fail closed)
        SuperchargeSource::Purchase => {
            !item.test && item.current_period_end.is_some_and(|end| end > now)
        }
        SuperchargeSource::Grant => {
            billing.perks_on() && item.current_period_end.is_some_and(|end| end > now)
        }
        // redeemed from a bought gift link: counts like a bought one, for
        // its fixed time
        SuperchargeSource::Gift => {
            item.current_period_end.is_some_and(|end| end > now)
                && if billing.available() {
                    billing.counts(item.test)
                } else {
                    !item.test
                }
        }
        SuperchargeSource::Plus => owner_plus,
    }
}

/// The supercharges on a server that count right now
pub async fn counted_supercharges(db: &Database, server_id: &str) -> Result<Vec<Supercharge>> {
    counted_at(db, &WingsTarget::Server(server_id.to_string())).await
}

/// The Wings on a server or a team that count right now
pub async fn counted_at(db: &Database, target: &WingsTarget) -> Result<Vec<Supercharge>> {
    let billing = config().await.features.billing;
    if !billing.perks_on() {
        return Ok(vec![]);
    }
    let items = match target {
        WingsTarget::Server(id) => db.fetch_supercharges_by_server(id).await?,
        WingsTarget::Team(id) => db.fetch_supercharges_by_team(id).await?,
    };
    let now = Timestamp::now_utc();
    let mut plus_of: std::collections::HashMap<String, bool> = Default::default();
    let mut counted = vec![];
    for item in items {
        let owner_plus = if item.source == SuperchargeSource::Plus {
            match plus_of.get(&item.user_id) {
                Some(plus) => *plus,
                None => {
                    let plus = match db.fetch_user(&item.user_id).await {
                        Ok(user) => user.has_plus().await,
                        Err(_) => false,
                    };
                    plus_of.insert(item.user_id.clone(), plus);
                    plus
                }
            }
        } else {
            false
        };
        if supercharge_counts(&billing, &item, owner_plus, now) {
            counted.push(item);
        }
    }
    Ok(counted)
}

/// Recount a server's supercharges and tell its members if the level or
/// the active perks changed. The Wings are split (proposal 0025): the
/// chosen perks take theirs first, in order, while the Wings pay for them;
/// the level counts only the rest. When the active perks change, the worn
/// copies of the server's tag follow.
pub async fn sync_server_supercharge(db: &Database, server_id: &str) -> Result<()> {
    let billing = config().await.features.billing;
    let Ok(mut server) = db.fetch_server(server_id).await else {
        // deleted servers keep nothing
        return Ok(());
    };

    let count = counted_supercharges(db, server_id).await?.len();
    let (perks, used) = crate::split_server_wings(&server, count).await;
    let next = v0::ServerSupercharge {
        count: count as u32,
        level: billing.level_for(count.saturating_sub(used)) as u32,
        perks,
    };

    let level = next.level;
    if server.supercharge.clone().unwrap_or_default() != next {
        let active_before = crate::server_active_perks(&server).await;
        server
            .update(
                db,
                PartialServer {
                    supercharge: Some(next),
                    ..Default::default()
                },
                vec![],
            )
            .await?;
        if crate::server_active_perks(&server).await != active_before {
            crate::refresh_server_tag_wearers(db, &server).await?;
        }
    }
    // the teams at home here follow its level (only those not at it yet are
    // written); their worn tags follow on the worker's next round
    db.set_server_teams_home_level(server_id, level).await?;
    Ok(())
}

/// Recount the place a supercharge is (or was) on, if any: its server or
/// its team
pub async fn sync_supercharge_place(db: &Database, item: &Supercharge) -> Result<()> {
    sync_wings_target(db, WingsTarget::of(item).as_ref()).await
}

/// Recount a server or a team (nothing for `None`)
pub async fn sync_wings_target(db: &Database, target: Option<&WingsTarget>) -> Result<()> {
    match target {
        Some(WingsTarget::Server(id)) => sync_server_supercharge(db, id).await,
        Some(WingsTarget::Team(id)) => crate::sync_team_wings(db, id).await,
        None => Ok(()),
    }
}

/// Give or take the Plus role in the official server
pub async fn sync_hq_role(db: &Database, user: &User) -> Result<()> {
    let billing = config().await.features.billing;
    if billing.hq_server.is_empty() || billing.plus_role.is_empty() {
        return Ok(());
    }
    let Ok(mut member) = db.fetch_member(&billing.hq_server, &user.id).await else {
        return Ok(());
    };

    let wanted = user.has_plus().await;
    let has = member.roles.contains(&billing.plus_role);
    if wanted == has {
        return Ok(());
    }

    let mut roles = member.roles.clone();
    if wanted {
        roles.push(billing.plus_role.clone());
    } else {
        roles.retain(|role| role != &billing.plus_role);
    }
    member
        .update(
            db,
            PartialMember {
                roles: Some(roles),
                ..Default::default()
            },
            vec![],
        )
        .await
}

/// Id of the n-th supercharge that comes with a member's Plus
pub fn included_supercharge_id(user_id: &str, n: usize) -> String {
    format!("{user_id}:plus:{n}")
}

/// End everything billing-related for an account being deleted. What
/// renews at a provider is stopped there first: nobody is charged for an
/// account that is gone (one that can't be stopped now is tried again by
/// `reconcile`).
pub async fn end_billing_for_user(db: &Database, user_id: &str) -> Result<()> {
    let search = crate::OrderSearch {
        user_id: Some(user_id.to_string()),
        ..Default::default()
    };
    let mut seen = std::collections::HashSet::new();
    for order in db.search_orders(&search, 10_000).await? {
        // also one that already ended here: the provider may still be
        // trying to charge its renewal
        if let Some(id) = &order.provider_subscription_id {
            if seen.insert(id.clone()) {
                crate::stop_renewal(db, &order).await;
            }
        }
    }
    if let Some(subscription) = db.fetch_plus_subscription(user_id).await? {
        db.end_plus_subscription(&subscription).await?;
    }
    for item in db.fetch_supercharges_by_user(user_id).await? {
        db.delete_supercharge(&item.id).await?;
        sync_supercharge_place(db, &item).await?;
    }
    db.update_user(
        user_id,
        &PartialUser {
            plus: Some(UserPlus::default()),
            ..Default::default()
        },
        vec![],
    )
    .await
}

/// Copy the subscription onto the user, publish their badge, keep the
/// supercharges that come with Plus and the HQ role in step
pub async fn sync_user_plus(db: &Database, user_id: &str) -> Result<()> {
    let billing = config().await.features.billing;
    let subscription = db.fetch_plus_subscription(user_id).await?;
    let mut user = db.fetch_user(user_id).await?;

    let mut plus = user.plus.clone().unwrap_or_default();
    let until = subscription.as_ref().map(|sub| sub.current_period_end);
    let live = subscription.as_ref().is_some_and(|sub| !sub.test);
    let grant = subscription
        .as_ref()
        .is_some_and(|sub| matches!(sub.source, PlusSource::Grant));
    if plus.until != until || plus.live != live || plus.grant != grant {
        plus.until = until;
        plus.live = live;
        plus.grant = grant;
        db.update_user(
            user_id,
            &PartialUser {
                plus: Some(plus.clone()),
                ..Default::default()
            },
            vec![],
        )
        .await?;
        user.plus = Some(plus);
    }

    publish_badges(&user).await;

    // supercharges that come with Plus
    let wanted = if user.has_plus().await {
        billing.plus_free_supercharges
    } else {
        0
    };
    // Included ones have fixed ids, so syncing twice at once can't create
    // extra ones
    let wanted_ids: Vec<String> = (0..wanted)
        .map(|n| included_supercharge_id(user_id, n))
        .collect();
    for id in &wanted_ids {
        db.ensure_supercharge(&Supercharge {
            id: id.clone(),
            user_id: user_id.to_string(),
            server_id: None,
            team_id: None,
            source: SuperchargeSource::Plus,
            created_at: Timestamp::now_utc(),
            current_period_end: None,
            cancel_at_period_end: false,
            test: subscription.as_ref().is_none_or(|sub| sub.test),
            order_id: None,
            provider_subscription_id: None,
        })
        .await?;
    }
    for item in db.fetch_supercharges_by_user(user_id).await? {
        if item.source == SuperchargeSource::Plus && !wanted_ids.contains(&item.id) {
            db.delete_supercharge(&item.id).await?;
            sync_supercharge_place(db, &item).await?;
        }
    }

    sync_hq_role(db, &user).await
}

/// Tell the user and everyone who can see them about their badges
pub async fn publish_badges(user: &User) {
    let event = EventV1::UserUpdate {
        id: user.id.clone(),
        data: v0::PartialUser {
            badges: Some(user.get_badges().await),
            ..Default::default()
        },
        clear: vec![],
        event_id: Some(Ulid::new().to_string()),
    };
    // a private account's badges are for friends only
    if user.privacy().private_account {
        event.private_broadcast(user.friends_and_self()).await;
    } else {
        event.p(user.id.clone()).await;
    }
}

/// Change whether the Plus badge shows
pub async fn set_plus_badge_hidden(db: &Database, user: &mut User, hidden: bool) -> Result<()> {
    let mut plus: UserPlus = user.plus.clone().unwrap_or_default();
    plus.hide_badge = hidden;
    db.update_user(
        &user.id,
        &PartialUser {
            plus: Some(plus.clone()),
            ..Default::default()
        },
        vec![],
    )
    .await?;
    user.plus = Some(plus);
    publish_badges(user).await;
    Ok(())
}

/// How long past its period end a provider subscription keeps going while
/// we wait for the provider to report the renewal (late webhooks, outage).
/// Then the provider is asked once more (`check_overdue`) and it ends here
/// unless it was renewed. A payment that comes even later brings it back
/// (`sync_subscription`).
fn provider_overdue(billing: &revolt_config::FeaturesBilling) -> iso8601_timestamp::Duration {
    iso8601_timestamp::Duration::days(billing.provider.past_due_grace_days as i64 + 2)
}

/// How much longer something overdue waits while its provider can't be asked
const OUT_OF_REACH_DAYS: i64 = 7;

/// Whether something a provider renews, over since `end`, is really over:
/// not while a late renewal may still be reported, nor when the provider
/// says it was renewed. `asked` keeps one answer per subscription.
async fn may_end(
    db: &Database,
    asked: &mut std::collections::HashMap<String, crate::OverdueCheck>,
    overdue: iso8601_timestamp::Duration,
    end: Timestamp,
    order_id: Option<&str>,
    subscription_id: &str,
) -> Result<bool> {
    let now = Timestamp::now_utc();
    if end + overdue > now {
        return Ok(false);
    }
    let answer = match asked.get(subscription_id) {
        Some(answer) => *answer,
        None => {
            let answer = crate::check_overdue(db, order_id, subscription_id).await?;
            asked.insert(subscription_id.to_string(), answer);
            answer
        }
    };
    Ok(match answer {
        // the caller looks at its end again
        crate::OverdueCheck::Synced | crate::OverdueCheck::Gone => true,
        crate::OverdueCheck::OutOfReach => {
            end + overdue + iso8601_timestamp::Duration::days(OUT_OF_REACH_DAYS) <= now
        }
    })
}

/// Renew or end subscriptions and supercharges whose period is over.
///
/// Only the built-in test provider renews here (simulated, nothing is
/// charged). Provider subscriptions renew through the provider's invoice
/// webhooks; here they only end once they are well overdue. Gifts never
/// renew. While billing is unavailable nothing renews.
pub async fn process_lapsed_billing(db: &Database) -> Result<()> {
    let billing = config().await.features.billing;
    let now = Timestamp::now_utc();
    let simulated = billing.mode() == revolt_config::BillingMode::InternalTest;

    let overdue = provider_overdue(&billing);
    let mut asked = std::collections::HashMap::new();

    for mut sub in db.fetch_lapsed_plus_subscriptions(now).await? {
        if let Some(id) = &sub.provider_subscription_id {
            let order_id = sub.order_id.as_deref();
            if !may_end(db, &mut asked, overdue, sub.current_period_end, order_id, id).await? {
                continue;
            }
            // as the provider sees it now: renewed, ended, or really overdue
            match db.fetch_plus_by_provider_subscription(id).await? {
                Some(fresh) if fresh.current_period_end + overdue <= now => sub = fresh,
                _ => continue,
            }
        }
        let renew = simulated
            && sub.provider_subscription_id.is_none()
            && sub.test
            && matches!(sub.source, PlusSource::Purchase)
            && !sub.cancel_at_period_end;
        if renew {
            while sub.current_period_end <= now {
                sub.current_period_end = sub.current_period_end + billing_month();
            }
            db.save_plus_subscription(&sub).await?;
            record_renewal(db, &sub.user_id, v0::OrderProduct::Plus, billing.plus_price).await?;
        } else {
            db.end_plus_subscription(&sub).await?;
            crate::util::mail::billing::feather_ended(db, &sub.user_id).await;
        }
        sync_user_plus(db, &sub.user_id).await?;
    }

    // unpaid orders don't wait forever
    db.cancel_stale_orders(crate::epoch_ms(now) - 30 * 60 * 1000)
        .await?;

    for mut item in db.fetch_lapsed_supercharges(now).await? {
        if let (Some(id), Some(end)) = (&item.provider_subscription_id, item.current_period_end) {
            if !may_end(db, &mut asked, overdue, end, item.order_id.as_deref(), id).await? {
                continue;
            }
            // as the provider sees it now: renewed, ended, or really overdue
            match db.fetch_supercharge(&item.id).await {
                Ok(fresh) if fresh.current_period_end.is_none_or(|end| end + overdue <= now) => {
                    item = fresh
                }
                _ => continue,
            }
        }
        if simulated
            && item.source == SuperchargeSource::Purchase
            && item.provider_subscription_id.is_none()
            && item.test
            && !item.cancel_at_period_end
        {
            let mut end = item.current_period_end.unwrap_or(now);
            while end <= now {
                end = end + billing_month();
            }
            item.current_period_end = Some(end);
            db.save_supercharge(&item).await?;
            record_renewal(
                db,
                &item.user_id,
                v0::OrderProduct::Supercharge {
                    server: item.server_id.clone().unwrap_or_default(),
                    team: item.team_id.clone(),
                    quantity: None,
                },
                billing.supercharge_price,
            )
            .await?;
        } else {
            db.delete_supercharge(&item.id).await?;
            sync_supercharge_place(db, &item).await?;
        }
    }

    Ok(())
}

/// While the store is off only grants run: end given Plus and given
/// feathers whose time is over. Everything bought waits untouched until the
/// store is on again (`process_lapsed_billing` handles it then).
pub async fn process_lapsed_grants(db: &Database) -> Result<()> {
    let now = Timestamp::now_utc();
    for sub in db.fetch_lapsed_plus_subscriptions(now).await? {
        if matches!(sub.source, PlusSource::Grant) {
            db.end_plus_subscription(&sub).await?;
            sync_user_plus(db, &sub.user_id).await?;
        }
    }
    for item in db.fetch_lapsed_supercharges(now).await? {
        if matches!(item.source, SuperchargeSource::Grant | SuperchargeSource::Gift) {
            db.delete_supercharge(&item.id).await?;
            sync_supercharge_place(db, &item).await?;
        }
    }
    Ok(())
}

/// Note a renewal in the member's billing history. In test mode nothing
/// is charged; a real provider charges and reports it through its webhook.
async fn record_renewal(
    db: &Database,
    user_id: &str,
    product: v0::OrderProduct,
    amount: u32,
) -> Result<()> {
    let billing = config().await.features.billing;
    let now = crate::epoch_ms(Timestamp::now_utc());
    let mut order = crate::BillingOrder::new(
        Ulid::new().to_string(),
        user_id.to_string(),
        product,
        amount,
        billing.currency.clone(),
        "test",
        true,
    );
    order.kind = v0::OrderKind::Renewal;
    order.status = v0::OrderStatus::Paid;
    order.paid_at = Some(now);
    order.fulfilment = crate::Fulfilment::Done;
    db.insert_order(&order).await.map(|_| ())
}

/// Recount every server and team that has or shows supercharges, and the
/// teams whose level changed (also when the store opened or closed). Requests that race each other can leave a count
/// briefly off; this puts it right.
pub async fn reconcile_supercharge_levels(db: &Database) -> Result<()> {
    for server_id in db.fetch_supercharge_server_ids().await? {
        sync_server_supercharge(db, &server_id).await?;
    }
    for team_id in db.fetch_supercharge_team_ids().await? {
        crate::sync_team_wings(db, &team_id).await?;
    }
    // once a start: every server that chose perks, Wings or not, is
    // recounted and its wearers brought in step (the store may have opened
    // or closed since the last run)
    static PERKS_CHECKED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if !PERKS_CHECKED.swap(true, std::sync::atomic::Ordering::SeqCst) {
        for server_id in db.fetch_server_ids_with_perks().await? {
            sync_server_supercharge(db, &server_id).await?;
            if let Ok(server) = db.fetch_server(&server_id).await {
                crate::refresh_server_tag_wearers(db, &server).await?;
            }
        }
    }
    crate::reconcile_team_levels(db).await
}

/// Check for lapsed subscriptions and recount server levels every minute,
/// and compare with the payment provider every five minutes
pub async fn billing_worker(db: Database) {
    let mut round: u64 = 0;
    loop {
        if config().await.features.billing.available() {
            if let Err(error) = process_lapsed_billing(&db).await {
                log::error!("billing: {error:?}");
            }
            if let Err(error) = reconcile_supercharge_levels(&db).await {
                log::error!("billing reconcile: {error:?}");
            }
            if let Err(error) = crate::process_waitlist(&db).await {
                log::error!("discover waitlist: {error:?}");
            }
            // the Wings timeline (7 days, then paused) runs by the minute;
            // crond's daily check sends the notices and recounts activity
            if let Err(error) =
                crate::sync_vanity_invites(&db, iso8601_timestamp::Timestamp::now_utc(), false).await
            {
                log::error!("vanity links: {error:?}");
            }
            if round % 5 == 0 {
                match crate::reconcile(&db).await {
                    Ok(report) if report != crate::ReconcileReport::default() => {
                        log::info!("billing reconciliation: {report:?}")
                    }
                    Ok(_) => {}
                    Err(error) => log::error!("billing reconciliation: {error:?}"),
                }
            }
        } else {
            if config().await.features.billing.perks_on() {
                if let Err(error) = process_lapsed_grants(&db).await {
                    log::error!("billing grants: {error:?}");
                }
            }
            // with the store off only given feathers count; custom links
            // then follow the member and activity rule, checked daily by crond
            if let Err(error) = reconcile_supercharge_levels(&db).await {
                log::error!("billing reconcile: {error:?}");
            }
        }
        round += 1;
        tokio::time::sleep(std::time::Duration::from_secs(60)).await;
    }
}

/// Handle webhook events that are due every few seconds (the receiver
/// starts new ones right away; this picks up retries and anything it
/// couldn't start)
pub async fn billing_webhook_worker(db: Database) {
    loop {
        if config().await.features.billing.mode().uses_provider() {
            if let Err(error) = crate::process_due_webhooks(&db).await {
                log::error!("billing webhooks: {error:?}");
            }
        }
        tokio::time::sleep(std::time::Duration::from_secs(5)).await;
    }
}

/// Voice bitrate of calls without a Feather level (bits per second)
pub const BASE_VOICE_BITRATE: u32 = 64_000;

/// What a person may do right now, in a server if one is given: the one
/// place that combines their plan (free, Plus bought, given or with the
/// Zrzur Staff badge), the server's Feather level and their rank
pub async fn entitlements(db: &Database, user: &User, server_id: Option<&str>) -> Result<v0::Entitlements> {
    let config = config().await;
    let billing = &config.features.billing;
    let limits = user.limits().await;
    let plus = user.has_plus().await;
    let plus_source = if !plus {
        None
    } else if user.staff_plus().await {
        Some("staff")
    } else {
        match db.fetch_plus_subscription(&user.id).await?.map(|sub| sub.source) {
            Some(PlusSource::Purchase) => Some("purchase"),
            Some(PlusSource::Gift { .. }) => Some("gift"),
            Some(PlusSource::Grant) => Some("grant"),
            Some(PlusSource::Prepaid) => Some("prepaid"),
            None => None,
        }
    };

    let server = match server_id {
        Some(id) => Some(db.fetch_server(id).await?),
        None => None,
    };
    let level = match &server {
        Some(server) => server_supercharge_level(server).await,
        None => 0,
    };
    let perks = billing.perks(level);
    let own_attachments = limits
        .file_upload_size_limit
        .get("attachments")
        .copied()
        .unwrap_or_default() as u64;
    let mut video = limits.video_resolution;
    let mut framerate = limits.video_framerate;
    if let Some(perks) = perks {
        if perks.video_resolution[0] * perks.video_resolution[1] > video[0] * video[1] {
            video = perks.video_resolution;
        }
        framerate = framerate.max(perks.video_framerate);
    }
    Ok(v0::Entitlements {
        plus,
        plus_source: plus_source.map(str::to_string),
        message_length: limits.message_length as u32,
        attachments: own_attachments.max(perks.map(|p| p.attachments as u64).unwrap_or_default()),
        bots: limits.bots as u32,
        video_resolution: video,
        video_framerate: framerate,
        voice_bitrate: perks.map(|p| p.voice_bitrate).unwrap_or(BASE_VOICE_BITRATE),
        server_level: level as u32,
        server_emoji: server.as_ref().map(|_| {
            billing.server_emoji(level, config.features.limits.global.server_emoji) as u32
        }),
    })
}

#[cfg(test)]
mod counting_tests {
    use iso8601_timestamp::{Duration, Timestamp};
    use revolt_config::{BillingMode, FeaturesBilling};
    use revolt_models::v0::SuperchargeSource;

    use super::supercharge_counts;
    use crate::Supercharge;

    fn wing(test: bool, ends_in_days: i64) -> Supercharge {
        let now = Timestamp::now_utc();
        Supercharge {
            id: "o:0".into(),
            user_id: "u".into(),
            server_id: Some("s".into()),
            team_id: None,
            source: SuperchargeSource::Purchase,
            created_at: now,
            current_period_end: Some(now + Duration::days(ends_in_days)),
            cancel_at_period_end: false,
            test,
            order_id: Some("o".into()),
            provider_subscription_id: Some("sub".into()),
        }
    }

    fn billing(mode: BillingMode) -> FeaturesBilling {
        FeaturesBilling {
            resolved_mode: mode,
            ..Default::default()
        }
    }

    #[test]
    fn live_wings_keep_counting_while_the_store_is_closed() {
        let now = Timestamp::now_utc();
        let closed = billing(BillingMode::Disabled);
        // paid live and still in its period: the level stays
        assert!(supercharge_counts(&closed, &wing(false, 10), false, now));
        // its paid period is over: nothing renews it while closed
        assert!(!supercharge_counts(&closed, &wing(false, -1), false, now));
        // no period recorded: fail closed
        let mut unknown = wing(false, 10);
        unknown.current_period_end = None;
        assert!(!supercharge_counts(&closed, &unknown, false, now));
        // sandbox Wings never count on a closed (live) store
        assert!(!supercharge_counts(&closed, &wing(true, 10), false, now));
    }

    #[test]
    fn open_store_counts_only_its_own_world() {
        let now = Timestamp::now_utc();
        let live = billing(BillingMode::LiveEnabled);
        assert!(supercharge_counts(&live, &wing(false, 10), false, now));
        assert!(!supercharge_counts(&live, &wing(true, 10), false, now));
        let sandbox = billing(BillingMode::Sandbox);
        assert!(supercharge_counts(&sandbox, &wing(true, 10), false, now));
        assert!(!supercharge_counts(&sandbox, &wing(false, 10), false, now));
    }
}
