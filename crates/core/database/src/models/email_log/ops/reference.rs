use revolt_result::Result;

use crate::{EmailLogEntry, ReferenceDb};

use super::AbstractEmailLog;

#[async_trait]
impl AbstractEmailLog for ReferenceDb {
    async fn insert_email_log(&self, entry: &EmailLogEntry) -> Result<()> {
        self.email_log
            .lock()
            .await
            .insert(entry.id.clone(), entry.clone());
        Ok(())
    }

    async fn fetch_email_log(
        &self,
        kind: Option<&str>,
        before: Option<i64>,
        limit: usize,
    ) -> Result<Vec<EmailLogEntry>> {
        let mut list: Vec<EmailLogEntry> = self
            .email_log
            .lock()
            .await
            .values()
            .filter(|e| kind.is_none_or(|k| e.kind == k))
            .filter(|e| before.is_none_or(|b| e.at < b))
            .cloned()
            .collect();
        list.sort_by(|a, b| b.at.cmp(&a.at).then_with(|| b.id.cmp(&a.id)));
        list.truncate(limit);
        Ok(list)
    }

    async fn count_email_log(&self, since: i64, ok: bool) -> Result<u64> {
        Ok(self
            .email_log
            .lock()
            .await
            .values()
            .filter(|e| e.at >= since && e.ok == ok)
            .count() as u64)
    }

    async fn fetch_last_email_failure(&self) -> Result<Option<EmailLogEntry>> {
        Ok(self
            .email_log
            .lock()
            .await
            .values()
            .filter(|e| !e.ok)
            .max_by(|a, b| a.at.cmp(&b.at).then_with(|| a.id.cmp(&b.id)))
            .cloned())
    }

    async fn delete_email_log_before(&self, before: i64) -> Result<u64> {
        let mut store = self.email_log.lock().await;
        let count = store.len();
        store.retain(|_, e| e.at >= before);
        Ok((count - store.len()) as u64)
    }
}
