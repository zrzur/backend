use futures::TryStreamExt;
use mongodb::{
    bson::{to_bson, Document},
    options::ReplaceOptions,
};
use revolt_models::v0::{RoomApp, RoomAppAd, RoomAppAdSeen, RoomAppAdState, RoomAppState};
use revolt_result::Result;

use super::AbstractRoomApps;
use crate::{Bot, MongoDb, RoomAppAdCount, RoomAppConsent, RoomAppDayCount, RoomAppPrint};

static BOTS: &str = "bots";
static CONSENTS: &str = "room_app_consents";
static ADS: &str = "room_app_ads";
static AD_DAYS: &str = "room_app_ad_days";
static DAYS: &str = "room_app_days";
static PRINTS: &str = "room_app_prints";
/// Bots one person tests at most
const TESTING: i64 = 100;

impl MongoDb {
    async fn find_room_apps(&self, filter: Document, limit: i64) -> Result<Vec<Bot>> {
        self.col::<Bot>(BOTS)
            .find(filter)
            .sort(doc! { "_id": 1_i32 })
            .limit(limit)
            .await
            .map_err(|_| create_database_error!("find", BOTS))?
            .try_collect()
            .await
            .map_err(|_| create_database_error!("find", BOTS))
    }

    async fn delete_consents(&self, filter: Document) -> Result<()> {
        self.col::<Document>(CONSENTS)
            .delete_many(filter)
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("delete_many", CONSENTS))
    }
}

#[async_trait]
impl AbstractRoomApps for MongoDb {
    async fn save_room_app(&self, bot_id: &str, revision: Option<i64>, app: Option<&RoomApp>) -> Result<bool> {
        let filter = match revision {
            Some(revision) => doc! { "_id": bot_id, "room_app.revision": revision },
            None => doc! { "_id": bot_id, "room_app": { "$exists": false } },
        };
        let change = match app {
            Some(app) => doc! { "$set": { "room_app": to_bson(app).map_err(|_| create_error!(InternalError))? } },
            None => doc! { "$unset": { "room_app": 1_i32 } },
        };
        self.col::<Document>(BOTS)
            .update_one(filter, change)
            .await
            .map(|done| done.matched_count == 1)
            .map_err(|_| create_database_error!("update_one", BOTS))
    }

    async fn fetch_published_room_apps(&self, limit: i64) -> Result<Vec<Bot>> {
        self.find_room_apps(doc! { "room_app.state": "published" }, limit).await
    }

    async fn fetch_room_apps(&self, state: Option<RoomAppState>, after: Option<&str>, limit: i64) -> Result<Vec<Bot>> {
        let mut filter = match state {
            // as `room_app_waits` has it
            Some(RoomAppState::Review) => doc! { "$or": [
                { "room_app.state": "review" },
                { "room_app.state": "published", "room_app.new_look": { "$exists": true } },
                { "room_app.state": "paused", "room_app.stopped": { "$ne": true }, "room_app.paused_from": "review" },
                { "room_app.state": "paused", "room_app.stopped": { "$ne": true }, "room_app.paused_from": "published", "room_app.new_look": { "$exists": true } },
            ] },
            Some(state) => doc! { "room_app.state": to_bson(&state).map_err(|_| create_error!(InternalError))? },
            None => doc! { "room_app.state": { "$exists": true } },
        };
        filter.insert("_id", doc! { "$gt": after.unwrap_or_default() });
        self.find_room_apps(filter, limit).await
    }

    async fn fetch_room_apps_in_testing(&self, user_id: &str) -> Result<Vec<Bot>> {
        let filter = doc! {
            "room_app.state": { "$in": ["testing", "review"] },
            "$or": [{ "owner": user_id }, { "room_app.testers": user_id }],
        };
        self.find_room_apps(filter, TESTING).await
    }

