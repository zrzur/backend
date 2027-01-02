use std::fmt::Display;
use std::panic::Location;

use strum_macros::IntoStaticStr;

#[cfg(feature = "serde")]
#[macro_use]
extern crate serde;

#[cfg(feature = "schemas")]
#[macro_use]
extern crate schemars;

#[cfg(feature = "utoipa")]
#[macro_use]
extern crate utoipa;

#[cfg(feature = "rocket")]
pub mod rocket;

#[cfg(feature = "axum")]
pub mod axum;

#[cfg(feature = "okapi")]
pub mod okapi;

/// Result type with custom Error
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Error information
#[cfg_attr(feature = "serde", derive(Deserialize))]
#[cfg_attr(feature = "schemas", derive(JsonSchema))]
#[cfg_attr(feature = "utoipa", derive(ToSchema))]
#[derive(Debug, Clone)]
pub struct Error {
    /// Type of error and additional information
    #[cfg_attr(feature = "serde", serde(flatten))]
    pub error_type: ErrorType,

    /// Where this error occurred
    pub location: Option<String>,
}

impl Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?} occurred in {:?}", self.error_type, self.location)
    }
}

impl std::error::Error for Error {}

/// A build for production. Technical detail stays in the log there: source
/// paths and database names never go into an answer.
const PRODUCTION: bool = !cfg!(debug_assertions);

impl Error {
    /// The source path an answer may carry
    #[cfg(feature = "serde")]
    fn public_location(&self, production: bool) -> Option<&str> {
        match self.error_type {
            _ if production => None,
            ErrorType::InvalidCredentials
                | ErrorType::InvalidSession
                | ErrorType::InvalidToken
                | ErrorType::UnverifiedAccount
                | ErrorType::LockedOut
                | ErrorType::DisallowedMFAMethod => None,
            _ => self.location.as_deref(),
        }
    }

    /// The type an answer may carry: `type` stays, a database error loses
    /// the names of the operation and the collection
    #[cfg(feature = "serde")]
    fn public_type(&self, production: bool) -> ErrorType {
        match self.error_type {
            ErrorType::DatabaseError { .. } if production => ErrorType::DatabaseError {
                operation: String::new(),
                collection: String::new(),
            },
            _ => self.error_type.clone(),
        }
    }

    /// Whether the fault is ours: these are what an operator has to see
    pub fn is_server_fault(&self) -> bool {
        matches!(
            self.error_type,
            ErrorType::LabelMe
                | ErrorType::InternalError
                | ErrorType::DatabaseError { .. }
                | ErrorType::OperationFailed
                | ErrorType::ProxyError
        )
    }

    /// Put what an answer leaves out into the log
    pub fn log(&self) {
        if self.is_server_fault() {
            log::error!("{self}");
        } else {
            log::debug!("{self}");
        }
    }
}

#[cfg(feature = "serde")]
impl serde::Serialize for Error {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct Body<'a> {
            #[serde(flatten)]
            error_type: ErrorType,
            #[serde(skip_serializing_if = "Option::is_none")]
            location: Option<&'a str>,
        }

        Body {
            error_type: self.public_type(PRODUCTION),
            location: self.public_location(PRODUCTION),
        }
        .serialize(serializer)
    }
}

/// One field that failed validation, for a message in the reader's language
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "schemas", derive(JsonSchema))]
#[cfg_attr(feature = "utoipa", derive(ToSchema))]
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ValidationProblem {
    /// The field as it was sent, `embeds[0].title` when nested
    pub field: String,
    /// `length`, `range`, `count`, `https`, `required`, `format`, `taken`,
    /// `per_day`, `image`, `adult` or `invalid`
    pub rule: String,
    /// Smallest value allowed: characters for `length`, items for `count`
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
    pub min: Option<i64>,
    /// Largest value allowed
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
    pub max: Option<i64>,
    /// What to do about it, one or two plain English lines for developers
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
    pub help: Option<String>,
}

impl ValidationProblem {
    pub fn new(field: impl Into<String>, rule: impl Into<String>) -> Self {
        Self {
            field: field.into(),
            rule: rule.into(),
            min: None,
            max: None,
            help: None,
        }
    }

