use std::time::Duration;

use revolt_config::config;
use revolt_database::{
    util::{permissions::DatabasePermissionQuery, reference::Reference},
    Account, AuditLogEntryAction, Channel, ChannelFollow, Database, RatelimitClaim, RatelimitEvent,
    RatelimitEventType, User,
};
use revolt_models::v0;
use revolt_permissions::{calculate_channel_permissions, ChannelPermission};
use revolt_result::{create_error, Result};
use rocket::{serde::json::Json, State};
use rocket_empty::EmptyResponse;
use validator::Validate;

use crate::util::audit_log_reason::AuditLogReason;

const HOUR: Duration = Duration::from_secs(60 * 60);

async fn assert_enabled() -> Result<()> {
    if config().await.features.channel_follows.enabled {
        Ok(())
    } else {
        Err(create_error!(FeatureDisabled {
            feature: "channel_follows".to_string()
        }))
    }
}

async fn assert_may(
    db: &Database,
    user: &User,
    channel: &Channel,
    permission: ChannelPermission,
) -> Result<()> {
    let mut query = DatabasePermissionQuery::new(db, user).channel(channel);
    let permissions = calculate_channel_permissions(&mut query).await;
    permissions.throw_if_lacking_channel_permission(ChannelPermission::ViewChannel)?;
    permissions.throw_if_lacking_channel_permission(permission)
}

/// # Follow Announcement Channel
///
/// Every message published in this announcement channel is copied to a text
/// channel of another server from now on. You must see the announcement
/// channel, and everyone in its server must be able to; you need Manage
/// Webhooks in the channel that receives the copies. A mature announcement
/// channel can only be followed from a mature channel. Following twice
/// answers with the follow there is.
#[openapi(tag = "Channel Information")]
#[post("/<target>/followers", data = "<data>")]
pub async fn follow_channel(
    db: &State<Database>,
    user: User,
    reason: AuditLogReason,
    target: Reference<'_>,
    data: Json<v0::DataFollowChannel>,
) -> Result<Json<v0::ChannelFollow>> {
    assert_enabled().await?;
    // not before the e-mail of an account made from an invite link is confirmed
    Account::assert_confirmed(db, &user.id).await?;
    let data = data.into_inner();
    data.validate()
        .map_err(|error| revolt_database::util::validation::validation_failed(&error))?;

    let origin = target.as_channel(db).await?;
    assert_may(db, &user, &origin, ChannelPermission::ViewChannel).await?;
    let channel = Reference::from_unchecked(&data.channel).as_channel(db).await?;
    assert_may(db, &user, &channel, ChannelPermission::ManageWebhooks).await?;

    let (follow, new) = ChannelFollow::create(db, &origin, &channel, &user.id).await?;
    let server = follow.server.clone();
    let view = follow
        .into_view(db)
        .await?
        .ok_or_else(|| create_error!(NotFound))?;
    if new {
        AuditLogEntryAction::ChannelFollowCreate {
            follow: view.id.clone(),
            channel: view.channel.clone(),
            origin: view.origin.clone(),
            name: format!("{} #{}", view.origin_server_name, view.origin_name),
        }
        .insert(db, server, reason, user.id, None)
        .await;
    }
    Ok(Json(view))
}

/// # Fetch Follower Count
///
/// How many channels follow this announcement channel, not which. Needs
/// Manage Messages here, like publishing.
#[openapi(tag = "Channel Information")]
#[get("/<target>/followers")]
pub async fn fetch_followers(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
) -> Result<Json<v0::ChannelFollowers>> {
    let channel = target.as_channel(db).await?;
    assert_may(db, &user, &channel, ChannelPermission::ManageMessages).await?;
    Ok(Json(v0::ChannelFollowers {
        count: db.count_channel_followers(channel.id()).await?,
    }))
}

