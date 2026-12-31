//! Threads: side conversations of a text channel, and the posts of a forum.
//! A thread uses its parent channel's permissions: Create Threads and Create
//! Forum Posts start one, Send Messages In Threads writes in one (forum posts
//! are threads, so they share it). All come on top of Send Messages, so a
//! channel closed to writing has closed threads, as it always had. Reading
//! never depends on them: what a server switched off stays readable.

use std::collections::HashMap;

use revolt_database::{
    events::client::EventV1,
    util::{
        idempotency::IdempotencyKey, permissions::DatabasePermissionQuery, reference::Reference,
        threads,
    },
    Channel, Database, ThreadInformation, User, AMQP,
};
use revolt_models::v0;
use revolt_permissions::{calculate_channel_permissions, ChannelPermission};
use revolt_result::{create_error, Result};
use rocket::{serde::json::Json, State};
use rocket_empty::EmptyResponse;
use validator::Validate;

/// Threads listed per page
const PAGE: i64 = 50;
const PAGE_MAX: i64 = 100;

/// # Start Thread
///
/// Start a thread in a text channel, from a message or with a first
/// message, or a post in a forum (a title, a first message and its tags).
/// Needs Send Messages in the channel, and Create Threads (Create Forum Posts
/// in a forum). Refused with `ThreadsDisabled` or `ForumsDisabled` when the
/// server has them switched off.
///
/// A `private` thread (text channels only, not from a message) is seen only
/// by the people added to it and those who can manage messages in the
/// channel.
#[openapi(tag = "Threads")]
#[post("/<target>/threads", data = "<data>")]
pub async fn create_thread(
    db: &State<Database>,
    amqp: &State<AMQP>,
    user: User,
    target: Reference<'_>,
    data: Json<v0::DataCreateThread>,
) -> Result<Json<v0::Channel>> {
    let data = data.into_inner();
    data.validate().map_err(|error| revolt_database::util::validation::validation_failed(&error))?;
    let name = data.name.trim().to_string();
    if name.is_empty() {
        return Err(revolt_result::failed_validation(vec![
            revolt_result::ValidationProblem::new("name", "required"),
        ]));
    }

    let parent = target.as_channel(db).await?;
    let Channel::TextChannel {
        id: parent_id,
        server,
        voice,
        parent: grandparent,
        forum,
        nsfw,
        default_auto_archive_minutes,
        ..
    } = &parent
    else {
        return Err(create_error!(InvalidOperation));
    };
    // threads live in text channels and forums, never in voice rooms or
    // other threads
    if voice.is_some() || grandparent.is_some() {
        return Err(create_error!(InvalidOperation));
    }

    let mut query = DatabasePermissionQuery::new(db, &user).channel(&parent);
    let permissions = calculate_channel_permissions(&mut query).await;
    permissions.throw_if_lacking_channel_permission(ChannelPermission::SendMessage)?;
    permissions.throw_if_lacking_channel_permission(if forum.is_some() {
        ChannelPermission::CreateForumPosts
    } else {
        ChannelPermission::CreateThreads
    })?;
    revolt_database::util::age::assert_can_view_channel(db, &user, &parent).await?;
    threads::assert_feature_on(&db.fetch_server(server).await?, &parent)?;

    let tags = match forum {
        Some(forum) => {
            // a forum post has a first message (words or files), no starter message
            let words = data.content.as_deref().is_some_and(|c| !c.trim().is_empty());
            let files = data.attachments.as_ref().is_some_and(|files| !files.is_empty());
            if !(words || files) || data.message.is_some() {
                return Err(create_error!(InvalidOperation));
            }
            let mut tags = data.tags.clone();
            tags.dedup();
            if tags.len() > 5 || tags.iter().any(|tag| !forum.tags.iter().any(|t| &t.id == tag)) {
                return Err(create_error!(InvalidOperation));
            }
            if forum.require_tag && tags.is_empty() {
                return Err(create_error!(InvalidOperation));
            }
            tags
        }
        None => {
            if !data.tags.is_empty() {
                return Err(create_error!(InvalidOperation));
            }
            vec![]
        }
    };

    threads::assert_auto_archive(data.auto_archive_minutes)?;
    // A private thread is not started from a message: "one thread per
    // message" would tell everyone that it exists
    if data.private && (forum.is_some() || data.message.is_some())
        || !data.private && !data.members.is_empty()
    {
        return Err(create_error!(InvalidOperation));
    }
    let mut members = vec![user.id.clone()];
    if data.private {
        for id in &data.members {
            if !members.contains(id) {
                let member = db.fetch_user(id).await?;
                threads::assert_can_be_added(db, &parent, &member).await?;
                members.push(member.id);
            }
        }
    }

    // one thread per message, and only from a message of this channel
    if let Some(message_id) = &data.message {
        permissions.throw_if_lacking_channel_permission(ChannelPermission::ReadMessageHistory)?;
        let message = db.fetch_message(message_id).await?;
        if &message.channel != parent_id {
            return Err(create_error!(NotFound));
        }
        let mut before = None;
        loop {
            let page = db.fetch_threads(parent_id, false, before.as_deref(), 100, None).await?;
            let archived = db.fetch_threads(parent_id, true, before.as_deref(), 100, None).await?;
            if page.iter().chain(archived.iter()).any(|thread| {
                matches!(thread, Channel::TextChannel { thread: Some(t), .. } if t.starter_message.as_ref() == Some(message_id))
            }) {
                return Err(create_error!(InvalidOperation));
            }
            if page.len() < 100 && archived.len() < 100 {
                break;
            }
            before = page.iter().chain(archived.iter()).map(|c| c.id().to_string()).min();
        }
    }

    let mut state = ThreadInformation {
        owner: user.id.clone(),
        starter_message: data.message.clone(),
        tags,
        private: data.private,
        auto_archive_minutes: data.auto_archive_minutes.or(*default_auto_archive_minutes),
        ..Default::default()
    };
    state.archive_at = Some(state.next_archive_at());
    let id = ulid::Ulid::new().to_string();
    let thread = Channel::TextChannel {
        // a post has its place in the forum from the start (a page of posts
        // goes by the last message)
        last_message_id: forum.is_some().then(|| id.clone()),
        id,
        server: server.clone(),
        name,
        description: None,
        icon: None,
        default_permissions: None,
        role_permissions: HashMap::new(),
        member_permissions: if data.private {
            threads::private_members(&members)
        } else {
            HashMap::new()
        },
        // mature with its parent, so the age rules carry over
        nsfw: *nsfw,
        voice: None,
        slowmode: None,
        announcement: false,
        permissions_synced: false,
        parent: Some(parent_id.clone()),
        thread: Some(state),
        forum: None,
        ticket: None,
        default_auto_archive_minutes: None,
    };
    db.insert_channel(&thread).await?;
    // announced to the server; the gateway forwards it to those who can see
    // the parent
    EventV1::ChannelCreate(thread.clone().into())
        .p(server.clone())
        .await;

    // The first message is an ordinary message of this user in the thread:
    // what message send allows or refuses (Send Embeds, components for bots
    // only, Mention Roles for a role ping) applies as it is
    if data.content.is_some() || data.attachments.is_some() || data.embeds.is_some() || data.components.is_some() {
        let first = super::message_send::send(
            db,
            amqp,
            user,
            Reference::from_unchecked(thread.id()),
            Json(v0::DataMessageSend {
                content: data.content,
                nonce: None,
                attachments: data.attachments,
                replies: None,
                embeds: data.embeds,
                masquerade: None,
                interactions: None,
                interaction: None,
                poll: None,
                sticker: None,
                e2ee: None,
                flags: None,
                components: data.components,
                game_invite: None,
            }),
            IdempotencyKey::unchecked_from_string(ulid::Ulid::new().to_string()),
            true,
        )
        .await;
        let first = match first {
            Ok(first) => first,
            Err(error) => {
                // the first message was refused (slow mode, AutoMod, ...): no
                // empty thread is left behind
                thread.delete(db).await?;
                return Err(error);
            }
        };
        // at once, not with the next round of the queue: the pages of a forum
        // go by it
        db.update_last_messsage_id(thread.id(), Some(&first.id)).await?;
        let thread = db.fetch_channel(thread.id()).await?;
        return Ok(Json(thread.into()));
    }

    Ok(Json(thread.into()))
}

