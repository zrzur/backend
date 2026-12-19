//! Temporary voice rooms.
//!
//! A voice channel marked as a room maker (`voice.maker`) hands every member
//! who asks a voice channel of their own (`voice.temporary` holds that
//! member's id). The room is removed when the last person leaves it; a room
//! nobody ever joined is removed after a short wait.

use std::time::{Duration, SystemTime};

use revolt_result::Result;
use ulid::Ulid;

use revolt_permissions::{
    calculate_channel_permissions, ChannelPermission, OverrideField, PermissionQuery,
};

use crate::{util::permissions::DatabasePermissionQuery, Channel, Database, PartialChannel, User};

use super::{get_voice_channel_members, get_voice_state, UserVoiceChannel};

/// What the member a room was made for may do in it, on top of their own
/// permissions: rename it, set its user limit, remove it, and always see and
/// join it (also when it is locked or hidden). Moving people between rooms
/// stays with the server's moderators: a room's owner removes people from
/// their room with its own controls.
pub const ROOM_OWNER_PERMISSIONS: i64 = ChannelPermission::ManageChannel as i64
    | ChannelPermission::ViewChannel as i64
    | ChannelPermission::Connect as i64;

/// What someone removed from a room loses there, until they are let in again
pub const ROOM_KICKED_PERMISSIONS: i64 = ChannelPermission::Connect as i64;

/// What someone muted in a room loses there: their microphone
pub const ROOM_MUTED_PERMISSIONS: i64 = ChannelPermission::Speak as i64;

/// What someone let into a locked or hidden room gets
pub const ROOM_GUEST_PERMISSIONS: i64 =
    ChannelPermission::ViewChannel as i64 | ChannelPermission::Connect as i64;

/// People a room's owner can let into it while it is locked or hidden
pub const MAX_ROOM_GUESTS: usize = 25;

/// How many people a room was opened to, its owner aside
pub fn room_guest_count(channel: &Channel, owner: Option<&str>) -> usize {
    match channel {
        Channel::TextChannel {
            member_permissions, ..
        } => member_permissions
            .iter()
            .filter(|(id, permission)| {
                Some(id.as_str()) != owner && permission.a & ChannelPermission::Connect as i64 != 0
            })
            .count(),
        _ => 0,
    }
}

/// What a closed room gives back to a bot that someone let into the room
/// called there (a command, a button, a form), or nothing.
///
/// `closed` is what the lock takes (Connect; View and Connect when hidden),
/// `invoker` what the person holds in the room, `bot_now` what the bot holds
/// in it, `bot_open` what the bot would hold were the room open, and
/// `bot_own` the bot's own override in the room. Only for someone the room
/// is open to (its owner, a guest, a moderator), only what the lock alone
/// takes from the bot, and never for a bot the owner removed from the room.
pub fn closed_room_gives_bot(
    closed: u64,
    invoker: u64,
    bot_now: u64,
    bot_open: u64,
    bot_own: OverrideField,
) -> u64 {
    if closed == 0 || invoker & closed != closed {
        return 0;
    }
    if bot_own.d & ROOM_KICKED_PERMISSIONS != 0 {
        return 0;
    }
    if bot_open & ChannelPermission::ViewChannel as u64 == 0 {
        return 0;
    }
    closed & bot_open & !bot_now
}

