use std::time::Duration;

use revolt_database::{Database, RATELIMIT_EVENT_RETENTION};
use revolt_result::Result;
use tokio::time::sleep;

/// Remove ratelimit events older than any window they are counted in, so
/// the collection does not grow forever
pub async fn task(db: Database, _: revolt_database::AMQP) -> Result<()> {
    loop {
        let count = db
            .delete_ratelimit_events_older_than(RATELIMIT_EVENT_RETENTION)
            .await?;
        log::info!("Pruned {count} old ratelimit events");

        sleep(Duration::from_hours(6)).await
    }
}
