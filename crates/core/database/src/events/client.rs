use iso8601_timestamp::Timestamp;
use revolt_result::Error;
use serde::{Deserialize, Serialize};

use revolt_models::v0::{
    AppendMessage, Channel, ChannelSlowmode, ChannelUnread, ChannelVoiceState, Emoji,
    FieldsChannel, FieldsMember, FieldsMessage, FieldsRole, FieldsServer, FieldsUser,
    FieldsWebhook, Member, MemberCompositeKey, Message, PartialChannel, PartialEmoji,
    PartialMember, PartialMessage, PartialRole, PartialServer, PartialUser, PartialUserVoiceState,
    PartialWebhook, PolicyChange, PollAnswerCount, RemovalIntention, Report, Server, ServerEvent,
    SoundboardSound, Sticker, User, UserSettings, UserVoiceState, Webhook,
};

use crate::{Account, Database, Session, amqp::get_amqp};

/// Ping Packet
#[derive(Serialize, Deserialize, Debug, Clone)]
#[cfg_attr(feature = "rocket-impl", derive(schemars::JsonSchema))]
#[serde(untagged)]
pub enum Ping {
    Binary(Vec<u8>),
    Number(usize),
}

/// Fields provided in Ready payload
#[derive(PartialEq, Debug, Clone, Deserialize)]
pub struct ReadyPayloadFields {
    pub users: bool,
    pub servers: bool,
    pub channels: bool,
    pub members: bool,
    pub emojis: bool,
    pub voice_states: bool,
    pub user_settings: Vec<String>,
    pub channel_unreads: bool,
    pub policy_changes: bool,
}

impl Default for ReadyPayloadFields {
    fn default() -> Self {
        Self {
            users: true,
            servers: true,
            channels: true,
            members: true,
            emojis: true,
            voice_states: true,
            user_settings: Vec::new(),
            channel_unreads: false,
            policy_changes: true,
        }
    }
}

/// Why someone stopped being rung in a DM or group call
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "rocket-impl", derive(schemars::JsonSchema))]
pub enum RingEndReason {
    /// They declined
    Declined,
    /// They joined the call (on any device)
    Answered,
    /// Nobody answered: the ring timed out, or the caller hung up first
    Missed,
    /// The caller stopped ringing them
    Stopped,
    /// The call ended
    Ended,
}

/// Protocol Events
///
/// `GET /gateway/schema` publishes these as JSON Schema; variants marked
/// `schemars(skip)` only travel between our own services.
#[derive(Serialize, Deserialize, Debug, Clone)]
#[cfg_attr(feature = "rocket-impl", derive(schemars::JsonSchema))]
#[serde(tag = "type")]
pub enum EventV1 {
    /// Multiple events
    Bulk {
        v: Vec<EventV1>,
    },
    /// Error event
    Error {
        data: Error,
    },

    /// A `SetActivity` was refused. Not an error of the connection: the
    /// session goes on, and the app should not send the same activity again.
    ActivityRefused {
        source: revolt_models::v0::ActivitySource,
        error: Error,
    },

    /// Someone asks to join the game you are playing; only sent to you
    GameJoinRequest(revolt_models::v0::GameJoinRequest),
    /// Your join request was answered; only sent to you. `join` is set when
    /// it was accepted (with the game's join secret if the host's game gave
    /// one: hand it to the desktop app, never show or keep it).
    GameJoinAnswer {
        id: String,
        accepted: bool,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        join: Option<revolt_models::v0::GameJoin>,
    },

    /// Your own privacy settings changed (from any of your sessions); only
    /// ever sent to the person themselves
    PrivacyUpdate {
        privacy: revolt_models::v0::UserPrivacy,
    },

    /// The people you ignore changed (from any of your sessions); only
    /// ever sent to the person themselves
    IgnoredUpdate {
        users: Vec<String>,
    },

