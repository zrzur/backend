use revolt_models::v0::{RoomApp, RoomAppState};
use revolt_result::Result;

use super::AbstractRoomApps;
use crate::{Bot, ReferenceDb, RoomAppConsent};

#[async_trait]
impl AbstractRoomApps for ReferenceDb {
    async fn save_room_app(&self, bot_id: &str, revision: Option<i64>, app: Option<&RoomApp>) -> Result<bool> {
        let mut bots = self.bots.lock().await;
        let bot = bots.get_mut(bot_id).ok_or_else(|| create_error!(NotFound))?;
        if bot.room_app.as_ref().map(|a| a.revision) != revision {
            return Ok(false);
        }
        bot.room_app = app.cloned();
        Ok(true)
    }

    async fn fetch_published_room_apps(&self, limit: i64) -> Result<Vec<Bot>> {
        let bots = self.bots.lock().await;
        let mut found: Vec<Bot> =
            bots.values().filter(|b| b.room_app.as_ref().is_some_and(|a| a.state == RoomAppState::Published)).cloned().collect();
        found.sort_by(|a, b| a.id.cmp(&b.id));
        found.truncate(limit.max(0) as usize);
        Ok(found)
    }

    async fn fetch_room_apps(&self, state: Option<RoomAppState>, after: Option<&str>, limit: i64) -> Result<Vec<Bot>> {
        let bots = self.bots.lock().await;
        let mut found: Vec<Bot> = bots
            .values()
            .filter(|b| b.id.as_str() > after.unwrap_or_default())
            .filter(|b| b.room_app.as_ref().is_some_and(|a| state.is_none_or(|state| a.state == state)))
            .cloned()
            .collect();
        found.sort_by(|a, b| a.id.cmp(&b.id));
        found.truncate(limit.max(0) as usize);
        Ok(found)
    }

    async fn fetch_room_apps_in_testing(&self, user_id: &str) -> Result<Vec<Bot>> {
        let bots = self.bots.lock().await;
        let mut found: Vec<Bot> = bots
            .values()
            .filter(|b| {
                b.room_app.as_ref().is_some_and(|a| {
                    matches!(a.state, RoomAppState::Testing | RoomAppState::Review)
                        && (b.owner == user_id || a.testers.iter().any(|t| t == user_id))
                })
            })
            .cloned()
            .collect();
        found.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(found)
    }

    async fn save_room_app_consent(&self, consent: &RoomAppConsent) -> Result<()> {
        self.room_app_consents.lock().await.insert(consent.id.clone(), consent.clone());
        Ok(())
    }

    async fn fetch_room_app_consent(&self, user_id: &str, app_id: &str) -> Result<Option<RoomAppConsent>> {
        Ok(self.room_app_consents.lock().await.get(&RoomAppConsent::key(user_id, app_id)).cloned())
    }

    async fn fetch_room_app_consents(&self, user_id: &str) -> Result<Vec<RoomAppConsent>> {
        let all = self.room_app_consents.lock().await;
        let mut found: Vec<RoomAppConsent> = all.values().filter(|c| c.user == user_id).cloned().collect();
        found.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(found)
    }

    async fn delete_room_app_consent(&self, user_id: &str, app_id: &str) -> Result<()> {
        self.room_app_consents.lock().await.remove(&RoomAppConsent::key(user_id, app_id));
        Ok(())
    }

    async fn delete_room_app_consents(&self, app_id: &str) -> Result<()> {
        self.room_app_consents.lock().await.retain(|_, c| c.app != app_id);
        Ok(())
    }

    async fn forget_room_app_person(&self, user_id: &str) -> Result<()> {
        self.room_app_consents.lock().await.retain(|_, c| c.user != user_id);
        for app in self.bots.lock().await.values_mut().filter_map(|b| b.room_app.as_mut()) {
            app.testers.retain(|t| t != user_id);
        }
        Ok(())
    }
}
