use std::{collections::HashSet, time::Duration};

use iso8601_timestamp::Timestamp;
use revolt_config::config;
use ulid::Ulid;

use crate::{Database, PartialChannel, PartialMember, PartialRole, PartialServer, User, PartialEmoji};
use revolt_models::v0;
use revolt_permissions::OverrideField;
use revolt_result::Result;

auto_derived!(
    /// Audit log entry
    pub struct AuditLogEntry {
        /// Unique ID
        #[serde(rename = "_id")]
        pub id: String,

        /// When the audit log entry gets auto-deleted
        ///
        /// This is only stored in the database and not given to users.
        pub expires_at: Timestamp,

        /// The server the entry happened in
        pub server: String,
        /// User provided reason
        pub reason: Option<String>,
        /// User who ran the action
        pub user: String,
        /// User this action is targetting
        pub target: Option<String>,
        /// The action ran
        pub action: AuditLogEntryAction,
    }

    /// Indivual audit log action
    #[serde(tag = "type")]
    #[allow(clippy::large_enum_variant)]
    pub enum AuditLogEntryAction {
        MessageDelete {
            author: String,
            channel: String,
        },
        MessageBulkDelete {
            channel: String,
            count: usize,
        },
        /// A message was published to the channels that follow this one
        MessagePublish {
            message: String,
            author: String,
            channel: String,
        },
        /// A channel follows an announcement channel of another server
        ChannelFollowCreate {
            follow: String,
            channel: String,
            origin: String,
            name: String,
        },
        ChannelFollowDelete {
            follow: String,
            channel: String,
            origin: String,
        },
        MessagePin {
            message: String,
            author: String,
            channel: String,
        },
        MessageUnpin {
            message: String,
            author: String,
            channel: String,
        },
        BanCreate {
            user: String,
        },
        BanDelete {
            user: String,
        },
        ChannelCreate {
            channel: String,
            name: String,
        },
        ChannelEdit {
            channel: String,
            before: PartialChannel,
            after: PartialChannel,
        },
        ChannelRolePermissionsEdit {
            channel: String,
            role: String,
            permissions: OverrideField,
        },
        ChannelMemberPermissionsEdit {
            channel: String,
            member: String,
            permissions: OverrideField,
        },
        ChannelDelete {
            channel: String,
            name: String,
        },
        MemberEdit {
            user: String,
            before: PartialMember,
            after: PartialMember,
        },
        MemberKick {
            user: String,
        },
        ServerEdit {
            before: PartialServer,
            after: PartialServer,
        },
        RoleEdit {
            role: String,
            before: PartialRole,
            after: PartialRole,
        },
        RoleCreate {
            role: String,
            name: String,
        },
        RoleDelete {
            role: String,
            name: String,
        },
        RolesReorder {
            before: Vec<String>,
            after: Vec<String>,
        },
        InviteCreate {
            invite: String,
            channel: String,
        },
        InviteDelete {
            invite: String,
            channel: String,
        },
        WebhookCreate {
            webhook: String,
            name: String,
            channel: String,
        },
        WebhookDelete {
            webhook: String,
            name: String,
            channel: String,
        },
        WebhookUpdate {
            webhook: String,
            name: String,
            channel: String,
        },
        WebhookTokenReset {
            webhook: String,
            name: String,
            channel: String,
        },
        EmojiCreate {
            emoji: String,
            name: String,
        },
        EmojiUpdate {
            emoji: String,
            before: PartialEmoji,
            after: PartialEmoji,
        },
        EmojiDelete {
            emoji: String,
            name: String,
        },
        /// A soundboard sound was added
        SoundboardSoundCreate {
            sound: String,
            name: String,
        },
        /// A soundboard sound was removed
        SoundboardSoundDelete {
            sound: String,
            name: String,
        },
        /// A sticker was added
        StickerCreate {
            sticker: String,
            name: String,
        },
        /// A sticker was removed
        StickerDelete {
            sticker: String,
            name: String,
        },
        /// A stage was closed (everyone left the call)
        StageEnd {
            channel: String,
        },
        /// A bot was added to the server
        BotAdd {
            bot: String,
            /// Permissions granted through its managed role (0 for none)
            permissions: i64,
            scopes: Vec<String>,
        },
        /// A bot was removed from the server
        BotRemove {
            bot: String,
        },
        /// Who may use a bot's commands changed (`command` absent: the whole bot)
        CommandPermissionsUpdate {
            bot: String,
            #[serde(skip_serializing_if = "Option::is_none", default)]
            command: Option<String>,
            /// The rules before the change
            #[serde(skip_serializing_if = "Vec::is_empty", default)]
            before: Vec<revolt_models::v0::CommandPermission>,
            /// The rules after it
            #[serde(skip_serializing_if = "Vec::is_empty", default)]
            after: Vec<revolt_models::v0::CommandPermission>,
        },
        /// AutoMod acted on a message (actions: block, alert, timeout)
        AutoModAction {
            rule: String,
            user: String,
            channel: String,
            actions: Vec<String>,
        },
        /// A scheduled event was created
        ServerEventCreate {
            event: String,
            title: String,
        },
        /// A scheduled event was changed
        ServerEventEdit {
            event: String,
            title: String,
        },
        /// A scheduled event was called off
        ServerEventCancel {
            event: String,
            title: String,
        },
        /// A scheduled event was deleted
        ServerEventDelete {
            event: String,
            title: String,
        },
        /// A draft event was published
        ServerEventPublish {
            event: String,
            title: String,
        },
        /// A scheduled event was started by hand
        ServerEventStart {
            event: String,
            title: String,
        },
        /// An active event was ended by hand
        ServerEventEnd {
            event: String,
            title: String,
        },
        /// The retention time of an event ran out (12 months after it
        /// ended). Made by the system; it names nobody and holds no text of
        /// the event. When it ran is the time of the entry.
        ServerEventRetention {
            event: String,
            /// How many answers were removed
            records: u64,
            /// `PeopleRemoved`: who answered, the seat list and the invited
            /// list are gone, the event and its counts stay. `EventDeleted`:
            /// the event of a server that no longer exists is gone as a whole
            outcome: String,
        },
        /// Someone who manages events but is not named on an event limited
        /// to roles or invited people read who takes part in it, giving the
        /// entry's reason
        ServerEventPeopleAccess {
            event: String,
        },
        /// An organiser removed a person from an event
        ServerEventAttendeeRemove {
            event: String,
            title: String,
            user: String,
        },
        /// An organiser gave a waiting person a seat
        ServerEventAttendeeSeat {
            event: String,
            title: String,
            user: String,
            /// The seat was given beyond the event's seat limit, which the
            /// organiser confirmed
            #[serde(default)]
            over_capacity: bool,
        },
        /// A reviewer accepted an application; `roles` were given
        ApplicationAccept {
            application: String,
            form: String,
            title: String,
            user: String,
            #[serde(default)]
            roles: Vec<String>,
        },
        /// A reviewer refused an application
        ApplicationRefuse {
            application: String,
            form: String,
            title: String,
            user: String,
        },
    }

    /// Audit Log Query
    pub struct AuditLogQuery {
        /// Filter by who ran the action
        pub user: Option<String>,
        /// Filter by who the action is targetting
        pub target: Option<String>,
        /// Filter by the action type
        pub r#type: Option<Vec<String>>,
        /// Entries before a certain entry id
        pub before: Option<String>,
        /// Entries after a certain entry id
        pub after: Option<String>,
        /// Maximum number of entries to fetch
        pub limit: i64,
    }
);

