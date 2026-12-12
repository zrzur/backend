use std::time::Duration;

use revolt_database::{util::e2ee::now_millis, Database, E2EE_COMMIT_RETENTION_MILLIS};
use revolt_result::Result;
use tokio::time::sleep;

/// End-to-end encryption (proposal 0023): commits are kept 30 days so a
/// session that was away can catch up; older ones are deleted. A session
/// further behind joins again from the group's GroupInfo.
pub async fn task(db: Database, _: revolt_database::AMQP) -> Result<()> {
    loop {
        let count = db.prune_e2ee_commits(now_millis() - E2EE_COMMIT_RETENTION_MILLIS).await?;
        if count > 0 {
            log::info!("Pruned {count} end-to-end encryption commits older than 30 days");
        }

        sleep(Duration::from_secs(60 * 60)).await
    }
}
