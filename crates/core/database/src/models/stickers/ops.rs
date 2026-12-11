use revolt_result::Result;

use crate::{FieldsSticker, PartialSticker, Sticker};

#[cfg(feature = "mongodb")]
mod mongodb;
mod reference;

#[async_trait]
pub trait AbstractStickers: Sync + Send {
    /// Insert a sticker
    async fn insert_sticker(&self, sticker: &Sticker) -> Result<()>;

    /// Fetch a sticker by its id
    async fn fetch_sticker(&self, id: &str) -> Result<Sticker>;

    /// Stickers of a server (bounded by the top level's slots), oldest first
    async fn fetch_stickers(&self, server_id: &str) -> Result<Vec<Sticker>>;

    /// Number of stickers of a server
    async fn count_stickers(&self, server_id: &str) -> Result<usize>;

    /// Change a sticker, clearing the fields in `remove`
    async fn update_sticker(
        &self,
        id: &str,
        partial: &PartialSticker,
        remove: Vec<FieldsSticker>,
    ) -> Result<()>;

    /// Remove a sticker
    async fn delete_sticker(&self, id: &str) -> Result<()>;
}
