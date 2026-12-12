use revolt_result::Result;

use crate::{Database, File};

/// Own stickers anyone may keep (owner, 2026-12-12: "15, the rest with Plus")
pub const USER_STICKERS_FREE: usize = 15;
/// Own stickers with Zrzur Plus. Placeholder until Maher sets the number.
pub const USER_STICKERS_PLUS: usize = 120;

auto_derived_partial!(
    /// A sticker a person keeps for themself and sends in any chat. Its id
    /// is the id of its file (tag `stickers`): their own upload, or a copy
    /// of the file of a sticker they saved from a message.
    pub struct UserSticker {
        /// Unique id (the file id)
        #[serde(rename = "_id")]
        pub id: String,
        /// Whose it is
        pub owner: String,
        /// Name (2-30 characters)
        pub name: String,
        /// What it shows, for people who can't see it (up to 100 characters)
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub description: Option<String>,
        /// A related emoji (a unicode emoji or a custom emoji id)
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub emoji: Option<String>,
        /// Whether its picture moves (read from the file, never the client)
        #[serde(skip_serializing_if = "crate::if_false", default)]
        pub animated: bool,
    },
    "PartialUserSticker"
);

/// Most own stickers this person may keep
pub fn user_sticker_limit(plus: bool) -> usize {
    if plus {
        USER_STICKERS_PLUS
    } else {
        USER_STICKERS_FREE
    }
}

#[allow(clippy::disallowed_methods)]
impl UserSticker {
    /// Save a new own sticker. The limit is checked after the insert, so two
    /// at once can't both take the last place: the one over it is taken
    /// back (and its file with it). Returns false when it was.
    pub async fn create(&self, db: &Database, max: usize) -> Result<bool> {
        db.insert_user_sticker(self).await?;
        if db.count_user_stickers(&self.owner).await? <= max {
            return Ok(true);
        }
        db.delete_user_sticker(&self.id).await?;
        db.mark_attachment_as_deleted(&self.id).await?;
        Ok(false)
    }

    /// Take a sticker off its owner's list. Its file stays: messages that
    /// already carried it to other people keep showing it (owner,
    /// 2026-12-12).
    pub async fn delete(self, db: &Database) -> Result<()> {
        db.delete_user_sticker(&self.id).await
    }

    /// Whether its picture moves, read from the file
    pub fn moves(file: &File) -> bool {
        matches!(
            file.metadata,
            crate::Metadata::Image {
                animated: Some(true),
                ..
            }
        ) || file.content_type == "image/gif"
    }
}

#[cfg(test)]
mod tests {
    use super::{user_sticker_limit, USER_STICKERS_FREE, USER_STICKERS_PLUS};

    #[test]
    fn plus_keeps_more_stickers() {
        assert_eq!(user_sticker_limit(false), 15);
        assert_eq!(user_sticker_limit(true), USER_STICKERS_PLUS);
        assert!(USER_STICKERS_PLUS > USER_STICKERS_FREE);
    }
}
