use std::collections::BTreeMap;

use super::{File, OAuthUser, RoomActivity};

auto_derived! {
    /// Where the activity of a bot stands
    #[derive(Copy, Default, Hash)]
    #[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
    pub enum RoomAppState {
        /// Being set up; nobody can open it
        #[default]
        Draft,
        /// The owner and the testers can open it
        Testing,
        /// Sent in; a person of the platform looks at it. The owner and the
        /// testers can still open it
        Review,
        /// Everybody can open it where a server allows it
        Published,
        /// Switched off, by its owner or by the platform
        Paused,
    }

    /// What an activity may ask a person for
    #[derive(Copy, Hash)]
    pub enum RoomAppPermission {
        /// Who is speaking, of the people in the activity who allowed it
        #[cfg_attr(feature = "serde", serde(rename = "voice.read"))]
        VoiceRead,
        /// The names of the channel and the server
        #[cfg_attr(feature = "serde", serde(rename = "place.read"))]
        PlaceRead,
        /// Show on the person's profile what they are playing
        #[cfg_attr(feature = "serde", serde(rename = "presence.write"))]
        PresenceWrite,
        /// Which friends of the person play it too, as numbers
        #[cfg_attr(feature = "serde", serde(rename = "friends.read"))]
        FriendsRead,
    }

    #[derive(Copy, Hash)]
    #[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
    pub enum RoomAppPlatform {
        Desktop,
        Phone,
        Web,
    }

    #[derive(Copy, Hash)]
    #[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
    pub enum RoomAppPlace {
        /// Voice rooms of servers
        Voice,
        /// Text channels
        Chat,
        /// Direct messages and groups
        Private,
    }

    #[derive(Copy, Default, Hash)]
    #[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
    pub enum RoomAppOrientation {
        #[default]
        Any,
        Portrait,
        Landscape,
    }

    /// Who an activity is for
    #[derive(Copy, Default, Hash)]
    pub enum RoomAppAge {
        #[default]
        #[cfg_attr(feature = "serde", serde(rename = "all"))]
        All,
        /// People who declared 16 or more
        #[cfg_attr(feature = "serde", serde(rename = "16"))]
        Sixteen,
        /// Declared adults, in age-restricted rooms only
        #[cfg_attr(feature = "serde", serde(rename = "18"))]
        Adult,
    }

    /// What an activity is, for the rows of the shelf. The apps have the words
    #[derive(Copy, Hash)]
    #[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
    pub enum RoomAppKind {
        Puzzle,
        Word,
        Drawing,
        Action,
        Cards,
        Board,
        Quiz,
        Strategy,
        Sport,
        Music,
        Watching,
        Social,
        Other,
    }

    /// A word on the card of an activity or an ad. The apps have the texts
    #[derive(Copy, Hash)]
    #[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
    pub enum RoomAppTag {
        Puzzle,
        Word,
        Drawing,
        Action,
        Cards,
        Board,
        Quiz,
        Strategy,
        Sport,
        Music,
        Watching,
        Social,
        Casual,
        Party,
        Teams,
        Versus,
        CoOp,
        Solo,
        Quick,
        Long,
        Creative,
        Learning,
        Story,
        Relaxing,
    }

    #[derive(Copy, Hash)]
    #[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
    pub enum RoomAppProof {
        /// A TXT record at `_zrzur-verification.<host>`
        Dns,
        /// A line in `https://<host>/.well-known/zrzur-verification.txt`
        Website,
    }

    /// Where requests to a path of the activity go
    pub struct RoomAppMapping {
        /// Path in the activity's own address, "/" for everything else
        pub prefix: String,
        /// Address it goes to, for example `https://api.example.com/v1`
        pub target: String,
    }

    pub struct RoomAppPermissionAsk {
        pub id: RoomAppPermission,
        /// One line that people read before they allow it
        pub reason: String,
    }

    /// A host the owner proved to be theirs
    pub struct RoomAppVerifiedHost {
        pub host: String,
        pub method: RoomAppProof,
        /// Milliseconds since 1970
        pub at: i64,
        /// The proof is not there any more, seen first at this time. After
        /// seven days the host needs a new proof and the activity pauses
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub lost_at: Option<i64>,
    }

    /// The name and the picture of a bot as the platform's team saw them.
    /// People see these, whatever the bot is called meanwhile
    #[derive(Default)]
    pub struct RoomAppLook {
        pub name: String,
        /// A copy of its own: it stays when the bot changes its picture
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub icon: Option<File>,
        /// The bot's picture it was made from
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub avatar: Option<String>,
    }

    /// The activity of a bot: a web page people open together in a room
    #[derive(Default)]
    pub struct RoomApp {
        #[cfg_attr(feature = "serde", serde(default))]
        pub state: RoomAppState,
        /// Who makes it, as people read it before they open it
        #[cfg_attr(feature = "serde", serde(default))]
        pub developer: String,
        /// One line about it
        #[cfg_attr(feature = "serde", serde(default))]
        pub description: String,
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub cover: Option<File>,
        /// Its colour, `#rrggbb`; without one the apps take it from the icon
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub colour: Option<String>,
        /// A larger picture, or a short video without sound, for its card
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub preview: Option<File>,
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub kind: Option<RoomAppKind>,
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Vec::is_empty", default))]
        pub tags: Vec<RoomAppTag>,
        /// People it needs to make sense
        #[cfg_attr(feature = "serde", serde(default = "crate::one"))]
        pub min_people: i32,
        /// One can buy something in it
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "crate::if_false", default))]
        pub purchases: bool,
        /// People in one session at most (1 to 99)
        #[cfg_attr(feature = "serde", serde(default))]
        pub max_people: i32,
        #[cfg_attr(feature = "serde", serde(default))]
        pub mappings: Vec<RoomAppMapping>,
        /// Address used instead of "/" while a tester has it open
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub test_target: Option<String>,
        #[cfg_attr(feature = "serde", serde(default))]
        pub testers: Vec<String>,
        #[cfg_attr(feature = "serde", serde(default))]
        pub platforms: Vec<RoomAppPlatform>,
        #[cfg_attr(feature = "serde", serde(default))]
        pub places: Vec<RoomAppPlace>,
        #[cfg_attr(feature = "serde", serde(default))]
        pub orientation: RoomAppOrientation,
        #[cfg_attr(feature = "serde", serde(default))]
        pub permissions: Vec<RoomAppPermissionAsk>,
        #[cfg_attr(feature = "serde", serde(default))]
        pub age: RoomAppAge,
        #[cfg_attr(feature = "serde", serde(default))]
        pub verified_hosts: Vec<RoomAppVerifiedHost>,
        /// Paused: what it was before
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub paused_from: Option<RoomAppState>,
        /// Paused by the platform: only the platform can start it again
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "crate::if_false", default))]
        pub stopped: bool,
        /// What the platform wrote when it sent the activity back or stopped it
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub note: Option<String>,
        /// The points the platform named when it sent it back: `sign_in`,
        /// `description`, `age`, `links`, `permissions`
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Vec::is_empty", default))]
        pub returned_for: Vec<String>,
        /// Name and picture people see: the approved ones
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub look: Option<RoomAppLook>,
        /// The ones that were sent in and wait for the platform. With
        /// `state: published` only these wait, and people go on playing
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub new_look: Option<RoomAppLook>,
        /// When it was last sent in for review, in milliseconds since 1970
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub submitted_at: Option<i64>,
        /// Goes up by one with every change
        #[cfg_attr(feature = "serde", serde(default))]
        pub revision: i64,
    }

    pub struct DataPauseRoomApp {
        /// `false`: go on where it was before
        pub paused: bool,
    }

    /// The activity as its owner sees it
    pub struct RoomAppOwned {
        pub app: RoomApp,
        /// Hosts that still need a proof before it can be tried
        pub unproved_hosts: Vec<String>,
        /// The line that proves a host: as a TXT record or in the file
        pub proof: String,
        /// The bot has another name or picture than the approved (or waiting)
        /// ones: `submit` sends them in
        #[cfg_attr(feature = "serde", serde(default))]
        pub look_changed: bool,
    }

    /// The whole activity; what is left out goes back to nothing
    #[derive(Default)]
    pub struct DataRoomApp {
        /// `draft` or `testing`; left out, it stays what it is. A change of
        /// the addresses, the permissions or the age of an activity that was
        /// sent in or published takes it back to `testing`
        #[cfg_attr(feature = "serde", serde(default))]
        pub state: Option<RoomAppState>,
        pub developer: String,
        #[cfg_attr(feature = "serde", serde(default))]
        pub description: String,
        /// Id of the cover: an uploaded file (`banners`), or the one it has
        #[cfg_attr(feature = "serde", serde(default))]
        pub cover: Option<String>,
        /// `#rrggbb`
        #[cfg_attr(feature = "serde", serde(default))]
        pub colour: Option<String>,
        /// Id of the preview: an uploaded file (`previews`), or the one it has
        #[cfg_attr(feature = "serde", serde(default))]
        pub preview: Option<String>,
        #[cfg_attr(feature = "serde", serde(default))]
        pub kind: Option<RoomAppKind>,
        /// Four at most
        #[cfg_attr(feature = "serde", serde(default))]
        pub tags: Vec<RoomAppTag>,
        /// 1 when it is left out
        #[cfg_attr(feature = "serde", serde(default))]
        pub min_people: Option<i32>,
        #[cfg_attr(feature = "serde", serde(default))]
        pub purchases: bool,
        pub max_people: i32,
        pub mappings: Vec<RoomAppMapping>,
        #[cfg_attr(feature = "serde", serde(default))]
        pub test_target: Option<String>,
        #[cfg_attr(feature = "serde", serde(default))]
        pub testers: Vec<String>,
        pub platforms: Vec<RoomAppPlatform>,
        pub places: Vec<RoomAppPlace>,
        #[cfg_attr(feature = "serde", serde(default))]
        pub orientation: RoomAppOrientation,
        #[cfg_attr(feature = "serde", serde(default))]
        pub permissions: Vec<RoomAppPermissionAsk>,
        #[cfg_attr(feature = "serde", serde(default))]
        pub age: RoomAppAge,
    }

    pub struct DataVerifyRoomAppHost {
        pub host: String,
        pub method: RoomAppProof,
    }

    /// The activity of a bot that is open in a room
    pub struct RoomActivityApp {
        /// The bot's id
        pub app_id: String,
        pub name: String,
        pub developer: String,
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub cover: Option<File>,
        /// The bot's picture
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub icon: Option<File>,
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub colour: Option<String>,
        /// Missing in private chats
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub server: Option<String>,
        /// The number the activity knows this private chat by, instead of its
        /// id. Only for the people in it
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub room: Option<String>,
        pub max_people: i32,
        /// Being tried by its owner and testers: not reviewed yet
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "crate::if_false", default))]
        pub test: bool,
        /// By user id: how the activity knows each person in it. A page is
        /// given these, never the user ids they stand for
        #[cfg_attr(feature = "serde", serde(default))]
        pub known_as: BTreeMap<String, RoomAppPerson>,
    }

    /// A person as an activity and its developer know them
    pub struct RoomAppPerson {
        /// Another number in every activity, always the same one in this
        pub id: String,
        /// The name others in the room see
        pub name: String,
        /// They allowed `voice.read`: other people's apps may tell the page
        /// when they speak. Only in `known_as`; missing is false
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "crate::if_false", default))]
        pub voice: bool,
    }

    /// An activity as people see it before they open it
    pub struct RoomAppCard {
        /// The bot's id
        pub app_id: String,
        pub name: String,
        pub developer: String,
        pub description: String,
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub cover: Option<File>,
        /// The bot's picture
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub icon: Option<File>,
        /// Its colour, `#rrggbb`; without one the apps take it from the icon
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub colour: Option<String>,
        /// A larger picture, or a short video without sound, for its card
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub preview: Option<File>,
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub kind: Option<RoomAppKind>,
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Vec::is_empty", default))]
        pub tags: Vec<RoomAppTag>,
        /// People it needs to make sense
        #[cfg_attr(feature = "serde", serde(default = "crate::one"))]
        pub min_people: i32,
        /// One can buy something in it
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "crate::if_false", default))]
        pub purchases: bool,
        pub max_people: i32,
        /// Where it may be started
        #[cfg_attr(feature = "serde", serde(default))]
        pub places: Vec<RoomAppPlace>,
        pub platforms: Vec<RoomAppPlatform>,
        pub orientation: RoomAppOrientation,
        pub age: RoomAppAge,
        /// What it asks for
        pub permissions: Vec<RoomAppPermissionAsk>,
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "String::is_empty", default))]
        pub terms_of_service_url: String,
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "String::is_empty", default))]
        pub privacy_policy_url: String,
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "String::is_empty", default))]
        pub support_url: String,
        /// Being tried by its owner and testers: not reviewed yet
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "crate::if_false", default))]
        pub test: bool,
        /// Published, and this person may start its test version beside it
        /// (`test` of `DataStartRoomApp`)
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "crate::if_false", default))]
        pub can_test: bool,
        /// Its bot is on this server
        pub installed: bool,
    }

    /// What may be started in a room
    pub struct RoomAppList {
        /// The server has activities of bots switched on
        pub enabled: bool,
        /// Those whose bot is on the server come first
        pub apps: Vec<RoomAppCard>,
        /// What is open there now
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub activity: Option<RoomActivity>,
        /// Test versions of published activities that run here and that this
        /// person may try; each beside `activity`, never in it
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Vec::is_empty", default))]
        pub tests: Vec<RoomActivity>,
    }

    #[derive(Default)]
    pub struct DataStartRoomApp {
        /// The test version of a published activity: from its `test_target`,
        /// in a session of its own, only for its owner and testers
        #[cfg_attr(feature = "serde", serde(default))]
        pub test: bool,
        /// What the person allows, after they were shown the card (it may be
        /// nothing). Left out: use what they allowed before, or ask
        #[cfg_attr(feature = "serde", serde(default))]
        pub consents: Option<Vec<RoomAppPermission>>,
        /// Join this session only; it is an error if it is over
        #[cfg_attr(feature = "serde", serde(default))]
        pub join: Option<String>,
        /// Where it will be opened
        #[cfg_attr(feature = "serde", serde(default))]
        pub platform: Option<RoomAppPlatform>,
        /// The person's language, such as `ar` or `zh-Hans`: the page hears it
        #[cfg_attr(feature = "serde", serde(default))]
        pub lang: Option<String>,
        /// From a shared link: the developer's own word, 1 to 64 of
        /// `A-Za-z0-9._~-`. The page hears it as `custom_id`; nothing keeps it
        #[cfg_attr(feature = "serde", serde(default))]
        pub custom_id: Option<String>,
        /// Whose link it was: the `referrer` of the person who shared it, as
        /// it is. The page hears their number in this activity as
        /// `referrer_id`; one that is too old or from elsewhere is left out
        #[cfg_attr(feature = "serde", serde(default))]
        pub referrer_id: Option<String>,
    }

    /// How an activity did, day by day. Never who: only how often
    pub struct RoomAppDays {
        pub days: Vec<RoomAppDay>,
    }

    pub struct RoomAppDay {
        /// Such as `2026-12-25` (UTC); a day without a start is left out
        pub day: String,
        /// Sessions that began
        pub started: i64,
        /// How often somebody went in, who began one included
        pub joined: i64,
        /// Most people in one session at once
        pub most_people: i64,
    }

    /// Friends of a person as one activity knows them
    pub struct RoomAppFriends {
        pub friends: Vec<RoomAppFriend>,
    }

    pub struct RoomAppFriend {
        /// Their number in this activity
        pub id: String,
        pub name: String,
        /// In the same session now
        pub here: bool,
    }

    /// The answer to a person who wants to open an activity
    #[cfg_attr(feature = "serde", serde(tag = "result", rename_all = "snake_case"))]
    #[allow(clippy::large_enum_variant)]
    pub enum RoomAppStarted {
        /// Show the card first, then send `consents`. Nothing was started
        ConsentNeeded {
            app: RoomAppCard,
            /// What the person allowed before
            allowed: Vec<RoomAppPermission>,
        },
        /// The person is in it now
        Opened {
            session: RoomActivity,
            /// Address to open, once and only for half a minute
            open: String,
            /// For the page, to show to its own server. Good for two minutes
            launch_token: String,
            /// The person's number in this activity
            person: String,
            /// Goes into a link this person shares, as `referrer_id` for who
            /// opens it: 7 days, closed for everybody but us
            #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
            referrer: Option<String>,
            /// Whose link the person came by: their number in this activity,
            /// as the page hears it in its address
            #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
            referrer_id: Option<String>,
            allowed: Vec<RoomAppPermission>,
        },
    }

    pub struct DataRoomAppLaunchToken {
        /// The session the page runs in
        pub session: String,
    }

    /// A new token for a page that used up the one it had
    pub struct RoomAppLaunchToken {
        pub launch_token: String,
    }

    /// The page wants to know who the person is (OAuth2)
    pub struct DataRoomAppAuthorize {
        /// The session the page runs in
        pub session: String,
        /// `identify` and `servers.read`, nothing else
        pub scopes: Vec<String>,
        /// PKCE (S256). Only an application with a client secret may leave it
        /// out
        #[cfg_attr(feature = "serde", serde(default))]
        pub code_challenge: Option<String>,
        /// The person was shown the scopes and said yes
        #[cfg_attr(feature = "serde", serde(default))]
        pub approve: bool,
    }

    /// The answer to a page that wants to know who the person is
    #[cfg_attr(feature = "serde", serde(tag = "result", rename_all = "snake_case"))]
    pub enum RoomAppAuthorized {
        /// Ask the person, then send `approve`. The page gets nothing
        ConsentNeeded { scopes: Vec<String> },
        /// For the page: its server exchanges it within a minute, once
        Code { code: String },
    }

    pub struct DataRoomAppAuthenticate {
        /// The session the page runs in
        pub session: String,
        /// What the page got from its own server
        pub access_token: String,
    }

    /// Whom an access token stands for, if it is this person's in this session
    pub struct RoomAppAuthenticated {
        /// With `identify` only
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub user: Option<OAuthUser>,
        pub scopes: Vec<String>,
        /// Milliseconds since 1970; it ends with the session in any case
        pub expires_at: i64,
    }

    /// A session as the developer's bot sees it
    pub struct RoomAppSession {
        #[cfg_attr(feature = "serde", serde(rename = "_id"))]
        pub id: String,
        pub app_id: String,
        /// In a private chat a number made for this activity and this chat
        pub channel_id: String,
        /// Missing in private chats
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub server_id: Option<String>,
        /// Milliseconds since 1970
        pub started_at: i64,
        /// Who is in it, in the order they came
        pub people: Vec<RoomAppPerson>,
        /// Goes up with every change; an older one is never applied
        pub revision: u64,
        /// Its owner and testers try it: not the one everybody opens
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "crate::if_false", default))]
        pub test: bool,
    }

    /// Activities of bots on a server
    #[derive(Default)]
    pub struct ServerRoomApps {
        #[cfg_attr(feature = "serde", serde(default))]
        pub enabled: bool,
        /// Those that may not be opened here
        #[cfg_attr(feature = "serde", serde(default))]
        pub blocked: Vec<String>,
    }

    pub struct DataServerRoomApps {
        #[cfg_attr(feature = "serde", serde(default))]
        pub enabled: Option<bool>,
        /// The whole list; replaces the one before
        #[cfg_attr(feature = "serde", serde(default))]
        pub blocked: Option<Vec<String>>,
    }

    /// What a person allowed one activity
    pub struct RoomAppAllowed {
        pub app_id: String,
        /// For its version that is not reviewed yet; the published one has an
        /// entry of its own. Taking it back takes back both
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "crate::if_false", default))]
        pub test: bool,
        pub name: String,
        pub developer: String,
        pub allowed: Vec<RoomAppPermission>,
        /// What the activity asked for when they answered; something new is
        /// asked again
        pub asked: Vec<RoomAppPermission>,
        /// Who they are, if they told it (OAuth2 scopes)
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Vec::is_empty", default))]
        pub signed_in: Vec<String>,
        /// Milliseconds since 1970
        pub at: i64,
    }
}