    /// Between `min` and `max` characters
    pub fn length(field: impl Into<String>, min: usize, max: usize) -> Self {
        Self {
            min: Some(min as i64),
            max: Some(max as i64),
            ..Self::new(field, "length")
        }
    }

    /// At most `max` items
    pub fn count(field: impl Into<String>, max: usize) -> Self {
        Self {
            max: Some(max as i64),
            ..Self::new(field, "count")
        }
    }

    fn bounds(&self, unit: &str) -> String {
        match (self.min, self.max) {
            (Some(min), Some(max)) if min == max => format!("must be {min}{unit}"),
            (Some(min), Some(max)) => format!("must be between {min} and {max}{unit}"),
            (Some(min), None) => format!("must be at least {min}{unit}"),
            (None, Some(max)) => format!("must be at most {max}{unit}"),
            (None, None) => "is not valid".to_string(),
        }
    }

    /// One plain English line, for the `error` field of the answer
    pub fn sentence(&self) -> String {
        let rule = match self.rule.as_str() {
            "length" => self.bounds(" characters"),
            "range" => self.bounds(""),
            "count" => self.bounds(" items"),
            "https" => "must be a https:// link".to_string(),
            "required" => "is required".to_string(),
            "format" => "has the wrong format".to_string(),
            "taken" => "is already used".to_string(),
            "per_day" => self.bounds(" a day"),
            "image" => "is not an image that can be used".to_string(),
            "adult" => "must have declared an age of 18 or over".to_string(),
            "age16" => "must have declared an age of 16 or over".to_string(),
            _ => "is not valid".to_string(),
        };
        format!("{} {rule}", self.field)
    }
}

/// A `FailedValidation` naming the fields: `error` is one plain line, and the
/// app shows each problem in the reader's language
#[track_caller]
pub fn failed_validation(fields: Vec<ValidationProblem>) -> Error {
    let loc = Location::caller();
    let error = fields
        .iter()
        .map(ValidationProblem::sentence)
        .collect::<Vec<_>>()
        .join("; ");
    Error {
        error_type: ErrorType::FailedValidation { error, fields },
        location: format!("{}:{}:{}", loc.file(), loc.line(), loc.column()).into(),
    }
}

/// Possible error types
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "serde", serde(tag = "type"))]
#[cfg_attr(feature = "schemas", derive(JsonSchema))]
#[cfg_attr(feature = "utoipa", derive(ToSchema))]
#[derive(Debug, Clone, IntoStaticStr)]
pub enum ErrorType {
    /// This error was not labeled :(
    LabelMe,

    // ? Support Errors
    ContactSupport {
        locale: String,
        msg: String,
    },

    // ? Onboarding related errors
    AlreadyOnboarded,
    /// The account has no declared year and month of birth yet: everything
    /// but declaring it (PATCH /auth/account/age) waits for it
    AgeNotDeclared,

    // ? User related errors
    UsernameTaken,
    InvalidUsername,
    DiscriminatorChangeRatelimited,
    UnknownUser,
    AlreadyFriends,
    AlreadySentRequest,
    Blocked,
    BlockedByOther,
    NotFriends,
    /// Their privacy settings don't let you start a direct message
    DirectMessagesRestricted,
    /// Their privacy settings don't let you add them to a group chat
    GroupInvitesRestricted,
    /// Their privacy settings don't let you send them a friend request
    FriendRequestsRestricted,
    TooManyPendingFriendRequests {
        max: usize,
    },

