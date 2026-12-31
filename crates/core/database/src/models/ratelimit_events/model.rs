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
        /// A person scheduled a message (`/users/@me/scheduled_messages`)
        ScheduledMessage,
        /// A new message request to someone who is not a friend
        /// (`[features.dm_spam]`)
        MessageRequest,
        /// A friend request sent (`[features.dm_spam]`)
        FriendRequest,
        /// A person invited somebody to a team (Zrzur messages them)
        TeamInvite,
        /// A message was published in an announcement channel (per channel)
        MessagePublish,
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

/// What [`RatelimitEvent::claim`] found
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RatelimitClaim {
    /// Counted: the event's id, to give it back with
    /// [`RatelimitEvent::release`] if the action does not happen after all
    Counted(String),
    /// The limit `limits[index]` is reached; nothing was counted.
    /// `resets_at` as in [`RatelimitEvent::pace`].
    Over {
        index: usize,
        resets_at: Option<i64>,
    },
}

#[allow(clippy::disallowed_methods)]
impl RatelimitEvent {
    /// Count one `event_type` for `target_id` if every `(window, max)` of
    /// `limits` still has room (`max` 0 is no limit). The event goes in
    /// first and is counted with the others, then taken out again if that
    /// makes one too many: two requests at once can never both take the
    /// last place (at worst both are refused).
    pub async fn claim(
        db: &Database,
        target_id: &str,
        event_type: RatelimitEventType,
        limits: &[(Duration, usize)],
    ) -> Result<RatelimitClaim> {
        let event = RatelimitEvent {
            id: Ulid::new().to_string(),
            target_id: target_id.to_string(),
            event_type: event_type.clone(),
        };
        db.insert_ratelimit_event(&event).await?;
        for (index, (window, max)) in limits.iter().enumerate() {
            if *max == 0 {
                continue;
            }
            // this one included: one more than `max` is too many
            let over = match db
                .has_ratelimited(target_id, event_type.clone(), *window, max + 1)
                .await
            {
                Ok(over) => over,
                Err(error) => {
                    let _ = db.delete_ratelimit_event(&event.id).await;
                    return Err(error);
                }
            };
            if over {
                db.delete_ratelimit_event(&event.id).await?;
                let resets_at = db
                    .oldest_ratelimit_event(target_id, event_type, *window)
                    .await?
                    .and_then(|id| Ulid::from_string(&id).ok())
                    .map(|id| id.timestamp_ms() as i64 + window.as_millis() as i64);
                return Ok(RatelimitClaim::Over { index, resets_at });
            }
        }
        Ok(RatelimitClaim::Counted(event.id))
    }

    /// Give a counted event back: the action it was claimed for failed
    pub async fn release(db: &Database, id: &str) -> Result<()> {
        db.delete_ratelimit_event(id).await
    }
}

/// One day, for paces
pub const PACE_DAY: Duration = Duration::from_secs(24 * 60 * 60);
/// One week, for paces
pub const PACE_WEEK: Duration = Duration::from_secs(7 * 24 * 60 * 60);
/// How long an event is kept (crond prunes older ones): the longest window
/// anything counts events in ([`PACE_WEEK`]) and a day to spare
pub const RATELIMIT_EVENT_RETENTION: Duration = Duration::from_secs(8 * 24 * 60 * 60);