impl AuditLogEntryAction {
    // TODO: migrate this to a rabbitmq queue to avoid spawning lots of tasks
    /// Generates an `AuditLogEntry` for the current action and inserts it into the database
    pub async fn insert<R: Into<Option<String>>>(
        self,
        db: &Database,
        server: String,
        reason: R,
        user: String,
        target: Option<String>,
    ) -> AuditLogEntry {
        let config = config().await;

        let id = Ulid::new();
        let expires_at = id
            .datetime()
            .checked_add(Duration::from_secs(config.api.audit_logs.expires_after))
            .unwrap()
            .into();

        let entry = AuditLogEntry {
            id: id.to_string(),
            expires_at,
            server,
            reason: reason.into(),
            user,
            target,
            action: self,
        };

        // running the insert inside a task races a test that reads the log next: `test-utils` covers
        // tests of other crates, which `cfg(test)` does not. So tests use no task
        // this will need to be redone for when we migrate to using rabbitmq here anyway.
        #[cfg(not(any(test, feature = "test-utils")))]
        tokio::task::spawn({
            let db = db.clone();
            let entry = entry.clone();

            async move { revolt_config::report_internal_error!(db.insert_audit_log_entry(&entry).await) }
        });

        #[cfg(any(test, feature = "test-utils"))]
        db.insert_audit_log_entry(&entry).await.unwrap();

        entry
    }
}

