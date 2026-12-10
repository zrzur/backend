use revolt_result::Result;

use crate::ScheduledMessage;

#[cfg(feature = "mongodb")]
mod mongodb;
mod reference;

#[async_trait]
pub trait AbstractScheduledMessages: Sync + Send {
    async fn insert_scheduled_message(&self, message: &ScheduledMessage) -> Result<()>;

    /// An author's own scheduled message; `NotFound` for anyone else's
    async fn fetch_scheduled_message(&self, author: &str, id: &str) -> Result<ScheduledMessage>;

    /// Every scheduled message of an author, soonest first
    async fn fetch_scheduled_messages(&self, author: &str) -> Result<Vec<ScheduledMessage>>;

    /// Messages of an author that still wait or are being sent
    async fn count_waiting_scheduled_messages(&self, author: &str) -> Result<usize>;

    /// Change a message that waits or failed; it waits again afterwards.
    /// Returns whether one was changed (not while it is being sent).
    async fn edit_scheduled_message(
        &self,
        author: &str,
        id: &str,
        content: Option<String>,
        send_at: Option<i64>,
        silent: Option<bool>,
    ) -> Result<bool>;

    /// Returns whether there was a message to remove (not while it is
    /// being sent)
    async fn delete_scheduled_message(&self, author: &str, id: &str) -> Result<bool>;

    async fn delete_scheduled_messages_of(&self, author: &str) -> Result<()>;

    /// Waiting messages due at `now`, the longest overdue first
    async fn fetch_due_scheduled_messages(
        &self,
        now: i64,
        limit: i64,
    ) -> Result<Vec<ScheduledMessage>>;

    /// Take a waiting message for sending. Returns it as it is now (edits
    /// up to this moment included); of several callers at once, exactly one
    /// gets it.
    async fn claim_scheduled_message(&self, id: &str, now: i64)
    -> Result<Option<ScheduledMessage>>;

    /// A claimed message was sent: remove it
    async fn finish_scheduled_message(&self, id: &str) -> Result<()>;

    /// A claimed message was refused: keep it as failed with the reason
    async fn fail_scheduled_message(&self, id: &str, error: &str) -> Result<()>;

    /// Claims older than `before` (a worker stopped mid-send) become failed
    /// ("Unknown"). Returns how many.
    async fn fail_stuck_scheduled_messages(&self, before: i64) -> Result<u64>;
}
