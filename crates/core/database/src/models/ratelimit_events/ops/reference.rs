use std::cmp::Ordering;
use std::time::Duration;
use std::time::SystemTime;

use super::AbstractRatelimitEvents;
use crate::RatelimitEvent;
use crate::RatelimitEventType;
use crate::ReferenceDb;
use revolt_result::Result;
use ulid::Ulid;

#[async_trait]
impl AbstractRatelimitEvents for ReferenceDb {
    /// Insert a new ratelimit event
    async fn insert_ratelimit_event(&self, event: &RatelimitEvent) -> Result<()> {
        let mut ratelimit_events = self.ratelimit_events.lock().await;
        if ratelimit_events.contains_key(&event.id) {
            Err(create_database_error!("insert", "message"))
        } else {
            ratelimit_events.insert(event.id.to_string(), event.clone());
            Ok(())
        }
    }

    /// Count number of events in given duration and check if we've hit the limit
    async fn has_ratelimited(
        &self,
        target_id: &str,
        event_type: RatelimitEventType,
        period: Duration,
        count: usize,
    ) -> Result<bool> {
        let ratelimit_events = self.ratelimit_events.lock().await;
        let gte_cmp_id = Ulid::from_datetime(SystemTime::now() - period).to_string();

        Ok(ratelimit_events
            .iter()
            .filter(|(id, event)| {
                id.cmp(&&gte_cmp_id) == Ordering::Greater
                    && event.target_id == target_id
                    && event.event_type == event_type
            })
            .count()
            >= count)
    }

    /// Id of the oldest event inside the given duration
    async fn oldest_ratelimit_event(
        &self,
        target_id: &str,
        event_type: RatelimitEventType,
        period: Duration,
    ) -> Result<Option<String>> {
        let ratelimit_events = self.ratelimit_events.lock().await;
        let gte_cmp_id = Ulid::from_datetime(SystemTime::now() - period).to_string();

        Ok(ratelimit_events
            .iter()
            .filter(|(id, event)| {
                id.cmp(&&gte_cmp_id) == Ordering::Greater
                    && event.target_id == target_id
                    && event.event_type == event_type
            })
            .map(|(id, _)| id.clone())
            .min())
    }

    /// Delete one event (a claim over its limit, or given back)
    async fn delete_ratelimit_event(&self, id: &str) -> Result<()> {
        self.ratelimit_events.lock().await.remove(id);
        Ok(())
    }

    /// Delete every event older than `older_than`, returning how many went
    async fn delete_ratelimit_events_older_than(&self, older_than: Duration) -> Result<usize> {
        let mut ratelimit_events = self.ratelimit_events.lock().await;
        let threshold = Ulid::from_datetime(SystemTime::now() - older_than).to_string();

        let before = ratelimit_events.len();
        ratelimit_events.retain(|id, _| *id >= threshold);

        Ok(before - ratelimit_events.len())
    }
}
