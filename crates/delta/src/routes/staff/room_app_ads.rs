//! Ads in the shelf of activities, in the admin console (proposal 0072).
//! Only the platform's team makes them. All of it needs
//! `platform.ads.manage`, every change is in the platform audit log, and an
//! ad runs only after every point of `ROOM_APP_AD_CHECKS` was ticked for the
//! revision that runs. Changing a running one takes it out of the shelf.

use revolt_config::config;
use revolt_database::{
    change_room_app_ad, plan_room_app_ad, room_app_ad_day_before, room_app_ad_state, stop_room_app_ad, voice::room_clock,
    AuditRecord, Database, File, StaffPermission, ROOM_APP_AD_CHECKS,
};
use revolt_models::v0::{
    self, DataRoomAppAd, RoomAppAd, RoomAppAdCard, RoomAppAdDay, RoomAppAdKind, RoomAppAdState, RoomAppCard, RoomAppState,
};
use revolt_result::{create_error, Result};
use rocket::{serde::json::Json, State};
use serde::{Deserialize, Serialize};

use super::form::{may, Form};
use super::{audited::audited, reason, room_apps::ticked, StaffContext};
use crate::routes::{
    bots::room_app::{fits, own_hosts},
    channels::{room_app_shelf::ad_card, room_apps::card},
};

const PAGE: i64 = 50;
const NEEDS: StaffPermission = StaffPermission::AdsManage;

async fn allowed(db: &Database, staff: &StaffContext) -> Result<()> {
    staff.require(db, NEEDS).await?;
    super::room_apps::on().await
}

fn now() -> i64 {
    room_clock() as i64
}

/// With the state the clock gives it
fn by_now(ad: RoomAppAd) -> Json<RoomAppAd> {
    Json(RoomAppAd { state: room_app_ad_state(&ad, now()), ..ad })
}

fn log(staff: &StaffContext, action: &str, ad: &RoomAppAd, summary: String) -> AuditRecord {
    let mut record = staff.record(action, Some(NEEDS));
    record.target_kind = Some("room_app_ad".to_string());
    record.target_id = Some(ad.id.clone());
    record.summary = Some(summary);
    record
}

/// The card of the activity an ad is for, if everybody can open it
async fn activity_of(db: &Database, id: &str) -> Result<Option<RoomAppCard>> {
    let bot = match db.fetch_bot(id).await {
        Ok(bot) => bot,
        Err(error) if matches!(error.error_type, revolt_result::ErrorType::NotFound) => return Ok(None),
        Err(error) => return Err(error),
    };
    match &bot.room_app {
        Some(app) if app.state == RoomAppState::Published => Ok(Some(card(&bot, app, &db.fetch_user(&bot.id).await?, false, false))),
        _ => Ok(None),
    }
}

/// # Ads in the shelf
///
/// `state` is draft, planned, running, over or stopped; without one all of
/// them. The newest first, 50 at a time; `after` is the last id of the page
/// before.
#[get("/room-app-ads?<state>&<after>")]
pub async fn list(db: &State<Database>, staff: StaffContext, state: Option<&str>, after: Option<&str>) -> Result<Json<Vec<RoomAppAd>>> {
    allowed(db, &staff).await?;
    let state: Option<RoomAppAdState> = match state {
        None | Some("all") => None,
        Some(name) => Some(serde_json::from_value(name.into()).map_err(|_| create_error!(InvalidOperation))?),
    };
    let ads = db.fetch_room_app_ads(state, now(), after, PAGE).await?;
    Ok(Json(ads.into_iter().map(|ad| by_now(ad).into_inner()).collect()))
}

#[derive(Serialize)]
pub struct AdDetail {
    #[serde(flatten)]
    pub ad: RoomAppAd,
    /// Exactly what the shelf gets in the language that was asked for;
    /// missing if its activity cannot be opened by everybody
    pub shown_as: Option<RoomAppAdCard>,
}

