//! Copies published announcements to the channels that follow them, and brings
//! edits and deletions to the copies. The work is
//! `revolt_database::run_follow_job`: small batches, each claimed for a while,
//! so any number of crond processes may run this and a crash loses nothing.

use std::time::Duration;

use revolt_database::{now_ms, run_follow_job, Database};
use revolt_result::Result;
use tokio::time::sleep;

/// Jobs worked on at the same time
const WORKERS: usize = 4;

pub async fn task(db: Database, _: revolt_database::AMQP) -> Result<()> {
    futures::future::join_all((0..WORKERS).map(|_| worker(db.clone()))).await;
    Ok(())
}

async fn worker(db: Database) {
    loop {
        let pause = match run_follow_job(&db, now_ms()).await {
            // room for everything else the database does
            Ok(true) => Duration::from_millis(100),
            Ok(false) => Duration::from_secs(3),
            Err(error) => {
                log::error!("Copying announcements failed: {error:?}");
                Duration::from_secs(30)
            }
        };
        sleep(pause).await;
    }
}
