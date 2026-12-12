//! A short lock in Redis (`SET key 1 NX EX seconds`) around a check and the
//! write it guards, so two requests at once can't both pass the check
//! (several API processes run side by side, so a lock in memory is not
//! enough). When Redis can't be reached the guarded code runs unlocked, as
//! it did before: a lost race is better than a refused request.

use std::time::Duration;

use redis_kiss::get_connection;
use revolt_result::{create_error, Result};

/// How long to keep trying before giving up
const TRIES: usize = 20;
const PAUSE: Duration = Duration::from_millis(50);

/// A lock taken (or `None`: Redis was out of reach); give it back with
/// [`release`]. If a request dies first, the lock ends with its timeout.
pub struct Held(Option<String>);

async fn try_take(key: &str, seconds: u64) -> Option<bool> {
    let conn = get_connection().await.ok()?;
    let taken: Option<String> = redis_kiss::redis::cmd("SET")
        .arg(key)
        .arg(1)
        .arg("NX")
        .arg("EX")
        .arg(seconds.max(1))
        .query_async(&mut conn.into_inner())
        .await
        .ok()?;
    Some(taken.is_some())
}

/// Take `key` for at most `seconds`, waiting up to a second for another
/// request holding it; `Err(RateLimited)` if it is still held then
pub async fn take(key: String, seconds: u64) -> Result<Held> {
    for _ in 0..TRIES {
        match try_take(&key, seconds).await {
            Some(true) => return Ok(Held(Some(key))),
            Some(false) => tokio::time::sleep(PAUSE).await,
            // no Redis: go on without the lock
            None => return Ok(Held(None)),
        }
    }
    Err(create_error!(RateLimited {
        retry_after: 1000,
        global: false,
    }))
}

/// As [`take`], but refuse when Redis can't be reached: for money, where
/// a lost race (two orders past one limit) is worse than a refused request
pub async fn take_strict(key: String, seconds: u64) -> Result<Held> {
    let held = take(key, seconds).await?;
    if held.0.is_none() {
        log::warn!("billing: no Redis for the order lock; refused");
        return Err(create_error!(InternalError));
    }
    Ok(held)
}

/// Give the lock back (best effort: it ends with its timeout anyway)
pub async fn release(held: Held) {
    let Some(key) = held.0 else {
        return;
    };
    let Ok(conn) = get_connection().await else {
        return;
    };
    let _: std::result::Result<(), _> = redis_kiss::redis::cmd("DEL")
        .arg(&key)
        .query_async(&mut conn.into_inner())
        .await;
}
