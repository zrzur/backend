//! Who may write in threads and forum posts. A forum post is a thread whose
//! parent is a forum, so one check covers both; every way of writing
//! (messages, bots, interactions, webhooks) comes through here.

use revolt_permissions::{
    calculate_channel_permissions, calculate_standing_channel_permissions, ChannelPermission,
    PermissionValue,
};
use revolt_result::{create_error, Result};

use revolt_permissions::OverrideField;

use crate::{
    events::client::EventV1, util::permissions::DatabasePermissionQuery, Channel, Database,
    PartialChannel, Server, SystemMessage, ThreadInformation, User,
};

/// Quiet time after which a thread archives itself when neither it nor its
/// channel says otherwise: three days
pub const DEFAULT_AUTO_ARCHIVE: u32 = 4320;
/// The quiet times to choose from, in minutes: an hour, a day, three days, a
/// week
pub const AUTO_ARCHIVE_CHOICES: [u32; 4] = [60, 1440, 4320, 10080];
/// People one private thread may hold. They are kept in the thread itself,
/// which the gateway reads for every event of it.
pub const PRIVATE_THREAD_MEMBERS: usize = 200;
/// What somebody added to a private thread gets on the thread's own
/// `member_permissions`. Only says that they may see it: what they can do
/// there comes from the parent, as in every thread.
const THREAD_MEMBER: OverrideField = OverrideField {
    a: ChannelPermission::ViewChannel as i64,
    d: 0,
};
/// Threads crond archives in one go
const ARCHIVE_BATCH: i64 = 100;

/// Refuse a quiet time that is not one of the choices
pub fn assert_auto_archive(minutes: Option<u32>) -> Result<()> {
    match minutes {
        Some(minutes) if !AUTO_ARCHIVE_CHOICES.contains(&minutes) => {
            Err(revolt_result::failed_validation(vec![
                revolt_result::ValidationProblem::new("auto_archive_minutes", "invalid"),
            ]))
        }
        _ => Ok(()),
    }
}

impl ThreadInformation {
    /// When this thread archives itself if nothing happens from now on (ms)
    pub fn next_archive_at(&self) -> i64 {
        crate::now_ms()
            + i64::from(self.auto_archive_minutes.unwrap_or(DEFAULT_AUTO_ARCHIVE)) * 60_000
    }
}

/// The own overrides of a new private thread: these people see it
pub fn private_members<'a>(
    people: impl IntoIterator<Item = &'a String>,
) -> std::collections::HashMap<String, OverrideField> {
    people
        .into_iter()
        .map(|user| (user.clone(), THREAD_MEMBER))
        .collect()
}

/// Called after a message was sent in `channel`: a thread counts it, moves
/// the time it archives itself and is reopened when it was archived. Every
/// way of sending comes through here. Other channels pass.
pub async fn message_sent(db: &Database, channel: &Channel, message_id: &str) -> Result<()> {
    let Channel::TextChannel {
        id,
        server,
        thread: Some(thread),
        ..
    } = channel
    else {
        return Ok(());
    };
    let archive_at = thread.next_archive_at();
    let Some(before) = db.count_thread_message(id, archive_at).await? else {
        return Ok(()); // deleted meanwhile
    };
    let reopened = before.archived;
    let now = ThreadInformation {
        archived: false,
        message_count: before.message_count.saturating_add(1),
        archive_at: Some(archive_at),
        ..before
    };
    EventV1::ChannelUpdate {
        id: id.clone(),
        data: PartialChannel {
            thread: Some(now),
            ..Default::default()
        }
        .into(),
        clear: vec![],
    }
    .p(id.clone())
    .await;

    // Archived threads are not in Ready, so whoever connected since does not
    // follow this one: announce it as a new one (the gateway tells only those
    // who can see it, and drops it for those who follow it already). Read
    // again first: the people of a private thread may have changed.
    if reopened {
        let mut thread = db.fetch_channel(id).await?;
        if let Channel::TextChannel {
            last_message_id, ..
        } = &mut thread
        {
            *last_message_id = Some(message_id.to_string());
        }
        EventV1::ChannelCreate(thread.into()).p(server.clone()).await;
    }
    Ok(())
}

