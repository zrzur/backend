auto_derived! {
    /// Something people do together in a voice room, next to the call
    #[derive(Copy, Hash)]
    #[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
    pub enum RoomActivityKind {
        /// Draw and guess, a game of our own
        Draw,
        /// One video at the same moment for everybody
        Watch,
        /// The activity of a bot, see `app`
        App,
    }

    /// Where a video of "watch together" comes from
    #[derive(Copy)]
    #[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
    pub enum WatchSource {
        /// `media` is the id of a YouTube video
        Youtube,
        /// `media` is the path of a video sent on this host (`<id>/original`)
        File,
    }

    /// One video in the list of "watch together"
    pub struct WatchItem {
        /// Id of this entry (the same video can be in the list twice)
        #[cfg_attr(feature = "serde", serde(rename = "_id"))]
        pub id: String,
        pub source: WatchSource,
        /// What to play, see `source`
        pub media: String,
        /// Title, when the source gave one
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub title: Option<String>,
        /// Who put it in the list
        pub added_by: String,
    }

    /// What everybody sees right now. While it plays, the moment is
    /// `position_ms` plus the time since `at` (in the server's clock).
    #[derive(Default)]
    pub struct WatchState {
        /// The video that is on
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub current: Option<WatchItem>,
        /// What comes after it, in order
        #[cfg_attr(feature = "serde", serde(default))]
        pub next: Vec<WatchItem>,
        #[cfg_attr(feature = "serde", serde(default))]
        pub playing: bool,
        #[cfg_attr(feature = "serde", serde(default))]
        pub position_ms: u64,
        /// Server time in milliseconds since 1970 at which `position_ms` was true
        #[cfg_attr(feature = "serde", serde(default))]
        pub at: u64,
        /// Only the host may change what plays (otherwise everybody in it)
        #[cfg_attr(feature = "serde", serde(default))]
        pub host_only: bool,
    }

    /// The activity running in a voice room or in a chat
    pub struct RoomActivity {
        /// Id of this session
        #[cfg_attr(feature = "serde", serde(rename = "_id"))]
        pub id: String,
        pub kind: RoomActivityKind,
        /// Where it runs; missing in a voice room
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub place: Option<super::RoomAppPlace>,
        /// Nobody is in it: it ends at this moment (milliseconds since 1970)
        /// unless somebody joins. Only in chats
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub ends_at: Option<u64>,
        /// Who leads it: the person who started it, then whoever is in it longest
        pub host: String,
        /// Who is in it, in the order they came
        pub people: Vec<String>,
        /// Goes up by one with every change; an older one is never applied
        pub revision: u64,
        /// What is watched. Only for the people in it: missing in what others get
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub watch: Option<WatchState>,
        /// Which activity, while `kind` is `app`
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub app: Option<super::RoomActivityApp>,
    }

    /// The activities that run in several chats and voice rooms, by channel,
    /// as somebody sees them who is not in them
    pub struct RoomActivities {
        pub activities: std::collections::HashMap<String, RoomActivity>,
    }

    /// The state of a room and what may be started there
    pub struct RoomActivityInfo {
        /// What may be started here; empty while the server has them off
        pub available: Vec<RoomActivityKind>,
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub activity: Option<RoomActivity>,
        /// Test versions of published activities that run here and that this
        /// person may try; each beside `activity`, never in it
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Vec::is_empty", default))]
        pub tests: Vec<RoomActivity>,
        /// Address to open once, only for the person who asked and only for
        /// half a minute (activities that are a page)
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub open: Option<String>,
        /// Server time in milliseconds since 1970, to set the clock by
        pub now: u64,
    }

    /// What to do with "watch together"
    #[cfg_attr(feature = "serde", serde(tag = "do", rename_all = "snake_case"))]
    pub enum DataWatchAction {
        /// Put a video at the end of the list (it starts if nothing is on)
        Add {
            /// A YouTube link, or a link to a video sent on this host
            link: String,
        },
        /// Take a video out of the list
        Remove { id: String },
        /// Play this one from the list now
        Pick { id: String },
        /// Go on from this moment
        Play { position_ms: u64 },
        /// Stop at this moment
        Pause { position_ms: u64 },
        /// Jump to this moment
        Seek { position_ms: u64 },
        /// This video is over, or skipped: the next one starts. `id` is the
        /// video meant, so two people at once do not skip two
        Next { id: String },
        /// Who may change what plays
        HostOnly { on: bool },
    }
}