/// # One ad, and how it looks
#[get("/room-app-ads/<id>?<lang>")]
pub async fn detail(db: &State<Database>, staff: StaffContext, id: &str, lang: Option<&str>) -> Result<Json<AdDetail>> {
    allowed(db, &staff).await?;
    let ad = db.fetch_room_app_ad(id).await?;
    let app = match &ad.app_id {
        Some(app) => activity_of(db, app).await?,
        None => None,
    };
    let there = ad.kind == RoomAppAdKind::Outside || app.is_some();
    let shown_as = there.then(|| ad_card(ad.clone(), app, lang.unwrap_or("en")));
    Ok(Json(AdDetail { ad: by_now(ad).into_inner(), shown_as }))
}

fn files(ad: &RoomAppAd) -> Vec<String> {
    [&ad.icon, &ad.cover, &ad.preview].into_iter().flatten().map(|file| file.id.clone()).collect()
}

/// Make an ad, or change `old`
async fn save(db: &Database, staff: &StaffContext, old: Option<RoomAppAd>, data: DataRoomAppAd) -> Result<Json<RoomAppAd>> {
    let mut ad = change_room_app_ad(old.as_ref(), &data, &own_hosts(&config().await))?;
    if let Some(app) = &ad.app_id {
        if db.fetch_bot(app).await.ok().and_then(|bot| bot.room_app).is_none() {
            return Err(create_error!(FailedValidation { error: "app_id".to_string() }));
        }
    }
    let new = |has: &Option<v0::File>, wanted: &Option<String>| has.as_ref().map(|file| &file.id) != wanted.as_ref();
    let mut slots = vec![];
    // an ad for an activity has no pictures of its own
    if data.kind == RoomAppAdKind::Outside {
        for (what, tag, has, wanted) in
            [("icon", "icons", &ad.icon, &data.icon), ("cover", "banners", &ad.cover, &data.cover), ("preview", "previews", &ad.preview, &data.preview)]
        {
            if new(has, wanted) {
                slots.push((what, tag, wanted.as_ref()));
            }
        }
    }
    // all of them are looked at before one is taken
    for (what, tag, wanted) in &slots {
        if let Some(id) = wanted {
            fits(db, &staff.user.id, tag, id, what).await?;
        }
    }
    let changed = slots.iter().map(|(what, ..)| *what).collect::<Vec<_>>().join(",");
    let action = if old.is_some() { "staff.room_app_ad.change" } else { "staff.room_app_ad.create" };
    let record = log(staff, action, &RoomAppAd { id: ad.id.clone(), ..Default::default() }, format!("revision={} files={changed}", ad.revision));
    let id = ad.id.clone();
    let mut taken = vec![];
    let stored = audited(db, record, async {
        for (what, tag, wanted) in slots {
            let slot = match what {
                "icon" => &mut ad.icon,
                "cover" => &mut ad.cover,
                _ => &mut ad.preview,
            };
            *slot = match wanted {
                Some(file) => {
                    let file: v0::File = File::use_room_app_ad(db, tag, file, &id, &staff.user.id).await?.into();
                    taken.push(file.id.clone());
                    Some(file)
                }
                None => None,
            };
        }
        if db.save_room_app_ad(old.as_ref().map(|old| old.revision), &ad).await? { Ok(()) } else { Err(create_error!(OperationFailed)) }
    })
    .await;
    // what nothing points at any more goes: the old ones, or the new ones
    let kept = files(&ad);
    let left = if stored.is_ok() { old.iter().flat_map(files).filter(|id| !kept.contains(id)).collect() } else { taken };
    for id in left {
        db.mark_attachment_as_deleted(&id).await?;
    }
    stored?;
    Ok(by_now(ad))
}

/// # Make an ad
#[post("/room-app-ads", data = "<data>")]
pub async fn create(db: &State<Database>, staff: StaffContext, data: Form<DataRoomAppAd, may::Ads>) -> Result<Json<RoomAppAd>> {
    allowed(db, &staff).await?;
    save(db, &staff, None, data.into_inner()).await
}

