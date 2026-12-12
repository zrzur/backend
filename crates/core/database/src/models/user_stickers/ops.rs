use revolt_result::Result;

use crate::{PartialUserSticker, UserSticker};

#[cfg(feature = "mongodb")]
mod mongodb;
mod reference;

#[async_trait]
pub trait AbstractUserStickers: Sync + Send {
    /// Insert an own sticker
    async fn insert_user_sticker(&self, sticker: &UserSticker) -> Result<()>;

    /// Fetch an own sticker by its id
    async fn fetch_user_sticker(&self, id: &str) -> Result<UserSticker>;

    /// A person's own stickers, oldest first
    async fn fetch_user_stickers(&self, owner: &str) -> Result<Vec<UserSticker>>;

    /// Number of a person's own stickers
    async fn count_user_stickers(&self, owner: &str) -> Result<usize>;

    /// Change an own sticker; `clear` names fields to empty ("description",
    /// "emoji")
    async fn update_user_sticker(
        &self,
        id: &str,
        partial: &PartialUserSticker,
        clear: Vec<&'static str>,
    ) -> Result<()>;

    /// Remove an own sticker
    async fn delete_user_sticker(&self, id: &str) -> Result<()>;

    /// Remove every own sticker of a person (their account is deleted)
    async fn delete_user_stickers_of(&self, owner: &str) -> Result<()>;
}