    /// Successfully authenticated
    Authenticated,
    /// Logged out
    Logout,
    /// Basic data to cache
    Ready {
        #[serde(skip_serializing_if = "Option::is_none")]
        users: Option<Vec<User>>,
        #[serde(skip_serializing_if = "Option::is_none")]
        servers: Option<Vec<Server>>,
        #[serde(skip_serializing_if = "Option::is_none")]
        channels: Option<Vec<Channel>>,
        #[serde(skip_serializing_if = "Option::is_none")]
        members: Option<Vec<Member>>,
        #[serde(skip_serializing_if = "Option::is_none")]
        emojis: Option<Vec<Emoji>>,
        #[serde(skip_serializing_if = "Option::is_none")]
        voice_states: Option<Vec<ChannelVoiceState>>,

        #[serde(skip_serializing_if = "Option::is_none")]
        user_settings: Option<UserSettings>,
        #[serde(skip_serializing_if = "Option::is_none")]
        channel_unreads: Option<Vec<ChannelUnread>>,

        #[serde(skip_serializing_if = "Option::is_none")]
        policy_changes: Option<Vec<PolicyChange>>,

        /// Id of this gateway session, for `Resume`. Only given when the
        /// client asked for a resumable session.
        #[serde(skip_serializing_if = "Option::is_none", default)]
        session_id: Option<String>,
    },

    /// The session was resumed: every missed event the client may still
    /// see was sent before this, in order
    Resumed,

    /// The session can't be resumed; send `Authenticate` on this socket
    /// for a new one (and catch up over the API)
    InvalidSession {
        resumable: bool,
    },

    /// Ping response
    Pong {
        data: Ping,
    },

    /// Release the bees.
    Bees,

    /// New message
    Message(Message),

    /// Update existing message
    MessageUpdate {
        id: String,
        channel: String,
        data: PartialMessage,
        #[serde(default)]
        clear: Vec<FieldsMessage>,
    },

    /// Append information to existing message
    MessageAppend {
        id: String,
        channel: String,
        append: AppendMessage,
    },

    /// Delete message
    MessageDelete {
        id: String,
        channel: String,
    },

    /// New reaction to a message
    MessageReact {
        id: String,
        channel_id: String,
        user_id: String,
        emoji_id: String,
    },

    /// Remove user's reaction from message
    MessageUnreact {
        id: String,
        channel_id: String,
        user_id: String,
        emoji_id: String,
    },

    /// Remove a reaction from message
    MessageRemoveReaction {
        id: String,
        channel_id: String,
        emoji_id: String,
    },

    /// Someone chose an answer of a poll: the counts of every answer after
    /// it (who voted is read on request, never sent to everyone)
    MessagePollVoteAdd {
        id: String,
        channel_id: String,
        answer_id: u32,
        answers: Vec<PollAnswerCount>,
        /// Votes of every answer together
        total: u32,
        /// Poll version after this change; older events can be dropped
        version: u64,
    },

    /// Someone took back their choice of an answer: the counts after it
    MessagePollVoteRemove {
        id: String,
        channel_id: String,
        answer_id: u32,
        answers: Vec<PollAnswerCount>,
        /// Votes of every answer together
        total: u32,
        /// Poll version after this change; older events can be dropped
        version: u64,
    },

    /// Your own choice on a poll changed (to your sessions only)
    MessagePollChoice {
        id: String,
        channel_id: String,
        answers: Vec<u32>,
        /// Poll version after this change
        version: u64,
    },

    /// A poll closed (ended early or after its time): final counts
    MessagePollEnd {
        id: String,
        channel_id: String,
        answers: Vec<PollAnswerCount>,
        /// Votes of every answer together
        total: u32,
        /// Poll version after this change; older events can be dropped
        version: u64,
    },

    /// Bulk delete messages
    BulkMessageDelete {
        channel: String,
        ids: Vec<String>,
    },

    /// New server
    ServerCreate {
        id: String,
        server: Server,
        channels: Vec<Channel>,
        emojis: Vec<Emoji>,
        voice_states: Vec<ChannelVoiceState>,
    },

    /// Update existing server
    ServerUpdate {
        id: String,
        data: PartialServer,
        #[serde(default)]
        clear: Vec<FieldsServer>,
    },

    /// Delete server
    ServerDelete {
        id: String,
    },

    /// Update existing server member
    ServerMemberUpdate {
        id: MemberCompositeKey,
        data: PartialMember,
        #[serde(default)]
        clear: Vec<FieldsMember>,
    },

    /// User joins server
    ServerMemberJoin {
        id: String,
        // Deprecated: use member.id.user
        #[deprecated = "Use member.id.user instead"]
        user: String,
        member: Member,
    },

    /// User left server
    ServerMemberLeave {
        id: String,
        user: String,
        reason: RemovalIntention,
    },