/// One batch of crond's pass: archive threads whose quiet time is over at
/// `now`, read from an index that holds only threads waiting for it. Each is
/// archived by one conditional write, so a message sent at the same moment
/// keeps it open and several crond can run side by side. Returns how many
/// were archived, and whether more may wait.
pub async fn archive_quiet_threads(db: &Database, now: i64) -> Result<(usize, bool)> {
    let due = db.fetch_threads_to_archive(now, ARCHIVE_BATCH).await?;
    let more = due.len() as i64 == ARCHIVE_BATCH;
    let mut archived = 0;
    for thread in due {
        let Some(Channel::TextChannel {
            id,
            thread: Some(thread),
            ..
        }) = db.archive_quiet_thread(thread.id(), now).await?
        else {
            continue;
        };
        archived += 1;
        let event = EventV1::ChannelUpdate {
            id: id.clone(),
            data: PartialChannel {
                thread: Some(thread),
                ..Default::default()
            }
            .into(),
            clear: vec![],
        };
        // an event that cannot be sent must not stop the others
        crate::events::client::told(event.p(id)).await;
    }
    Ok((archived, more))
}

/// Add somebody to a private thread. The caller has checked who asks; here:
/// only members of the server who can see the thread's channel, and no more
/// than fit. Adding somebody twice changes nothing.
pub async fn add_member(db: &Database, thread: &mut Channel, user: &User, by: &str) -> Result<()> {
    if !thread.is_private_thread() {
        return Err(create_error!(InvalidOperation));
    }
    if !thread.private_thread_excludes(&user.id) {
        return Ok(());
    }
    if thread.private_thread_members().len() >= PRIVATE_THREAD_MEMBERS {
        return Err(create_error!(GroupTooLarge {
            max: PRIVATE_THREAD_MEMBERS
        }));
    }
    let parent = thread_parent(db, thread)
        .await?
        .ok_or_else(|| create_error!(InvalidOperation))?;
    assert_can_be_added(db, &parent, user).await?;
    thread
        .set_member_permission(db, &user.id, THREAD_MEMBER)
        .await?;
    say(
        db,
        thread,
        SystemMessage::UserAdded {
            id: user.id.clone(),
            by: by.to_string(),
        },
    )
    .await;
    Ok(())
}

/// Refuse adding somebody who cannot see the channel anyway: they would be on
/// the list and see nothing
pub async fn assert_can_be_added(db: &Database, parent: &Channel, user: &User) -> Result<()> {
    let mut query = DatabasePermissionQuery::new(db, user).channel(parent);
    calculate_channel_permissions(&mut query)
        .await
        .has_channel_permission(ChannelPermission::ViewChannel)
        .then_some(())
        .ok_or_else(|| create_error!(NotFound))
}

/// Take somebody out of a private thread, or let them leave (`by` is them)
pub async fn remove_member(
    db: &Database,
    thread: &mut Channel,
    user_id: &str,
    by: &str,
) -> Result<()> {
    if !thread.is_private_thread() {
        return Err(create_error!(InvalidOperation));
    }
    if thread.private_thread_excludes(user_id) {
        return Err(create_error!(NotFound));
    }
    thread
        .set_member_permission(db, user_id, OverrideField { a: 0, d: 0 })
        .await?;
    let id = user_id.to_string();
    say(
        db,
        thread,
        if user_id == by {
            SystemMessage::UserLeft { id }
        } else {
            SystemMessage::UserRemove {
                id,
                by: by.to_string(),
            }
        },
    )
    .await;
    Ok(())
}

