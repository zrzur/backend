//! Scheduled messages (`/users/@me/scheduled_messages`): write now, send
//! later. Only the author sees them.
//!
//! Scheduling checks what a send would check now (the person may send in
//! the channel), and delta checks everything again when the time comes
//! (`util::scheduled_messages`). Waiting messages are limited per person
//! (`features.scheduled_messages.max_pending`) and scheduling is rate
//! limited: the routes have a bucket of their own and each new message
//! claims a long-window event (`per_day`).

use revolt_config::config;
use revolt_database::util::permissions::DatabasePermissionQuery;
use revolt_database::util::reference::Reference;
use revolt_database::{
    Channel, Database, PACE_DAY, RatelimitClaim, RatelimitEvent, RatelimitEventType,
    ScheduledMessage, User, now_ms, scheduled_time_allowed,
};
use revolt_models::v0;
use revolt_permissions::{ChannelPermission, calculate_channel_permissions};
use revolt_result::{Result, create_error};
use rocket::{State, serde::json::Json};
use rocket_empty::EmptyResponse;
use validator::Validate;

/// The feature is on and the caller is a person
async fn require_open(user: &User) -> Result<()> {
    if !config().await.features.scheduled_messages.enabled {
        return Err(create_error!(FeatureDisabled {
            feature: "scheduled_messages".to_string()
        }));
    }
    if user.bot.is_some() {
        return Err(create_error!(IsBot));
    }
    Ok(())
}

async fn require_time(send_at: i64, now: i64) -> Result<()> {
    if scheduled_time_allowed(send_at, now).await {
        Ok(())
    } else {
        Err(create_error!(FailedValidation {
            error: "the time must be at least a minute ahead and within the allowed range"
                .to_string()
        }))
    }
}

/// The text fits the person's message length
async fn require_length(user: &User, content: &str) -> Result<()> {
    let max = user.limits().await.message_length;
    if content.trim().is_empty() || content.chars().count() > max {
        return Err(create_error!(FailedValidation {
            error: format!("the text must have 1 to {max} characters")
        }));
    }
    Ok(())
}

/// The person may send in this channel now (the send itself checks again)
async fn require_can_send(db: &Database, user: &User, channel: &Channel) -> Result<()> {
    let mut query = DatabasePermissionQuery::new(db, user).channel(channel);
    let permissions = calculate_channel_permissions(&mut query).await;
    permissions.throw_if_lacking_channel_permission(ChannelPermission::ViewChannel)?;
    permissions.throw_if_lacking_channel_permission(ChannelPermission::SendMessage)?;
    revolt_database::util::age::assert_can_view_channel(db, user, channel).await?;
    refuse_encrypted(db, user, channel).await
}

/// A scheduled message is stored readable until it is sent: never for a chat
/// that is encrypted (as a send refuses readable text there, `E2eeRequired`)
async fn refuse_encrypted(db: &Database, user: &User, channel: &Channel) -> Result<()> {
    if matches!(channel, Channel::DirectMessage { .. } | Channel::Group { .. })
        && user.bot.is_none()
        && config().await.features.e2ee.enabled
        && db.fetch_e2ee_epoch(channel.id()).await? > 0
    {
        return Err(create_error!(E2eeRequired));
    }
    Ok(())
}

/// # Fetch Scheduled Messages
///
/// Your scheduled messages, soonest first: waiting ones and ones whose send
/// was refused (with the reason).
#[openapi(tag = "Messaging")]
#[get("/@me/scheduled_messages")]
pub async fn list(db: &State<Database>, user: User) -> Result<Json<v0::ScheduledMessagesResponse>> {
    require_open(&user).await?;
    let settings = &config().await.features.scheduled_messages;
    Ok(Json(v0::ScheduledMessagesResponse {
        scheduled: db
            .fetch_scheduled_messages(&user.id)
            .await?
            .into_iter()
            .map(|message| message.into_model())
            .collect(),
        max_pending: settings.max_pending,
        max_days_ahead: settings.max_days_ahead,
    }))
}

