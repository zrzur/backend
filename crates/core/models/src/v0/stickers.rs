#[cfg(feature = "validator")]
use validator::Validate;

auto_derived!(
    /// A sticker of a server
    pub struct Sticker {
        /// Unique id (also the id of its file, tag `stickers`)
        #[cfg_attr(feature = "serde", serde(rename = "_id"))]
        pub id: String,
        /// Server it belongs to
        pub server: String,
        /// Who added it
        pub creator_id: String,
        /// Name
        pub name: String,
        /// What it shows, for people who can't see it
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub description: Option<String>,
        /// A related emoji (a unicode emoji or a custom emoji id)
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub emoji: Option<String>,
        /// Whether its picture moves
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "crate::if_false", default)
        )]
        pub animated: bool,
    }

    /// The sticker a message carries, as it was when it was sent. A sticker
    /// removed later keeps its name here; its picture is gone.
    pub struct MessageSticker {
        /// Sticker id (also the id of its file, tag `stickers`)
        #[cfg_attr(feature = "serde", serde(rename = "_id"))]
        pub id: String,
        /// Name when it was sent
        pub name: String,
        /// Whether its picture moves
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "crate::if_false", default)
        )]
        pub animated: bool,
    }

    /// Add a sticker to a server
    #[cfg_attr(feature = "validator", derive(Validate))]
    pub struct DataCreateSticker {
        /// Name (2-30 characters)
        #[cfg_attr(feature = "validator", validate(length(min = 2, max = 30)))]
        pub name: String,
        /// What it shows (up to 100 characters)
        #[cfg_attr(feature = "validator", validate(length(min = 1, max = 100)))]
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub description: Option<String>,
        /// A related emoji (a unicode emoji or a custom emoji id)
        #[cfg_attr(feature = "validator", validate(length(min = 1, max = 64)))]
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub emoji: Option<String>,
    }

    /// Fields of a sticker that can be cleared
    pub enum FieldsSticker {
        Description,
        Emoji,
    }

    /// Change a sticker
    #[cfg_attr(feature = "validator", derive(Validate))]
    pub struct DataEditSticker {
        /// New name (2-30 characters)
        #[cfg_attr(feature = "validator", validate(length(min = 2, max = 30)))]
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub name: Option<String>,
        /// New description (up to 100 characters)
        #[cfg_attr(feature = "validator", validate(length(min = 1, max = 100)))]
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub description: Option<String>,
        /// New related emoji
        #[cfg_attr(feature = "validator", validate(length(min = 1, max = 64)))]
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub emoji: Option<String>,
        /// Fields to clear
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub remove: Option<Vec<FieldsSticker>>,
    }

    /// A server's stickers
    pub struct StickerList {
        /// Its stickers, oldest first
        pub stickers: Vec<Sticker>,
        /// Most stickers this server may have (more with Wings)
        pub limit: usize,
    }

    /// A sticker a person keeps for themself and can send in any chat:
    /// uploaded by them or saved from a message (owner, 2026-12-12)
    pub struct UserSticker {
        /// Unique id (also the id of its file, tag `stickers`)
        #[cfg_attr(feature = "serde", serde(rename = "_id"))]
        pub id: String,
        /// Whose it is
        pub owner: String,
        /// Name
        pub name: String,
        /// What it shows, for people who can't see it
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub description: Option<String>,
        /// A related emoji (a unicode emoji or a custom emoji id)
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub emoji: Option<String>,
        /// Whether its picture moves
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "crate::if_false", default)
        )]
        pub animated: bool,
    }

    /// A person's own stickers
    pub struct UserStickerList {
        /// Their stickers, oldest first
        pub stickers: Vec<UserSticker>,
        /// Most they may keep (more with Zrzur Plus)
        pub limit: usize,
    }
);