    // ? Channel related errors
    UnknownChannel,
    UnknownAttachment,
    UnknownMessage,
    CannotDeleteMessage,
    CannotEditMessage,
    CannotJoinCall,
    TooManyAttachments {
        max: usize,
    },
    TooManyEmbeds {
        max: usize,
    },
    TooManyReplies {
        max: usize,
    },
    /// A server has this many scheduled and active events already
    TooManyServerEvents {
        max: usize,
    },
    /// This person has this many reminders waiting already
    TooManyReminders {
        max: usize,
    },
    /// This person has this many scheduled messages waiting already, or
    /// scheduled this many today
    TooManyScheduledMessages {
        max: usize,
    },
    /// This person has this many messages saved already
    TooManySavedMessages {
        max: usize,
    },
    /// This person keeps this many notes about other people already
    TooManyUserNotes {
        max: usize,
    },
    /// A server has this many draft events already
    TooManyServerEventDrafts {
        max: usize,
    },
    /// Every seat of the event is taken and nobody can wait for one
    ServerEventFull,
    /// Reading who takes part in an event limited to roles or invited
    /// people, by someone who manages events but is not named on that
    /// event, needs a written reason (header `X-Audit-Log-Reason`); the
    /// access is then noted in the audit log
    ServerEventReasonRequired,
    /// Seating this person would put more people in the event than it has
    /// seats. An organiser who means it repeats the request with
    /// `over_capacity=true`
    ServerEventOverCapacity {
        capacity: u32,
    },
    /// A field of an event was refused. `field` is the field's name and
    /// `reason` one of: `too_many`, `out_of_range`, `not_a_member`,
    /// `unknown_role`, `empty`, `not_a_time`, `unknown`
    ServerEventInvalid {
        field: String,
        reason: String,
    },
    /// Tournaments are off in this server (or on this instance)
    TournamentsDisabled,
    /// A field of a tournament request was refused. `reason` is one of
    /// `empty`, `out_of_range`, `not_a_member`, `unknown_role`,
    /// `unknown_channel`, `too_many`, `order`, `not_a_side`, `score`,
    /// `not_https`, `unknown`
    TournamentInvalid {
        field: String,
        reason: String,
    },
    /// The request does not fit where the tournament, entry or match
    /// stands. `reason`, for example: `status`, `already_registered`,
    /// `not_registered`, `team_full`, `team_incomplete`, `not_invited`,
    /// `not_enough_participants`, `matches_open`, `not_captain`,
    /// `team_registered` (that Zrzur team already has an entry)
    TournamentConflict {
        reason: String,
    },
    /// You may not register: `members_only`, `account_age`, `banned`,
    /// `bot`, `closed`. `user`: the rostered player who may not play, when
    /// a Zrzur team registers
    TournamentIneligible {
        reason: String,
        #[cfg_attr(feature = "serde", serde(default, skip_serializing_if = "Option::is_none"))]
        user: Option<String>,
    },
    /// The commentary room of a tournament has as many listeners as it may
    /// hold (commentators, organisers and referees always get in)
    CommentaryRoomFull {
        max: usize,
        /// The instance's cap for all commentary rooms together
        /// (`features.tournaments.max_listeners_total`), not the room's own
        #[cfg_attr(feature = "serde", serde(default))]
        instance: bool,
    },
    /// No game with this id in the catalogue
    GameNotFound,
    /// The game catalogue is off on this server, or its sources did not
    /// answer
    GameCatalogueUnavailable,
    /// A server has at most this many tournaments that are not over
    TooManyTournaments {
        max: usize,
    },
    /// The server needs this Wings level for `feature` (a key of the
    /// server's perks, `GET /servers/<id>/perks`)
    LevelRequired {
        level: usize,
        feature: String,
    },
    /// A field of a server tag (proposal 0025) was refused. `field`: `tag`,
    /// `badge`, `colour` or `server_tag`; `reason`, for example: `length`,
    /// `characters`, `filtered`, `reserved`, `unknown`, `locked`,
    /// `not_member`, `no_tag`
    ServerTagInvalid {
        field: String,
        reason: String,
    },
    /// The server needs this perk turned on and paid for with Wings first
    /// (`server_tag`)
    PerkRequired {
        perk: String,
    },
    /// The server's tag was changed too recently; try again after this
    /// many seconds
    ServerTagCooldown {
        retry_after_secs: u64,
    },
    /// The Wings on the server not used by its active perks (`free`) do not
    /// pay for this perk (`needed`)
    NotEnoughWings {
        needed: usize,
        free: usize,
    },
    /// The person needs Zrzur Plus for `feature`. (Teams answered this
    /// before their paid side moved to Wings; they use `LevelRequired` now.
    /// Kept: error codes are never removed.)
    PlusRequired {
        feature: String,
    },
    /// Teams are switched off on this instance
    TeamsDisabled,
    /// Leagues are switched off on this instance (proposal 0030)
    LeaguesDisabled,
    /// A field of a team request was refused. `reason` is one of `length`,
    /// `characters`, `filtered`, `reserved`, `too_many`, `unknown`
    TeamInvalid {
        field: String,
        reason: String,
    },
    /// Another team already has this name (names are unique, whatever the
    /// capitals)
    TeamNameTaken,
    /// The request does not fit where the team or the person stands.
    /// `reason`, for example: `already_member`, `not_member`, `pending`,
    /// `refused_recently`, `expired`, `not_pending`, `captain_must_hand_over`,
    /// `team_chat`, `not_recruiting`, `confirm_name`
    TeamConflict {
        reason: String,
    },
    /// Only this team role (or a higher one) may do this: `Captain` or
    /// `CoCaptain`
    TeamRoleRequired {
        role: String,
    },
    /// A person is in at most this many teams
    TooManyTeams {
        max: usize,
    },
    /// The team has as many members (or co-captains) as any level allows
    TeamFull {
        max: usize,
    },
    /// The team logo is larger than the team's level allows (`max` bytes).
    /// `level`: the lowest team level whose limit takes this file, and
    /// `level_max` that limit (both none when no level would)
    TeamLogoTooLarge {
        max: usize,
        level: Option<usize>,
        level_max: Option<usize>,
    },
    TooManyChannels {
        max: usize,
    },
    /// This channel has as many webhooks as it may have
    TooManyChannelWebhooks {
        max: usize,
    },
    /// This server has as many webhooks as it may have
    TooManyServerWebhooks {
        max: usize,
    },
    /// Too many requests. `retry_after` is in milliseconds, like every 429
    RateLimited {
        retry_after: u64,
        global: bool,
    },
    /// A webhook posting to a forum must name a thread: `thread_id` for an
    /// existing one or `thread_name` for a new one
    ForumThreadRequired,
    /// This server switched threads off: existing ones can be read, nothing new
    ThreadsDisabled,
    /// This server switched forums off: existing ones can be read, nothing new
    ForumsDisabled,
    /// Plugins are switched off on this server (`features.plugins_enabled`)
    PluginsDisabled,
    /// A server layout can't be read from what was given. `reason` is one
    /// of `invite_link`, `not_a_link`, `not_a_template`, `empty`,
    /// `too_large`, `nothing_given`
    ImportInvalid {
        reason: String,
    },
    /// The template link names nothing: deleted, or never existed
    ImportTemplateNotFound,
    /// The template can't be fetched right now (the source did not answer
    /// or refused, or reading by link is switched off): paste its text
    ImportSourceUnavailable,
    /// A layout can only be built into a server nothing was built in yet
    ImportTargetNotEmpty,
    /// Discord did not answer, refused, or asked to wait longer than allowed
    DiscordUnavailable,
    /// Not the owner or an administrator of that Discord server, or the
    /// Discord link is too old: link again
    DiscordGuildNotAllowed,
    /// The bot was added to another Discord server than the one chosen
    DiscordWrongGuild,
    /// A move from Discord is already open
    DiscordMoveActive {
        id: String,
    },
    /// The move is not in a state where this can be done
    DiscordMoveState {
        state: String,
    },
    /// The bot may not post in that Discord channel
    DiscordCannotPost,
    EmptyMessage,
    PayloadTooLarge,
    CannotRemoveYourself,
    GroupTooLarge {
        max: usize,
    },
    AlreadyInGroup,
    NotInGroup,
    AlreadyPinned,
    NotPinned,
    InSlowmode {
        retry_after: u64,
    },

