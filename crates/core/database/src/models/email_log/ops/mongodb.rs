use mongodb::options::FindOptions;
use revolt_result::Result;

use crate::{EmailLogEntry, MongoDb};

use super::AbstractEmailLog;

static COL: &str = "email_log";

#[async_trait]
impl AbstractEmailLog for MongoDb {
    async fn insert_email_log(&self, entry: &EmailLogEntry) -> Result<()> {
        query!(self, insert_one, COL, &entry).map(|_| ())
    }

    async fn fetch_email_log(
        &self,
        kind: Option<&str>,
        before: Option<i64>,
        limit: usize,
    ) -> Result<Vec<EmailLogEntry>> {
        let mut filter = doc! {};
        if let Some(kind) = kind {
            filter.insert("kind", kind);
        }
        if let Some(before) = before {
            filter.insert("at", doc! { "$lt": before });
        }
        self.find_with_options(
            COL,
            filter,
            FindOptions::builder()
                .sort(doc! { "at": -1_i32, "_id": -1_i32 })
                .limit(limit as i64)
                .build(),
        )
        .await
        .map_err(|_| create_database_error!("find", COL))
    }

    async fn count_email_log(&self, since: i64, ok: bool) -> Result<u64> {
        self.col::<EmailLogEntry>(COL)
            .count_documents(doc! { "at": { "$gte": since }, "ok": ok })
            .await
            .map_err(|_| create_database_error!("count_documents", COL))
    }

    async fn fetch_last_email_failure(&self) -> Result<Option<EmailLogEntry>> {
        let list: Vec<EmailLogEntry> = self
            .find_with_options(
                COL,
                doc! { "ok": false },
                FindOptions::builder()
                    .sort(doc! { "at": -1_i32, "_id": -1_i32 })
                    .limit(1)
                    .build(),
            )
            .await
            .map_err(|_| create_database_error!("find", COL))?;
        Ok(list.into_iter().next())
    }

    async fn delete_email_log_before(&self, before: i64) -> Result<u64> {
        self.col::<EmailLogEntry>(COL)
            .delete_many(doc! { "at": { "$lt": before } })
            .await
            .map(|r| r.deleted_count)
            .map_err(|_| create_database_error!("delete_many", COL))
    }
}
