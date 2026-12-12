use mongodb::options::FindOptions;
use revolt_result::Result;

use crate::{FieldsSticker, IntoDocumentPath, MongoDb, PartialSticker, Sticker};

use super::AbstractStickers;

static COL: &str = "stickers";

/// No server has more stickers than this, whatever its level
const MOST_STICKERS: i64 = 64;

impl IntoDocumentPath for FieldsSticker {
    fn as_path(&self) -> Option<&'static str> {
        Some(self.as_str())
    }
}

#[async_trait]
impl AbstractStickers for MongoDb {
    async fn insert_sticker(&self, sticker: &Sticker) -> Result<()> {
        query!(self, insert_one, COL, &sticker).map(|_| ())
    }

    async fn fetch_sticker(&self, id: &str) -> Result<Sticker> {
        query!(self, find_one_by_id, COL, id)?.ok_or_else(|| create_error!(NotFound))
    }

    /// Uses the `server_id` index (`server`, `_id`)
    async fn fetch_stickers(&self, server_id: &str) -> Result<Vec<Sticker>> {
        self.find_with_options(
            COL,
            doc! { "server": server_id },
            FindOptions::builder()
                .sort(doc! { "server": 1_i32, "_id": 1_i32 })
                .limit(MOST_STICKERS)
                .build(),
        )
        .await
        .map_err(|_| create_database_error!("find", COL))
    }

    async fn count_stickers(&self, server_id: &str) -> Result<usize> {
        self.col::<Sticker>(COL)
            .count_documents(doc! { "server": server_id })
            .await
            .map(|count| count as usize)
            .map_err(|_| create_database_error!("count_documents", COL))
    }

    async fn update_sticker(
        &self,
        id: &str,
        partial: &PartialSticker,
        remove: Vec<FieldsSticker>,
    ) -> Result<()> {
        query!(
            self,
            update_one_by_id,
            COL,
            id,
            partial,
            remove.iter().map(|x| x as &dyn IntoDocumentPath).collect(),
            None
        )
        .map(|_| ())
    }

    async fn delete_sticker(&self, id: &str) -> Result<()> {
        query!(self, delete_one_by_id, COL, id).map(|_| ())
    }
}