    /// Server role created or updated
    ServerRoleUpdate {
        id: String,
        role_id: String,
        data: PartialRole,
        #[serde(default)]
        clear: Vec<FieldsRole>,
    },

    /// Server role deleted
    ServerRoleDelete {
        id: String,
        role_id: String,
    },

    /// Server roles ranks updated
    ServerRoleRanksUpdate {
        id: String,
        ranks: Vec<String>,
    },

    /// Update existing user
    UserUpdate {
        id: String,
        data: PartialUser,
        #[serde(default)]
        clear: Vec<FieldsUser>,
        event_id: Option<String>,
    },

    /// Relationship with another user changed
    UserRelationship {
        id: String,
        user: User,
    },
    /// Settings updated remotely
    UserSettingsUpdate {
        id: String,
        update: UserSettings,
    },

    /// User has been platform banned or deleted their account
    ///
    /// Clients should remove the following associated data:
    /// - Messages
    /// - DM Channels
    /// - Relationships
    /// - Server Memberships
    ///
    /// User flags are specified to explain why a wipe is occurring though not all reasons will necessarily ever appear.
    UserPlatformWipe {
        user_id: String,
        flags: i32,
    },
    /// New emoji
    EmojiCreate(Emoji),

    /// Update existing emoji
    EmojiUpdate {
        id: String,
        data: PartialEmoji,
    },

    /// Delete emoji
    EmojiDelete {
        id: String,
    },

    /// New soundboard sound (sent to the server)
    SoundboardSoundCreate(SoundboardSound),
    /// New sticker (sent to the server)
    StickerCreate(Sticker),
    /// A sticker changed (the whole sticker)
    StickerUpdate(Sticker),
    /// A sticker was removed
    StickerDelete {
        id: String,
        server: String,
    },
    /// A soundboard sound changed (the whole sound)
    SoundboardSoundUpdate(SoundboardSound),
    /// A soundboard sound was removed
    SoundboardSoundDelete {
        id: String,
        server: String,
    },

    /// New report
    ReportCreate(Report),
    /// New channel
    ChannelCreate(Channel),

    /// Update existing channel
    ChannelUpdate {
        id: String,
        data: PartialChannel,
        #[serde(default)]
        clear: Vec<FieldsChannel>,
    },

    /// Delete channel
    ChannelDelete {
        id: String,
    },

    /// User joins a group
    ChannelGroupJoin {
        id: String,
        user: String,
    },

    /// User leaves a group
    ChannelGroupLeave {
        id: String,
        user: String,
    },

    /// A commit moved the MLS group of an encrypted chat to the next epoch
    /// (proposal 0023); members apply it before newer messages
    E2eeCommit {
        channel: String,
        epoch: u64,
        device: String,
        data: String,
    },

    /// A Welcome waits for one of your devices: fetch `/e2ee/welcomes`
    E2eeWelcome {
        channel: String,
        device: String,
    },

    /// User started typing in a channel
    ChannelStartTyping {
        id: String,
        user: String,
    },

    /// User stopped typing in a channel
    ChannelStopTyping {
        id: String,
        user: String,
    },

    /// User acknowledged message in channel
    ChannelAck {
        id: String,
        user: String,
        message_id: String,
    },

    /// New webhook
    WebhookCreate(Webhook),

    /// Update existing webhook
    WebhookUpdate {
        id: String,
        channel_id: String,
        data: PartialWebhook,
        remove: Vec<FieldsWebhook>,
    },

    /// Delete webhook
    WebhookDelete {
        id: String,
        channel_id: String,
    },

    /// New scheduled server event (sent to the place's channel, or to the
    /// server for external places)
    ServerEventCreate(ServerEvent),

    /// A scheduled server event changed (status included)
    ServerEventUpdate {
        event: ServerEvent,
    },

    /// A scheduled server event is gone, or no longer visible to you
    ServerEventDelete {
        id: String,
        server: String,
    },

    /// An application is new or changed. Sent to its reviewers (with votes
    /// and notes) and to the applicant (without them).
    ApplicationUpdate {
        server: String,
        application: revolt_models::v0::ServerApplication,
    },

    /// An application form is new or changed (sent to the server)
    ApplicationFormUpdate(revolt_models::v0::ApplicationForm),

    /// An application form is gone, with its applications
    ApplicationFormDelete {
        id: String,
        server: String,
    },