    // ? Server related errors
    CantCreateServers,
    UnknownServer,
    InvalidRole,
    Banned,
    TooManyServers {
        max: usize,
    },
    TooManyEmoji {
        max: usize,
    },
    /// This server has as many soundboard sounds as it may have
    TooManySounds {
        max: usize,
    },
    /// This server has as many stickers as it may have
    TooManyStickers {
        max: usize,
    },
    /// This library sound is on the server's soundboard already
    SoundAlreadyAdded,
    /// The sound library is not ready on this server yet; try again in a minute
    SoundLibraryUnavailable,
    /// This stage has as many speakers as it may have
    TooManySpeakers {
        max: usize,
    },
    TooManyCommunityItems {
        max: usize,
    },
    /// A creator made as many designs today as one day allows; try tomorrow
    CommunityDailyLimit {
        max: usize,
    },
    /// Needs a platform permission (creator, reviewer, admin)
    MissingPlatformPermission {
        permission: String,
    },
    /// An admin action needs two-factor authentication (an authenticator
    /// app) switched on for the account first
    MfaRequired,
    /// Someone else changed the community design first
    CommunityItemConflict,
    /// The platform word list stopped this text (`category` is the reason)
    ProfileTextFiltered {
        category: String,
    },
    /// Daily report limit reached (urgent reports are never limited)
    TooManyReports {
        max: usize,
    },
    /// Someone else changed the Trust & Safety case first
    SafetyCaseConflict,
    /// End-to-end encryption (proposal 0023): another commit or another
    /// tab got there first; fetch what changed and try again
    E2eeConflict,
    /// End-to-end encryption (proposal 0023): this chat is encrypted, so a
    /// readable message cannot be sent in it
    E2eeRequired,
    // ? Developer platform errors
    UnknownApplication,
    ApplicationNotInstalled,
    ApplicationOffline,
    /// An address Zrzur sends signed requests to failed its checks: `reason`
    /// says which. Any feature that delivers to third parties uses it.
    SignedDeliveryRejected {
        reason: String,
    },
    UnknownCommand,
    CommandAlreadyExists,
    TooManyCommands {
        max: usize,
    },
    UnknownInteraction,
    InteractionExpired,
    InteractionAlreadyAcknowledged,
    TooManyFollowups {
        max: usize,
    },
    TooManySupercharges {
        max: usize,
    },
    /// This gift link was redeemed already, or refunded (P7-14)
    GiftCodeUsed,
    /// Made too many bots this week (or, with `days` 1, today)
    TooManyBotCreations {
        max: usize,
        /// When the account can make a bot again, in milliseconds since 1970
        #[cfg_attr(feature = "serde", serde(default, skip_serializing_if = "Option::is_none"))]
        resets_at: Option<i64>,
        /// The window `max` counts over, in days (absent: 7)
        #[cfg_attr(feature = "serde", serde(default, skip_serializing_if = "Option::is_none"))]
        days: Option<u32>,
    },
    /// Made `max` servers in the last `days` days
    TooManyServerCreations {
        max: usize,
        days: u32,
        /// When the account can make a server again, in milliseconds since 1970
        #[cfg_attr(feature = "serde", serde(default, skip_serializing_if = "Option::is_none"))]
        resets_at: Option<i64>,
    },
    /// Owns as many servers as one person may
    TooManyOwnedServers {
        max: usize,
    },
    /// Has as many friends as one person may
    TooManyFriends {
        max: usize,
    },
    /// The other person has as many friends as one person may
    FriendHasTooManyFriends {
        max: usize,
    },
    /// The server holds as many invite links as it may
    TooManyInvites {
        max: usize,
    },
    /// The server has as many categories as it may
    TooManyCategories {
        max: usize,
    },
    /// A category holds as many channels as it may
    TooManyCategoryChannels {
        max: usize,
    },
    /// The top row of Discover is full
    PromotionSlotsFull,
    /// The server has to be approved for Discover first
    NotOnDiscover,
    TooManyRoles {
        max: usize,
    },
    AlreadyInServer,
    CannotTimeoutYourself,
    /// The server is below the Wings level that unlocks a custom invite link
    VanityUnavailable,
    /// Another server already uses this custom invite link
    VanityTaken,
    /// This name cannot be used as a custom invite link
    VanityReserved,
    /// The server dropped below the required level; its custom link is paused
    VanityPaused,
    /// The server may not hold a custom invite link: it is not official or a
    /// partner, and lacks the members (`members` of `min_members`), the
    /// activity (`messages` from `authors` members in the last `days` days),
    /// or both. `missing` is `Members`, `Activity` or `Both`.
    VanityNotEligible {
        missing: String,
        members: usize,
        min_members: usize,
        messages: usize,
        min_messages: usize,
        authors: usize,
        min_authors: usize,
        days: u32,
    },