/// A bot called into a locked or hidden temporary room by someone the room
/// is open to comes in with them, as a guest of the room: the lock is there
/// to keep people out, not the server's bots the room's own people use (a
/// music bot asked to play in the room, a bot answering a command in its
/// chat). The owner sees it among the guests and can take it off again.
///
/// Returns whether the room changed (then a `ChannelUpdate` went out).
pub async fn let_in_called_bot(
    db: &Database,
    channel: &mut Channel,
    invoker: u64,
    bot: &User,
) -> Result<bool> {
    let Channel::TextChannel {
        voice: Some(voice),
        default_permissions,
        member_permissions,
        ..
    } = &*channel
    else {
        return Ok(false);
    };
    if voice.temporary.is_none() || !(voice.locked || voice.hidden) {
        return Ok(false);
    }
    let own = member_permissions
        .get(&bot.id)
        .copied()
        .unwrap_or(OverrideField { a: 0, d: 0 });
    let owner = voice.temporary.clone();

    let mut query = DatabasePermissionQuery::new(db, bot).channel(&*channel);
    let closed = query.get_channel_closed_permissions().await;
    let bot_now = u64::from(calculate_channel_permissions(&mut query).await);

    // the same room, open: no lock, and no deny the lock put on its defaults
    let mut open = channel.clone();
    if let Channel::TextChannel {
        voice: Some(voice),
        default_permissions: open_defaults,
        ..
    } = &mut open
    {
        voice.locked = false;
        voice.hidden = false;
        *open_defaults = default_permissions.map(|defaults| OverrideField {
            a: defaults.a,
            d: defaults.d & !(closed as i64),
        });
    }
    let mut open_query = DatabasePermissionQuery::new(db, bot).channel(&open);
    let bot_open = u64::from(calculate_channel_permissions(&mut open_query).await);

    let give = closed_room_gives_bot(closed, invoker, bot_now, bot_open, own) as i64;
    if give == 0 {
        return Ok(false);
    }
    let already = own.a & ChannelPermission::Connect as i64 != 0;
    if !already && room_guest_count(channel, owner.as_deref()) >= MAX_ROOM_GUESTS {
        return Ok(false);
    }
    channel
        .set_member_permission(
            db,
            &bot.id,
            OverrideField {
                a: own.a | give,
                d: own.d & !give,
            },
        )
        .await?;
    Ok(true)
}

/// Give a temporary room to another member: they get the room's controls,
/// the member before keeps only a guest's access
pub async fn give_temporary_room(db: &Database, channel: &mut Channel, to: &str) -> Result<()> {
    let Channel::TextChannel {
        voice: Some(voice), ..
    } = &*channel
    else {
        return Err(revolt_result::create_error!(InvalidOperation));
    };
    let Some(previous) = voice.temporary.clone() else {
        return Err(revolt_result::create_error!(InvalidOperation));
    };
    if previous == to {
        return Ok(());
    }
    let mut voice = voice.clone();
    voice.temporary = Some(to.to_string());

    channel
        .set_member_permission(
            db,
            &previous,
            OverrideField {
                a: ROOM_GUEST_PERMISSIONS,
                d: 0,
            },
        )
        .await?;
    channel
        .set_member_permission(
            db,
            to,
            OverrideField {
                a: ROOM_OWNER_PERMISSIONS,
                d: 0,
            },
        )
        .await?;
    channel
        .update(
            db,
            PartialChannel {
                voice: Some(voice),
                ..Default::default()
            },
            vec![],
        )
        .await
}

/// The member a room was made for left it while others are still inside:
/// the room goes to whoever has been in it longest. Returns the new member,
/// or none when nothing changed.
pub async fn hand_over_temporary_room(
    db: &Database,
    channel: &Channel,
    leaving: &str,
) -> Result<Option<String>> {
    if temporary_room_owner(channel).as_deref() != Some(leaving) {
        return Ok(None);
    }
    let seat = UserVoiceChannel::from_channel(channel);
    let Some(members) = get_voice_channel_members(&seat).await? else {
        return Ok(None);
    };
    let mut next = None;
    for id in members {
        if id == leaving {
            continue;
        }
        if let Some(state) = get_voice_state(&seat, &id).await? {
            if next
                .as_ref()
                .is_none_or(|(joined_at, _)| state.joined_at < *joined_at)
            {
                next = Some((state.joined_at, id));
            }
        }
    }
    let Some((_, next)) = next else {
        return Ok(None);
    };
    let mut channel = channel.clone();
    give_temporary_room(db, &mut channel, &next).await?;
    Ok(Some(next))
}

/// How long a room nobody joined is kept
pub const UNUSED_ROOM_SECS: u64 = 60;