    /// A tournament is new or changed (sent to the server's members; drafts
    /// are not sent)
    TournamentUpdate(revolt_models::v0::Tournament),

    /// A tournament is gone
    TournamentDelete {
        id: String,
        server: String,
    },

    /// The commentary room of a tournament closes at `closes_at` (its
    /// time on air ends; sent ten minutes before)
    TournamentCommentaryClosing {
        id: String,
        server: String,
        closes_at: iso8601_timestamp::Timestamp,
    },

    /// An entry of a tournament is new or changed
    TournamentParticipantUpdate {
        server: String,
        participant: revolt_models::v0::TournamentParticipant,
    },

    /// A match of a tournament is new or changed
    TournamentMatchUpdate {
        server: String,
        r#match: revolt_models::v0::TournamentMatch,
    },

    /// The answer counts of a scheduled server event changed. It does not
    /// say who answered.
    ServerEventCounts {
        id: String,
        server: String,
        /// The place's channel, for channel places
        #[serde(skip_serializing_if = "Option::is_none", default)]
        channel: Option<String>,
        counts: revolt_models::v0::ServerEventCounts,
    },

    /// Your own answer to a scheduled server event changed (sent only to
    /// you): you answered on another device, a seat became yours, or an
    /// organiser removed you. Absent `rsvp`: you have no answer now.
    ServerEventRsvpUpdate {
        id: String,
        server: String,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        rsvp: Option<revolt_models::v0::ServerEventRsvp>,
    },

    /// The number of people taking part in a scheduled server event changed
    /// (the older form of `ServerEventCounts`). `user` is empty, except on
    /// the copy sent to the person who answered.
    ServerEventInterest {
        id: String,
        server: String,
        /// The place's channel, for channel places
        #[serde(skip_serializing_if = "Option::is_none", default)]
        channel: Option<String>,
        user: String,
        interested: bool,
        count: u32,
    },

    /// Auth events
    #[cfg_attr(feature = "rocket-impl", schemars(skip))]
    CreateAccount {
        account: Account,
    },
    #[cfg_attr(feature = "rocket-impl", schemars(skip))]
    CreateSession {
        session: Session,
    },
    #[cfg_attr(feature = "rocket-impl", schemars(skip))]
    DeleteSession {
        user_id: String,
        session_id: String,
    },
    /// The age group of your account changed (sent only to you)
    AccountAgeUpdate {
        band: revolt_models::v0::AgeBand,
    },
    #[cfg_attr(feature = "rocket-impl", schemars(skip))]
    DeleteAllSessions {
        user_id: String,
        exclude_session_id: Option<String>,
    },

    /// Voice events
    VoiceChannelJoin {
        id: String,
        state: UserVoiceState,
    },
    VoiceChannelLeave {
        id: String,
        user: String,
    },
    VoiceChannelMove {
        user: String,
        from: String,
        to: String,
        state: UserVoiceState,
    },
    UserVoiceStateUpdate {
        id: String,
        channel_id: String,
        data: PartialUserVoiceState,
    },
    UserMoveVoiceChannel {
        node: String,
        from: String,
        to: String,
        token: String,
    },
    /// The live state of a stage changed (topic, speakers or raised hands)
    StageUpdate {
        id: String,
        data: revolt_models::v0::StageChange,
    },
    /// The status line of a voice room changed; none: cleared. Not sent when
    /// the last person leaves, which clears it too
    VoiceStatusUpdate {
        id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        status: Option<String>,
        /// Who changed it
        user: String,
    },
    /// Clips or recording in a voice room changed (the whole state)
    VoiceCaptureUpdate {
        id: String,
        data: revolt_models::v0::VoiceCaptureState,
    },
    /// The activity of a voice room or a chat changed (the whole state; none: it ended)
    RoomActivityUpdate {
        id: String,
        activity: Option<revolt_models::v0::RoomActivity>,
        /// Server time in milliseconds since 1970
        now: u64,
    },
    /// Only to the owner and the testers of a published activity: its test
    /// version in this room changed (none: it ended). It runs beside what
    /// `RoomActivityUpdate` tells of, one for each app
    RoomTestActivityUpdate {
        id: String,
        app_id: String,
        activity: Option<revolt_models::v0::RoomActivity>,
        /// Server time in milliseconds since 1970
        now: u64,
    },
    /// To a bot only: its activity was opened in a room
    RoomAppSessionStart {
        session: revolt_models::v0::RoomAppSession,
    },
    /// To a bot only: people came or went
    RoomAppSessionUpdate {
        session: revolt_models::v0::RoomAppSession,
    },
    /// To a bot only: the session is over
    RoomAppSessionEnd {
        id: String,
        app_id: String,
        channel_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        server_id: Option<String>,
    },
    /// Someone played a soundboard sound in a voice channel
    SoundboardPlay {
        channel_id: String,
        sound_id: String,
        user: String,
    },
    /// Someone in a call reacted: shown for a moment, never stored
    VoiceReaction {
        channel_id: String,
        user: String,
        /// A Unicode emoji or the id of a custom one
        emoji: String,
    },
    /// User's active slowmodes
    UserSlowmodes {
        slowmodes: Vec<ChannelSlowmode>,
    },
    VoiceCallUpdate {
        initiator_id: String,
        channel_id: String,
        started_at: Option<Timestamp>,
        ended: bool,
    },