impl AuditLogEntry {
    /// Fetches the corrasponding users and members for each audit log entry
    pub async fn with_users(
        db: &Database,
        server_id: &str,
        user: &User,
        entries: &[Self],
    ) -> Result<(Vec<v0::User>, Vec<v0::Member>)> {
        let mut user_ids = HashSet::new();

        for entry in entries {
            user_ids.insert(entry.user.clone());

            match &entry.action {
                AuditLogEntryAction::MessageDelete { author, .. } => {
                    user_ids.insert(author.clone());
                }
                AuditLogEntryAction::BanCreate { user } => {
                    user_ids.insert(user.clone());
                }
                AuditLogEntryAction::BanDelete { user } => {
                    user_ids.insert(user.clone());
                }
                AuditLogEntryAction::ChannelCreate { .. } => {}
                AuditLogEntryAction::MemberEdit { user, .. } => {
                    user_ids.insert(user.clone());
                }
                AuditLogEntryAction::MemberKick { user } => {
                    user_ids.insert(user.clone());
                }
                AuditLogEntryAction::ChannelFollowCreate { .. }
                | AuditLogEntryAction::ChannelFollowDelete { .. } => {}
                AuditLogEntryAction::MessagePublish { author, .. }
                | AuditLogEntryAction::MessagePin { author, .. } => {
                    user_ids.insert(author.clone());
                }
                AuditLogEntryAction::MessageUnpin { author, .. } => {
                    user_ids.insert(author.clone());
                }
                AuditLogEntryAction::ServerEdit { .. } => {}
                AuditLogEntryAction::RoleEdit { .. } => {}
                AuditLogEntryAction::RoleCreate { .. } => {}
                AuditLogEntryAction::RoleDelete { .. } => {}
                AuditLogEntryAction::RolesReorder { .. } => {}
                AuditLogEntryAction::MessageBulkDelete { .. } => {}
                AuditLogEntryAction::ChannelEdit { .. } => {}
                AuditLogEntryAction::ChannelRolePermissionsEdit { .. } => {}
                AuditLogEntryAction::ChannelMemberPermissionsEdit { .. } => {}
                AuditLogEntryAction::ChannelDelete { .. } => {}
                AuditLogEntryAction::InviteCreate { .. } => {}
                AuditLogEntryAction::InviteDelete { .. } => {}
                AuditLogEntryAction::WebhookCreate { .. } => {}
                AuditLogEntryAction::WebhookDelete { .. } => {}
                AuditLogEntryAction::WebhookUpdate { .. } => {}
                AuditLogEntryAction::WebhookTokenReset { .. } => {}
                AuditLogEntryAction::EmojiCreate { .. } => {}
                AuditLogEntryAction::EmojiUpdate { .. } => {}
                AuditLogEntryAction::EmojiDelete { .. } => {}
                AuditLogEntryAction::SoundboardSoundCreate { .. }
                | AuditLogEntryAction::SoundboardSoundDelete { .. }
                | AuditLogEntryAction::StickerCreate { .. }
                | AuditLogEntryAction::StickerDelete { .. }
                | AuditLogEntryAction::StageEnd { .. } => {}
                // the bot's avatar is shown with the entry
                AuditLogEntryAction::BotAdd { bot, .. }
                | AuditLogEntryAction::BotRemove { bot }
                | AuditLogEntryAction::CommandPermissionsUpdate { bot, .. } => {
                    user_ids.insert(bot.clone());
                }
                AuditLogEntryAction::AutoModAction { user, .. } => {
                    user_ids.insert(user.clone());
                }
                AuditLogEntryAction::ServerEventCreate { .. }
                | AuditLogEntryAction::ServerEventEdit { .. }
                | AuditLogEntryAction::ServerEventCancel { .. }
                | AuditLogEntryAction::ServerEventDelete { .. }
                | AuditLogEntryAction::ServerEventPublish { .. }
                | AuditLogEntryAction::ServerEventStart { .. }
                | AuditLogEntryAction::ServerEventEnd { .. }
                | AuditLogEntryAction::ServerEventRetention { .. }
                | AuditLogEntryAction::ServerEventPeopleAccess { .. } => {}
                AuditLogEntryAction::ApplicationAccept { user, .. }
                | AuditLogEntryAction::ApplicationRefuse { user, .. } => {
                    user_ids.insert(user.clone());
                }
                AuditLogEntryAction::ServerEventAttendeeRemove { user, .. }
                | AuditLogEntryAction::ServerEventAttendeeSeat { user, .. } => {
                    // empty once hidden from this reader
                    if !user.is_empty() {
                        user_ids.insert(user.clone());
                    }
                }
            };
        }

        let user_ids = user_ids.into_iter().collect::<Vec<_>>();

        let users = User::fetch_many_ids_as_mutuals(db, user, &user_ids).await?;
        let members = db
            .fetch_members(server_id, &user_ids)
            .await?
            .into_iter()
            .map(Into::into)
            .collect();

        Ok((users, members))
    }
}