    // ? Bot related errors
    ReachedMaximumBots,
    IsBot,
    IsNotBot,
    BotIsPrivate,

    // ? User safety related errors
    CannotReportYourself,

    // ? Permission errors
    MissingPermission {
        permission: String,
    },
    MissingUserPermission {
        permission: String,
    },
    /// A bot asked for, or acted without, a gateway intent it may not use
    MissingIntent {
        intent: String,
    },
    /// A bot tried to masquerade under the name of someone in the server
    MasqueradeNameTaken,
    /// Official accounts can't be answered, reacted to, pinned, reported,
    /// befriended or blocked; a reply to Zrzur Support goes through a ticket
    OfficialAccount,
    /// An unverified bot is already in as many servers as it may be
    BotNeedsVerification,
    /// Only a verified bot may link an official server
    BotNotVerified,
    /// The bot has to be a member of the server it links as its official one
    BotNotInServer,
    /// Another bot already has this server as its official server
    OfficialServerTaken,
    /// The server's verification level asks for more before talking:
    /// `email` (verify your email), `account_age` or `member_age`
    /// (wait `wait_seconds`)
    VerificationRequired {
        requirement: String,
        wait_seconds: Option<u64>,
    },
    /// AutoMod blocked the message; `rule` is the rule's name
    AutoModBlocked {
        rule: String,
    },
    /// Zrzur Shield refused the message: it links to `domain`, a known scam
    /// or phishing site
    BlockedLink {
        domain: String,
    },
    /// Rules screening: accept the server rules before talking
    RulesNotAccepted,
    /// The server paused invites for now (security action)
    InvitesPaused,
    /// A server you share paused DMs between members who aren't friends
    DirectMessagesPaused,
    /// Limited access after too many message or friend requests: no new
    /// ones until `until` (milliseconds since 1970). An automatic Trust &
    /// Safety action the person can appeal.
    ContactLimited {
        until: i64,
    },
    NotElevated,
    NotPrivileged,
    CannotGiveMissingPermissions,
    NotOwner,
    IsElevated,

