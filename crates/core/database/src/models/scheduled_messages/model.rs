//! Scheduled messages: written now, sent later (`scheduled_messages`).
//!
//! Only the author sees them. delta sends a due message through the normal
//! send path (`send_inner` in delta), with the author as they are at that
//! moment, so every rule of a send is checked again: permissions, blocks,
//! paused DMs, age gates, link safety, AutoMod, slowmode. To send, a worker
//! claims the message with one conditional write (`Pending` → `Sending`), so
//! several delta processes never send it twice. A sent message is removed;
//! a refused one stays as `Failed` with the error code, for the author to
//! edit (which makes it wait again) or cancel.

use revolt_config::config;
use revolt_models::v0;
use ulid::Ulid;

auto_derived!(
    /// Where a scheduled message stands
    pub enum ScheduledMessageState {
        Pending,
        Sending,
        Failed,
    }

    /// A message to send later
    pub struct ScheduledMessage {
        #[serde(rename = "_id")]
        pub id: String,
        /// Its author: the only person who sees it
        pub author: String,
        pub channel: String,
        /// Milliseconds since the epoch
        pub send_at: i64,
        pub created_at: i64,
        pub content: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        pub replies: Vec<v0::ReplyIntent>,
        #[serde(default)]
        pub silent: bool,
        pub state: ScheduledMessageState,
        /// Error code of a refused send
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub error: Option<String>,
        /// When a worker claimed it (`Sending`)
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub claimed_at: Option<i64>,
    }
);

/// A claim older than this is a worker that stopped mid-send: the message
/// is marked failed ("Unknown") and never sent again, so nothing goes twice
pub const SCHEDULED_STUCK_AFTER_MS: i64 = 5 * 60 * 1000;

/// The earliest a message may be scheduled ahead (with a little slack for
/// the trip here): anything sooner is just a send
pub const SCHEDULED_MIN_AHEAD_MS: i64 = 60 * 1000;

impl ScheduledMessage {
    pub fn new(
        author: &str,
        channel: &str,
        content: String,
        send_at: i64,
        silent: bool,
        replies: Vec<v0::ReplyIntent>,
        now: i64,
    ) -> Self {
        Self {
            id: Ulid::new().to_string(),
            author: author.to_string(),
            channel: channel.to_string(),
            send_at,
            created_at: now,
            content,
            replies,
            silent,
            state: ScheduledMessageState::Pending,
            error: None,
            claimed_at: None,
        }
    }

    /// What the send route gets: the text, the replies and the silent flag
    pub fn to_send(&self) -> v0::DataMessageSend {
        v0::DataMessageSend {
            nonce: None,
            content: Some(self.content.clone()),
            attachments: None,
            replies: if self.replies.is_empty() {
                None
            } else {
                Some(self.replies.clone())
            },
            embeds: None,
            masquerade: None,
            interactions: None,
            components: None,
            interaction: None,
            poll: None,
            // a scheduled message is text only: no sticker, no invite to play,
            // never an encrypted body
            sticker: None,
            game_invite: None,
            e2ee: None,
            flags: if self.silent {
                // flags are bit positions: SuppressNotifications is bit 1 (2)
                Some(1 << (v0::MessageFlags::SuppressNotifications as u32))
            } else {
                None
            },
        }
    }

    pub fn into_model(self) -> v0::ScheduledMessage {
        v0::ScheduledMessage {
            id: self.id,
            channel: self.channel,
            send_at: self.send_at,
            created_at: self.created_at,
            content: self.content,
            replies: self.replies,
            silent: self.silent,
            state: match self.state {
                ScheduledMessageState::Pending => v0::ScheduledMessageState::Pending,
                ScheduledMessageState::Sending => v0::ScheduledMessageState::Sending,
                ScheduledMessageState::Failed => v0::ScheduledMessageState::Failed,
            },
            error: self.error,
        }
    }
}

/// Whether `send_at` is a time a message may be scheduled for: at least a
/// minute ahead and not further than the setting allows
pub async fn scheduled_time_allowed(send_at: i64, now: i64) -> bool {
    let days = config().await.features.scheduled_messages.max_days_ahead as i64;
    send_at >= now + SCHEDULED_MIN_AHEAD_MS - 5_000 && send_at <= now + days * 24 * 60 * 60 * 1000
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn silent_sets_the_flag() {
        let message = ScheduledMessage::new("a", "c", "hi".into(), 10, true, vec![], 0);
        assert_eq!(message.to_send().flags, Some(2));
        let loud = ScheduledMessage::new("a", "c", "hi".into(), 10, false, vec![], 0);
        assert_eq!(loud.to_send().flags, None);
        assert_eq!(loud.to_send().content.as_deref(), Some("hi"));
        assert!(loud.to_send().replies.is_none());
    }
}