/// # Threads Of A Channel
///
/// Active threads (or archived ones with `archived=true`), newest first,
/// 50 per page (`limit` up to 100); `before` is a thread id. Private threads
/// come only for the people in them and those who can manage messages here.
#[openapi(tag = "Threads")]
#[get("/<target>/threads?<archived>&<before>&<limit>")]
pub async fn list_threads(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
    archived: Option<bool>,
    before: Option<String>,
    limit: Option<i64>,
) -> Result<Json<Vec<v0::Channel>>> {
    let parent = target.as_channel(db).await?;
    if !matches!(parent, Channel::TextChannel { parent: None, voice: None, .. }) {
        return Err(create_error!(InvalidOperation));
    }
    let mut query = DatabasePermissionQuery::new(db, &user).channel(&parent);
    let permissions = calculate_channel_permissions(&mut query).await;
    permissions.throw_if_lacking_channel_permission(ChannelPermission::ViewChannel)?;
    let moderator = permissions.has_channel_permission(ChannelPermission::ManageMessages);
    revolt_database::util::age::assert_can_view_channel(db, &user, &parent).await?;

    let threads = db
        .fetch_threads(
            parent.id(),
            archived.unwrap_or(false),
            before.as_deref(),
            limit.unwrap_or(PAGE).clamp(1, PAGE_MAX),
            (!moderator).then_some(user.id.as_str()),
        )
        .await?;
    Ok(Json(threads.into_iter().map(Into::into).collect()))
}

