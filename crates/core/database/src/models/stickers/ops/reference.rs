use revolt_result::Result;

use crate::ReferenceDb;
use crate::{FieldsSticker, PartialSticker, Sticker};

use super::AbstractStickers;

#[async_trait]
impl AbstractStickers for ReferenceDb {
    async fn insert_sticker(&self, sticker: &Sticker) -> Result<()> {
        let mut stickers = self.stickers.lock().await;
        if stickers.contains_key(&sticker.id) {
            return Err(create_database_error!("insert", "stickers"));
        }
        stickers.insert(sticker.id.clone(), sticker.clone());
        Ok(())
    }

    async fn fetch_sticker(&self, id: &str) -> Result<Sticker> {
        self.stickers
            .lock()
            .await
            .get(id)
            .cloned()
            .ok_or_else(|| create_error!(NotFound))
    }

    async fn fetch_stickers(&self, server_id: &str) -> Result<Vec<Sticker>> {
        let mut stickers: Vec<Sticker> = self
            .stickers
            .lock()
            .await
            .values()
            .filter(|sticker| sticker.server == server_id)
            .cloned()
            .collect();
        stickers.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(stickers)
    }

    async fn count_stickers(&self, server_id: &str) -> Result<usize> {
        Ok(self
            .stickers
            .lock()
            .await
            .values()
            .filter(|sticker| sticker.server == server_id)
            .count())
    }

    async fn update_sticker(
        &self,
        id: &str,
        partial: &PartialSticker,
        remove: Vec<FieldsSticker>,
    ) -> Result<()> {
        let mut stickers = self.stickers.lock().await;
        let sticker = stickers
            .get_mut(id)
            .ok_or_else(|| create_error!(NotFound))?;
        for field in remove {
            match field {
                FieldsSticker::Description => sticker.description = None,
                FieldsSticker::Emoji => sticker.emoji = None,
            }
        }
        sticker.apply_options(partial.clone());
        Ok(())
    }

    async fn delete_sticker(&self, id: &str) -> Result<()> {
        self.stickers
            .lock()
            .await
            .remove(id)
            .map(|_| ())
            .ok_or_else(|| create_error!(NotFound))
    }
}
