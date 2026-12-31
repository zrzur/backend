use std::collections::HashSet;
use std::str::FromStr;

use once_cell::sync::Lazy;
use revolt_models::v0;
use revolt_result::Result;
use ulid::Ulid;

use crate::events::client::EventV1;
use crate::Database;

static PERMISSIBLE_EMOJIS: Lazy<HashSet<String>> = Lazy::new(|| {
    // Strip CR so Windows CRLF checkouts do not poison the set with trailing `\r`
    // (lookups would then fail for every Unicode reaction).
    include_str!("unicode_emoji.txt")
        .split('\n')
        .map(|x| x.trim_end_matches('\r').replace('\u{FE0F}', ""))
        .filter(|x| !x.is_empty())
        .collect()
});

auto_derived_partial!(
    /// Emoji
    pub struct Emoji {
        /// Unique Id
        #[serde(rename = "_id")]
        pub id: String,
        /// What owns this emoji
        pub parent: EmojiParent,
        /// Uploader user id
        pub creator_id: String,
        /// Emoji name
        pub name: String,
        /// Whether the emoji is animated
        #[serde(skip_serializing_if = "crate::if_false", default)]
        pub animated: bool,
        /// Whether the emoji is marked as nsfw
        #[serde(skip_serializing_if = "crate::if_false", default)]
        pub nsfw: bool,
    },
    "PartialEmoji"
);

auto_derived!(
    /// Parent Id of the emoji
    #[serde(tag = "type")]
    pub enum EmojiParent {
        Server { id: String },
        Detached,
    }
);

#[allow(clippy::disallowed_methods)]
impl Emoji {
    /// Get parent id
    fn parent(&self) -> &str {
        match &self.parent {
            EmojiParent::Server { id } => id,
            EmojiParent::Detached => "",
        }
    }

    /// Create an emoji
    pub async fn create(&self, db: &Database) -> Result<()> {
        self.create_within(db, usize::MAX).await.map(|_| ())
    }

    /// Create an emoji of a server that may have `max` of them. The limit is
    /// checked after the insert, so of several uploads at once none gets
    /// past it (at worst all of them step back). Returns false when the
    /// emoji was taken back; its file goes too.
    pub async fn create_within(&self, db: &Database, max: usize) -> Result<bool> {
        db.insert_emoji(self).await?;
        if db.fetch_emoji_by_parent_id(self.parent()).await?.len() > max {
            db.detach_emoji(self).await?;
            db.mark_attachment_as_deleted(&self.id).await?;
            return Ok(false);
        }

        EventV1::EmojiCreate(self.clone().into())
            .p(self.parent().to_string())
            .await;

        Ok(true)
    }

    /// Delete an emoji
    pub async fn delete(&self, db: &Database) -> Result<()> {
        EventV1::EmojiDelete {
            id: self.id.to_string(),
        }
        .p(self.parent().to_string())
        .await;

        db.detach_emoji(self).await
    }

    /// Update an emoji
    pub async fn update(&mut self, db: &Database, partial: PartialEmoji) -> Result<()> {
        if let Some(name) = partial.name.clone() {
            self.name = name;
        }

        db.update_emoji(&self.id, &partial).await?;

        EventV1::EmojiUpdate {
            id: self.id.clone(),
            data: v0::PartialEmoji {
                name: partial.name.clone(),
            },
        }
        .p(self.parent().to_string())
        .await;

        Ok(())
    }

    /// Normalise a Unicode emoji for whitelist lookup (VS16 + stray CR).
    pub fn sanitize_unicode_emoji(emoji: &str) -> String {
        emoji.trim_end_matches('\r').replace('\u{FE0F}', "")
    }

    /// Whether this is exactly one unicode emoji from the supported list
    pub fn is_permissible_unicode(emoji: &str) -> bool {
        !emoji.is_empty() && PERMISSIBLE_EMOJIS.contains(&Self::sanitize_unicode_emoji(emoji))
    }

