//! Who may join a voice room, and who may stay in one. `join_call` asks before
//! it hands out a token; voice-ingress asks again when the token is used, and
//! now and then for those who are in.

use revolt_models::v0::UserFlags;
use revolt_permissions::{calculate_channel_permissions, ChannelPermission, PermissionValue};
use revolt_result::{Error, ErrorType, Result};

use super::{get_voice_channel_members, voice_room_limit, UserVoiceChannel, VOICE_ROOM_MAX_USERS};
use crate::{
    bot_suspended,
    util::{age, message_requests, permissions::DatabasePermissionQuery, reference::Reference, verification},
    Channel, Database, DeletionInfo, User,
};

/// Flags of an account that takes part in nothing
pub const CLOSED_ACCOUNT: i32 = UserFlags::SuspendedUntil as i32
    | UserFlags::Deleted as i32
    | UserFlags::Banned as i32
    | UserFlags::Spam as i32;

/// Not found is an answer; any other error is not
fn found<T>(result: Result<T>) -> Result<Option<T>> {
    match result {
        Ok(it) => Ok(Some(it)),
        // accounts say it in their own words
        Err(Error { error_type: ErrorType::NotFound | ErrorType::UnknownUser, .. }) => Ok(None),
        Err(error) => Err(error),
    }
}

/// Whether a check let them through. The database not answering is no "no".
fn passed(check: Result<()>) -> Result<bool> {
    match check {
        Ok(()) => Ok(true),
        Err(error) if matches!(error.error_type, ErrorType::DatabaseError { .. } | ErrorType::InternalError) => {
            Err(error)
        }
        Err(_) => Ok(false),
    }
}

/// Whether an account is open: not suspended, banned, disabled, deleted or
/// waiting for its deletion
async fn is_open(db: &Database, user: &User) -> Result<bool> {
    if user.flags.unwrap_or_default() & CLOSED_ACCOUNT != 0 {
        return Ok(false);
    }
    Ok(found(db.fetch_account(&user.id).await)?.is_none_or(|account| {
        !account.disabled
            && !matches!(account.deletion, Some(DeletionInfo::Scheduled { .. } | DeletionInfo::Deleted))
    }))
}

/// Whether this person's account may be in calls at all; a bot's, while it is
/// not stopped and its owner's account is open
pub async fn account_may_call(db: &Database, user: &User) -> Result<bool> {
    if user.bot.is_none() {
        return is_open(db, user).await;
    }
    if user.flags.unwrap_or_default() & CLOSED_ACCOUNT != 0 {
        return Ok(false);
    }
    let Some(bot) = found(db.fetch_bot(&user.id).await)? else {
        return Ok(false);
    };
    if bot_suspended(&bot) {
        return Ok(false);
    }
    match found(db.fetch_user(&bot.owner).await)? {
        Some(owner) => is_open(db, &owner).await,
        None => Ok(false),
    }
}

/// What someone may do in a room's channel; None: no member of its server
async fn permissions_in(db: &Database, user: &User, channel: &Channel) -> Result<Option<PermissionValue>> {
    let (server, member);
    let mut query = DatabasePermissionQuery::new(db, user).channel(channel).user(user);
    if let Some(id) = channel.server() {
        server = match found(Reference::from_unchecked(id).as_server(db).await)? {
            Some(server) => server,
            None => return Ok(None),
        };
        member = match found(db.fetch_member(&server.id, &user.id).await)? {
            Some(member) => member,
            None => return Ok(None),
        };
        query = query.member(&member).server(&server);
    }
    Ok(Some(calculate_channel_permissions(&mut query).await))
}

/// Whether someone in a room may stay: an open account, still a member, and
/// still sees it. A timeout does not end a call, it only mutes.
pub async fn may_stay_in_room(db: &Database, user: &User, channel: &Channel) -> Result<bool> {
    Ok(channel.voice().is_some()
        && account_may_call(db, user).await?
        && permissions_in(db, user, channel)
            .await?
            .is_some_and(|may| may.has_channel_permission(ChannelPermission::ViewChannel)))
}

/// Whether someone may come into a room now, with a token that was given out
/// a while ago: what `join_call` asks, again. `moved_in`: a moderator brought
/// them, past the room's own limit.
pub async fn may_join_room(db: &Database, user: &User, channel: &Channel, moved_in: bool) -> Result<bool> {
    let Some(voice) = channel.voice() else {
        return Ok(false);
    };
    if !account_may_call(db, user).await? {
        return Ok(false);
    }
    if matches!(channel, Channel::DirectMessage { request_for: Some(_), .. })
        && !message_requests::is_request_for(channel, &user.id)
    {
        return Ok(false);
    }

    // a timeout takes Connect away too
    let Some(may) = permissions_in(db, user, channel).await? else {
        return Ok(false);
    };
    if !may.has_channel_permission(ChannelPermission::ViewChannel)
        || !may.has_channel_permission(ChannelPermission::Connect)
    {
        return Ok(false);
    }

    let others = get_voice_channel_members(&UserVoiceChannel::from_channel(channel))
        .await?
        .unwrap_or_default()
        .iter()
        .filter(|id| **id != user.id)
        .count();
    if others >= VOICE_ROOM_MAX_USERS {
        return Ok(false);
    }
    if moved_in {
        return Ok(true);
    }
    if others >= voice_room_limit(voice.max_users)
        && !may.has_channel_permission(ChannelPermission::MoveMembers)
        && voice.temporary.as_deref() != Some(user.id.as_str())
    {
        return Ok(false);
    }

    Ok(passed(age::assert_can_view_channel(db, user, channel).await)?
        && passed(verification::assert_can_talk(db, user, channel).await)?)
}
