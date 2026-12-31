use super::{File, RoomAppCard};

auto_derived! {
    /// A link to an activity with words and a picture of its own, for a
    /// message: a promotion, or "your turn" of one game
    pub struct RoomAppLink {
        #[cfg_attr(feature = "serde", serde(rename = "_id"))]
        pub id: String,
        /// The bot
        pub app: String,
        pub title: String,
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "String::is_empty", default))]
        pub description: String,
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub picture: Option<File>,
        /// The page of whoever opens the link hears it, unless the link itself
        /// carries another one
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub custom_id: Option<String>,
        /// Milliseconds since 1970
        pub created_at: i64,
        /// Good until then; without it, until its owner takes it away
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub until: Option<i64>,
    }

    pub struct DataCreateRoomAppLink {
        /// 1 to 60 characters on one line
        pub title: String,
        /// At most 160 characters on one line
        #[cfg_attr(feature = "serde", serde(default))]
        pub description: String,
        /// Id of a picture you uploaded (`banners`), at least 640 x 360
        #[cfg_attr(feature = "serde", serde(default))]
        pub picture: Option<String>,
        /// 1 to 64 of `A-Z a-z 0-9 . _ ~ -`
        #[cfg_attr(feature = "serde", serde(default))]
        pub custom_id: Option<String>,
    }

    /// What a link in a message looks like, for somebody who may open it
    pub struct RoomAppLinkCard {
        /// The activity itself, as the platform's team approved it
        pub app: RoomAppCard,
        pub link: RoomAppLink,
    }
}
