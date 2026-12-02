use std::time::Duration;

use iso8601_timestamp::Timestamp;
use revolt_database::Database;
use revolt_result::Result;
use tokio::time::sleep;

/// Remove audit log entries past their `expires_at`. It is stored as a number
/// (milliseconds), which the TTL index on it never expires.
pub async fn task(db: Database, _: revolt_database::AMQP) -> Result<()> {
    loop {
        let count = db.delete_expired_audit_logs(Timestamp::now_utc()).await?;
        log::info!("Pruned {count} expired audit log entries");

        sleep(Duration::from_hours(6)).await
    }
}