/// # Fetch Followed Channels
///
/// The announcement channels this channel follows. Needs Manage Webhooks.
#[openapi(tag = "Channel Information")]
#[get("/<target>/follows")]
pub async fn fetch_follows(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
) -> Result<Json<Vec<v0::ChannelFollow>>> {
    let channel = target.as_channel(db).await?;
    assert_may(db, &user, &channel, ChannelPermission::ManageWebhooks).await?;
    let mut follows = vec![];
    for follow in db.fetch_channel_follows(channel.id()).await? {
        follows.extend(follow.into_view(db).await?);
    }
    Ok(Json(follows))
}

/// # Unfollow Announcement Channel
///
/// Nothing more is copied here. Copies already here stay. Needs Manage
/// Webhooks.
#[openapi(tag = "Channel Information")]
#[delete("/<target>/follows/<follow_id>")]
pub async fn unfollow_channel(
    db: &State<Database>,
    user: User,
    reason: AuditLogReason,
    target: Reference<'_>,
    follow_id: Reference<'_>,
) -> Result<EmptyResponse> {
    let channel = target.as_channel(db).await?;
    assert_may(db, &user, &channel, ChannelPermission::ManageWebhooks).await?;
    let follow = db
        .fetch_channel_follows(channel.id())
        .await?
        .into_iter()
        .find(|follow| follow.id == follow_id.id)
        .ok_or_else(|| create_error!(NotFound))?;
    if db.delete_channel_follow(&follow.id).await? {
        AuditLogEntryAction::ChannelFollowDelete {
            follow: follow.id,
            channel: follow.channel,
            origin: follow.origin,
        }
        .insert(db, follow.server, reason, user.id, None)
        .await;
    }
    Ok(EmptyResponse)
}

/// # Publish Message
///
/// Copy a message of an announcement channel to every channel that follows
/// it. Later edits and its deletion reach the copies. Needs Manage Messages.
/// Polls, stickers, invites to games, forwarded messages and copies can't be
/// published. Publishing twice changes nothing.
#[openapi(tag = "Messaging")]
#[post("/<target>/messages/<msg>/publish")]
pub async fn publish_message(
    db: &State<Database>,
    user: User,
    reason: AuditLogReason,
    target: Reference<'_>,
    msg: Reference<'_>,
) -> Result<EmptyResponse> {
    assert_enabled().await?;
    let channel = target.as_channel(db).await?;
    assert_may(db, &user, &channel, ChannelPermission::ManageMessages).await?;
    let mut message = msg.as_message_in_channel(db, channel.id()).await?;
    let server = match channel.server() {
        Some(server) => db.fetch_server(server).await?,
        None => return Err(create_error!(InvalidOperation)),
    };
    if !channel.can_be_followed(&server) || !message.can_be_published() {
        return Err(create_error!(InvalidOperation));
    }
    if message.is_published() {
        return Ok(EmptyResponse);
    }

    let max = config().await.features.channel_follows.publishes_per_hour;
    let claim = RatelimitEvent::claim(
        db,
        channel.id(),
        RatelimitEventType::MessagePublish,
        &[(HOUR, max)],
    )
    .await?;
    let claimed = match claim {
        RatelimitClaim::Counted(event) => event,
        RatelimitClaim::Over { resets_at, .. } => {
            return Err(create_error!(RateLimited {
                retry_after: resets_at
                    .map(|at| (at - revolt_database::now_ms()).max(0) as u64)
                    .unwrap_or(HOUR.as_millis() as u64),
                global: false,
            }))
        }
    };
    if let Err(error) = message.publish(db).await {
        RatelimitEvent::release(db, &claimed).await?;
        return Err(error);
    }

    AuditLogEntryAction::MessagePublish {
        message: message.id.clone(),
        author: message.author.clone(),
        channel: message.channel.clone(),
    }
    .insert(db, server.id, reason, user.id, Some(message.author))
    .await;
    Ok(EmptyResponse)
}
