use revolt_models::v0::{RoomApp, RoomAppAd, RoomAppAdSeen, RoomAppAdState, RoomAppLink, RoomAppState};
use revolt_result::Result;

use super::AbstractRoomApps;
use crate::{room_app_ad_state, room_app_waits, Bot, ReferenceDb, RoomAppAdCount, RoomAppConsent, RoomAppDayCount, RoomAppPrint};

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
            .filter(|b| b.room_app.as_ref().is_some_and(|a| state.is_none_or(|state| a.state == state || state == RoomAppState::Review && room_app_waits(a).is_some())))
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

    async fn fetch_room_app_consent(&self, user_id: &str, app_id: &str, test: bool) -> Result<Option<RoomAppConsent>> {
        Ok(self.room_app_consents.lock().await.get(&RoomAppConsent::key(user_id, app_id, test)).cloned())
    }

    async fn fetch_room_app_consents_of(&self, app_id: &str, user_ids: &[String], test: bool) -> Result<Vec<RoomAppConsent>> {
        let all = self.room_app_consents.lock().await;
        Ok(user_ids.iter().filter_map(|user| all.get(&RoomAppConsent::key(user, app_id, test)).cloned()).collect())
    }

    async fn fetch_room_app_consents(&self, user_id: &str) -> Result<Vec<RoomAppConsent>> {
        let all = self.room_app_consents.lock().await;
        let mut found: Vec<RoomAppConsent> = all.values().filter(|c| c.user == user_id).cloned().collect();
        found.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(found)
    }

    async fn delete_room_app_consent(&self, user_id: &str, app_id: &str) -> Result<()> {
        let mut all = self.room_app_consents.lock().await;
        for test in [false, true] {
            all.remove(&RoomAppConsent::key(user_id, app_id, test));
        }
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

    async fn save_room_app_ad(&self, revision: Option<i64>, ad: &RoomAppAd) -> Result<bool> {
        let mut ads = self.room_app_ads.lock().await;
        if ads.get(&ad.id).map(|old| old.revision) != revision {
            return Ok(false);
        }
        ads.insert(ad.id.clone(), ad.clone());
        Ok(true)
    }

    async fn fetch_room_app_ad(&self, id: &str) -> Result<RoomAppAd> {
        self.room_app_ads.lock().await.get(id).cloned().ok_or_else(|| create_error!(NotFound))
    }

    async fn fetch_room_app_ads(
        &self,
        state: Option<RoomAppAdState>,
        now: i64,
        before: Option<&str>,
        limit: i64,
    ) -> Result<Vec<RoomAppAd>> {
        let ads = self.room_app_ads.lock().await;
        let mut found: Vec<RoomAppAd> = ads
            .values()
            .filter(|ad| before.is_none_or(|before| ad.id.as_str() < before))
            .filter(|ad| state.is_none_or(|state| room_app_ad_state(ad, now) == state))
            .cloned()
            .collect();
        found.sort_by(|a, b| b.id.cmp(&a.id));
        found.truncate(limit.max(0) as usize);
        Ok(found)
    }

    async fn count_room_app_ad(&self, ad: &str, day: &str, what: RoomAppAdSeen) -> Result<()> {
        let mut days = self.room_app_ad_days.lock().await;
        let id = format!("{ad}:{day}");
        let count = days.entry(id.clone()).or_insert_with(|| RoomAppAdCount {
            id,
            ad: ad.to_string(),
            day: day.to_string(),
            shown: 0,
            opened: 0,
            pressed: 0,
        });
        match what {
            RoomAppAdSeen::Shown => count.shown += 1,
            RoomAppAdSeen::Opened => count.opened += 1,
            RoomAppAdSeen::Pressed => count.pressed += 1,
        }
        Ok(())
    }

    async fn count_room_app_day(&self, app: &str, day: &str, began: bool, people: i64) -> Result<()> {
        let mut days = self.room_app_days.lock().await;
        let id = format!("{app}:{day}");
        let count = days.entry(id.clone()).or_insert_with(|| RoomAppDayCount {
            id,
            app: app.to_string(),
            day: day.to_string(),
            started: 0,
            joined: 0,
            most_people: 0,
        });
        count.started += began as i64;
        count.joined += 1;
        count.most_people = count.most_people.max(people);
        Ok(())
    }

    async fn fetch_room_app_days(&self, app: &str, from: &str) -> Result<Vec<RoomAppDayCount>> {
        let days = self.room_app_days.lock().await;
        let mut found: Vec<RoomAppDayCount> = days.values().filter(|d| d.app == app && d.day.as_str() >= from).cloned().collect();
        found.sort_by(|a, b| a.day.cmp(&b.day));
        Ok(found)
    }

    async fn save_room_app_print(&self, print: &RoomAppPrint) -> Result<()> {
        self.room_app_prints.lock().await.insert(print.id.clone(), print.clone());
        Ok(())
    }

    async fn fetch_room_app_print(&self, app: &str) -> Result<Option<RoomAppPrint>> {
        Ok(self.room_app_prints.lock().await.get(app).cloned())
    }

    async fn fetch_room_app_prints_to_check(&self, since: i64, away: i64) -> Result<Vec<RoomAppPrint>> {
        Ok(self.room_app_prints.lock().await.values().filter(|p| p.changes.iter().any(|c| c.at >= since) || p.away_since.is_some_and(|at| at <= away) || p.parts.is_empty()).cloned().collect())
    }

    async fn delete_room_app_days(&self, app: &str) -> Result<()> {
        self.room_app_prints.lock().await.remove(app);
        self.room_app_days.lock().await.retain(|_, d| d.app != app);
        Ok(())
    }

    async fn insert_room_app_link(&self, link: &RoomAppLink) -> Result<()> {
        self.room_app_links.lock().await.insert(link.id.clone(), link.clone());
        Ok(())
    }

    async fn fetch_room_app_link(&self, app: &str, id: &str, now: i64) -> Result<Option<RoomAppLink>> {
        Ok(self.room_app_links.lock().await.get(id).filter(|l| l.app == app && l.until.is_none_or(|until| until > now)).cloned())
    }

    async fn fetch_room_app_links(&self, app: &str) -> Result<Vec<RoomAppLink>> {
        let links = self.room_app_links.lock().await;
        let mut found: Vec<RoomAppLink> = links.values().filter(|l| l.app == app && l.until.is_none()).cloned().collect();
        found.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(found)
    }

    async fn count_room_app_links(&self, app: &str, stay: bool) -> Result<u64> {
        Ok(self.room_app_links.lock().await.values().filter(|l| l.app == app && l.until.is_none() == stay).count() as u64)
    }

    async fn delete_room_app_link(&self, app: &str, id: &str) -> Result<Option<RoomAppLink>> {
        let mut links = self.room_app_links.lock().await;
        if links.get(id).is_none_or(|l| l.app != app) {
            return Ok(None);
        }
        Ok(links.remove(id))
    }

    async fn delete_room_app_links(&self, app: Option<&str>, now: i64) -> Result<Vec<RoomAppLink>> {
        let mut links = self.room_app_links.lock().await;
        let gone = |l: &RoomAppLink| app.map_or(l.until.is_some_and(|until| until <= now), |app| l.app == app);
        let found: Vec<RoomAppLink> = links.values().filter(|l| gone(l)).cloned().collect();
        links.retain(|_, l| !gone(l));
        Ok(found)
    }

    async fn fetch_room_app_ad_days(&self, ad: &str, from: &str) -> Result<Vec<RoomAppAdCount>> {
        let days = self.room_app_ad_days.lock().await;
        let mut found: Vec<RoomAppAdCount> = days.values().filter(|d| d.ad == ad && d.day.as_str() >= from).cloned().collect();
        found.sort_by(|a, b| a.day.cmp(&b.day));
        Ok(found)
    }
}
