//! Tournaments on schedule: drafts open at `registration_opens_at`,
//! check-in opens `checkin_minutes` before the start, play starts at
//! `starts_at` (or the tournament is cancelled with too few entries),
//! no-shows lose, reminders go out, and match rooms and commentary rooms go
//! an hour after their match or tournament is over. The work is
//! `run_tournament_pass`; one tournament failing is logged and the others go
//! on.

use std::time::Duration;

use iso8601_timestamp::Timestamp;
use revolt_database::{run_tournament_pass, Database};
use revolt_result::Result;
use tokio::time::sleep;

pub async fn task(db: Database, _: revolt_database::AMQP) -> Result<()> {
    loop {
        match run_tournament_pass(&db, Timestamp::now_utc()).await {
            Ok(report) if report != Default::default() => {
                log::info!("Tournaments: {report:?}");
            }
            Ok(_) => {}
            Err(error) => log::error!("Tournament pass failed: {error:?}"),
        }
        sleep(Duration::from_secs(30)).await;
    }
}
