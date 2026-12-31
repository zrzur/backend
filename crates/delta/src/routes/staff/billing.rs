//! Billing in the admin console: Feather subscriptions, Wings and Discover
//! purchases. Same functions as `/billing/admin` (which stays limited to
//! `privileged` accounts with an MFA ticket), through a staff session:
//!
//! - `platform.billing.read`: summary, orders, billing audit, webhooks,
//!   reconciliation issues
//! - `platform.billing.manage` + a fresh step-up: refund, grant Plus or
//!   feathers (and end a grant early), deliver again, retry a webhook,
//!   reconcile now. Grants work while the store is off; nobody grants
//!   themselves.
//!
//! Every change is written to the platform audit log first (and the
//! billing functions keep writing their own billing audit). No payment is
//! ever created here.

use iso8601_timestamp::Timestamp;
use revolt_database::{
    AuditOutcome, AuditRecord, Database, OrderSearch, StaffPermission, WebhookEventStatus,
    admin_summary, end_grant, epoch_ms, fulfil_order, grant_feathers, grant_plus,
    process_webhook_event, reconcile,
    record_platform_audit, request_refund,
};
use revolt_models::v0::{self, OrderStatus};
use revolt_result::{Result, create_error};
use rocket::{State, serde::json::Json};
use validator::Validate;

use super::form::{may, Form};
use super::StaffContext;

fn limit(limit: Option<i64>) -> i64 {
    limit.unwrap_or(50).clamp(1, 200)
}

/// Record, then run a change; a change that fails afterwards gets a second
/// record saying so
async fn audited<T>(
    db: &Database,
    record: AuditRecord,
    change: impl std::future::Future<Output = Result<T>>,
) -> Result<T> {
    record_platform_audit(db, record.clone(), AuditOutcome::Success).await?;
    match change.await {
        Ok(value) => Ok(value),
        Err(error) => {
            let mut failed = record;
            failed.summary = Some(
                format!("{:?}", error.error_type)
                    .chars()
                    .take(200)
                    .collect(),
            );
            let _ = record_platform_audit(db, failed, AuditOutcome::Failed).await;
            Err(error)
        }
    }
}

/// A reason the person reads and the audit log keeps: 300 at most
fn short_reason(reason: &str) -> Result<()> {
    if reason.trim().chars().count() > 300 {
        return Err(revolt_result::failed_validation(vec![
            revolt_result::ValidationProblem::length("reason", 3, 300),
        ]));
    }
    Ok(())
}

fn validated<T: Validate>(data: T) -> Result<T> {
    data.validate()
        .map_err(|error| revolt_database::util::validation::validation_failed(&error))?;
    Ok(data)
}

/// # Billing summary
#[get("/billing/summary")]
pub async fn summary(
    db: &State<Database>,
    staff: StaffContext,
) -> Result<Json<v0::BillingAdminSummary>> {
    summary_core(db, &staff).await.map(Json)
}

/// The console's `summary`, for any caller holding a [`StaffContext`]
/// (the console route and Zrzur Desk): the same checks and records
pub(super) async fn summary_core(
    db: &Database,
    staff: &StaffContext,
) -> Result<v0::BillingAdminSummary> {
    staff.require(db, StaffPermission::BillingRead).await?;
    Ok(admin_summary(db).await?)
}

/// # Orders
///
/// Newest first; `reference` matches an order id or any provider id.
#[get("/billing/orders?<member>&<status>&<reference>&<failed>&<before>&<limit>")]
#[allow(clippy::too_many_arguments)]
pub async fn orders(
    db: &State<Database>,
    staff: StaffContext,
    member: Option<&str>,
    status: Option<&str>,
    reference: Option<&str>,
    failed: Option<bool>,
    before: Option<i64>,
    limit: Option<i64>,
) -> Result<Json<Vec<v0::AdminOrder>>> {
    staff.require(db, StaffPermission::BillingRead).await?;
    if reference.is_some_and(|r| r.len() > 128) || member.is_some_and(|m| m.len() > 64) {
        return Err(create_error!(FailedValidation {
            error: "query too long".to_string()
        }));
    }
    let status = match status {
        Some(status) => Some(
            serde_json::from_value::<OrderStatus>(serde_json::Value::String(status.to_string()))
                .map_err(|_| create_error!(InvalidOperation))?,
        ),
        None => None,
    };
    let search = OrderSearch {
        user_id: member.map(String::from),
        status,
        reference: reference.map(String::from),
        fulfilment_failed: failed.unwrap_or(false),
        before_ms: before,
    };
    Ok(Json(
        db.search_orders(&search, self::limit(limit))
            .await?
            .into_iter()
            .map(Into::into)
            .collect(),
    ))
}