/// The ad, if it is still the one that was looked at
async fn at(db: &Database, id: &str, revision: Option<i64>) -> Result<RoomAppAd> {
    let ad = db.fetch_room_app_ad(id).await?;
    if Some(ad.revision) == revision { Ok(ad) } else { Err(create_error!(OperationFailed)) }
}

/// # Change an ad
///
/// All of it, with the `revision` that was read. It is a draft again, also
/// if it was running.
#[put("/room-app-ads/<id>", data = "<data>")]
pub async fn change(db: &State<Database>, staff: StaffContext, id: &str, data: Form<DataRoomAppAd, may::Ads>) -> Result<Json<RoomAppAd>> {
    allowed(db, &staff).await?;
    let old = at(db, id, data.revision).await?;
    save(db, &staff, Some(old), data.into_inner()).await
}

async fn replace(db: &Database, record: AuditRecord, old: &RoomAppAd, new: RoomAppAd) -> Result<Json<RoomAppAd>> {
    audited(db, record, async {
        if db.save_room_app_ad(Some(old.revision), &new).await? { Ok(()) } else { Err(create_error!(OperationFailed)) }
    })
    .await?;
    Ok(by_now(new))
}

#[derive(Deserialize)]
pub struct DataPlan {
    pub revision: i64,
    /// Milliseconds since 1970
    pub from: i64,
    pub until: i64,
    /// All of `ROOM_APP_AD_CHECKS`
    #[serde(default)]
    pub checks: Vec<String>,
}

/// # Plan an ad
///
/// From then on it runs by itself, 90 days at the longest.
#[post("/room-app-ads/<id>/plan", data = "<data>")]
pub async fn plan(db: &State<Database>, staff: StaffContext, id: &str, data: Form<DataPlan, may::Ads>) -> Result<Json<RoomAppAd>> {
    allowed(db, &staff).await?;
    let ticks = ticked(&ROOM_APP_AD_CHECKS, &data.checks, true)?;
    let old = at(db, id, Some(data.revision)).await?;
    if let Some(app) = &old.app_id {
        if activity_of(db, app).await?.is_none() {
            return Err(create_error!(FailedValidation { error: "app_id".to_string() }));
        }
    }
    let new = plan_room_app_ad(&old, data.from, data.until, now())?;
    let summary = format!("revision={} from={} until={} checks={}", old.revision, data.from, data.until, ticks.join(","));
    replace(db, log(&staff, "staff.room_app_ad.plan", &old, summary), &old, new).await
}

#[derive(Deserialize)]
pub struct DataStop {
    pub reason: String,
}

/// # Stop an ad
///
/// Out of every shelf at once.
#[post("/room-app-ads/<id>/stop", data = "<data>")]
pub async fn stop(db: &State<Database>, staff: StaffContext, id: &str, data: Form<DataStop, may::Ads>) -> Result<Json<RoomAppAd>> {
    allowed(db, &staff).await?;
    let why = reason(&data.reason)?;
    let old = db.fetch_room_app_ad(id).await?;
    let new = stop_room_app_ad(&old, &why)?;
    let mut record = log(&staff, "staff.room_app_ad.stop", &old, format!("revision={}", old.revision));
    record.reason = Some(why);
    replace(db, record, &old, new).await
}

/// # The numbers of an ad
///
/// Per day (UTC), only days with a number; at most 400 days back.
#[get("/room-app-ads/<id>/numbers?<days>")]
pub async fn numbers(db: &State<Database>, staff: StaffContext, id: &str, days: Option<i64>) -> Result<Json<Vec<RoomAppAdDay>>> {
    allowed(db, &staff).await?;
    let from = room_app_ad_day_before(now(), days.unwrap_or(30).clamp(1, 400));
    let counts = db.fetch_room_app_ad_days(id, &from).await?;
    let day = |count: revolt_database::RoomAppAdCount| RoomAppAdDay {
        day: count.day,
        shown: count.shown,
        opened: count.opened,
        pressed: count.pressed,
    };
    Ok(Json(counts.into_iter().map(day).collect()))
}