    // ? General errors
    DatabaseError {
        operation: String,
        collection: String,
    },
    InternalError,
    InvalidOperation,
    InvalidCredentials,
    InvalidProperty,
    InvalidSession,
    InvalidFlagValue,
    NotAuthenticated,
    DuplicateNonce,
    NotFound,
    NoEffect,
    FailedValidation {
        /// One plain English line for developers
        error: String,
        /// Which fields failed and how. Absent when no single field did.
        #[cfg_attr(feature = "serde", serde(default, skip_serializing_if = "Vec::is_empty"))]
        fields: Vec<ValidationProblem>,
    },
    HeaderTooLarge,
    OperationFailed,
    IncorrectData {
        with: String,
    },

    // ? Voice errors
    LiveKitUnavailable,
    NotAVoiceChannel,
    AlreadyConnected,
    NotConnected,
    UnknownNode,
    // ? Linked accounts (Steam)
    /// This account on the other service is linked to another Zrzur account
    LinkedAccountTaken,
    /// The sign-in at the other service could not be confirmed
    LinkedSignInFailed,
    /// The other service did not answer or refused the request
    LinkedServiceFailed,
    /// Refreshed a moment ago; try again after this many seconds
    LinkedRefreshTooSoon {
        retry_after: u64,
    },
    // ? Micro-service errors
    ProxyError,
    FileTooSmall,
    FileTooLarge {
        max: usize,
    },
    FileTypeNotAllowed,
    /// This file (or a picture very like it) was removed earlier for
    /// breaking the rules, and can't be uploaded again. Checked
    /// automatically at upload (proposal 0026).
    MediaBlocked,
    ImageProcessingFailed,
    NoEmbedData,

