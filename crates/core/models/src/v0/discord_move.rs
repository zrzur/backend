//! "Move your server from Discord" (proposal 0047): the owner links their
//! Discord account, adds a read-only Zrzur bot, and the server is read over
//! Discord's REST API and built here, step by step.

use std::collections::HashMap;

use iso8601_timestamp::Timestamp;

#[cfg(feature = "validator")]
use validator::Validate;

use super::{DataServerStructure, ImportReport};

auto_derived!(
    /// Where a move stands
    #[derive(Default, Copy)]
    #[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
    pub enum DiscordMoveState {
        /// Created; waiting for the bot to be added
        #[default]
        AwaitingBot,
        /// The bot is in; waiting for a worker
        Queued,
        /// Reading the Discord server
        Reading,
        /// The preview is ready; the owner chooses
        PreviewReady,
        /// The server is being built
        Building,
        /// Built; the owner may post the announcement in Discord
        Announcing,
        /// Finished; the bot left
        Done,
        /// Stopped with an error
        Failed,
        /// Stopped by the owner
        Cancelled,
    }

    /// How the person stands in the Discord server
    #[derive(Copy)]
    #[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
    pub enum DiscordGuildRole {
        Owner,
        Admin,
    }

    /// Progress inside the current phase
    #[derive(Default)]
    pub struct DiscordMoveProgress {
        pub done: u32,
        pub total: u32,
    }

    /// Why a move stopped
    pub struct DiscordMoveError {
        /// `discord_unavailable`, `discord_forbidden`, `bot_removed`,
        /// `rate_limited`, `server_limit`, `server_creation_limit`,
        /// `build_failed`, `expired`, `internal`
        pub code: String,
        /// Resume can carry on from where it stopped
        pub resumable: bool,
        /// `server_creation_limit`: when a new server may be made again
        /// (milliseconds since the epoch), so resume works from then
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub resets_at: Option<i64>,
    }

    /// One thing in a preview group the owner can leave out
    pub struct DiscordMoveItem {
        /// Channel and role items: the layout key (`c…`, `r…`); others: the
        /// Discord id
        pub id: String,
        pub name: String,
        /// Channels: `text`, `announcement`, `voice`, `stage`, `forum`;
        /// emoji: `animated` or `still`; stickers: `png`, `apng`, `gif`
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub kind: Option<String>,
        /// Roles: holds control of the server at the source (never carried)
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "crate::if_false", default)
        )]
        pub held_back: bool,
        /// Events: when it starts
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub starts_at: Option<String>,
    }

    /// A group of the preview
    #[derive(Default)]
    pub struct DiscordMoveGroup {
        /// How many the source has
        pub count: u32,
        /// How many fit this server's limits (emoji, stickers)
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub fits: Option<u32>,
        #[cfg_attr(feature = "serde", serde(default))]
        pub items: Vec<DiscordMoveItem>,
    }

    /// Icon, banner, description
    #[derive(Default)]
    pub struct DiscordMoveLook {
        pub icon: bool,
        pub banner: bool,
        pub description: bool,
    }

    /// Rules channel, welcome screen and onboarding questions
    #[derive(Default)]
    pub struct DiscordMoveWelcome {
        /// Layout key of the rules channel
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub rules_channel: Option<String>,
        pub welcome_screen: bool,
        pub onboarding_questions: u32,
    }

    /// AutoMod rules
    #[derive(Default)]
    pub struct DiscordMoveSafety {
        pub automod_rules: u32,
        /// They could be read (needs Manage Server)
        pub read: bool,
    }

    /// Everything a preview shows, by group
    #[derive(Default)]
    pub struct DiscordMoveGroups {
        pub channels: DiscordMoveGroup,
        pub roles: DiscordMoveGroup,
        pub emoji: DiscordMoveGroup,
        pub stickers: DiscordMoveGroup,
        pub look: DiscordMoveLook,
        pub welcome: DiscordMoveWelcome,
        pub safety: DiscordMoveSafety,
        pub events: DiscordMoveGroup,
    }

    /// What the move would build
    pub struct DiscordMovePreview {
        pub name: String,
        pub structure: DataServerStructure,
        pub report: ImportReport,
        pub groups: DiscordMoveGroups,
        /// `emoji_over_limit`, `stickers_over_limit`, `lottie_stickers_skipped`,
        /// `automod_needs_manage_server`, `welcome_screen_not_readable`,
        /// `stage_channels_as_voice`, `member_overwrites_dropped`,
        /// `held_back_roles`
        pub warnings: Vec<String>,
    }

    /// One thing the build left out
    pub struct DiscordMoveSkipped {
        /// `emoji`, `sticker`, `icon`, `banner`, `event`, `automod`
        pub kind: String,
        pub id: String,
        pub name: String,
        /// `too_large`, `refused`, `not_an_image`, `over_limit`, `unavailable`
        pub reason: String,
    }

    /// What the build made
    #[derive(Default)]
    pub struct DiscordMoveResult {
        pub server: String,
        pub emoji: u32,
        pub stickers: u32,
        pub events: u32,
        pub automod_rules: u32,
        #[cfg_attr(feature = "serde", serde(default))]
        pub skipped: Vec<DiscordMoveSkipped>,
    }

    /// A move from Discord as its owner sees it
    pub struct DiscordMove {
        #[cfg_attr(feature = "serde", serde(rename = "_id"))]
        pub id: String,
        pub guild_id: String,
        pub guild_name: String,
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub guild_icon_url: Option<String>,
        pub role: DiscordGuildRole,
        pub manage_server: bool,
        pub state: DiscordMoveState,
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub phase: Option<String>,
        #[cfg_attr(feature = "serde", serde(default))]
        pub progress: DiscordMoveProgress,
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub error: Option<DiscordMoveError>,
        /// The Zrzur server, once the structure is built
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub server: Option<String>,
        pub created_at: Timestamp,
        pub updated_at: Timestamp,
        /// The bot is (as far as Zrzur knows) still in the Discord server
        pub bot_in_guild: bool,
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub preview: Option<DiscordMovePreview>,
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub result: Option<DiscordMoveResult>,
    }

    /// The linked Discord account
    pub struct DiscordUserSummary {
        pub id: String,
        pub name: String,
    }

    /// A Discord server the person may move
    pub struct DiscordGuildChoice {
        pub id: String,
        pub name: String,
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub icon_url: Option<String>,
        pub role: DiscordGuildRole,
    }

    /// The owner linked Discord: the servers they may move
    pub struct DiscordMoveLink {
        pub discord_user: DiscordUserSummary,
        pub guilds: Vec<DiscordGuildChoice>,
        /// Servers left out: neither owner nor administrator there
        pub hidden: u32,
    }

    /// Start a move
    #[cfg_attr(feature = "validator", derive(Validate))]
    pub struct DataDiscordMoveCreate {
        #[cfg_attr(feature = "validator", validate(length(min = 1, max = 24)))]
        pub guild_id: String,
        #[cfg_attr(feature = "validator", validate(length(min = 1, max = 128)))]
        pub origin: String,
        /// Also copy AutoMod rules and the welcome screen (the bot asks for
        /// Manage Server)
        #[cfg_attr(feature = "serde", serde(default))]
        pub manage_server: bool,
    }

    /// A move was started: add the bot next
    pub struct DiscordMoveCreated {
        #[cfg_attr(feature = "serde", serde(rename = "move"))]
        pub discord_move: DiscordMove,
        pub bot_url: String,
    }

    /// The bot was added: what Discord sent back
    #[cfg_attr(feature = "validator", derive(Validate))]
    pub struct DataDiscordMoveBot {
        #[cfg_attr(feature = "validator", validate(length(min = 1, max = 512)))]
        pub code: String,
        #[cfg_attr(feature = "validator", validate(length(min = 16, max = 64)))]
        pub state: String,
        #[cfg_attr(feature = "validator", validate(length(min = 1, max = 24)))]
        pub guild_id: String,
    }

    /// Groups the owner keeps (all on by default)
    pub struct DiscordMoveChoice {
        #[cfg_attr(feature = "serde", serde(default = "crate::if_true_default"))]
        pub look: bool,
        #[cfg_attr(feature = "serde", serde(default = "crate::if_true_default"))]
        pub emoji: bool,
        #[cfg_attr(feature = "serde", serde(default = "crate::if_true_default"))]
        pub stickers: bool,
        #[cfg_attr(feature = "serde", serde(default = "crate::if_true_default"))]
        pub welcome: bool,
        #[cfg_attr(feature = "serde", serde(default = "crate::if_true_default"))]
        pub safety: bool,
        #[cfg_attr(feature = "serde", serde(default = "crate::if_true_default"))]
        pub events: bool,
    }

    /// Single items left out, by group
    #[derive(Default)]
    pub struct DiscordMoveSkip {
        #[cfg_attr(feature = "serde", serde(default))]
        pub emoji: Vec<String>,
        #[cfg_attr(feature = "serde", serde(default))]
        pub stickers: Vec<String>,
        #[cfg_attr(feature = "serde", serde(default))]
        pub events: Vec<String>,
    }

    /// Build the server
    #[cfg_attr(feature = "validator", derive(Validate))]
    pub struct DataDiscordMoveBuild {
        #[cfg_attr(feature = "validator", validate(length(min = 1, max = 32)))]
        pub name: String,
        #[cfg_attr(feature = "validator", validate)]
        pub structure: DataServerStructure,
        #[cfg_attr(feature = "serde", serde(default))]
        pub groups: Option<DiscordMoveChoice>,
        #[cfg_attr(feature = "serde", serde(default))]
        pub skip: DiscordMoveSkip,
        #[cfg_attr(feature = "serde", serde(default = "crate::if_true_default"))]
        pub carry_over: bool,
        /// Role keys never carried over
        #[cfg_attr(feature = "serde", serde(default))]
        pub no_carry: Vec<String>,
        /// An empty server of the owner to build into
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub into: Option<String>,
    }

    /// A Discord channel the bot can post the announcement in
    pub struct DiscordAnnounceChannel {
        pub id: String,
        pub name: String,
        /// `text` or `announcement`
        pub kind: String,
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub category: Option<String>,
    }

    /// Post the announcement
    #[cfg_attr(feature = "validator", derive(Validate))]
    pub struct DataDiscordAnnounce {
        #[cfg_attr(feature = "validator", validate(length(min = 1, max = 24)))]
        pub channel_id: String,
        #[cfg_attr(feature = "validator", validate(length(min = 1, max = 2000)))]
        pub text: String,
    }

    /// Where a server came from
    pub struct ServerMovedFrom {
        /// `discord`
        pub service: String,
        /// The owner proved they own or run the source server
        pub verified_owner: bool,
        pub at: Timestamp,
    }

    /// One role of a moved server and whether it carries over
    pub struct DiscordCarryRole {
        pub role: String,
        pub name: String,
        pub carry: bool,
        pub held_back: bool,
    }

    /// Role carry-over of a moved server, for its owner
    pub struct DiscordRolesSettings {
        pub moved: bool,
        pub verified_owner: bool,
        pub guild_name: String,
        pub carry_over: bool,
        pub roles: Vec<DiscordCarryRole>,
    }

    /// Change role carry-over
    #[derive(Default)]
    pub struct DataDiscordRolesEdit {
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub carry_over: Option<bool>,
        #[cfg_attr(feature = "serde", serde(default))]
        pub roles: HashMap<String, bool>,
    }

    /// One role a member brings from Discord into a moved server
    pub struct DiscordCarriedRole {
        /// Zrzur role id
        pub id: String,
        pub name: String,
        /// The member has it now (false: given when they join)
        pub given: bool,
    }

    /// For the signed-in member: what Discord roles came with them into
    /// one server moved from Discord
    pub struct DiscordCarriedServer {
        /// Zrzur server id
        pub server: String,
        pub server_name: String,
        /// Name of the Discord server it was moved from
        pub guild_name: String,
        /// The owner has carry-over on (off: nothing is given any more)
        pub carry_over: bool,
        /// The member is in the server
        pub member: bool,
        pub roles: Vec<DiscordCarriedRole>,
    }
);