/// # Edit Thread
///
/// Rename, archive, reopen or tag a thread: its owner or anyone who can
/// manage messages. Locking (only moderators write) needs Manage Messages.
#[openapi(tag = "Threads")]
#[patch("/<target>/thread", data = "<data>")]
pub async fn edit_thread(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
    data: Json<v0::DataEditThread>,
) -> Result<Json<v0::Channel>> {
    let data = data.into_inner();
    data.validate().map_err(|error| revolt_database::util::validation::validation_failed(&error))?;

    let mut channel = target.as_channel(db).await?;
    let Channel::TextChannel {
        thread: Some(thread),
        parent: Some(parent_id),
        ..
    } = &channel
    else {
        return Err(create_error!(InvalidOperation));
    };
    let (mut next, parent_id) = (thread.clone(), parent_id.clone());

    let mut query = DatabasePermissionQuery::new(db, &user).channel(&channel);
    let permissions = calculate_channel_permissions(&mut query).await;
    permissions.throw_if_lacking_channel_permission(ChannelPermission::ViewChannel)?;
    let moderator = permissions.has_channel_permission(ChannelPermission::ManageMessages);
    if !moderator && next.owner != user.id {
        return Err(create_error!(MissingPermission {
            permission: "ManageMessages".to_string()
        }));
    }
    // a thread's owner edits it like they write in it; moderators keep order
    // even in a closed or switched-off thread
    if !moderator {
        threads::assert_can_write(db, &channel, &permissions).await?;
    }

    if let Some(locked) = data.locked {
        if !moderator {
            return Err(create_error!(MissingPermission {
                permission: "ManageMessages".to_string()
            }));
        }
        next.locked = locked;
    }
    if let Some(pinned) = data.pinned {
        if !moderator {
            return Err(create_error!(MissingPermission {
                permission: "ManageMessages".to_string()
            }));
        }
        let forum = db.fetch_channel(&parent_id).await?;
        if !matches!(forum, Channel::TextChannel { forum: Some(_), .. }) {
            return Err(create_error!(InvalidOperation));
        }
        if pinned && !next.pinned && super::forum_posts::pinned(db, &parent_id).await?.len() >= super::forum_posts::PINNED {
            return Err(revolt_result::failed_validation(vec![
                revolt_result::ValidationProblem::new("pinned", "too_many"),
            ]));
        }
        next.pinned = pinned;
    }
    if let Some(archived) = data.archived {
        // a locked thread is reopened by moderators only
        if !archived && next.locked && !moderator {
            return Err(create_error!(MissingPermission {
                permission: "ManageMessages".to_string()
            }));
        }
        next.archived = archived;
    }
    if data.auto_archive_minutes.is_some() {
        threads::assert_auto_archive(data.auto_archive_minutes)?;
        next.auto_archive_minutes = data.auto_archive_minutes;
    }
    // an edit is a sign of life: the quiet time starts again
    next.archive_at = (!next.archived).then(|| next.next_archive_at());
    if let Some(tags) = data.tags {
        let parent = db.fetch_channel(&parent_id).await?;
        let Channel::TextChannel {
            forum: Some(forum), ..
        } = &parent
        else {
            return Err(create_error!(InvalidOperation));
        };
        let mut tags = tags;
        tags.dedup();
        if tags.len() > 5
            || tags.iter().any(|tag| !forum.tags.iter().any(|t| &t.id == tag))
            || (forum.require_tag && tags.is_empty())
        {
            return Err(create_error!(InvalidOperation));
        }
        next.tags = tags;
    }

    let name = match data.name.map(|name| name.trim().to_string()) {
        Some(name) if name.is_empty() => {
            return Err(revolt_result::failed_validation(vec![
                revolt_result::ValidationProblem::new("name", "required"),
            ]))
        }
        other => other,
    };

    channel
        .update(
            db,
            revolt_database::PartialChannel {
                name,
                thread: Some(next),
                ..Default::default()
            },
            vec![],
        )
        .await?;
    Ok(Json(channel.into()))
}

