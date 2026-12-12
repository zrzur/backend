use mongodb::options::FindOptions;
use revolt_result::Result;

use crate::{MongoDb, PartialUserSticker, UserSticker, USER_STICKERS_PLUS};

use super::AbstractUserStickers;

static COL: &str = "user_stickers";

#[async_trait]
impl AbstractUserStickers for MongoDb {
    async fn insert_user_sticker(&self, sticker: &UserSticker) -> Result<()> {
        query!(self, insert_one, COL, &sticker).map(|_| ())
    }

    async fn fetch_user_sticker(&self, id: &str) -> Result<UserSticker> {
        query!(self, find_one_by_id, COL, id)?.ok_or_else(|| create_error!(NotFound))
    }

    /// Uses the `owner_id` index (`owner`, `_id`)
    async fn fetch_user_stickers(&self, owner: &str) -> Result<Vec<UserSticker>> {
        self.find_with_options(
            COL,
            doc! { "owner": owner },
            FindOptions::builder()
                .sort(doc! { "owner": 1_i32, "_id": 1_i32 })
                .limit(USER_STICKERS_PLUS as i64)
                .build(),
        )
        .await
        .map_err(|_| create_database_error!("find", COL))
    }

    async fn count_user_stickers(&self, owner: &str) -> Result<usize> {
        self.col::<UserSticker>(COL)
            .count_documents(doc! { "owner": owner })
            .await
            .map(|count| count as usize)
            .map_err(|_| create_database_error!("count_documents", COL))
    }

    async fn update_user_sticker(
        &self,
        id: &str,
        partial: &PartialUserSticker,
        clear: Vec<&'static str>,
    ) -> Result<()> {
        let set: mongodb::bson::Document = mongodb::bson::to_document(partial)
            .map_err(|_| create_database_error!("to_document", COL))?
            .into_iter()
            .filter(|(_, value)| !matches!(value, mongodb::bson::Bson::Null))
            .collect();
        let mut update = doc! {};
        if !set.is_empty() {
            update.insert("$set", set);
        }
        if !clear.is_empty() {
            let mut unset = doc! {};
            for field in clear {
                unset.insert(field, 1_i32);
            }
            update.insert("$unset", unset);
        }
        if update.is_empty() {
            return Ok(());
        }
        self.col::<UserSticker>(COL)
            .update_one(doc! { "_id": id }, update)
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("update_one", COL))
    }

    async fn delete_user_sticker(&self, id: &str) -> Result<()> {
        query!(self, delete_one_by_id, COL, id).map(|_| ())
    }

    async fn delete_user_stickers_of(&self, owner: &str) -> Result<()> {
        self.col::<UserSticker>(COL)
            .delete_many(doc! { "owner": owner })
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("delete_many", COL))
    }
}
