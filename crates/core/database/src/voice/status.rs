//! The status line of a voice room ("ranked, one seat left"), in Redis next to
//! the voice state. It belongs to the call: the last one out takes it along.

use redis_kiss::{redis::cmd, AsyncCommands};
use revolt_result::{Result, ToRevoltError};

use super::get_connection;

pub(crate) fn status_key(channel_id: &str) -> String {
    format!("voice_status:{channel_id}")
}

/// Only while someone is in the room, checked and written in one step: a line
/// written as the last one leaves would stay for ever
const SET_STATUS_SCRIPT: &str = r"
if redis.call('SCARD', KEYS[1]) == 0 then return 0 end
redis.call('SET', KEYS[2], ARGV[1])
return 1
";

pub async fn get_voice_status(channel_id: &str) -> Result<Option<String>> {
    get_connection()
        .await?
        .get(status_key(channel_id))
        .await
        .to_internal_error()
}

/// Set the line; false when nobody is in the room
pub async fn set_voice_status(channel_id: &str, status: &str) -> Result<bool> {
    let set: i64 = cmd("EVAL")
        .arg(SET_STATUS_SCRIPT)
        .arg(2)
        .arg(format!("vc_members:{channel_id}"))
        .arg(status_key(channel_id))
        .arg(status)
        .query_async(&mut get_connection().await?.into_inner())
        .await
        .to_internal_error()?;
    Ok(set == 1)
}

pub async fn clear_voice_status(channel_id: &str) -> Result<()> {
    get_connection()
        .await?
        .del(status_key(channel_id))
        .await
        .to_internal_error()
}