    /// One person stopped being rung in a DM or group call (sent to the
    /// channel, so the caller and that person's other devices both hear it)
    VoiceRingEnd {
        channel_id: String,
        user: String,
        reason: RingEndReason,
    },

    /// A user used one of this bot's commands (sent to the bot only)
    InteractionCreate {
        interaction: revolt_models::v0::Interaction,
    },
    /// Progress of an interaction (sent to the invoking user only)
    InteractionStateUpdate {
        id: String,
        channel_id: String,
        state: revolt_models::v0::InteractionState,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        message_id: Option<String>,
    },
    /// Message only the invoking user sees; never stored in the channel
    EphemeralMessageCreate {
        message: revolt_models::v0::EphemeralMessage,
    },
    /// Edit of an ephemeral message
    EphemeralMessageUpdate {
        message: revolt_models::v0::EphemeralMessage,
    },
    /// An ephemeral message was deleted by its bot
    EphemeralMessageDelete {
        id: String,
        channel_id: String,
    },
    /// The bot opened a form for the invoking user (sent to that user only)
    InteractionModal {
        id: String,
        channel_id: String,
        modal: revolt_models::v0::Modal,
    },
    /// The bot answered a press with its activity: show its start card (sent
    /// to the invoking user only). Nothing has started yet
    InteractionLaunchActivity {
        interaction_id: String,
        channel_id: String,
        app_id: String,
    },
    /// Suggestions for the option being typed into (sent to the invoking user only)
    InteractionAutocompleteResult {
        id: String,
        choices: Vec<revolt_models::v0::CommandOptionChoice>,
    },
    /// A reminder the person set on a message is due (to their sessions only)
    MessageReminderDue(revolt_models::v0::MessageReminderDue),
    /// An application changed its commands; clients refetch them for this server
    ApplicationCommandsUpdate {
        application_id: String,
        server_id: String,
    },

    /// A design joined the public Designs gallery (published or approved).
    /// Sent on the `designs` topic to every signed-in person; `favourite` is
    /// always false here, so keep your own.
    CommunityItemCreate(revolt_models::v0::CommunityItem),
    /// A design in the public gallery changed (name, image, tags...)
    CommunityItemUpdate(revolt_models::v0::CommunityItem),
    /// A design left the public gallery (suspended, archived, deleted).
    /// Ids of designs you never saw can arrive too: ignore them.
    CommunityItemDelete { id: String },
    /// More people applied a public design
    CommunityItemPopularity { id: String, popularity: i64 },

    /// A team you are in changed, or you just joined it (proposal 0008)
    TeamUpdate(revolt_models::v0::Team),
    /// A team you were in ended
    TeamDelete { id: String },
    /// Someone's place in a team you are in changed. Absent `member`: they
    /// left or were removed (sent to them too).
    TeamMemberUpdate {
        team: String,
        user: String,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        member: Option<revolt_models::v0::TeamMember>,
    },
    /// An invite or application changed: sent to the person it names and to
    /// the team's captain and co-captains
    TeamRequestUpdate(revolt_models::v0::TeamRequest),
    /// A move from Discord changed (sent to its owner only)
    DiscordMoveUpdate {
        #[serde(rename = "move")]
        discord_move: revolt_models::v0::DiscordMove,
    },
}