/// The member a temporary room was made for
pub fn temporary_room_owner(channel: &Channel) -> Option<String> {
    channel.voice().and_then(|voice| voice.temporary.clone())
}

/// Whether a channel was made at least `secs` ago (by its id)
pub fn channel_older_than(channel: &Channel, secs: u64) -> bool {
    Ulid::from_string(channel.id())
        .ok()
        .and_then(|id| SystemTime::now().duration_since(id.datetime()).ok())
        .is_some_and(|age| age >= Duration::from_secs(secs))
}

/// Remove a temporary room nobody is in. Anything else is left alone.
/// Returns whether the room was removed.
pub async fn remove_temporary_room_if_empty(db: &Database, channel: &Channel) -> Result<bool> {
    if temporary_room_owner(channel).is_none() {
        return Ok(false);
    }
    if get_voice_channel_members(&UserVoiceChannel::from_channel(channel))
        .await?
        .is_some()
    {
        return Ok(false);
    }

    channel.delete(db).await?;
    if let Some(server) = channel.server() {
        crate::repoint_vanity_after_channel_delete(db, server, channel.id()).await?;
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use revolt_permissions::{ChannelPermission, OverrideField};

    use super::closed_room_gives_bot;

    const VIEW: u64 = ChannelPermission::ViewChannel as u64;
    const CONNECT: u64 = ChannelPermission::Connect as u64;
    const SEND: u64 = ChannelPermission::SendMessage as u64;
    const NONE: OverrideField = OverrideField { a: 0, d: 0 };

    #[test]
    fn a_bot_called_into_a_hidden_room_gets_what_the_lock_took() {
        // the owner (View and Connect) calls a bot that sees the room when open
        let give = closed_room_gives_bot(
            VIEW | CONNECT,
            VIEW | CONNECT | SEND,
            0,
            VIEW | CONNECT | SEND,
            NONE,
        );
        assert_eq!(give, VIEW | CONNECT);
    }

    #[test]
    fn a_bot_called_into_a_locked_room_may_join_it() {
        let give = closed_room_gives_bot(
            CONNECT,
            VIEW | CONNECT | SEND,
            VIEW | SEND,
            VIEW | CONNECT | SEND,
            NONE,
        );
        assert_eq!(give, CONNECT);
    }

    #[test]
    fn someone_kept_out_brings_no_bot_in() {
        // sees the locked room, but may not join it
        assert_eq!(
            closed_room_gives_bot(CONNECT, VIEW | SEND, VIEW, VIEW | CONNECT, NONE),
            0
        );
    }

    #[test]
    fn an_open_room_changes_nothing() {
        assert_eq!(
            closed_room_gives_bot(0, VIEW | CONNECT, VIEW, VIEW | CONNECT, NONE),
            0
        );
    }

    #[test]
    fn the_server_still_decides_what_a_bot_may_do() {
        // the bot cannot see the room even when it is open: the lock is not why
        assert_eq!(
            closed_room_gives_bot(VIEW | CONNECT, VIEW | CONNECT, 0, 0, NONE),
            0
        );
        // the bot sees the open room but may not join it: only seeing comes back
        assert_eq!(
            closed_room_gives_bot(VIEW | CONNECT, VIEW | CONNECT, 0, VIEW, NONE),
            VIEW
        );
    }

    #[test]
    fn a_bot_the_owner_removed_stays_out() {
        let removed = OverrideField {
            a: 0,
            d: CONNECT as i64,
        };
        assert_eq!(
            closed_room_gives_bot(CONNECT, VIEW | CONNECT, VIEW, VIEW | CONNECT, removed),
            0
        );
    }

    #[test]
    fn a_bot_already_let_in_needs_nothing() {
        assert_eq!(
            closed_room_gives_bot(
                CONNECT,
                VIEW | CONNECT,
                VIEW | CONNECT,
                VIEW | CONNECT,
                NONE
            ),
            0
        );
    }
}