/// # Order
#[get("/billing/orders/<id>")]
pub async fn order(
    db: &State<Database>,
    staff: StaffContext,
    id: &str,
) -> Result<Json<v0::AdminOrder>> {
    staff.require(db, StaffPermission::BillingRead).await?;
    Ok(Json(db.fetch_order(id).await?.into()))
}

/// # Billing audit log
#[get("/billing/audit?<order>&<member>&<limit>")]
pub async fn audit(
    db: &State<Database>,
    staff: StaffContext,
    order: Option<&str>,
    member: Option<&str>,
    limit: Option<i64>,
) -> Result<Json<Vec<v0::BillingAuditEntry>>> {
    staff.require(db, StaffPermission::BillingRead).await?;
    Ok(Json(
        db.fetch_billing_audit(order, member, self::limit(limit))
            .await?,
    ))
}

/// # Webhook events
#[get("/billing/webhooks?<status>&<limit>")]
pub async fn webhooks(
    db: &State<Database>,
    staff: StaffContext,
    status: Option<&str>,
    limit: Option<i64>,
) -> Result<Json<Vec<v0::WebhookEventInfo>>> {
    staff.require(db, StaffPermission::BillingRead).await?;
    let status = match status {
        Some("Received") => Some(WebhookEventStatus::Received),
        Some("Processed") => Some(WebhookEventStatus::Processed),
        Some("Ignored") => Some(WebhookEventStatus::Ignored),
        Some("Failed") => Some(WebhookEventStatus::Failed),
        Some(_) => return Err(create_error!(InvalidOperation)),
        None => None,
    };
    Ok(Json(
        db.fetch_webhook_events(status, self::limit(limit))
            .await?
            .into_iter()
            .map(Into::into)
            .collect(),
    ))
}

/// # Reconciliation issues
#[get("/billing/issues?<resolved>&<limit>")]
pub async fn issues(
    db: &State<Database>,
    staff: StaffContext,
    resolved: Option<bool>,
    limit: Option<i64>,
) -> Result<Json<Vec<v0::ReconciliationIssue>>> {
    staff.require(db, StaffPermission::BillingRead).await?;
    Ok(Json(
        db.fetch_reconciliation_issues(resolved.unwrap_or(false), self::limit(limit))
            .await?,
    ))
}

fn order_record(staff: &StaffContext, action: &str, id: &str) -> AuditRecord {
    let mut record = staff.record(action, Some(StaffPermission::BillingManage));
    record.target_kind = Some("order".to_string());
    record.target_id = Some(id.to_string());
    record
}

/// # Refund an order
///
/// Gives money back at the provider (all that is left when no amount is
/// given). A full refund takes the perks back; a partial one keeps them
/// unless `revoke` is set.
#[post("/billing/orders/<id>/refund", data = "<data>")]
pub async fn refund(
    db: &State<Database>,
    staff: StaffContext,
    id: &str,
    data: Form<v0::DataRefundOrder, may::Billing>,
) -> Result<Json<v0::AdminOrder>> {
    refund_core(db, &staff, id, data.into_inner())
        .await
        .map(Json)
}

/// The console's `refund`, for any caller holding a [`StaffContext`]
/// (the console route and Zrzur Desk): the same checks and records
pub(super) async fn refund_core(
    db: &Database,
    staff: &StaffContext,
    id: &str,
    data: v0::DataRefundOrder,
) -> Result<v0::AdminOrder> {
    staff
        .require_step_up(db, StaffPermission::BillingManage)
        .await?;
    let data = validated(data)?;
    short_reason(&data.reason)?;
    let before = db.fetch_order(id).await?;
    // nobody decides on their own purchase: another member of the team does
    if before.user_id == staff.user.id {
        return Err(create_error!(NotPrivileged));
    }
    // what this refund gives back: the amount asked for, or all that was
    // left (never the order's whole amount after an earlier partial refund)
    let given = data
        .amount
        .unwrap_or(before.amount.saturating_sub(before.amount_refunded));
    let mut record = order_record(&staff, "staff.billing.refund", id);
    record.reason = Some(data.reason.trim().chars().take(500).collect());
    record.summary = Some(match data.amount {
        Some(amount) => format!("amount={amount} revoke={}", data.revoke.unwrap_or(false)),
        None => format!("full revoke={}", data.revoke.unwrap_or(false)),
    });
    let order = audited(
        db,
        record,
        request_refund(
            db,
            id,
            data.amount,
            data.revoke,
            &staff.user.id,
            &data.reason,
        ),
    )
    .await?;
    let amount = format!(
        "{:.2} {}",
        given as f64 / 100.0,
        order.currency.to_uppercase()
    );
    crate::util::official::refunded(db, &order.user_id, &amount, &data.reason).await;
    crate::util::official::refund_email(db, &order, given).await;
    Ok(std::convert::identity(order.into()))
}

