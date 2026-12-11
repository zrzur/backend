use revolt_result::Result;

use crate::{events::client::EventV1, Database};

/// Stickers a server may have, by Wings level (0 to 3).
///
/// Placeholders until Maher decides (proposal 0029): the numbers Discord
/// gives per boost level. A level above the last gets the last.
pub const STICKER_SLOTS_BY_LEVEL: [usize; 4] = [5, 15, 30, 60];

/// Longest side of a sticker's picture, in pixels
pub const STICKER_MAX_SIDE: usize = 320;
/// Largest sticker file when the limits table names none
pub const STICKER_DEFAULT_BYTES: usize = 512_000;
/// Most frames of an animated sticker
pub const STICKER_MAX_FRAMES: u32 = 240;
/// Longest an animated sticker plays, in milliseconds
pub const STICKER_MAX_DURATION_MS: u32 = 10_000;

auto_derived_partial!(
    /// A sticker of a server. Its id is the id of its file (tag `stickers`).
    pub struct Sticker {
        /// Unique id (the file id)
        #[serde(rename = "_id")]
        pub id: String,
        /// Server it belongs to
        pub server: String,
        /// Who added it
        pub creator_id: String,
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
    "PartialSticker"
);

auto_derived!(
    /// Fields of a sticker that can be cleared
    pub enum FieldsSticker {
        Description,
        Emoji,
    }
);

impl FieldsSticker {
    /// Name of the field as stored
    pub fn as_str(&self) -> &'static str {
        match self {
            FieldsSticker::Description => "description",
            FieldsSticker::Emoji => "emoji",
        }
    }
}

/// Most stickers a server of this Wings level may have
pub fn sticker_limit(wings_level: usize) -> usize {
    STICKER_SLOTS_BY_LEVEL[wings_level.min(STICKER_SLOTS_BY_LEVEL.len() - 1)]
}

#[allow(clippy::disallowed_methods)]
impl Sticker {
    /// Save a new sticker and tell the server. The limit is checked after
    /// the insert, so two uploads at once can't both take the last place:
    /// the one over the limit is taken back. Returns false when it was.
    ///
    /// As with soundboard sounds, two uploads at the very same moment can
    /// each see the other and both step back; each then tries once more
    /// after a short wait of its own while a place is free.
    pub async fn create(&self, db: &Database, max: usize) -> Result<bool> {
        const TRIES: u64 = 3;
        for attempt in 1..=TRIES {
            db.insert_sticker(self).await?;
            if db.count_stickers(&self.server).await? <= max {
                EventV1::StickerCreate(self.clone().into())
                    .p(self.server.clone())
                    .await;
                return Ok(true);
            }
            db.delete_sticker(&self.id).await?;
            if attempt == TRIES || db.count_stickers(&self.server).await? >= max {
                return Ok(false);
            }
            // a wait that differs per sticker, so the two do not meet again
            let own = self.id.bytes().fold(0u64, |sum, byte| {
                sum.wrapping_mul(31).wrapping_add(byte as u64)
            }) % 40;
            tokio::time::sleep(std::time::Duration::from_millis((10 + own) * attempt)).await;
        }
        Ok(false)
    }

    /// Change a sticker and tell the server
    pub async fn update(
        &mut self,
        db: &Database,
        partial: PartialSticker,
        remove: Vec<FieldsSticker>,
    ) -> Result<()> {
        for field in &remove {
            match field {
                FieldsSticker::Description => self.description = None,
                FieldsSticker::Emoji => self.emoji = None,
            }
        }
        self.apply_options(partial.clone());
        db.update_sticker(&self.id, &partial, remove).await?;
        EventV1::StickerUpdate(self.clone().into())
            .p(self.server.clone())
            .await;
        Ok(())
    }

    /// Remove a sticker (its file goes too) and tell the server. Messages
    /// that carried it keep its name.
    pub async fn delete(self, db: &Database) -> Result<()> {
        db.delete_sticker(&self.id).await?;
        db.mark_attachment_as_deleted(&self.id).await?;
        EventV1::StickerDelete {
            id: self.id,
            server: self.server.clone(),
        }
        .p(self.server)
        .await;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{sticker_limit, STICKER_SLOTS_BY_LEVEL};

    #[test]
    fn wings_give_more_stickers() {
        assert_eq!(sticker_limit(0), 5);
        assert_eq!(sticker_limit(1), 15);
        assert_eq!(sticker_limit(2), 30);
        assert_eq!(sticker_limit(3), 60);
        // nothing past the top level
        assert_eq!(sticker_limit(9), 60);
    }

    #[test]
    fn slots_never_shrink_with_a_higher_level() {
        assert!(STICKER_SLOTS_BY_LEVEL
            .windows(2)
            .all(|pair| pair[0] <= pair[1]));
    }
}
