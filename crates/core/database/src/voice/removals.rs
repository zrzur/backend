//! People who have to leave a voice room, and rooms that have to close, until
//! the voice server did it.
//!
//! A kick or a ban counts at once, also while the voice server is away or
//! slow. What it did not take is kept in Redis and tried again by
//! voice-ingress (`run_voice_removals`). Code without a voice client (an
//! account that is suspended, a member who is removed) notes it here too.

use futures::StreamExt;
use redis_kiss::redis::{cmd, Pipeline};
use revolt_config::capture_error;
use revolt_result::{Result, ToRevoltError};

use super::{
    get_channel_node, get_connection, get_user_voice_channels, get_user_voice_channels_in_server,
    now_ms, revoke_voice_reentry, UserVoiceChannel, VoiceClient,
};
use crate::Database;

/// `channel:user` (no user: the whole room), scored by when it is due (ms)
const DUE: &str = "voice_removals";
/// The same names, with `first asked (ms):tries:node`
const ABOUT: &str = "voice_removals_about";

/// Nobody else takes one up for this long after it was handed out
const LEASE_MS: i64 = 30_000;
/// The longest wait between two tries
const SLOWEST_MS: i64 = 60_000;
/// Then it is given up. Whoever is still in a room without a seat is found by
/// the comparison of seats and rooms (voice-ingress, reconcile.rs).
const GIVE_UP_MS: i64 = 24 * 60 * 60 * 1000;
/// Taken up in one go, and tried beside each other
const AT_ONCE: usize = 256;
const BESIDE: usize = 16;