/// # Deliver a paid order again
///
/// Delivery is keyed by the order, so nothing is given twice.
#[post("/billing/orders/<id>/deliver")]
pub async fn deliver(
    db: &State<Database>,
    staff: StaffContext,
    id: &str,
) -> Result<Json<v0::AdminOrder>> {
    deliver_core(db, &staff, id).await.map(Json)
}

/// The console's `deliver`, for any caller holding a [`StaffContext`]
/// (the console route and Zrzur Desk): the same checks and records
pub(super) async fn deliver_core(
    db: &Database,
    staff: &StaffContext,
    id: &str,
) -> Result<v0::AdminOrder> {
    staff
        .require_step_up(db, StaffPermission::BillingManage)
        .await?;
    db.fetch_order(id).await?;
    let record = order_record(&staff, "staff.billing.deliver", id);
    audited(db, record, fulfil_order(db, id)).await?;
    Ok(std::convert::identity(db.fetch_order(id).await?.into()))
}

/// # Retry a failed webhook event
#[post("/billing/webhooks/<id>/retry")]
pub async fn retry_webhook(
    db: &State<Database>,
    staff: StaffContext,
    id: &str,
) -> Result<Json<v0::WebhookEventInfo>> {
    retry_webhook_core(db, &staff, id).await.map(Json)
}

/// The console's `retry_webhook`, for any caller holding a [`StaffContext`]
/// (the console route and Zrzur Desk): the same checks and records
pub(super) async fn retry_webhook_core(
    db: &Database,
    staff: &StaffContext,
    id: &str,
) -> Result<v0::WebhookEventInfo> {
    staff
        .require_step_up(db, StaffPermission::BillingManage)
        .await?;
    let event = db
        .fetch_webhook_event(id)
        .await?
        .ok_or_else(|| create_error!(NotFound))?;
    if event.status != WebhookEventStatus::Failed {
        return Err(create_error!(InvalidOperation));
    }
    let mut record = staff.record(
        "staff.billing.webhook_retry",
        Some(StaffPermission::BillingManage),
    );
    record.target_kind = Some("webhook".to_string());
    record.target_id = Some(id.to_string());
    audited(db, record, async {
        let now = epoch_ms(Timestamp::now_utc());
        db.finish_webhook_event(id, WebhookEventStatus::Received, None, now, None, now)
            .await?;
        process_webhook_event(db, id).await
    })
    .await?;
    Ok(std::convert::identity(
        db.fetch_webhook_event(id)
            .await?
            .ok_or_else(|| create_error!(NotFound))?
            .into(),
    ))
}

/// # Reconcile now
///
/// Compares orders and subscriptions with the provider (safe policy only:
/// never creates payments or refunds) and returns the open issues.
#[post("/billing/reconcile")]
pub async fn reconcile_now(
    db: &State<Database>,
    staff: StaffContext,
) -> Result<Json<Vec<v0::ReconciliationIssue>>> {
    reconcile_now_core(db, &staff).await.map(Json)
}

/// The console's `reconcile_now`, for any caller holding a [`StaffContext`]
/// (the console route and Zrzur Desk): the same checks and records
pub(super) async fn reconcile_now_core(
    db: &Database,
    staff: &StaffContext,
) -> Result<Vec<v0::ReconciliationIssue>> {
    staff
        .require_step_up(db, StaffPermission::BillingManage)
        .await?;
    let record = staff.record(
        "staff.billing.reconcile",
        Some(StaffPermission::BillingManage),
    );
    audited(db, record, reconcile(db)).await?;
    Ok(std::convert::identity(
        db.fetch_reconciliation_issues(false, 200).await?,
    ))
}

/// # Grant Plus
///
/// Plus for some days without payment, recorded with the reason. Works
/// while the store is off.
#[post("/billing/grants", data = "<data>")]
pub async fn grant(
    db: &State<Database>,
    staff: StaffContext,
    data: Form<v0::DataGrantPlus, may::Billing>,
) -> Result<Json<v0::BillingOverview>> {
    grant_core(db, &staff, data.into_inner()).await.map(Json)
}

