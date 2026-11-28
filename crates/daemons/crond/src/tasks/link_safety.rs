//! Zrzur Shield: at start and every `features.link_safety.refresh_hours`,
//! download the lists of known scam and phishing domains into Redis, where
//! the API checks the links of every message. A list that can't be had
//! keeps the last good copy; the API's built-in list works meanwhile. All
//! of it lives in `revolt_database::util::link_safety`.

use std::time::Duration;

use revolt_config::config;
use revolt_database::{util::link_safety::refresh, Database, AMQP};
use revolt_result::Result;
use tokio::time::sleep;

pub async fn task(_: Database, _: AMQP) -> Result<()> {
    loop {
        let settings = config().await.features.link_safety;
        if settings.enabled && !settings.sources.is_empty() {
            match refresh(&settings.sources).await {
                Ok((updated, domains)) => log::info!(
                    "link safety: {updated} of {} lists updated, {domains} domains listed",
                    settings.sources.len()
                ),
                // the next pass tries again; the last good lists stay
                Err(error) => log::error!("link safety refresh failed: {error:?}"),
            }
        }
        sleep(Duration::from_secs(settings.refresh_hours.max(1) * 60 * 60)).await;
    }
}
