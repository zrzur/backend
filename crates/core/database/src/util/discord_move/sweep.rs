//! The sweeper (crond): the bot leaves every guild at the latest
//! `bot_stay_hours` after it was added, whatever happened to the move;
//! moves nobody finished end; what was read is dropped when a move ends.

use iso8601_timestamp::{Duration as TimeDuration, Timestamp};
use revolt_models::v0::DiscordMoveState as State;
use revolt_result::Result;

use super::DiscordApi;
use crate::{Database, DiscordMove};

/// A move waiting for the bot this long ends
pub const AWAITING_BOT_HOURS: i64 = 1;
/// A worker that did not renew its hold this long ago is gone
pub const LOST_WORKER_MS: i64 = 10 * 60 * 1000;
/// A move left waiting for its owner (preview or announcement) this long ends
pub const IDLE_HOURS: i64 = 24;

fn now_ms() -> i64 {
    Timestamp::now_utc()
        .duration_since(Timestamp::UNIX_EPOCH)
        .whole_milliseconds() as i64
}

fn ms(at: Timestamp) -> i64 {
    at.duration_since(Timestamp::UNIX_EPOCH)
        .whole_milliseconds() as i64
}

fn older_than(at: Timestamp, hours: i64) -> bool {
    Timestamp::now_utc()
        .checked_sub(TimeDuration::hours(hours))
        .is_some_and(|limit| at < limit)
}

/// What the sweeper changes on one move; `true` when it changed
pub async fn sweep_one(
    api: Option<&DiscordApi>,
    item: &mut DiscordMove,
    bot_stay_hours: i64,
) -> bool {
    let mut changed = false;
    match item.state {
        State::AwaitingBot if older_than(item.created_at, AWAITING_BOT_HOURS) => {
            item.fail("expired", false);
            changed = true;
        }
        State::Queued | State::Reading | State::Building
            if item.lease_until < now_ms() - LOST_WORKER_MS
                && ms(item.updated_at) < now_ms() - LOST_WORKER_MS =>
        {
            item.fail("internal", true);
            changed = true;
        }
        State::PreviewReady if older_than(item.updated_at, IDLE_HOURS) => {
            item.fail("expired", false);
            changed = true;
        }
        State::Announcing if older_than(item.updated_at, IDLE_HOURS) => {
            item.state = State::Done;
            changed = true;
        }
        _ => {}
    }
    let leave_now = !item.bot_left
        && item.bot_added_at.is_some()
        && (!item.is_open()
            || item.state == State::Failed
            || item
                .bot_added_at
                .is_some_and(|at| older_than(at, bot_stay_hours)));
    if let (true, Some(api)) = (leave_now, api) {
        match api.leave(&item.guild_id).await {
            Ok(()) => {
                item.bot_left = true;
                changed = true;
            }
            Err(fault) => log::warn!(
                "discord move {}: the bot could not leave: {fault:?}",
                item.id
            ),
        }
    }
    if item.bot_added_at.is_none() && !item.bot_left && !item.is_open() {
        item.bot_left = true;
        changed = true;
    }
    // a failed move keeps what it read while it can be resumed
    let resumable = item.state == State::Failed
        && item.error.as_ref().is_some_and(|error| error.resumable)
        && !older_than(item.updated_at, IDLE_HOURS);
    if !item.is_open() && !resumable && (item.source.is_some() || item.upload_secret.is_some()) {
        item.forget_source();
        changed = true;
    }
    changed
}

/// One pass over every move that may need it
pub async fn sweep(db: &Database) -> Result<()> {
    let config = revolt_config::config().await;
    let api = DiscordApi::new(&config.discord, &config.features.discord_move);
    // without a bot token there is no bot to make leave
    let api = (!config.discord.bot_token.trim().is_empty()).then_some(&api);
    for mut item in db.fetch_discord_moves_to_sweep().await? {
        if sweep_one(api, &mut item, config.features.discord_move.bot_stay_hours).await {
            item.save_and_publish(db).await?;
        }
    }
    Ok(())
}
