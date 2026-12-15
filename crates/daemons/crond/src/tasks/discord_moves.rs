use std::time::Duration;

use revolt_database::{util::discord_move::sweep::sweep, Database};
use revolt_result::Result;
use tokio::time::sleep;

/// "Move your server from Discord": the bot leaves every Discord server at
/// the latest a day after it was added, moves nobody finished end, and what
/// was read from Discord is dropped when a move ends. Runs every five
/// minutes, also while the feature is off, so a switched-off instance still
/// cleans up after itself.
pub async fn task(db: Database, _: revolt_database::AMQP) -> Result<()> {
    loop {
        if let Err(error) = sweep(&db).await {
            log::error!("discord moves sweep: {error:?}");
        }
        sleep(Duration::from_secs(300)).await
    }
}