/// The thread to add people to or take them out of, and whether the asker
/// moderates it
async fn private_thread(db: &Database, user: &User, target: &Reference<'_>) -> Result<(Channel, bool)> {
    let channel = target.as_channel(db).await?;
    let mut query = DatabasePermissionQuery::new(db, user).channel(&channel);
    let permissions = calculate_channel_permissions(&mut query).await;
    permissions.throw_if_lacking_channel_permission(ChannelPermission::ViewChannel)?;
    revolt_database::util::age::assert_can_view_channel(db, user, &channel).await?;
    if !channel.is_private_thread() {
        return Err(create_error!(InvalidOperation));
    }
    Ok((
        channel,
        permissions.has_channel_permission(ChannelPermission::ManageMessages),
    ))
}

/// Who started a thread, or keeps order in it, says who is in it
fn assert_may_choose_members(channel: &Channel, user: &User, moderator: bool) -> Result<()> {
    match channel {
        Channel::TextChannel {
            thread: Some(thread),
            ..
        } if moderator || (thread.owner == user.id && !thread.locked) => Ok(()),
        _ => Err(create_error!(MissingPermission {
            permission: "ManageMessages".to_string()
        })),
    }
}

/// # Add Thread Member
///
/// Add a member of the server to a private thread: who started it, or anyone
/// who can manage messages. They must be able to see the thread's channel. A
/// private thread holds up to 200 people; they are the keys of its
/// `member_permissions`.
#[openapi(tag = "Threads")]
#[put("/<target>/thread/members/<member_id>")]
pub async fn add_thread_member(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
    member_id: Reference<'_>,
) -> Result<EmptyResponse> {
    let (mut thread, moderator) = private_thread(db, &user, &target).await?;
    assert_may_choose_members(&thread, &user, moderator)?;
    if !moderator {
        let mut query = DatabasePermissionQuery::new(db, &user).channel(&thread);
        let permissions = calculate_channel_permissions(&mut query).await;
        threads::assert_can_write(db, &thread, &permissions).await?;
    }
    let member = member_id.as_user(db).await?;
    threads::add_member(db, &mut thread, &member, &user.id).await?;
    Ok(EmptyResponse)
}

/// # Remove Thread Member
///
/// Take somebody out of a private thread (who started it, or anyone who can
/// manage messages), or leave it yourself. They stop seeing it at once.
#[openapi(tag = "Threads")]
#[delete("/<target>/thread/members/<member_id>")]
pub async fn remove_thread_member(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
    member_id: Reference<'_>,
) -> Result<EmptyResponse> {
    let (mut thread, moderator) = private_thread(db, &user, &target).await?;
    if member_id.id != user.id {
        assert_may_choose_members(&thread, &user, moderator)?;
    }
    threads::remove_member(db, &mut thread, member_id.id, &user.id).await?;
    Ok(EmptyResponse)
}
