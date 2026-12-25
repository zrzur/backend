use futures::TryStreamExt;
use mongodb::{
    bson::{to_bson, Document},
    options::ReplaceOptions,
};
use revolt_models::v0::{RoomApp, RoomAppState};
use revolt_result::Result;

use super::AbstractRoomApps;
use crate::{Bot, MongoDb, RoomAppConsent};

static BOTS: &str = "bots";
static CONSENTS: &str = "room_app_consents";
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
        let state = match state {
            Some(state) => to_bson(&state).map_err(|_| create_error!(InternalError))?,
            None => doc! { "$exists": true }.into(),
        };
        self.find_room_apps(doc! { "room_app.state": state, "_id": { "$gt": after.unwrap_or_default() } }, limit).await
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

    async fn fetch_room_app_consent(&self, user_id: &str, app_id: &str) -> Result<Option<RoomAppConsent>> {
        self.col::<RoomAppConsent>(CONSENTS)
            .find_one(doc! { "_id": RoomAppConsent::key(user_id, app_id) })
            .await
            .map_err(|_| create_database_error!("find_one", CONSENTS))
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
        self.delete_consents(doc! { "_id": RoomAppConsent::key(user_id, app_id) }).await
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
}