    async fn save_room_app_consent(&self, consent: &RoomAppConsent) -> Result<()> {
        self.col::<RoomAppConsent>(CONSENTS)
            .replace_one(doc! { "_id": &consent.id }, consent)
            .with_options(ReplaceOptions::builder().upsert(true).build())
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("replace_one", CONSENTS))
    }

    async fn fetch_room_app_consent(&self, user_id: &str, app_id: &str, test: bool) -> Result<Option<RoomAppConsent>> {
        self.col::<RoomAppConsent>(CONSENTS)
            .find_one(doc! { "_id": RoomAppConsent::key(user_id, app_id, test) })
            .await
            .map_err(|_| create_database_error!("find_one", CONSENTS))
    }

    async fn fetch_room_app_consents_of(&self, app_id: &str, user_ids: &[String], test: bool) -> Result<Vec<RoomAppConsent>> {
        let ids: Vec<String> = user_ids.iter().map(|user| RoomAppConsent::key(user, app_id, test)).collect();
        self.col::<RoomAppConsent>(CONSENTS)
            .find(doc! { "_id": { "$in": ids } })
            .await
            .map_err(|_| create_database_error!("find", CONSENTS))?
            .try_collect()
            .await
            .map_err(|_| create_database_error!("find", CONSENTS))
    }

    async fn fetch_room_app_consents(&self, user_id: &str) -> Result<Vec<RoomAppConsent>> {
        self.col::<RoomAppConsent>(CONSENTS)
            .find(doc! { "user": user_id })
            .sort(doc! { "_id": 1_i32 })
            .await
            .map_err(|_| create_database_error!("find", CONSENTS))?
            .try_collect()
            .await
            .map_err(|_| create_database_error!("find", CONSENTS))
    }

    async fn delete_room_app_consent(&self, user_id: &str, app_id: &str) -> Result<()> {
        let both = [false, true].map(|test| RoomAppConsent::key(user_id, app_id, test));
        self.delete_consents(doc! { "_id": { "$in": both.to_vec() } }).await
    }

    async fn delete_room_app_consents(&self, app_id: &str) -> Result<()> {
        self.delete_consents(doc! { "app": app_id }).await
    }

    async fn forget_room_app_person(&self, user_id: &str) -> Result<()> {
        self.delete_consents(doc! { "user": user_id }).await?;
        self.col::<Document>(BOTS)
            .update_many(doc! { "room_app.testers": user_id }, doc! { "$pull": { "room_app.testers": user_id } })
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("update_many", BOTS))
    }

    async fn save_room_app_ad(&self, revision: Option<i64>, ad: &RoomAppAd) -> Result<bool> {
        let ads = self.col::<RoomAppAd>(ADS);
        let Some(revision) = revision else {
            return ads.insert_one(ad).await.map(|_| true).map_err(|_| create_database_error!("insert_one", ADS));
        };
        ads.replace_one(doc! { "_id": &ad.id, "revision": revision }, ad)
            .await
            .map(|done| done.matched_count == 1)
            .map_err(|_| create_database_error!("replace_one", ADS))
    }

    async fn fetch_room_app_ad(&self, id: &str) -> Result<RoomAppAd> {
        self.col::<RoomAppAd>(ADS)
            .find_one(doc! { "_id": id })
            .await
            .map_err(|_| create_database_error!("find_one", ADS))?
            .ok_or_else(|| create_error!(NotFound))
    }

    async fn fetch_room_app_ads(
        &self,
        state: Option<RoomAppAdState>,
        now: i64,
        before: Option<&str>,
        limit: i64,
    ) -> Result<Vec<RoomAppAd>> {
        let mut filter = match state {
            None => doc! {},
            Some(RoomAppAdState::Draft) => doc! { "state": "draft" },
            Some(RoomAppAdState::Stopped) => doc! { "state": "stopped" },
            Some(RoomAppAdState::Planned) => doc! { "state": "planned", "from": { "$gt": now } },
            Some(RoomAppAdState::Running) => doc! { "state": "planned", "until": { "$gt": now }, "from": { "$lte": now } },
            Some(RoomAppAdState::Over) => doc! { "state": "planned", "until": { "$lte": now } },
        };
        if let Some(before) = before {
            filter.insert("_id", doc! { "$lt": before });
        }
        self.col::<RoomAppAd>(ADS)
            .find(filter)
            .sort(doc! { "_id": -1_i32 })
            .limit(limit.max(1))
            .await
            .map_err(|_| create_database_error!("find", ADS))?
            .try_collect()
            .await
            .map_err(|_| create_database_error!("find", ADS))
    }

    async fn count_room_app_ad(&self, ad: &str, day: &str, what: RoomAppAdSeen) -> Result<()> {
        self.col::<Document>(AD_DAYS)
            .update_one(
                doc! { "_id": format!("{ad}:{day}") },
                doc! { "$inc": { super::super::ads::seen_word(what): 1_i64 }, "$setOnInsert": { "ad": ad, "day": day } },
            )
            .upsert(true)
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("update_one", AD_DAYS))
    }

    async fn count_room_app_day(&self, app: &str, day: &str, began: bool, people: i64) -> Result<()> {
        self.col::<Document>(DAYS)
            .update_one(
                doc! { "_id": format!("{app}:{day}") },
                doc! {
                    "$inc": { "started": began as i64, "joined": 1_i64 },
                    "$max": { "most_people": people },
                    "$setOnInsert": { "app": app, "day": day },
                },
            )
            .upsert(true)
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("update_one", DAYS))
    }

    async fn fetch_room_app_days(&self, app: &str, from: &str) -> Result<Vec<RoomAppDayCount>> {
        self.col::<RoomAppDayCount>(DAYS)
            // the id says both, so it needs no index of its own
            .find(doc! { "_id": { "$gte": format!("{app}:{from}"), "$lt": format!("{app};") } })
            .sort(doc! { "_id": 1_i32 })
            .await
            .map_err(|_| create_database_error!("find", DAYS))?
            .try_collect()
            .await
            .map_err(|_| create_database_error!("find", DAYS))
    }

    async fn save_room_app_print(&self, print: &RoomAppPrint) -> Result<()> {
        self.col::<RoomAppPrint>(PRINTS)
            .replace_one(doc! { "_id": &print.id }, print)
            .upsert(true)
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("replace_one", PRINTS))
    }

    async fn fetch_room_app_print(&self, app: &str) -> Result<Option<RoomAppPrint>> {
        self.col::<RoomAppPrint>(PRINTS).find_one(doc! { "_id": app }).await.map_err(|_| create_database_error!("find_one", PRINTS))
    }

    async fn fetch_room_app_prints_to_check(&self, since: i64, away: i64) -> Result<Vec<RoomAppPrint>> {
        self.col::<RoomAppPrint>(PRINTS)
            .find(doc! { "$or": [{ "changes.at": { "$gte": since } }, { "away_since": { "$lte": away } }, { "parts": { "$size": 0 } }] })
            .await
            .map_err(|_| create_database_error!("find", PRINTS))?
            .try_collect()
            .await
            .map_err(|_| create_database_error!("find", PRINTS))
    }

    async fn delete_room_app_days(&self, app: &str) -> Result<()> {
        self.col::<Document>(PRINTS).delete_one(doc! { "_id": app }).await.map_err(|_| create_database_error!("delete_one", PRINTS))?;
        self.col::<Document>(DAYS)
            .delete_many(doc! { "_id": { "$gte": format!("{app}:"), "$lt": format!("{app};") } })
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("delete_many", DAYS))
    }

    async fn fetch_room_app_ad_days(&self, ad: &str, from: &str) -> Result<Vec<RoomAppAdCount>> {
        self.col::<RoomAppAdCount>(AD_DAYS)
            // the id says both, so it needs no index of its own
            .find(doc! { "_id": { "$gte": format!("{ad}:{from}"), "$lt": format!("{ad};") } })
            .sort(doc! { "_id": 1_i32 })
            .await
            .map_err(|_| create_database_error!("find", AD_DAYS))?
            .try_collect()
            .await
            .map_err(|_| create_database_error!("find", AD_DAYS))
    }
}
