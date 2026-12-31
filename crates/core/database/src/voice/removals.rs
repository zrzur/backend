//! People who have to leave a voice room, and rooms that have to close, until
//! the voice server did it.
//!
//! A kick or a ban counts at once, also while the voice server is away or
//! slow. What it did not take is kept in Redis and tried again by
//! voice-ingress (`run_voice_removals`). Code without a voice client (an
//! account that is suspended, a member who is removed) notes it here too.
//!
//! A removal is about the session that was there when it was asked for. Who is
//! let in again meanwhile keeps the new session, and the old one still goes. A
//! room that has to close is closed before anybody new comes in.

use futures::StreamExt;
use redis_kiss::redis::{cmd, Pipeline};
use revolt_config::capture_error;
use revolt_result::{create_error, Result, ToRevoltError};

use super::{
    get_channel_node, get_connection, get_user_voice_channels, get_user_voice_channels_in_server,
    get_voice_session, now_ms, revoke_voice_reentry, UserVoiceChannel, VoiceClient,
};
use crate::Database;

/// `channel:user` (no user: the whole room), scored by when it is due (ms)
const DUE: &str = "voice_removals";
/// The same names, with `first asked (ms):tries:session:node`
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
/// Longer than the voice server may take to close a room
const CLOSING_SECS: usize = 15;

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

/// What is known of a removal that waits
#[derive(Debug, PartialEq)]
struct About<'a> {
    asked: i64,
    tries: u32,
    session: &'a str,
    node: Option<&'a str>,
}

impl<'a> About<'a> {
    fn read(about: &'a str, now: i64) -> Self {
        let mut parts = about.splitn(4, ':');
        About {
            asked: parts.next().and_then(|at| at.parse().ok()).unwrap_or(now),
            tries: parts.next().and_then(|n| n.parse().ok()).unwrap_or(0),
            session: parts.next().unwrap_or_default(),
            node: parts.next().filter(|node| !node.is_empty()),
        }
    }

    fn write(&self) -> String {
        format!("{}:{}:{}:{}", self.asked, self.tries, self.session, self.node.unwrap_or_default())
    }
}

/// Have someone taken out of a room (no user: the room closed) by
/// voice-ingress, at once or after so many tries that failed. `session`: the
/// one meant; None: whichever holds their seat, or was there when asked.
async fn queue(
    node: Option<&str>,
    channel_id: &str,
    user_id: &str,
    session: Option<&str>,
    asked: i64,
    tries: u32,
) -> Result<()> {
    let seated = match session {
        None if !user_id.is_empty() => get_voice_session(channel_id, user_id).await?,
        _ => None,
    };
    let session = session.or(seated.as_deref()).unwrap_or_default();
    let now = now_ms();
    let after = if tries == 0 { 0 } else { wait_ms(tries) };
    let name = format!("{channel_id}:{user_id}");
    Pipeline::new()
        .atomic()
        .hset(ABOUT, &name, About { asked, tries, session, node }.write())
        .zadd(DUE, &name, now + after)
        .query_async(&mut get_connection().await?.into_inner())
        .await
        .to_internal_error()
}

