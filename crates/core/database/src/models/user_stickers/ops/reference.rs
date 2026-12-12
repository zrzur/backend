use revolt_result::Result;

use crate::ReferenceDb;
use crate::{PartialUserSticker, UserSticker};

use super::AbstractUserStickers;

#[async_trait]
impl AbstractUserStickers for ReferenceDb {
    async fn insert_user_sticker(&self, sticker: &UserSticker) -> Result<()> {
        let mut stickers = self.user_stickers.lock().await;
        if stickers.contains_key(&sticker.id) {
            return Err(create_database_error!("insert", "user_stickers"));
        }
        stickers.insert(sticker.id.clone(), sticker.clone());
        Ok(())
    }

    async fn fetch_user_sticker(&self, id: &str) -> Result<UserSticker> {
        self.user_stickers
            .lock()
            .await
            .get(id)
            .cloned()
            .ok_or_else(|| create_error!(NotFound))
    }

    async fn fetch_user_stickers(&self, owner: &str) -> Result<Vec<UserSticker>> {
        let mut stickers: Vec<UserSticker> = self
            .user_stickers
            .lock()
            .await
            .values()
            .filter(|sticker| sticker.owner == owner)
            .cloned()
            .collect();
        stickers.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(stickers)
    }

    async fn count_user_stickers(&self, owner: &str) -> Result<usize> {
        Ok(self
            .user_stickers
            .lock()
            .await
            .values()
            .filter(|sticker| sticker.owner == owner)
            .count())
    }

    async fn update_user_sticker(
        &self,
        id: &str,
        partial: &PartialUserSticker,
        clear: Vec<&'static str>,
    ) -> Result<()> {
        let mut stickers = self.user_stickers.lock().await;
        let sticker = stickers
            .get_mut(id)
            .ok_or_else(|| create_error!(NotFound))?;
        for field in clear {
            match field {
                "description" => sticker.description = None,
                "emoji" => sticker.emoji = None,
                _ => {}
            }
        }
        sticker.apply_options(partial.clone());
        Ok(())
    }

    async fn delete_user_sticker(&self, id: &str) -> Result<()> {
        self.user_stickers
            .lock()
            .await
            .remove(id)
            .map(|_| ())
            .ok_or_else(|| create_error!(NotFound))
    }

    async fn delete_user_stickers_of(&self, owner: &str) -> Result<()> {
        self.user_stickers
            .lock()
            .await
            .retain(|_, sticker| sticker.owner != owner);
        Ok(())
    }
}