/// # Schedule Message
///
/// Write a message now and have it sent at the given time.
#[openapi(tag = "Messaging")]
#[post("/@me/scheduled_messages", data = "<data>")]
pub async fn create(
    db: &State<Database>,
    user: User,
    data: Json<v0::DataCreateScheduledMessage>,
) -> Result<Json<v0::ScheduledMessage>> {
    require_open(&user).await?;
    let data = data.into_inner();
    data.validate()
        .map_err(|error| revolt_database::util::validation::validation_failed(&error))?;
    let now = now_ms();
    require_time(data.send_at, now).await?;
    require_length(&user, &data.content).await?;
    let replies = data.replies.unwrap_or_default();
    let max_replies = config().await.features.limits.global.message_replies;
    if replies.len() > max_replies {
        return Err(create_error!(TooManyReplies { max: max_replies }));
    }

    // a channel that is not there and one the person may not send in give
    // their usual answers, as a send would
    let channel = Reference::from_unchecked(&data.channel)
        .as_channel(db)
        .await?;
    require_can_send(db, &user, &channel).await?;

    let settings = config().await.features.scheduled_messages;
    // the day's allowance first: a refused schedule still counts nothing
    let claim = RatelimitEvent::claim(
        db,
        &user.id,
        RatelimitEventType::ScheduledMessage,
        &[(PACE_DAY, settings.per_day)],
    )
    .await?;
    let RatelimitClaim::Counted(event) = claim else {
        return Err(create_error!(TooManyScheduledMessages {
            max: settings.per_day
        }));
    };

    // written first, then counted with the others: two at once can never
    // both take the last place (one over the limit is taken out again)
    let message = ScheduledMessage::new(
        &user.id,
        channel.id(),
        data.content,
        data.send_at,
        data.silent,
        replies,
        now,
    );
    db.insert_scheduled_message(&message).await?;
    if db.count_waiting_scheduled_messages(&user.id).await? > settings.max_pending {
        db.delete_scheduled_message(&user.id, &message.id).await?;
        RatelimitEvent::release(db, &event).await?;
        return Err(create_error!(TooManyScheduledMessages {
            max: settings.max_pending
        }));
    }

    Ok(Json(message.into_model()))
}

/// # Edit Scheduled Message
///
/// Change the text, the time or the silent choice of a message that has
/// not been sent. A message whose send was refused waits again afterwards.
#[openapi(tag = "Messaging")]
#[patch("/@me/scheduled_messages/<id>", data = "<data>")]
pub async fn edit(
    db: &State<Database>,
    user: User,
    id: String,
    data: Json<v0::DataEditScheduledMessage>,
) -> Result<Json<v0::ScheduledMessage>> {
    require_open(&user).await?;
    let data = data.into_inner();
    data.validate()
        .map_err(|error| revolt_database::util::validation::validation_failed(&error))?;
    let now = now_ms();
    let current = db.fetch_scheduled_message(&user.id, &id).await?;
    if let Some(send_at) = data.send_at {
        require_time(send_at, now).await?;
    }
    if let Some(content) = &data.content {
        require_length(&user, content).await?;
        // the chat may have become encrypted since it was scheduled
        let channel = Reference::from_unchecked(&current.channel)
            .as_channel(db)
            .await?;
        refuse_encrypted(db, &user, &channel).await?;
    }
    // making a failed one wait again counts as a new one against the limit,
    // and its time must still be ahead
    if current.state == revolt_database::ScheduledMessageState::Failed {
        require_time(data.send_at.unwrap_or(current.send_at), now).await?;
        let max = config().await.features.scheduled_messages.max_pending;
        if db.count_waiting_scheduled_messages(&user.id).await? >= max {
            return Err(create_error!(TooManyScheduledMessages { max }));
        }
    }
    if !db
        .edit_scheduled_message(&user.id, &id, data.content, data.send_at, data.silent)
        .await?
    {
        return Err(create_error!(NotFound));
    }
    Ok(Json(
        db.fetch_scheduled_message(&user.id, &id)
            .await?
            .into_model(),
    ))
}

/// # Cancel Scheduled Message
///
/// Remove a scheduled message before it is sent, or clear a refused one.
#[openapi(tag = "Messaging")]
#[delete("/@me/scheduled_messages/<id>")]
pub async fn delete(db: &State<Database>, user: User, id: String) -> Result<EmptyResponse> {
    require_open(&user).await?;
    if !db.delete_scheduled_message(&user.id, &id).await? {
        return Err(create_error!(NotFound));
    }
    Ok(EmptyResponse)
}
