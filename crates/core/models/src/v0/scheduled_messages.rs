use super::ReplyIntent;

#[cfg(feature = "validator")]
use validator::Validate;

auto_derived!(
    /// Where a scheduled message stands
    pub enum ScheduledMessageState {
        /// Waiting for its time
        Pending,
        /// Being sent right now
        Sending,
        /// The send was refused; `error` says why. Editing it makes it wait again.
        Failed,
    }

    /// A message its author wrote now to be sent later. Only the author sees it.
    pub struct ScheduledMessage {
        /// Id of the scheduled message
        #[serde(rename = "_id")]
        pub id: String,
        /// Channel it goes to
        pub channel: String,
        /// When to send it, in milliseconds since the epoch
        pub send_at: i64,
        /// When it was scheduled, in milliseconds since the epoch
        pub created_at: i64,
        /// The text
        pub content: String,
        /// Messages it replies to
        #[serde(skip_serializing_if = "Vec::is_empty", default)]
        pub replies: Vec<ReplyIntent>,
        /// Sent without notifying anyone (the message flag SuppressNotifications)
        #[serde(default)]
        pub silent: bool,
        pub state: ScheduledMessageState,
        /// Why the send was refused: an error code such as `MissingPermission`
        /// or `NotFound` (the channel is gone)
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub error: Option<String>,
    }

    /// Schedule a message
    #[cfg_attr(feature = "validator", derive(Validate))]
    pub struct DataCreateScheduledMessage {
        /// Channel to send it to
        #[cfg_attr(feature = "validator", validate(length(min = 1, max = 64)))]
        pub channel: String,
        /// The text
        #[cfg_attr(feature = "validator", validate(length(min = 1, max = 4000)))]
        pub content: String,
        /// When to send it, in milliseconds since the epoch
        pub send_at: i64,
        /// Send it without notifying anyone
        #[serde(default)]
        pub silent: bool,
        /// Messages it replies to
        #[serde(default)]
        pub replies: Option<Vec<ReplyIntent>>,
    }

    /// Change a scheduled message that has not been sent
    #[cfg_attr(feature = "validator", derive(Validate))]
    pub struct DataEditScheduledMessage {
        /// New text
        #[cfg_attr(feature = "validator", validate(length(min = 1, max = 4000)))]
        pub content: Option<String>,
        /// New time, in milliseconds since the epoch
        pub send_at: Option<i64>,
        /// Send it without notifying anyone
        pub silent: Option<bool>,
    }

    /// A person's scheduled messages, soonest first
    pub struct ScheduledMessagesResponse {
        pub scheduled: Vec<ScheduledMessage>,
        /// How many may wait at the same time
        pub max_pending: usize,
        /// How far ahead a message may be scheduled, in days
        pub max_days_ahead: u32,
    }
);
