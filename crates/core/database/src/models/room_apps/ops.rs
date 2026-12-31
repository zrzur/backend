use revolt_models::v0::{RoomApp, RoomAppAd, RoomAppAdSeen, RoomAppAdState, RoomAppLink, RoomAppState};
use revolt_result::Result;

use crate::{Bot, RoomAppAdCount, RoomAppConsent, RoomAppDayCount, RoomAppPrint};

#[cfg(feature = "mongodb")]
mod mongodb;
mod reference;

#[async_trait]
pub trait AbstractRoomApps: Sync + Send {
    /// Store (or remove) a bot's activity, only while the stored one still
    /// has the revision that was read (`None`: there was none). `false`:
    /// somebody else changed it meanwhile.
    async fn save_room_app(&self, bot_id: &str, revision: Option<i64>, app: Option<&RoomApp>) -> Result<bool>;

    /// Bots whose activity everybody may open, by id
    async fn fetch_published_room_apps(&self, limit: i64) -> Result<Vec<Bot>>;

    /// Activities for the platform's team, by the bot's id: in one state, or all.
    /// Those in review include published ones whose new name or picture waits
    async fn fetch_room_apps(&self, state: Option<RoomAppState>, after: Option<&str>, limit: i64) -> Result<Vec<Bot>>;

    /// Bots whose activity is being tried and this person owns or tests
    async fn fetch_room_apps_in_testing(&self, user_id: &str) -> Result<Vec<Bot>>;

    async fn save_room_app_consent(&self, consent: &RoomAppConsent) -> Result<()>;
    /// `test`: for the version that is not reviewed yet
    async fn fetch_room_app_consent(&self, user_id: &str, app_id: &str, test: bool) -> Result<Option<RoomAppConsent>>;
    /// Of these people, what each allowed this one activity
    async fn fetch_room_app_consents_of(&self, app_id: &str, user_ids: &[String], test: bool) -> Result<Vec<RoomAppConsent>>;
    async fn fetch_room_app_consents(&self, user_id: &str) -> Result<Vec<RoomAppConsent>>;
    /// Both, that for the test version as well
    async fn delete_room_app_consent(&self, user_id: &str, app_id: &str) -> Result<()>;

    /// An activity is gone: what people allowed it
    /// Somebody went in: began it, or not; so many are in it now
    async fn count_room_app_day(&self, app: &str, day: &str, began: bool, people: i64) -> Result<()>;
    async fn fetch_room_app_days(&self, app: &str, from: &str) -> Result<Vec<RoomAppDayCount>>;
    async fn save_room_app_print(&self, print: &RoomAppPrint) -> Result<()>;
    async fn fetch_room_app_print(&self, app: &str) -> Result<Option<RoomAppPrint>>;
    /// Those that changed at `since` or later, those whose page has not come
    /// since `away` or longer, and those nobody has seen since the review
    async fn fetch_room_app_prints_to_check(&self, since: i64, away: i64) -> Result<Vec<RoomAppPrint>>;
    /// Its days and its fingerprints
    async fn delete_room_app_days(&self, app: &str) -> Result<()>;

    async fn delete_room_app_consents(&self, app_id: &str) -> Result<()>;

    /// A person is gone: what they allowed, and their places as a tester
    async fn forget_room_app_person(&self, user_id: &str) -> Result<()>;

    /// Store an ad, only while the stored one still has the revision that was
    /// read (`None`: it is new). `false`: somebody else changed it meanwhile.
    async fn save_room_app_ad(&self, revision: Option<i64>, ad: &RoomAppAd) -> Result<bool>;
    async fn fetch_room_app_ad(&self, id: &str) -> Result<RoomAppAd>;

    /// Ads in one state by the clock, or all, the newest first
    async fn fetch_room_app_ads(
        &self,
        state: Option<RoomAppAdState>,
        now: i64,
        before: Option<&str>,
        limit: i64,
    ) -> Result<Vec<RoomAppAd>>;

    async fn insert_room_app_link(&self, link: &RoomAppLink) -> Result<()>;
    /// A link of this activity that is still good at `now`
    async fn fetch_room_app_link(&self, app: &str, id: &str, now: i64) -> Result<Option<RoomAppLink>>;
    /// Those that stay until their owner takes them away, the oldest first
    async fn fetch_room_app_links(&self, app: &str) -> Result<Vec<RoomAppLink>>;
    /// How many there are that stay, or that run out
    async fn count_room_app_links(&self, app: &str, stay: bool) -> Result<u64>;
    /// The link that was there
    async fn delete_room_app_link(&self, app: &str, id: &str) -> Result<Option<RoomAppLink>>;
    /// All of one activity (`app`), or a thousand of those that ran out at
    /// `now`: the links that were there
    async fn delete_room_app_links(&self, app: Option<&str>, now: i64) -> Result<Vec<RoomAppLink>>;

    /// One more in the numbers of that day
    async fn count_room_app_ad(&self, ad: &str, day: &str, what: RoomAppAdSeen) -> Result<()>;
    /// The numbers from that day on, the oldest first
    async fn fetch_room_app_ad_days(&self, ad: &str, from: &str) -> Result<Vec<RoomAppAdCount>>;
}