    /// Check whether we can use a given emoji
    pub async fn can_use(db: &Database, emoji: &str) -> Result<bool> {
        if Ulid::from_str(emoji).is_ok() {
            db.fetch_emoji(emoji).await?;
            Ok(true)
        } else {
            Ok(PERMISSIBLE_EMOJIS.contains(&Self::sanitize_unicode_emoji(emoji)))
        }
    }

    /// Generates a PartialEmoji containing the data which has changed in an update
    pub fn generate_diff(&self, partial: &PartialEmoji) -> PartialEmoji {
        let mut before = PartialEmoji::default();

        generate_diff!(
            self, before, partial, remove,
            (
                name,
            )
        );

        before
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn supported_unicode_emojis_are_whitelisted() {
        assert!(PERMISSIBLE_EMOJIS.contains(&Emoji::sanitize_unicode_emoji("👍")));
        assert!(PERMISSIBLE_EMOJIS.contains(&Emoji::sanitize_unicode_emoji("😀")));
        assert!(PERMISSIBLE_EMOJIS.contains(&Emoji::sanitize_unicode_emoji("❤️")));
        assert!(PERMISSIBLE_EMOJIS.contains(&Emoji::sanitize_unicode_emoji("❤")));
    }

    #[test]
    fn unsupported_unicode_is_not_whitelisted() {
        assert!(!PERMISSIBLE_EMOJIS.contains(&Emoji::sanitize_unicode_emoji("not-an-emoji")));
        assert!(!PERMISSIBLE_EMOJIS.contains(&Emoji::sanitize_unicode_emoji("")));
    }

    #[test]
    fn whitelist_loader_strips_crlf() {
        // Control: naive split without CR strip fails on CRLF-poisoned lines.
        let poisoned: HashSet<String> = "👍\r\n😀\r\n"
            .split('\n')
            .map(|x| x.replace('\u{FE0F}', ""))
            .filter(|x| !x.is_empty())
            .collect();
        assert!(!poisoned.contains("👍"));

        assert!(
            PERMISSIBLE_EMOJIS.contains("👍"),
            "production set must contain bare thumbs-up after CR strip"
        );
        assert!(PERMISSIBLE_EMOJIS.contains("😀"));
    }

    #[test]
    fn custom_emoji_ids_are_ulids() {
        assert!(Ulid::from_str("01J00000000000000000000000").is_ok());
        assert!(Ulid::from_str("👍").is_err());
    }
}

#[cfg(test)]
mod create_tests {
    use lapin::{options::ExchangeDeclareOptions, types::FieldTable, ExchangeKind};

    use crate::{Emoji, EmojiParent, File, Metadata};
    use lapin::{ExchangeKind, options::ExchangeDeclareOptions, types::FieldTable};

    /// Two uploads that both saw a free place: the limit still holds
    #[tokio::test]
    async fn the_limit_holds_after_the_insert() {
        database_test!(|db| async move {
            let server = ulid::Ulid::new().to_string();
            let mut kept = vec![];
            for _ in 0..3 {
                let id = ulid::Ulid::new().to_string();
                db.insert_attachment(&File {
                    id: id.clone(),
                    tag: "emojis".to_string(),
                    filename: "wave.png".to_string(),
                    hash: None,
                    uploaded_at: None,
                    uploader_id: None,
                    used_for: None,
                    deleted: None,
                    reported: None,
                    purged: None,
                    metadata: Metadata::File,
                    content_type: "image/png".to_string(),
                    size: 1,
                    message_id: None,
                    user_id: None,
                    server_id: None,
                    object_id: None,
                    forwarded_from: None,
                })
                .await
                .unwrap();
                let emoji = Emoji {
                    id: id.clone(),
                    parent: EmojiParent::Server { id: server.clone() },
                    creator_id: "01CREATOR".to_string(),
                    name: "wave".to_string(),
                    animated: false,
                    nsfw: false,
                };
                if emoji.create_within(&db, 2).await.unwrap() {
                    kept.push(id);
                } else {
                    let file = db.fetch_attachment("emojis", &id).await;
                    assert!(file.map_or(true, |file| file.deleted == Some(true)));
                }
            }
            assert_eq!(kept.len(), 2);
            assert_eq!(db.fetch_emoji_by_parent_id(&server).await.unwrap().len(), 2);
        });
    }
}