/// The console's `grant`, for any caller holding a [`StaffContext`]
/// (the console route and Zrzur Desk): the same checks and records
pub(super) async fn grant_core(
    db: &Database,
    staff: &StaffContext,
    data: v0::DataGrantPlus,
) -> Result<v0::BillingOverview> {
    staff
        .require_step_up(db, StaffPermission::BillingManage)
        .await?;
    let data = validated(data)?;
    short_reason(&data.reason)?;
    let subject = db.fetch_user(&data.user).await?;
    if subject.bot.is_some() {
        return Err(create_error!(IsBot));
    }
    // nobody gives themselves a free subscription
    if subject.id == staff.user.id {
        return Err(create_error!(NotPrivileged));
    }
    let mut record = staff.record("staff.billing.grant", Some(StaffPermission::BillingManage));
    record.target_kind = Some("user".to_string());
    record.target_id = Some(subject.id.clone());
    record.reason = Some(data.reason.trim().chars().take(500).collect());
    record.summary = Some(format!("{} days", data.days));
    audited(
        db,
        record,
        grant_plus(db, &staff.user.id, &data.user, data.days, &data.reason),
    )
    .await?;
    crate::util::official::feather_granted(db, &data.user, data.days as i64).await;
    Ok(std::convert::identity(
        crate::routes::billing::overview_of(db, &data.user).await?,
    ))
}

/// # Grant feathers
///
/// Feathers for some days without payment, to a person (unplaced) or onto
/// a server (to the person named, or the server's owner), recorded with the
/// reason. Works while the store is off.
#[post("/billing/grants/feathers", data = "<data>")]
pub async fn grant_feathers_route(
    db: &State<Database>,
    staff: StaffContext,
    data: Form<v0::DataGrantFeathers, may::Billing>,
) -> Result<Json<v0::BillingOverview>> {
    grant_feathers_core(db, &staff, data.into_inner()).await.map(Json)
}

/// The console's `grant_feathers_route`, for the console and Zrzur Desk
pub(super) async fn grant_feathers_core(
    db: &Database,
    staff: &StaffContext,
    data: v0::DataGrantFeathers,
) -> Result<v0::BillingOverview> {
    staff
        .require_step_up(db, StaffPermission::BillingManage)
        .await?;
    let data = validated(data)?;
    short_reason(&data.reason)?;
    // who gets them, worked out the same way the grant does
    let server = match &data.server {
        Some(id) => Some(db.fetch_server(id).await?),
        None => None,
    };
    let subject_id = match (&data.user, &server) {
        (Some(user), _) => user.clone(),
        (None, Some(server)) => server.owner.clone(),
        (None, None) => {
            return Err(create_error!(FailedValidation {
                error: "user".to_string()
            }))
        }
    };
    // nobody gives themselves free feathers
    if subject_id == staff.user.id {
        return Err(create_error!(NotPrivileged));
    }
    let mut record = staff.record(
        "staff.billing.grant_feathers",
        Some(StaffPermission::BillingManage),
    );
    record.target_kind = Some("user".to_string());
    record.target_id = Some(subject_id.clone());
    record.reason = Some(data.reason.trim().chars().take(500).collect());
    record.summary = Some(format!(
        "{} feathers, {} days{}",
        data.count,
        data.days,
        server
            .as_ref()
            .map(|server| format!(", server {}", server.id))
            .unwrap_or_default()
    ));
    audited(
        db,
        record,
        grant_feathers(
            db,
            &staff.user.id,
            Some(&subject_id),
            server.as_ref().map(|server| server.id.as_str()),
            data.count,
            data.days,
            &data.reason,
        ),
    )
    .await?;
    crate::util::official::feathers_granted(
        db,
        &subject_id,
        data.count as i64,
        data.days as i64,
        server.as_ref().map(|server| server.name.as_str()),
    )
    .await;
    crate::routes::billing::overview_of(db, &subject_id).await
}

/// # End a grant
///
/// Ends given Plus, or one feather grant, before its time. Bought Plus and
/// bought feathers are never ended here (refund them instead).
#[post("/billing/grants/end", data = "<data>")]
pub async fn end_grant_route(
    db: &State<Database>,
    staff: StaffContext,
    data: Form<v0::DataEndGrant, may::Billing>,
) -> Result<Json<v0::BillingOverview>> {
    end_grant_core(db, &staff, data.into_inner()).await.map(Json)
}

