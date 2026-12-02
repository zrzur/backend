use std::{fmt, time::Duration};

use revolt_result::Result;
use ulid::Ulid;

use crate::Database;

auto_derived!(
    /// Ratelimit Event
    pub struct RatelimitEvent {
        /// Id
        #[serde(rename = "_id")]
        pub id: String,
        /// Relevant Object Id
        pub target_id: String,
        /// Type of event
        pub event_type: RatelimitEventType,
    }

    /// Event type
    pub enum RatelimitEventType {
        DiscriminatorChange,
        /// A bot was made (bots are unlimited, making them is paced)
        BotCreation,
        /// A user's avatar or names were sent to every server they are in
        AppearanceFanOut,
        /// A user made a server (created or imported; making them is paced)
        ServerCreation,
        /// A staff member's press told someone about a server decision
        /// (`/staff/desk/notify`, per presser)
        OfficialNotice,
        /// Someone was told about a server decision after a press
        /// (`/staff/desk/notify`, per person told)
        OfficialNoticeReceived,
        /// Someone was told about an automatic removal
        /// (`/staff/desk/notify`, per person told)
        OfficialAutoNotice,
    }
);

impl fmt::Display for RatelimitEventType {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        fmt::Debug::fmt(self, f)
    }
}

#[allow(clippy::disallowed_methods)]
impl RatelimitEvent {
    /// Create ratelimit event
    pub async fn create(
        db: &Database,
        target_id: String,
        event_type: RatelimitEventType,
    ) -> Result<()> {
        db.insert_ratelimit_event(&RatelimitEvent {
            id: Ulid::new().to_string(),
            target_id,
            event_type,
        })
        .await
    }

    /// Whether `target_id` already did `max` of `event_type` in the last
    /// `window`: `Some(resets_at)` (milliseconds since 1970, when the oldest
    /// one leaves the window and frees a place) if so, `None` if another is
    /// allowed. `max` 0 is no pace.
    pub async fn pace(
        db: &Database,
        target_id: &str,
        event_type: RatelimitEventType,
        window: Duration,
        max: usize,
    ) -> Result<Option<Option<i64>>> {
        if max == 0
            || !db
                .has_ratelimited(target_id, event_type.clone(), window, max)
                .await?
        {
            return Ok(None);
        }
        let resets_at = db
            .oldest_ratelimit_event(target_id, event_type, window)
            .await?
            .and_then(|id| Ulid::from_string(&id).ok())
            .map(|id| id.timestamp_ms() as i64 + window.as_millis() as i64);
        Ok(Some(resets_at))
    }
}

/// One day, for paces
pub const PACE_DAY: Duration = Duration::from_secs(24 * 60 * 60);
/// One week, for paces
pub const PACE_WEEK: Duration = Duration::from_secs(7 * 24 * 60 * 60);
/// How long an event is kept (crond prunes older ones): the longest window
/// anything counts events in ([`PACE_WEEK`]) and a day to spare
pub const RATELIMIT_EVENT_RETENTION: Duration = Duration::from_secs(8 * 24 * 60 * 60);
