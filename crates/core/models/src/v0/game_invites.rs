use iso8601_timestamp::Timestamp;

auto_derived!(
    /// Who may ask to join the game you are playing (proposal 0031)
    #[derive(Copy, Default)]
    pub enum JoinRequestPrivacy {
        /// Nobody: no "Ask to join" button anywhere
        #[default]
        Nobody,
        /// Friends only
        Friends,
        /// Friends and people sharing a server or group
        Mutual,
    }

    /// Who may ask to join, as an activity shows it. A hint for showing the
    /// button: the server checks again on every request.
    #[derive(Copy)]
    pub enum JoinAudience {
        /// Friends only
        Friends,
        /// Friends and people sharing a server or group
        Mutual,
    }

    /// The group someone plays in
    #[derive(Copy)]
    pub struct ActivityParty {
        /// People in it now, 1 to `max`
        pub size: u32,
        /// Room for, at most 100
        pub max: u32,
    }

    /// The game an invite or a join request is about
    pub struct GameRef {
        /// Name of the game, 1 to 128 characters
        pub name: String,
        /// Id the game gave the desktop app (letters, digits, `.`, `_`, `-`;
        /// at most 64): where the desktop app hands the join secret
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub application_id: Option<String>,
        /// Id in Zrzur's own list of games (`game.counter-strike-2`): the
        /// desktop app starts the game from its own list, never from this
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub game_id: Option<String>,
        /// Picture of the game: an address on Zrzur's file or proxy server
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub large_image: Option<String>,
    }

    /// An invite to play, as a message carries it. The join secret is never
    /// here: Join asks the server for it.
    pub struct MessageGameInvite {
        /// Id of the invite
        #[serde(rename = "_id")]
        pub id: String,
        /// The game
        pub game: GameRef,
        /// The group, when the game said
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub party: Option<ActivityParty>,
        /// Voice channel to meet in
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub voice_channel: Option<String>,
        /// The game gave a join secret: Join can put people into the game
        #[serde(skip_serializing_if = "crate::if_false", default)]
        pub joinable: bool,
        /// After this, Join is refused
        pub expires_at: Timestamp,
    }

    /// An invite to play, to send with a message
    pub struct DataGameInvite {
        /// The game
        pub game: GameRef,
        /// The group, when the game said
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub party: Option<ActivityParty>,
        /// The game's join secret (at most 256 characters). Kept with the
        /// invite until it expires and given only to members who press Join.
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub secret: Option<String>,
        /// A voice channel of the same server (or this direct message or
        /// group) to meet in
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub voice_channel: Option<String>,
        /// Minutes it stays valid, 5 to 60 (15 when left out)
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub lifetime_minutes: Option<u32>,
    }

    /// What Join gives: where to go
    pub struct GameJoin {
        /// The game
        pub game: GameRef,
        /// The game's join secret, when there is one
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub secret: Option<String>,
        /// Voice channel to meet in
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub voice_channel: Option<String>,
    }

    /// Someone asks to join the game you are playing (only sent to you)
    pub struct GameJoinRequest {
        /// Id of the request
        #[serde(rename = "_id")]
        pub id: String,
        /// Who asks
        pub user: String,
        /// Whose game
        pub host: String,
        /// The game
        pub game: GameRef,
        /// After this it can no longer be answered
        pub expires_at: Timestamp,
    }

    /// Accept a join request
    #[derive(Default)]
    pub struct DataAcceptJoinRequest {
        /// The game's join secret (at most 256 characters), from the desktop
        /// app; passed on to the person who asked and not kept
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub secret: Option<String>,
        /// A voice channel to meet in
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub voice_channel: Option<String>,
    }
);