/// The console's `end_grant_route`, for the console and Zrzur Desk
pub(super) async fn end_grant_core(
    db: &Database,
    staff: &StaffContext,
    data: v0::DataEndGrant,
) -> Result<v0::BillingOverview> {
    staff
        .require_step_up(db, StaffPermission::BillingManage)
        .await?;
    let data = validated(data)?;
    short_reason(&data.reason)?;
    db.fetch_user(&data.user).await?;
    let mut record = staff.record("staff.billing.end_grant", Some(StaffPermission::BillingManage));
    record.target_kind = Some("user".to_string());
    record.target_id = Some(data.user.clone());
    record.reason = Some(data.reason.trim().chars().take(500).collect());
    record.summary = Some(
        data.grant
            .clone()
            .unwrap_or_else(|| "plus".to_string()),
    );
    audited(
        db,
        record,
        end_grant(db, &staff.user.id, &data.user, data.grant.as_deref(), &data.reason),
    )
    .await?;
    crate::util::official::grant_ended(db, &data.user, data.grant.is_none(), &data.reason).await;
    crate::routes::billing::overview_of(db, &data.user).await
}

fn region_view(
    regional: &revolt_config::RegionalPrices,
    country: &str,
    stored: Option<&revolt_database::PriceRegion>,
) -> v0::PriceRegionView {
    let built_in = revolt_database::built_in_tier(country);
    let tier = stored.map(|region| region.tier).unwrap_or(built_in);
    v0::PriceRegionView {
        country: country.to_string(),
        tier,
        percent: regional.percent(tier),
        built_in_tier: built_in,
        changed: stored.is_some(),
    }
}

/// # Prices by country
///
/// Each country's purchasing-power tier (P7-06): the ones outside tier 1
/// and the ones staff moved.
#[get("/billing/prices")]
pub async fn price_regions(db: &State<Database>, staff: StaffContext) -> Result<Json<v0::PriceRegions>> {
    staff.require(db, StaffPermission::BillingRead).await?;
    let regional = revolt_config::config().await.features.billing.regional;
    let stored = db.fetch_price_regions().await?;
    let mut countries: Vec<String> = revolt_database::BUILT_IN_TIERS
        .iter()
        .flat_map(|(_, list)| list.iter().map(|c| c.to_string()))
        .chain(stored.iter().map(|region| region.country.clone()))
        .collect();
    countries.sort();
    countries.dedup();
    Ok(Json(v0::PriceRegions {
        enabled: regional.enabled,
        tiers: regional.tiers.clone(),
        countries: countries
            .iter()
            .map(|country| {
                region_view(&regional, country, stored.iter().find(|r| &r.country == country))
            })
            .collect(),
    }))
}

/// # Move a country to another price tier
///
/// Applies to orders made from now on; orders already made keep their
/// price. Leaving out `tier` puts the country back where the code has it.
#[put("/billing/prices/<country>", data = "<data>")]
pub async fn set_price_region(
    db: &State<Database>,
    staff: StaffContext,
    country: &str,
    data: Form<v0::DataPriceRegion, may::Billing>,
) -> Result<Json<v0::PriceRegionView>> {
    staff
        .require_step_up(db, StaffPermission::BillingManage)
        .await?;
    let data = validated(data.into_inner())?;
    short_reason(&data.reason)?;
    let country = revolt_database::country_code(country).ok_or_else(|| create_error!(InvalidOperation))?;
    if data
        .tier
        .is_some_and(|tier| !(1..=revolt_database::MAX_PRICE_TIER).contains(&tier))
    {
        return Err(create_error!(InvalidOperation));
    }
    let mut record = staff.record("staff.billing.price_region", Some(StaffPermission::BillingManage));
    record.target_kind = Some("country".to_string());
    record.target_id = Some(country.clone());
    record.reason = Some(data.reason.trim().chars().take(500).collect());
    record.summary = Some(match data.tier {
        Some(tier) => format!("tier {tier}"),
        None => "built-in tier".to_string(),
    });
    let region = data.tier.map(|tier| revolt_database::PriceRegion {
        country: country.clone(),
        tier,
        changed_by: staff.user.id.clone(),
        changed_at: epoch_ms(Timestamp::now_utc()),
    });
    audited(db, record, async {
        match &region {
            Some(region) => db.save_price_region(region).await,
            None => db.delete_price_region(&country).await,
        }
    })
    .await?;
    let regional = revolt_config::config().await.features.billing.regional;
    Ok(Json(region_view(&regional, &country, region.as_ref())))
}
