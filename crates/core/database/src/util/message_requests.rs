//! Message requests
//!
//! A direct message that someone who is not your friend starts is a
//! request: it is delivered as usual, but clients keep it apart from the
//! other conversations (with Accept, Block and Report) until the recipient
//! accepts it or replies. Requests are on for everyone by default; under 18
//! they can't be turned off, adults may turn them off in their privacy
//! settings. Nothing here warns, limits or reports the sender: a request
//! only shields the person receiving it.

use revolt_result::Result;

use crate::{Channel, Database, FieldsChannel, PartialChannel, User};

/// Who a new conversation `sender` starts with `recipient` is a request for:
/// the recipient, unless they are friends (or either side is a bot or an
/// official account), or the recipient turned requests off
pub async fn request_for(db: &Database, sender: &User, recipient: &User) -> Option<String> {
    if sender.id == recipient.id
        || sender.bot.is_some()
        || recipient.bot.is_some()
        || sender.official
        || recipient.official
        || recipient.is_friends_with(&sender.id)
    {
        return None;
    }

    if recipient.effective_privacy(db).await.message_requests_off {
        return None;
    }

    Some(recipient.id.clone())
}

/// Whether `user_id` has not accepted this conversation yet
pub fn is_request_for(channel: &Channel, user_id: &str) -> bool {
    matches!(
        channel,
        Channel::DirectMessage { request_for: Some(id), .. } if id == user_id
    )
}

/// Accept a request: the conversation joins the person's other
/// conversations. Returns whether there was a request to accept.
pub async fn accept(db: &Database, channel: &mut Channel, user_id: &str) -> Result<bool> {
    if !is_request_for(channel, user_id) {
        return Ok(false);
    }

    channel
        .update(
            db,
            PartialChannel::default(),
            vec![FieldsChannel::RequestFor, FieldsChannel::RequestSpam],
        )
        .await?;
    Ok(true)
}

/// Replying to a request accepts it. The message is sent either way, so a
/// failure is only logged.
pub async fn accept_on_reply(db: &Database, channel: &Channel, user: &User) {
    if !is_request_for(channel, &user.id) {
        return;
    }

    let mut channel = channel.clone();
    if let Err(error) = accept(db, &mut channel, &user.id).await {
        log::warn!("message request not accepted: {:?}", error.error_type);
    }
}