    // ? Legacy errors
    VosoUnavailable,

    // ? Feature flag disabled in the config
    FeatureDisabled {
        feature: String,
    },

    // ? Server applications (proposal 0011)
    /// Applications are off in this server (or on this instance)
    ApplicationsDisabled,
    /// A field of an application form or answer was refused. `reason`:
    /// `empty`, `too_long`, `out_of_range`, `unknown_role`,
    /// `unknown_channel`, `managed_role`, `too_many`, `form`, `answers`
    /// (`error` then says what in plain words)
    ApplicationInvalid {
        field: String,
        reason: String,
    },
    /// The request does not fit where the application or form stands:
    /// `not_pending`, `already_pending`, `form_full`, `form_closed`,
    /// `own_application`
    ApplicationConflict {
        reason: String,
    },
    /// You may not apply with this form: `account_age`, `member_age`,
    /// `roles`, `cooldown` (then `until` says when you may apply again),
    /// `bot`, `timed_out`
    ApplicationIneligible {
        reason: String,
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        until: Option<String>,
    },

    // ? Authentication
    RenderFail,
    MissingHeaders,
    CaptchaFailed,
    BlockedByShield,
    UnverifiedAccount,
    EmailFailed,
    InvalidToken,
    MissingInvite,
    InvalidInvite,

    CompromisedPassword,
    ShortPassword,
    Blacklisted,
    LockedOut,

    TotpAlreadyEnabled,
    DisallowedMFAMethod,

    // ? Age rules
    AgeRequirementNotMet,
    AgeChangeNotAllowed,
    AgeRestricted,
    /// A message from a mature channel can only be forwarded into another
    /// mature channel
    ForwardMatureContent,

    // ? Polls
    /// The poll is over: no more votes, and it can't be ended again
    PollEnded,

    // ? Voice clips and recorded rooms
    /// This person shared as many clips this month as they may
    TooManyVoiceClips {
        max: u32,
    },
    /// This server recorded as long this month as its Wings level allows
    /// (max is in seconds; 0: recording needs Wings)
    RecordingTimeUsedUp {
        max: u64,
    },
    /// Someone named in the clip or episode did not agree to be in it
    VoiceNotAgreed,
}

#[macro_export]
macro_rules! create_error {
    // A validation error that names no field
    ( FailedValidation { error: $value: expr $(,)? } ) => {
        $crate::create_error!(FailedValidation { error: $value, fields: Vec::new() })
    };
    ( FailedValidation { $value: ident } ) => {
        $crate::create_error!(FailedValidation { error: $value, fields: Vec::new() })
    };
    ( $error: ident $( $tt:tt )? ) => {
        $crate::Error {
            error_type: $crate::ErrorType::$error $( $tt )?,
            location: format!("{}:{}:{}", file!(), line!(), column!()).into(),
        }
    };
}

#[macro_export]
macro_rules! create_database_error {
    ( $operation: expr, $collection: expr ) => {
        $crate::create_error!(DatabaseError {
            operation: $operation.to_string(),
            collection: $collection.to_string()
        })
    };
}

#[macro_export]
#[cfg(debug_assertions)]
macro_rules! query {
    ( $self: ident, $type: ident, $collection: expr, $($rest:expr),+ ) => {
        Ok($self.$type($collection, $($rest),+).await.unwrap())
    };
}

#[macro_export]
#[cfg(not(debug_assertions))]
macro_rules! query {
    ( $self: ident, $type: ident, $collection: expr, $($rest:expr),+ ) => {
        $self.$type($collection, $($rest),+).await
            .map_err(|_| create_database_error!(stringify!($type), $collection))
    };
}

pub trait ToRevoltError<T> {
    #[track_caller]
    fn to_internal_error(self) -> Result<T, Error>;
}