/// A line in the thread about who came or went; losing it is no failure
async fn say(db: &Database, thread: &Channel, message: SystemMessage) {
    if let Err(error) = message
        .into_message(thread.id().to_string())
        .send_without_notifications(db, None, None, false, false, true)
        .await
    {
        log::warn!("no line about the people of thread {}: {error:?}", thread.id());
    }
}

/// The parent of a thread; None for anything else
pub async fn thread_parent(db: &Database, channel: &Channel) -> Result<Option<Channel>> {
    match channel {
        Channel::TextChannel {
            thread: Some(_),
            parent: Some(parent),
            ..
        } => Ok(Some(db.fetch_channel(parent).await?)),
        _ => Ok(None),
    }
}

/// Refuse when the server switched off what this channel holds: threads for a
/// text channel, posts for a forum. Applies to everyone, the owner too: they
/// can switch it back on, and until then the content is read-only.
pub fn assert_feature_on(server: &Server, parent: &Channel) -> Result<()> {
    if matches!(parent, Channel::TextChannel { forum: Some(_), .. }) {
        if server.forums_disabled {
            return Err(create_error!(ForumsDisabled));
        }
    } else if server.threads_disabled {
        return Err(create_error!(ThreadsDisabled));
    }
    Ok(())
}

/// Refuse adding to a thread whose feature is switched off: writing, editing,
/// reacting, pinning. Taking away stays allowed (deleting a message, removing
/// a reaction), so people keep control of what they wrote. Webhooks follow the
/// same line: no new messages or edits, but they can delete their own. Other
/// channels pass.
pub async fn assert_not_read_only(db: &Database, channel: &Channel) -> Result<()> {
    if let (Some(parent), Some(server)) = (thread_parent(db, channel).await?, channel.server()) {
        assert_feature_on(&db.fetch_server(server).await?, &parent)?;
    }
    Ok(())
}

/// Refuse writing in a thread without the right to. `permissions` are those of
/// the writer in the thread, which come from its parent with the parent's
/// overrides. Other channels pass.
pub async fn assert_can_write(
    db: &Database,
    channel: &Channel,
    permissions: &PermissionValue,
) -> Result<()> {
    assert_not_read_only(db, channel).await?;
    if matches!(channel, Channel::TextChannel { thread: Some(_), .. }) {
        permissions.throw_if_lacking_channel_permission(ChannelPermission::SendMessageInThreads)?;
    }
    Ok(())
}

/// Refuse showing someone as typing where they can't write. One rule for the
/// REST route and the gateway.
pub async fn assert_can_type(db: &Database, user: &User, channel: &Channel) -> Result<()> {
    let mut query = DatabasePermissionQuery::new(db, user).channel(channel);
    let permissions = calculate_channel_permissions(&mut query).await;
    permissions.throw_if_lacking_channel_permission(ChannelPermission::SendMessage)?;
    assert_can_write(db, channel, &permissions).await?;
    super::age::assert_can_view_channel(db, user, channel).await
}

/// What a webhook's creator stands to get in `parent`. A webhook carries its
/// own permissions and has no roles, so this is what closes threads and forums
/// to it: a permission denied to the role of the person (or bot) who made it
/// is denied to the webhook. A creator who left counts as everyone else, as
/// does an account that no longer exists.
pub async fn webhook_creator_permissions(
    db: &Database,
    creator_id: &str,
    parent: &Channel,
) -> Result<PermissionValue> {
    if let Ok(creator) = db.fetch_user(creator_id).await {
        let mut query = DatabasePermissionQuery::new(db, &creator).channel(parent);
        return Ok(calculate_standing_channel_permissions(&mut query).await);
    }

    let server_id = parent
        .server()
        .ok_or_else(|| create_error!(InvalidOperation))?;
    let server = db.fetch_server(server_id).await?;
    let mut permissions = PermissionValue::from(server.default_permissions as u64);
    if let Some((Some(default), _)) = parent.effective_overrides(Some(&server)) {
        permissions.apply(default.into());
    }
    if parent.private_thread_excludes(creator_id) {
        permissions.revoke_all();
    }
    Ok(permissions)
}