/// People named in one queue message of `EventV1::private_broadcast`
pub const PRIVATE_BROADCAST_CHUNK: usize = 100;

/// Tell others about something that is done. Publishing panics when Redis or
/// (in a debug build) the queue is gone; what happened stays so, and whoever
/// did it has to hear that and not a fault.
pub async fn told(news: impl std::future::Future<Output = ()>) {
    use futures::FutureExt as _;
    if std::panic::AssertUnwindSafe(news).catch_unwind().await.is_err() {
        log::error!("something changed, but its event was not sent");
    }
}

impl EventV1 {
    // Shim for legacy redis channel names
    fn redis_suffix(&self, channel: String) -> String {
        use EventV1::*;
        match self {
            ChannelAck { .. }
            | Logout
            | DeleteSession { .. }
            | DeleteAllSessions { .. }
            | AccountAgeUpdate { .. }
            | UserRelationship { .. }
            | UserSettingsUpdate { .. }
            | UserSlowmodes { .. }
            | MessagePollChoice { .. }
            | MessageReminderDue(_)
            | E2eeWelcome { .. }
            | UserMoveVoiceChannel { .. }
            | InteractionCreate { .. }
            | InteractionStateUpdate { .. }
            | EphemeralMessageCreate { .. }
            | EphemeralMessageUpdate { .. }
            | EphemeralMessageDelete { .. }
            | InteractionModal { .. }
            | InteractionLaunchActivity { .. }
            | InteractionAutocompleteResult { .. }
            | ChannelCreate(Channel::DirectMessage { .. } | Channel::Group { .. })
            | ServerCreate { .. } => format!("{channel}!"),

            _ => channel,
        }
    }

    /// Send to the people connected now. When Redis can't be reached the
    /// event is lost for them, but what caused it is already saved: the
    /// request must not fail, nor the task behind it end.
    async fn live(&self, channel: String) {
        if let Err(e) = redis_kiss::publish(channel, self).await {
            log::error!("A live event was not delivered: {e:?}");
        }
    }

    /// Publish helper wrapper
    pub async fn p(self, channel: String) {
        #[cfg(debug_assertions)]
        info!("Publishing event to {channel}: {self:?}");

        let redis_channel = self.redis_suffix(channel.clone());

        self.live(redis_channel).await;

        if let Err(e) = get_amqp().publish_event(channel, &self).await {
            if cfg!(debug_assertions) {
                panic!("{e:?}");
            } else {
                log::error!("{e:?}");
            };
        };
    }

    pub async fn p_broadcast(self, channels: Vec<String>) {
        #[cfg(debug_assertions)]
        info!("Broadcasting event to channels: {channels:?}: {self:?}");

        for channel in &channels {
            let redis_channel = self.redis_suffix(channel.clone());
            self.live(redis_channel).await;
        }

        if let Err(e) = get_amqp().publish_event_broadcast(channels, &self).await {
            if cfg!(debug_assertions) {
                panic!("{e:?}");
            } else {
                log::error!("{e:?}");
            };
        };
    }

    /// Publish to one person only, on their private topic
    pub async fn private(self, user: String) {
        #[cfg(debug_assertions)]
        info!("Publishing event to {user}!: {self:?}");

        self.live(format!("{user}!")).await;

        if let Err(e) = get_amqp().publish_event(user, &self).await {
            if cfg!(debug_assertions) {
                panic!("{e:?}");
            } else {
                log::error!("{e:?}");
            };
        };
    }

    /// Publish to several people, each on their private topic. The queue
    /// gets one message for every `PRIVATE_BROADCAST_CHUNK` people: the
    /// names travel in the message's header, and a header for thousands of
    /// people is refused by the broker, which then closes the channel for
    /// everything that follows.
    pub async fn private_broadcast(self, users: Vec<String>) {
        for chunk in users.chunks(PRIVATE_BROADCAST_CHUNK) {
            for user in chunk {
                self.live(format!("{user}!")).await;
            }
            if let Err(e) = get_amqp()
                .publish_event_broadcast(chunk.to_vec(), &self)
                .await
            {
                if cfg!(debug_assertions) {
                    panic!("{e:?}");
                } else {
                    log::error!("{e:?}");
                };
            };
        }
    }

    /// Publish internal global event
    pub async fn global(self) {
        self.p("global".to_string()).await;
    }
}