/// Nothing to take out any more
async fn forget_voice_removal(channel_id: &str, user_id: &str) -> Result<()> {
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
/// every one is asked: the room may still run where it was. `before`: only the
/// session of then (it, and when), not one that came later.
async fn ask(
    client: &VoiceClient,
    node: Option<&str>,
    channel_id: &str,
    user_id: &str,
    before: Option<(&str, i64)>,
) -> Result<bool> {
    let nodes: Vec<&str> = match node {
        Some(node) => vec![node],
        None => client.rooms.keys().map(String::as_str).collect(),
    };
    let answers = futures::future::join_all(nodes.into_iter().map(|node| async move {
        if user_id.is_empty() {
            client.delete_room(node, channel_id).await
        } else if let Some((session, asked)) = before {
            client.remove_session(node, user_id, channel_id, session, asked).await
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

async fn ask_or_queue(
    client: &VoiceClient,
    node: Option<&str>,
    channel_id: &str,
    user_id: &str,
    session: Option<&str>,
) -> Result<bool> {
    let asked = now_ms();
    match ask(client, node, channel_id, user_id, None).await {
        Ok(any) => {
            forget_voice_removal(channel_id, user_id).await?;
            Ok(any)
        }
        Err(_) => {
            queue(node, channel_id, user_id, session, asked, 1).await?;
            Ok(false)
        }
    }
}

/// Take someone out of a room now, or as soon as the voice server answers.
/// True: they were taken out now, and the voice server says so to everybody.
/// `session`: the one meant, when it is not the one that holds their seat.
pub async fn take_out_of_room(
    client: &VoiceClient,
    node: Option<&str>,
    channel_id: &str,
    user_id: &str,
    session: Option<&str>,
) -> Result<bool> {
    ask_or_queue(client, node, channel_id, user_id, session).await
}

/// Close a room now, or as soon as the voice server answers
pub async fn close_room(client: &VoiceClient, node: Option<&str>, channel_id: &str) -> Result<bool> {
    ask_or_queue(client, node, channel_id, "", None).await
}

/// One at a time closes a room that has to: a late answer must not close the
/// one opened after it. False: somebody else is at it.
async fn lock_closing(channel_id: &str) -> Result<bool> {
    let got: Option<String> = cmd("SET")
        .arg(closing_key(channel_id))
        .arg(1)
        .arg("NX")
        .arg("EX")
        .arg(CLOSING_SECS)
        .query_async(&mut get_connection().await?.into_inner())
        .await
        .to_internal_error()?;
    Ok(got.is_some())
}

async fn unlock_closing(channel_id: &str) -> Result<()> {
    cmd("DEL")
        .arg(closing_key(channel_id))
        .query_async(&mut get_connection().await?.into_inner())
        .await
        .to_internal_error()
}

fn closing_key(channel_id: &str) -> String {
    format!("vc_closing:{channel_id}")
}

/// Before anybody new comes into a room: when the one of before still has to
/// close, that is done now. As long as it cannot be, nobody comes in.
pub async fn finish_closing(client: &VoiceClient, channel_id: &str) -> Result<()> {
    if !is_voice_removal_waiting(channel_id, "").await? {
        return Ok(());
    }
    if !lock_closing(channel_id).await? {
        return Err(create_error!(LiveKitUnavailable));
    }
    let closed = async {
        // done by somebody else just now: a new room may be open already
        if !is_voice_removal_waiting(channel_id, "").await? {
            return Ok(());
        }
        let about: Option<String> = cmd("HGET")
            .arg(ABOUT)
            .arg(format!("{channel_id}:"))
            .query_async(&mut get_connection().await?.into_inner())
            .await
            .to_internal_error()?;
        let about = about.unwrap_or_default();
        ask(client, About::read(&about, 0).node, channel_id, "", None).await?;
        forget_voice_removal(channel_id, "").await
    }
    .await;
    unlock_closing(channel_id).await?;
    closed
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
    if !user_id.is_empty() {
        return try_once(client, name, about).await;
    }
    // somebody who wants in is closing it (`finish_closing`)
    if !lock_closing(channel_id).await? {
        return Ok(());
    }
    let tried = match is_voice_removal_waiting(channel_id, "").await {
        Ok(true) => try_once(client, name, about).await,
        other => other.map(|_| ()),
    };
    unlock_closing(channel_id).await?;
    tried
}

async fn try_once(client: &VoiceClient, name: &str, about: &str) -> Result<()> {
    let (channel_id, user_id) = name.split_once(':').unwrap_or((name, ""));
    let now = now_ms();
    let known = About::read(about, now);

    let before = Some((known.session, known.asked));
    let done = ask(client, known.node, channel_id, user_id, before).await.is_ok();
    if !done && now - known.asked > GIVE_UP_MS {
        log::error!("gave up taking {user_id:?} out of the voice room {channel_id}: no answer for a day");
    }
    let mut settle = cmd("EVAL");
    settle.arg(SETTLE_SCRIPT).arg(2).arg(DUE).arg(ABOUT).arg(name).arg(about);
    if !done && now - known.asked <= GIVE_UP_MS {
        let tries = known.tries + 1;
        settle.arg(now + wait_ms(tries)).arg(About { tries, ..known }.write());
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
        queue(node.as_deref(), &seat.id, user_id, None, now_ms(), 0).await?;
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
    use super::{wait_ms, About};

    #[test]
    fn the_wait_grows_to_a_minute() {
        assert_eq!([0, 1, 2, 3, 6, 7, 500].map(wait_ms), [1000, 1000, 2000, 4000, 32_000, 60_000, 60_000]);
    }

    #[test]
    fn what_is_known_is_read_as_it_was_written() {
        for (session, node) in [("PA_x", Some("eu:1")), ("", None)] {
            let about = About { asked: 7, tries: 2, session, node };
            assert_eq!(About::read(&about.write(), 0), about);
        }
        let nothing = About { asked: 9, tries: 0, session: "", node: None };
        assert_eq!(About::read("", 9), nothing);
    }
}