impl<T, E: std::fmt::Debug + std::error::Error> ToRevoltError<T> for Result<T, E> {
    #[track_caller]
    fn to_internal_error(self) -> Result<T, Error> {
        let loc = Location::caller();

        self.map_err(|e| {
            log::error!("{e:?}");
            #[cfg(feature = "sentry")]
            sentry::capture_error(&e);

            Error {
                error_type: ErrorType::InternalError,
                location: format!("{}:{}:{}", loc.file(), loc.line(), loc.column()).into(),
            }
        })
    }
}

impl<T> ToRevoltError<T> for Option<T> {
    #[track_caller]
    fn to_internal_error(self) -> Result<T, Error> {
        let loc = Location::caller();

        self.ok_or_else(|| Error {
            error_type: ErrorType::InternalError,
            location: format!("{}:{}:{}", loc.file(), loc.line(), loc.column()).into(),
        })
    }
}

#[cfg(all(test, feature = "serde"))]
mod public_answer {
    use super::*;

    #[test]
    fn production_answers_carry_no_source_path_and_no_database_names() {
        let error = create_database_error!("find_one", "accounts");
        assert_eq!(error.public_location(true), None);
        assert!(error.public_location(false).is_some());
        let ErrorType::DatabaseError { operation, collection } = error.public_type(true) else {
            panic!("the type has to stay");
        };
        assert_eq!((operation.as_str(), collection.as_str()), ("", ""));
        let ErrorType::DatabaseError { collection, .. } = error.public_type(false) else {
            panic!("the type has to stay");
        };
        assert_eq!(collection, "accounts");
    }

    #[test]
    fn a_field_problem_reads_as_one_plain_line() {
        let error = failed_validation(vec![ValidationProblem::length("statement", 20, 1000)]);
        let ErrorType::FailedValidation { error, fields } = error.error_type else {
            panic!("wrong type");
        };
        assert_eq!(error, "statement must be between 20 and 1000 characters");
        assert_eq!(fields.len(), 1);
    }

    #[test]
    fn the_old_form_of_the_macro_names_no_field() {
        let error = "plain";
        let built = [
            create_error!(FailedValidation { error: error.to_string() }),
            {
                let error = error.to_string();
                create_error!(FailedValidation { error })
            },
        ];
        for one in built {
            assert!(matches!(
                one.error_type,
                ErrorType::FailedValidation { ref fields, .. } if fields.is_empty()
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::ErrorType;

    #[test]
    fn use_macro_to_construct_error() {
        let error = create_error!(LabelMe);
        assert!(matches!(error.error_type, ErrorType::LabelMe));
    }

    #[test]
    fn use_macro_to_construct_complex_error() {
        let error = create_error!(LabelMe);
        assert!(matches!(error.error_type, ErrorType::LabelMe));
    }
}

#[cfg(test)]
mod stable_codes {
    use std::collections::BTreeSet;

    /// The variant names of `ErrorType`, read from this very file
    fn variants() -> BTreeSet<String> {
        let source = include_str!("lib.rs");
        let body = source
            .split_once("pub enum ErrorType {")
            .expect("ErrorType in lib.rs")
            .1;
        let mut names = BTreeSet::new();
        for line in body.lines() {
            if line.starts_with('}') {
                break;
            }
            // variants sit at one level of indentation
            let Some(rest) = line.strip_prefix("    ") else { continue };
            if rest.starts_with(|c: char| c.is_ascii_uppercase()) {
                let name: String = rest.chars().take_while(|c| c.is_alphanumeric()).collect();
                names.insert(name);
            }
        }
        names
    }

    #[test]
    fn error_codes_are_stable() {
        let listed: BTreeSet<String> = include_str!("../error-codes.txt")
            .lines()
            .filter(|line| !line.is_empty() && !line.starts_with('#'))
            .map(str::to_string)
            .collect();
        let actual = variants();
        assert!(actual.len() > 100, "parsing broke: {}", actual.len());

        let removed: Vec<_> = listed.difference(&actual).collect();
        assert!(removed.is_empty(), "error codes are stable, these went away: {removed:?}");
        let added: Vec<_> = actual.difference(&listed).collect();
        assert!(added.is_empty(), "add these to error-codes.txt and the docs: {added:?}");
    }
}
