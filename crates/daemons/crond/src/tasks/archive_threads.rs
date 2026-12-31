//! Archives threads and forum posts nobody wrote in for their quiet time. The
//! work is `threads::archive_quiet_threads`: small batches from an index that
//! holds only threads waiting for it, with a pause between them. A thread is
//! archived within a minute or so of its time.

use std::time::Duration;

use revolt_database::{now_ms, util::threads::archive_quiet_threads, Database};
use revolt_result::Result;
use tokio::time::sleep;

/// Batches in one pass; what is left waits for the next one
const BATCHES: usize = 50;

pub async fn task(db: Database, _: revolt_database::AMQP) -> Result<()> {
    loop {
        let mut archived = 0;
        for _ in 0..BATCHES {
            match archive_quiet_threads(&db, now_ms()).await {
                Ok((done, more)) => {
                    archived += done;
                    if !more {
                        break;
                    }
                }
                Err(error) => {
                    log::error!("Archiving quiet threads failed: {error:?}");
                    break;
                }
            }
            sleep(Duration::from_millis(250)).await;
        }
        if archived > 0 {
            log::info!("Archived {archived} quiet threads");
        }
        sleep(Duration::from_secs(60)).await;
    }
}
