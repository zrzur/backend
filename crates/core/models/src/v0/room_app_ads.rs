use std::collections::BTreeMap;

use super::{File, RoomActivity, RoomActivityKind, RoomAppAge, RoomAppCard, RoomAppPlace, RoomAppTag};

auto_derived! {
    /// What an ad in the shelf is for
    #[derive(Copy, Default, Hash)]
    #[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
    pub enum RoomAppAdKind {
        /// An activity that can be started here
        #[default]
        Activity,
        /// Something outside, such as a game in a shop; it only has a link
        Outside,
    }

    /// Where the link of an ad goes: the app says "View on Steam"
    #[derive(Copy, Default, Hash)]
    #[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
    pub enum RoomAppAdShop {
        Steam,
        Epic,
        Gog,
        Itch,
        Playstation,
        Xbox,
        Nintendo,
        AppStore,
        GooglePlay,
        #[default]
        Website,
    }

    #[derive(Copy, Default, Hash)]
    #[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
    pub enum RoomAppAdState {
        #[default]
        Draft,
        /// It will run
        Planned,
        /// It runs now. Never stored: the dates say it
        Running,
        /// Its time is over. Never stored
        Over,
        /// Taken off by the platform's team
        Stopped,
    }

    /// The words of an ad in one language: plain text
    #[derive(Default)]
    pub struct RoomAppAdWords {
        /// One line below the name in the shelf
        #[cfg_attr(feature = "serde", serde(default))]
        pub line: String,
        /// On its card
        #[cfg_attr(feature = "serde", serde(default))]
        pub text: String,
    }

    /// An ad as the platform's team sees it
    #[derive(Default)]
    pub struct RoomAppAd {
        #[cfg_attr(feature = "serde", serde(rename = "_id"))]
        pub id: String,
        pub state: RoomAppAdState,
        pub kind: RoomAppAdKind,
        /// `activity`: the bot's id; name, texts and pictures are its own
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub app_id: Option<String>,
        /// On whose behalf it is shown
        pub advertiser: String,
        /// Who paid, when it is somebody else
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub payer: Option<String>,
        #[cfg_attr(feature = "serde", serde(default))]
        pub name: String,
        /// By language: en, ar, de, fr, es, ru, zh-Hans
        #[cfg_attr(feature = "serde", serde(default))]
        pub words: BTreeMap<String, RoomAppAdWords>,
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub icon: Option<File>,
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub cover: Option<File>,
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub preview: Option<File>,
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub colour: Option<String>,
        #[cfg_attr(feature = "serde", serde(default))]
        pub tags: Vec<RoomAppTag>,
        #[cfg_attr(feature = "serde", serde(default))]
        pub age: RoomAppAge,
        #[cfg_attr(feature = "serde", serde(default))]
        pub shop: RoomAppAdShop,
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub url: Option<String>,
        /// When it runs, in milliseconds since 1970
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub from: Option<i64>,
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub until: Option<i64>,
        /// Why it was stopped
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub note: Option<String>,
        /// Goes up by one with every change
        #[cfg_attr(feature = "serde", serde(default))]
        pub revision: i64,
    }

    /// The whole ad; what is left out goes back to nothing
    #[derive(Default)]
    pub struct DataRoomAppAd {
        /// The one that was read; left out for a new ad
        #[cfg_attr(feature = "serde", serde(default))]
        pub revision: Option<i64>,
        pub kind: RoomAppAdKind,
        #[cfg_attr(feature = "serde", serde(default))]
        pub app_id: Option<String>,
        pub advertiser: String,
        #[cfg_attr(feature = "serde", serde(default))]
        pub payer: Option<String>,
        #[cfg_attr(feature = "serde", serde(default))]
        pub name: String,
        #[cfg_attr(feature = "serde", serde(default))]
        pub words: BTreeMap<String, RoomAppAdWords>,
        /// Ids of uploaded files (`icons`, `banners`, `previews`), or the ones it has
        #[cfg_attr(feature = "serde", serde(default))]
        pub icon: Option<String>,
        #[cfg_attr(feature = "serde", serde(default))]
        pub cover: Option<String>,
        #[cfg_attr(feature = "serde", serde(default))]
        pub preview: Option<String>,
        #[cfg_attr(feature = "serde", serde(default))]
        pub colour: Option<String>,
        #[cfg_attr(feature = "serde", serde(default))]
        pub tags: Vec<RoomAppTag>,
        #[cfg_attr(feature = "serde", serde(default))]
        pub age: RoomAppAge,
        #[cfg_attr(feature = "serde", serde(default))]
        pub shop: RoomAppAdShop,
        #[cfg_attr(feature = "serde", serde(default))]
        pub url: Option<String>,
    }

    /// An ad as people see it: always marked as one, the same for everybody
    pub struct RoomAppAdCard {
        #[cfg_attr(feature = "serde", serde(rename = "_id"))]
        pub id: String,
        pub kind: RoomAppAdKind,
        pub advertiser: String,
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub payer: Option<String>,
        /// `activity`: everything else is in here
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub app: Option<RoomAppCard>,
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "String::is_empty", default))]
        pub name: String,
        /// In the language that was asked for
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "String::is_empty", default))]
        pub line: String,
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "String::is_empty", default))]
        pub text: String,
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub icon: Option<File>,
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub cover: Option<File>,
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub preview: Option<File>,
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub colour: Option<String>,
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Vec::is_empty", default))]
        pub tags: Vec<RoomAppTag>,
        #[cfg_attr(feature = "serde", serde(default))]
        pub age: RoomAppAge,
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub shop: Option<RoomAppAdShop>,
        /// Where it leads: open it only after the person was shown `host`
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub url: Option<String>,
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub host: Option<String>,
    }

    #[derive(Copy, Hash)]
    #[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
    pub enum RoomAppAdSeen {
        /// It stood in the shelf
        Shown,
        /// Its card was opened
        Opened,
        /// Its button was pressed
        Pressed,
    }

    pub struct DataRoomAppAdSeen {
        pub what: RoomAppAdSeen,
    }

    /// What became of an ad on one day (UTC): numbers, no people
    #[derive(Default)]
    pub struct RoomAppAdDay {
        /// Such as `2026-12-25`
        pub day: String,
        pub shown: i64,
        pub opened: i64,
        pub pressed: i64,
    }

    /// Everything the shelf of activities shows
    pub struct RoomAppShelf {
        /// What this channel is
        pub place: RoomAppPlace,
        /// The person may start something in this channel now
        pub can_start: bool,
        /// Our own, first
        pub ours: Vec<RoomActivityKind>,
        /// Those whose bot is on the server come first, then by name
        pub apps: Vec<RoomAppCard>,
        /// Not open to everybody yet: the person makes them or tries them
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Vec::is_empty", default))]
        pub testing: Vec<RoomAppCard>,
        /// What is open there now
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub activity: Option<RoomActivity>,
        /// Test versions of published activities that run here and that this
        /// person may try; each beside `activity`, never in it
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Vec::is_empty", default))]
        pub tests: Vec<RoomActivity>,
        /// In a new chance order every time. Show the first two that the
        /// person did not hide
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Vec::is_empty", default))]
        pub ads: Vec<RoomAppAdCard>,
    }
}
