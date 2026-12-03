//! Delete support tickets 12 months after they were closed, as the privacy
//! policy says (PR-14). Open and answered tickets stay; a reopened ticket
//! has no closing time and stays too. The e-mail log of the admin console
//! goes after 90 days, in the same pass.

use std::time::Duration;

use revolt_database::{safety_now, Database, AMQP, EMAIL_LOG_KEEP_MS, SUPPORT_KEEP_CLOSED_MS};
use revolt_result::Result;
use tokio::time::sleep;

pub async fn task(db: Database, _amqp: AMQP) -> Result<()> {
    loop {
        let deleted = db
            .delete_support_tickets_closed_before(safety_now() - SUPPORT_KEEP_CLOSED_MS)
            .await?;
        if deleted > 0 {
            log::info!("Deleted {deleted} support tickets closed over 12 months ago");
        }
        let forgotten = db.delete_email_log_before(safety_now() - EMAIL_LOG_KEEP_MS).await?;
        if forgotten > 0 {
            log::info!("Deleted {forgotten} e-mail log entries over 90 days old");
        }

        sleep(Duration::from_secs(60 * 60)).await
    }
}