/// Hand out what is due, once: several voice-ingress share the work
const CLAIM_SCRIPT: &str = r"
local names = redis.call('ZRANGEBYSCORE', KEYS[1], '-inf', ARGV[1], 'LIMIT', 0, ARGV[3])
local out = {}
for _, name in ipairs(names) do
    redis.call('ZADD', KEYS[1], ARGV[2], name)
    out[#out + 1] = name
    out[#out + 1] = redis.call('HGET', KEYS[2], name) or ''
end
return out
";

/// Note how a try went, unless it was asked for anew or called off meanwhile.
/// ARGV: name, what was known of it, [when to try again, what is known now]
const SETTLE_SCRIPT: &str = r"
if (redis.call('HGET', KEYS[2], ARGV[1]) or '') ~= ARGV[2] then return 0 end
if ARGV[3] then
    if not redis.call('ZSCORE', KEYS[1], ARGV[1]) then return 0 end
    redis.call('ZADD', KEYS[1], ARGV[3], ARGV[1])
    redis.call('HSET', KEYS[2], ARGV[1], ARGV[4])
else
    redis.call('ZREM', KEYS[1], ARGV[1])
    redis.call('HDEL', KEYS[2], ARGV[1])
end
return 1
";

/// The wait after so many tries that failed: 1, 2, 4 … 60 seconds
fn wait_ms(tries: u32) -> i64 {
    (1000_i64 << tries.saturating_sub(1).min(6)).min(SLOWEST_MS)
}

/// Have someone taken out of a room (no user: the room closed) by
/// voice-ingress, at once or after so many tries that failed
async fn queue(node: Option<&str>, channel_id: &str, user_id: &str, tries: u32) -> Result<()> {
    let now = now_ms();
    let after = if tries == 0 { 0 } else { wait_ms(tries) };
    let name = format!("{channel_id}:{user_id}");
    Pipeline::new()
        .atomic()
        .hset(ABOUT, &name, format!("{now}:{tries}:{}", node.unwrap_or_default()))
        .zadd(DUE, &name, now + after)
        .query_async(&mut get_connection().await?.into_inner())
        .await
        .to_internal_error()
}

/// Nothing to take out any more: done, or they may come back in
pub async fn forget_voice_removal(channel_id: &str, user_id: &str) -> Result<()> {
    let name = format!("{channel_id}:{user_id}");
    Pipeline::new()
        .atomic()
        .zrem(DUE, &name)
        .hdel(ABOUT, &name)
        .query_async(&mut get_connection().await?.into_inner())
        .await
        .to_internal_error()
}

/// Whether someone still has to be taken out of a room (no user: the room
/// still has to be closed)
pub async fn is_voice_removal_waiting(channel_id: &str, user_id: &str) -> Result<bool> {
    let due: Option<f64> = cmd("ZSCORE")
        .arg(DUE)
        .arg(format!("{channel_id}:{user_id}"))
        .query_async(&mut get_connection().await?.into_inner())
        .await
        .to_internal_error()?;
    Ok(due.is_some())
}

/// Ask the voice server; whether there was somebody (a room). Without a node
/// every one is asked: the room may still run where it was.
async fn ask(client: &VoiceClient, node: Option<&str>, channel_id: &str, user_id: &str) -> Result<bool> {
    let nodes: Vec<&str> = match node {
        Some(node) => vec![node],
        None => client.rooms.keys().map(String::as_str).collect(),
    };
    let answers = futures::future::join_all(nodes.into_iter().map(|node| async move {
        if user_id.is_empty() {
            client.delete_room(node, channel_id).await
        } else {
            client.remove_user(node, user_id, channel_id).await
        }
    }))
    .await;
    let mut any = false;
    for answer in answers {
        any |= answer?;
    }
    Ok(any)
}

async fn ask_or_queue(client: &VoiceClient, node: Option<&str>, channel_id: &str, user_id: &str) -> Result<bool> {
    match ask(client, node, channel_id, user_id).await {
        Ok(any) => {
            forget_voice_removal(channel_id, user_id).await?;
            Ok(any)
        }
        Err(_) => {
            queue(node, channel_id, user_id, 1).await?;
            Ok(false)
        }
    }
}

/// Take someone out of a room now, or as soon as the voice server answers.
/// True: they were taken out now, and the voice server says so to everybody.
pub async fn take_out_of_room(
    client: &VoiceClient,
    node: Option<&str>,
    channel_id: &str,
    user_id: &str,
) -> Result<bool> {
    ask_or_queue(client, node, channel_id, user_id).await
}

/// Close a room now, or as soon as the voice server answers
pub async fn close_room(client: &VoiceClient, node: Option<&str>, channel_id: &str) -> Result<bool> {
    ask_or_queue(client, node, channel_id, "").await
}

/// Try what is due; how many were tried. voice-ingress runs it every second.
pub async fn run_voice_removals(client: &VoiceClient) -> Result<usize> {
    let now = now_ms();
    let due: Vec<(String, String)> = cmd("EVAL")
        .arg(CLAIM_SCRIPT)
        .arg(2)
        .arg(DUE)
        .arg(ABOUT)
        .arg(now)
        .arg(now + LEASE_MS)
        .arg(AT_ONCE)
        .query_async(&mut get_connection().await?.into_inner())
        .await
        .to_internal_error()?;
    let count = due.len();

    futures::stream::iter(due)
        .for_each_concurrent(BESIDE, |(name, about)| async move {
            if let Err(error) = try_again(client, &name, &about).await {
                capture_error(&error);
            }
        })
        .await;
    Ok(count)
}

async fn try_again(client: &VoiceClient, name: &str, about: &str) -> Result<()> {
    let (channel_id, user_id) = name.split_once(':').unwrap_or((name, ""));
    let mut parts = about.splitn(3, ':');
    let now = now_ms();
    let first: i64 = parts.next().and_then(|at| at.parse().ok()).unwrap_or(now);
    let tries: u32 = parts.next().and_then(|n| n.parse().ok()).unwrap_or(0);
    let node = parts.next().filter(|node| !node.is_empty());

    let done = ask(client, node, channel_id, user_id).await.is_ok();
    if !done && now - first > GIVE_UP_MS {
        log::error!("gave up taking {user_id:?} out of the voice room {channel_id}: no answer for a day");
    }
    let mut settle = cmd("EVAL");
    settle.arg(SETTLE_SCRIPT).arg(2).arg(DUE).arg(ABOUT).arg(name).arg(about);
    if !done && now - first <= GIVE_UP_MS {
        settle
            .arg(now + wait_ms(tries + 1))
            .arg(format!("{first}:{}:{}", tries + 1, node.unwrap_or_default()));
    }
    settle
        .query_async::<_, i64>(&mut get_connection().await?.into_inner())
        .await
        .to_internal_error()?;
    Ok(())
}

/// Out of these rooms as soon as voice-ingress gets to it, and no token lets
/// them back in. The seats go when the voice server says they left.
async fn leave_rooms(seats: Vec<UserVoiceChannel>, user_id: &str) -> Result<()> {
    for seat in seats {
        revoke_voice_reentry(&seat.id, user_id).await?;
        let node = get_channel_node(&seat.id).await?;
        queue(node.as_deref(), &seat.id, user_id, 0).await?;
    }
    Ok(())
}

/// A member who is gone from a server, whichever way: out of all its calls
pub async fn leave_server_voice(server_id: &str, user_id: &str) -> Result<()> {
    leave_rooms(get_user_voice_channels_in_server(user_id, server_id).await?, user_id).await
}

/// Someone who may not call any more (a bot that is stopped): out of all calls
pub async fn leave_all_voice(user_id: &str) -> Result<()> {
    leave_rooms(get_user_voice_channels(user_id).await?, user_id).await
}

/// An account that was suspended, banned, disabled or is to be deleted: its
/// calls end, and those of its bots. Never fails what closed the account;
/// whoever is missed here is found by reconcile.rs.
pub async fn end_calls_of_account(db: &Database, user_id: &str) {
    let mut everyone = vec![user_id.to_string()];
    match db.fetch_bots_by_user(user_id).await {
        Ok(bots) => everyone.extend(bots.into_iter().map(|bot| bot.id)),
        Err(error) => log::warn!("could not read the bots of {user_id}: {error:?}"),
    }
    for id in everyone {
        if let Err(error) = leave_all_voice(&id).await {
            log::warn!("could not end the calls of {id}: {error:?}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::wait_ms;

    #[test]
    fn the_wait_grows_to_a_minute() {
        assert_eq!([0, 1, 2, 3, 6, 7, 500].map(wait_ms), [1000, 1000, 2000, 4000, 32_000, 60_000, 60_000]);
    }
}
