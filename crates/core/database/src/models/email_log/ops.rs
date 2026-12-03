use revolt_result::Result;

use crate::EmailLogEntry;

#[cfg(feature = "mongodb")]
mod mongodb;
mod reference;

#[async_trait]
pub trait AbstractEmailLog: Sync + Send {
    async fn insert_email_log(&self, entry: &EmailLogEntry) -> Result<()>;

    /// Newest first; `kind` limits it to one kind, `before` to entries
    /// written before that time (milliseconds since the epoch)
    async fn fetch_email_log(
        &self,
        kind: Option<&str>,
        before: Option<i64>,
        limit: usize,
    ) -> Result<Vec<EmailLogEntry>>;

    /// How many sent (`ok`) or failed (`!ok`) e-mails were written at or
    /// after `since`
    async fn count_email_log(&self, since: i64, ok: bool) -> Result<u64>;

    /// The newest failed e-mail
    async fn fetch_last_email_failure(&self) -> Result<Option<EmailLogEntry>>;

    /// Delete entries written before `before`; returns how many went
    async fn delete_email_log_before(&self, before: i64) -> Result<u64>;
}
