use futures::StreamExt;
use mongodb::options::{FindOptions, ReplaceOptions};
use revolt_result::Result;

use crate::MongoDb;
use crate::UserNote;

use super::AbstractUserNotes;

static COL: &str = "user_notes";

#[async_trait]
impl AbstractUserNotes for MongoDb {
    async fn set_user_note(&self, note: &UserNote) -> Result<()> {
        self.col::<UserNote>(COL)
            .replace_one(doc! { "_id": &note.id }, note)
            .with_options(ReplaceOptions::builder().upsert(true).build())
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("replace_one", COL))
    }

    async fn delete_user_note(&self, user_id: &str, target_id: &str) -> Result<bool> {
        self.col::<UserNote>(COL)
            .delete_one(doc! {
                "_id": UserNote::key(user_id, target_id),
                "user_id": user_id,
            })
            .await
            .map(|result| result.deleted_count > 0)
            .map_err(|_| create_database_error!("delete_one", COL))
    }

    async fn fetch_user_note(&self, user_id: &str, target_id: &str) -> Result<Option<UserNote>> {
        self.col::<UserNote>(COL)
            .find_one(doc! {
                "_id": UserNote::key(user_id, target_id),
                "user_id": user_id,
            })
            .await
            .map_err(|_| create_database_error!("find_one", COL))
    }

    async fn fetch_user_notes(&self, user_id: &str) -> Result<Vec<UserNote>> {
        let options = FindOptions::builder()
            .sort(doc! { "updated_at": -1_i32, "_id": -1_i32 })
            .build();
        let mut cursor = self
            .col::<UserNote>(COL)
            .find(doc! { "user_id": user_id })
            .with_options(options)
            .await
            .map_err(|_| create_database_error!("find", COL))?;
        let mut found = vec![];
        while let Some(note) = cursor.next().await {
            found.push(note.map_err(|_| create_database_error!("find", COL))?);
        }
        Ok(found)
    }

    async fn count_user_notes(&self, user_id: &str) -> Result<usize> {
        self.col::<UserNote>(COL)
            .count_documents(doc! { "user_id": user_id })
            .await
            .map(|count| count as usize)
            .map_err(|_| create_database_error!("count_documents", COL))
    }

    async fn delete_user_notes_of(&self, user_id: &str) -> Result<()> {
        self.col::<UserNote>(COL)
            .delete_many(doc! { "$or": [ { "user_id": user_id }, { "target_id": user_id } ] })
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("delete_many", COL))
    }
}
