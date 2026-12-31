#![allow(deprecated)]
use std::{borrow::Cow, collections::HashMap};

use redis_kiss::get_connection;
use revolt_config::config;
use revolt_models::v0::{self, MessageAuthor};
use revolt_permissions::{ChannelPermission, OverrideField};
use revolt_result::Result;
use serde::{Deserialize, Serialize};
use ulid::Ulid;

use crate::{
    events::client::{told, EventV1}, Category, Database, File, PartialServer, Server, SystemMessage, User,
    AMQP,
};

#[cfg(feature = "mongodb")]
use crate::IntoDocumentPath;

auto_derived!(
    #[serde(tag = "channel_type")]
    pub enum Channel {
        /// Personal "Saved Notes" channel which allows users to save messages
        SavedMessages {
            /// Unique Id
            #[serde(rename = "_id")]
            id: String,
            /// Id of the user this channel belongs to
            user: String,
        },
        /// Direct message channel between two users
        DirectMessage {
            /// Unique Id
            #[serde(rename = "_id")]
            id: String,

            /// Whether this direct message channel is currently open on both sides
            active: bool,
            /// 2-tuple of user ids participating in direct message
            recipients: Vec<String>,
            /// Id of the last message sent in this channel
            #[serde(skip_serializing_if = "Option::is_none")]
            last_message_id: Option<String>,
            /// People who pressed Start in their conversation with a bot: from
            /// then on the bot may write to them, as if they had written first
            #[serde(default, skip_serializing_if = "Vec::is_empty")]
            started_by: Vec<String>,
            /// People who stopped (blocked) the bot of this conversation
            /// since they last started it: what they wrote before no longer
            /// counts as consent. Without an entry in either list (a
            /// conversation from before bots in DMs), their messages do.
            #[serde(default, skip_serializing_if = "Vec::is_empty")]
            stopped_by: Vec<String>,
            /// A message request: the recipient who has not accepted this
            /// conversation yet (see `util::message_requests`)
            #[serde(skip_serializing_if = "Option::is_none", default)]
            request_for: Option<String>,
            /// The request is in the Spam folder (`util::dm_spam`)
            #[serde(skip_serializing_if = "crate::if_false", default)]
            request_spam: bool,
        },
        /// Group channel between 1 or more participants
        Group {
            /// Unique Id
            #[serde(rename = "_id")]
            id: String,

            /// Display name of the channel
            name: String,
            /// User id of the owner of the group
            owner: String,
            /// Channel description
            #[serde(skip_serializing_if = "Option::is_none")]
            description: Option<String>,
            /// Array of user ids participating in channel
            recipients: Vec<String>,

            /// Custom icon attachment
            #[serde(skip_serializing_if = "Option::is_none")]
            icon: Option<File>,
            /// Id of the last message sent in this channel
            #[serde(skip_serializing_if = "Option::is_none")]
            last_message_id: Option<String>,

            /// Permissions assigned to members of this group
            /// (does not apply to the owner of the group)
            #[serde(skip_serializing_if = "Option::is_none")]
            permissions: Option<i64>,

            /// Whether this group is marked as not safe for work
            #[serde(skip_serializing_if = "crate::if_false", default)]
            nsfw: bool,
        },
        /// Text channel belonging to a server
        TextChannel {
            /// Unique Id
            #[serde(rename = "_id")]
            id: String,
            /// Id of the server this channel belongs to
            server: String,

            /// Display name of the channel
            name: String,
            /// Channel description
            #[serde(skip_serializing_if = "Option::is_none")]
            description: Option<String>,

            /// Custom icon attachment
            #[serde(skip_serializing_if = "Option::is_none")]
            icon: Option<File>,
            /// Id of the last message sent in this channel
            #[serde(skip_serializing_if = "Option::is_none")]
            last_message_id: Option<String>,

            /// Default permissions assigned to users in this channel
            #[serde(skip_serializing_if = "Option::is_none")]
            default_permissions: Option<OverrideField>,
            /// Permissions assigned based on role to this channel
            #[serde(
                default = "HashMap::<String, OverrideField>::new",
                skip_serializing_if = "HashMap::<String, OverrideField>::is_empty"
            )]
            role_permissions: HashMap<String, OverrideField>,
            /// Permissions for single members, applied after the roles (for
            /// example a ticket only its author and the staff can see)
            #[serde(
                default = "HashMap::<String, OverrideField>::new",
                skip_serializing_if = "HashMap::<String, OverrideField>::is_empty"
            )]
            member_permissions: HashMap<String, OverrideField>,

            /// Whether this channel is marked as not safe for work
            #[serde(skip_serializing_if = "crate::if_false", default)]
            nsfw: bool,

            /// Voice Information for when this channel is also a voice channel
            #[serde(skip_serializing_if = "Option::is_none")]
            voice: Option<VoiceInformation>,

            /// The channel's slowmode delay in seconds
            #[serde(skip_serializing_if = "Option::is_none")]
            slowmode: Option<u64>,

            /// Announcement channel: only people who can manage messages post
            #[serde(skip_serializing_if = "crate::if_false", default)]
            announcement: bool,

            /// Uses its category's default and role permissions instead of
            /// its own; per-member overrides still apply after them
            #[serde(skip_serializing_if = "crate::if_false", default)]
            permissions_synced: bool,

            /// The channel this thread belongs to (a thread uses its permissions)
            #[serde(skip_serializing_if = "Option::is_none", default)]
            parent: Option<String>,
            /// Thread state, when this channel is a thread
            #[serde(skip_serializing_if = "Option::is_none", default)]
            thread: Option<ThreadInformation>,
            /// Forum settings, when this channel is a forum (posts are threads)
            #[serde(skip_serializing_if = "Option::is_none", default)]
            forum: Option<ForumInformation>,
            /// Ticket state, when this channel is a member's ticket
            #[serde(skip_serializing_if = "Option::is_none", default)]
            ticket: Option<TicketInformation>,
            /// Quiet time after which new threads here archive themselves, in
            /// minutes (None: DEFAULT_AUTO_ARCHIVE)
            #[serde(skip_serializing_if = "Option::is_none", default)]
            default_auto_archive_minutes: Option<u32>,
        },
    }

    /// State of a thread
    #[derive(Default)]
    pub struct ThreadInformation {
        /// Who started it
        pub owner: String,
        /// Message it was started from
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub starter_message: Option<String>,
        /// Hidden from the active list; a new message reopens it
        #[serde(skip_serializing_if = "crate::if_false", default)]
        pub archived: bool,
        /// Only people who can manage messages write in it
        #[serde(skip_serializing_if = "crate::if_false", default)]
        pub locked: bool,
        /// Forum tags of this post
        #[serde(skip_serializing_if = "Vec::is_empty", default)]
        pub tags: Vec<String>,
        /// Messages sent in it
        #[serde(default)]
        pub message_count: u32,
        /// Only the people added to it (`member_permissions` of the thread
        /// itself) and those who can manage messages here see it. Set when it
        /// is made, never changed.
        #[serde(skip_serializing_if = "crate::if_false", default)]
        pub private: bool,
        /// Quiet time after which it archives itself, in minutes (None:
        /// DEFAULT_AUTO_ARCHIVE)
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub auto_archive_minutes: Option<u32>,
        /// When it archives itself (ms); moved by every message, absent while
        /// archived. A thread from before this field has none until its next
        /// message, so an update never archives old threads all at once.
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub archive_at: Option<i64>,
        /// Forum post kept at the top of its forum
        #[serde(skip_serializing_if = "crate::if_false", default)]
        pub pinned: bool,
    }

    /// State of a ticket
    #[derive(Default)]
    pub struct TicketInformation {
        /// The member who opened it
        pub opener: String,
        /// Its number in this server, from 1
        pub number: u32,
        /// Closed: the member no longer sees it; the staff can reopen it
        #[serde(skip_serializing_if = "crate::if_false", default)]
        pub closed: bool,
        /// Name of the ticket type it was opened as
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub kind: Option<String>,
        /// The staff member who took it
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub claimed_by: Option<String>,
        /// What its opener gave the help, 1 to 5
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub rating: Option<u8>,
    }

    /// Settings of a forum channel
    #[derive(Default)]
    pub struct ForumInformation {
        /// Tags posts can carry
        #[serde(skip_serializing_if = "Vec::is_empty", default)]
        pub tags: Vec<ForumTag>,
        /// Every post needs at least one tag
        #[serde(skip_serializing_if = "crate::if_false", default)]
        pub require_tag: bool,
    }

    /// A forum tag
    pub struct ForumTag {
        pub id: String,
        pub name: String,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub emoji: Option<String>,
    }

    #[derive(Default)]
    pub struct VoiceInformation {
        /// Maximium amount of users allowed in the voice channel at once
        #[serde(skip_serializing_if = "Option::is_none")]
        pub max_users: Option<usize>,
        /// Stage channel: speakers talk, the audience listens
        #[serde(skip_serializing_if = "crate::if_false", default)]
        pub stage: bool,
        /// Room maker: asking for a room here makes a temporary room
        #[serde(skip_serializing_if = "crate::if_false", default)]
        pub maker: bool,
        /// Temporary room: the member it was made for; removed when empty
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub temporary: Option<String>,
        /// Temporary room: only the people let in can join
        #[serde(skip_serializing_if = "crate::if_false", default)]
        pub locked: bool,
        /// Temporary room: only the people let in can see it
        #[serde(skip_serializing_if = "crate::if_false", default)]
        pub hidden: bool,
        /// Room maker: how its rooms are named (`{name}` = the member)
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub room_name: Option<String>,
        /// The linked text channel shown beside the call; none: the room's
        /// own messages
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub chat: Option<String>,
    }
);

auto_derived!(
    #[derive(Default)]
    pub struct PartialChannel {
        #[serde(skip_serializing_if = "Option::is_none")]
        pub name: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub owner: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub description: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub icon: Option<File>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub nsfw: Option<bool>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub active: Option<bool>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub permissions: Option<i64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub role_permissions: Option<HashMap<String, OverrideField>>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub member_permissions: Option<HashMap<String, OverrideField>>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub default_permissions: Option<OverrideField>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub last_message_id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub voice: Option<VoiceInformation>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub slowmode: Option<u64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub announcement: Option<bool>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub permissions_synced: Option<bool>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub thread: Option<ThreadInformation>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub forum: Option<ForumInformation>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub ticket: Option<TicketInformation>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub request_spam: Option<bool>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub default_auto_archive_minutes: Option<u32>,
    }

    /// Optional fields on channel object
    pub enum FieldsChannel {
        Description,
        Icon,
        DefaultPermissions,
        Voice,
        Slowmode,
        RequestFor,
        RequestSpam,
    }
);

/// Voice information as a client may set it: `temporary` is the server's to
/// set, a stage is never a room maker, and the linked chat is checked only
/// when a room is edited
fn client_voice(voice: v0::VoiceInformation) -> VoiceInformation {
    let mut voice: VoiceInformation = voice.into();
    voice.temporary = None;
    voice.chat = None;
    voice.locked = false;
    voice.hidden = false;
    if voice.stage {
        voice.maker = false;
    }
    voice.room_name = voice
        .room_name
        .map(|name| name.trim().to_string())
        .filter(|name| voice.maker && !name.is_empty());
    voice
}

/// Every voice room of a server whose chat is `deleted` gets no chat again,
/// published as a `ChannelUpdate` with its voice information without `chat`
async fn clear_voice_chat_links(db: &Database, server: &str, deleted: &str) -> Result<()> {
    let server = match db.fetch_server(server).await {
        Ok(server) => server,
        // the server itself is going away
        Err(_) => return Ok(()),
    };
    for mut room in db.fetch_channels(&server.channels).await? {
        let Some(voice) = room.voice() else {
            continue;
        };
        if voice.chat.as_deref() != Some(deleted) {
            continue;
        }
        let mut voice = voice.into_owned();
        voice.chat = None;
        room.update(
            db,
            PartialChannel {
                voice: Some(voice),
                ..Default::default()
            },
            vec![],
        )
        .await?;
    }
    Ok(())
}

#[allow(clippy::disallowed_methods)]
impl Channel {
    /* /// Create a channel
    pub async fn create(&self, db: &Database) -> Result<()> {
        db.insert_channel(self).await?;

        let event = EventV1::ChannelCreate(self.clone().into());
        match self {
            Self::SavedMessages { user, .. } => event.private(user.clone()).await,
            Self::DirectMessage { recipients, .. } | Self::Group { recipients, .. } => {
                for recipient in recipients {
                    event.clone().private(recipient.clone()).await;
                }
            }
            Self::TextChannel { server, .. } | Self::VoiceChannel { server, .. } => {
                event.p(server.clone()).await;
            }
        }

        Ok(())
    }*/

    /// A server channel, not saved yet
    pub fn build_server_channel(
        server: &str,
        id: String,
        data: v0::DataCreateServerChannel,
        default_permissions: Option<OverrideField>,
        permissions_synced: bool,
    ) -> Channel {
        match data.channel_type {
            v0::LegacyServerChannelType::Text => Channel::TextChannel {
                id: id.clone(),
                server: server.to_owned(),
                name: data.name,
                description: data.description,
                icon: None,
                last_message_id: None,
                default_permissions,
                role_permissions: HashMap::new(),
                member_permissions: HashMap::new(),
                nsfw: data.nsfw.unwrap_or(false),
                voice: data.voice.map(client_voice),
                slowmode: None,
                announcement: data.announcement.unwrap_or(false),
                permissions_synced,
                parent: None,
                thread: None,
                forum: None,
                ticket: None,
                default_auto_archive_minutes: None,
            },
            v0::LegacyServerChannelType::Voice => Channel::TextChannel {
                id: id.clone(),
                server: server.to_owned(),
                name: data.name,
                description: data.description,
                icon: None,
                last_message_id: None,
                default_permissions,
                role_permissions: HashMap::new(),
                member_permissions: HashMap::new(),
                nsfw: data.nsfw.unwrap_or(false),
                voice: Some(client_voice(data.voice.unwrap_or_default())),
                slowmode: None,
                announcement: false,
                permissions_synced,
                parent: None,
                thread: None,
                forum: None,
                ticket: None,
                default_auto_archive_minutes: None,
            },
            v0::LegacyServerChannelType::Forum => Channel::TextChannel {
                id: id.clone(),
                server: server.to_owned(),
                name: data.name,
                description: data.description,
                icon: None,
                last_message_id: None,
                default_permissions,
                role_permissions: HashMap::new(),
                member_permissions: HashMap::new(),
                nsfw: data.nsfw.unwrap_or(false),
                voice: None,
                slowmode: None,
                announcement: false,
                permissions_synced,
                parent: None,
                thread: None,
                forum: Some(ForumInformation::default()),
                ticket: None,
                default_auto_archive_minutes: None,
            },
        }
    }

    /// Create a new server channel
    pub async fn create_server_channel(
        db: &Database,
        server: &mut Server,
        data: v0::DataCreateServerChannel,
        update_server: bool,
    ) -> Result<Channel> {
        let config = config().await;
        // a category the server doesn't have is refused before anything is made
        let category = data.category.clone();
        if let Some(category) = &category {
            let exists = server
                .categories
                .as_ref()
                .is_some_and(|categories| categories.iter().any(|c| &c.id == category));
            if !exists {
                return Err(create_error!(NotFound));
            }
            // a category holds at most `category_channels`
            let max = config.features.limits.global.category_channels;
            let held = server
                .categories
                .as_ref()
                .and_then(|categories| categories.iter().find(|c| &c.id == category))
                .map_or(0, |c| c.channels.len());
            if max > 0 && held >= max {
                return Err(create_error!(TooManyCategoryChannels { max }));
            }
        }
        if server.channels.len() > config.features.limits.global.server_channels {
            return Err(create_error!(TooManyChannels {
                max: config.features.limits.global.server_channels,
            }));
        };

        let id = ulid::Ulid::new().to_string();
        // a private channel starts hidden from @everyone
        let default_permissions = data.private.unwrap_or(false).then_some(OverrideField {
            a: 0,
            d: ChannelPermission::ViewChannel as i64,
        });
        // a channel made in a category follows its permissions, unless it
        // starts private with its own
        let permissions_synced = category.is_some() && default_permissions.is_none();
        let channel = Channel::build_server_channel(
            &server.id,
            id.clone(),
            data,
            default_permissions,
            permissions_synced,
        );

        db.insert_channel(&channel).await?;

        if update_server {
            server
                .update(
                    db,
                    PartialServer {
                        channels: Some([server.channels.clone(), [id.clone()].into()].concat()),
                        categories: category.map(|category| {
                            let mut categories = server.categories.clone().unwrap_or_default();
                            if let Some(entry) = categories.iter_mut().find(|c| c.id == category) {
                                entry.channels.push(id.clone());
                            }
                            categories
                        }),
                        ..Default::default()
                    },
                    vec![],
                )
                .await?;

            EventV1::ChannelCreate(channel.clone().into())
                .p(server.id.clone())
                .await;
        }

        Ok(channel)
    }

    /// Create a group
    pub async fn create_group(
        db: &Database,
        mut data: v0::DataCreateGroup,
        owner_id: String,
    ) -> Result<Channel> {
        data.users.insert(owner_id.to_string());

        let config = config().await;
        if data.users.len() > config.features.limits.global.group_size {
            return Err(create_error!(GroupTooLarge {
                max: config.features.limits.global.group_size,
            }));
        }

        let id = ulid::Ulid::new().to_string();

        let icon = if let Some(icon_id) = data.icon {
            Some(File::use_channel_icon(db, &icon_id, &id, &owner_id).await?)
        } else {
            None
        };

        let recipients = data.users.into_iter().collect::<Vec<String>>();
        let channel = Channel::Group {
            id,

            name: data.name,
            owner: owner_id,
            description: data.description,
            recipients: recipients.clone(),

            icon,
            last_message_id: None,

            permissions: None,

            nsfw: data.nsfw.unwrap_or(false),
        };

        db.insert_channel(&channel).await?;

        EventV1::ChannelCreate(channel.clone().into())
            .p_broadcast(recipients)
            .await;

        Ok(channel)
    }

    /// Create a DM (or return the existing one / saved messages)
    pub async fn create_dm(db: &Database, user_a: &User, user_b: &User) -> Result<Channel> {
        Channel::create_dm_with_request(db, user_a, user_b, None).await
    }

    /// [`Channel::create_dm`]; a new conversation is a message request for
    /// `request_for` (an existing one is returned as it is)
    pub async fn create_dm_with_request(
        db: &Database,
        user_a: &User,
        user_b: &User,
        request_for: Option<String>,
    ) -> Result<Channel> {
        Channel::create_dm_request(db, user_a, user_b, request_for, false).await
    }

    /// [`Channel::create_dm_with_request`]; `request_spam` puts a new
    /// request in the recipient's Spam folder
    pub async fn create_dm_request(
        db: &Database,
        user_a: &User,
        user_b: &User,
        request_for: Option<String>,
        request_spam: bool,
    ) -> Result<Channel> {
        // Try to find existing channel
        if let Ok(channel) = db.find_direct_message_channel(&user_a.id, &user_b.id).await {
            Ok(channel)
        } else {
            let channel = if user_a.id == user_b.id {
                // Create a new saved messages channel
                Channel::SavedMessages {
                    id: Ulid::new().to_string(),
                    user: user_a.id.to_string(),
                }
            } else {
                // Create a new DM channel
                Channel::DirectMessage {
                    id: Ulid::new().to_string(),
                    active: true, // show by default
                    recipients: vec![user_a.id.clone(), user_b.id.clone()],
                    last_message_id: None,
                    started_by: vec![],
                    stopped_by: vec![],
                    request_spam: request_spam && request_for.is_some(),
                    request_for,
                }
            };

            db.insert_channel(&channel).await?;

            if let Channel::DirectMessage { .. } = &channel {
                // a person opening a conversation with a bot: the bot hears
                // of it only when they start it (util::bot_dms)
                let quiet_bot = user_a.bot.is_none()
                    && user_b.bot.is_some()
                    && crate::util::bot_dms::enabled().await;
                let told = if quiet_bot {
                    vec![user_a.id.clone()]
                } else {
                    vec![user_a.id.clone(), user_b.id.clone()]
                };
                EventV1::ChannelCreate(channel.clone().into())
                    .p_broadcast(told)
                    .await;
            };

            Ok(channel)
        }
    }

    /// Add user to a group
    pub async fn add_user_to_group(
        &mut self,
        db: &Database,
        amqp: &AMQP,
        user: &User,
        by_id: &str,
    ) -> Result<()> {
        if let Channel::Group { recipients, .. } = self {
            if recipients.contains(&String::from(&user.id)) {
                return Err(create_error!(AlreadyInGroup));
            }

            let config = config().await;
            if recipients.len() >= config.features.limits.global.group_size {
                return Err(create_error!(GroupTooLarge {
                    max: config.features.limits.global.group_size
                }));
            }

            recipients.push(String::from(&user.id));
        }

        match &self {
            Channel::Group { id, .. } => {
                db.add_user_to_group(id, &user.id).await?;

                EventV1::ChannelGroupJoin {
                    id: id.to_string(),
                    user: user.id.to_string(),
                }
                .p(id.to_string())
                .await;

                SystemMessage::UserAdded {
                    id: user.id.to_string(),
                    by: by_id.to_string(),
                }
                .into_message(id.to_string())
                .send(
                    db,
                    Some(amqp),
                    MessageAuthor::System {
                        username: &user.username,
                        avatar: user.avatar.as_ref().map(|file| file.id.as_ref()),
                    },
                    None,
                    None,
                    self,
                    false,
                )
                .await
                .ok();

                EventV1::ChannelCreate(self.clone().into())
                    .p(user.id.to_string())
                    .await;

                Ok(())
            }
            _ => Err(create_error!(InvalidOperation)),
        }
    }

    /// Map out whether it is a direct DM
    pub fn is_direct_dm(&self) -> bool {
        matches!(self, Channel::DirectMessage { .. })
    }

    /// Check whether has a user as a recipient
    pub fn contains_user(&self, user_id: &str) -> bool {
        match self {
            Channel::Group { recipients, .. } | Channel::DirectMessage { recipients, .. } => {
                recipients.iter().any(|recipient| recipient == user_id)
            }
            Channel::SavedMessages { user, .. } => user == user_id,
            _ => false,
        }
    }

    /// Get list of recipients
    pub fn users(&self) -> Result<Vec<String>> {
        match self {
            Channel::Group { recipients, .. } | Channel::DirectMessage { recipients, .. } => {
                Ok(recipients.to_owned())
            }
            _ => Err(create_error!(NotFound)),
        }
    }

    /// Clone this channel's id
    pub fn id(&self) -> &str {
        match self {
            Channel::DirectMessage { id, .. }
            | Channel::Group { id, .. }
            | Channel::SavedMessages { id, .. }
            | Channel::TextChannel { id, .. } => id,
        }
    }

    /// Clone this channel's server id
    pub fn server(&self) -> Option<&str> {
        match self {
            Channel::TextChannel { server, .. } => Some(server),
            _ => None,
        }
    }

    /// The category whose permissions this channel follows, when it is
    /// synced with one
    pub fn synced_category<'a>(&self, server: &'a Server) -> Option<&'a Category> {
        match self {
            Channel::TextChannel {
                id,
                permissions_synced: true,
                ..
            } => server
                .categories
                .as_ref()?
                .iter()
                .find(|category| category.channels.contains(id)),
            _ => None,
        }
    }

    /// The default and role overrides that apply in this server channel:
    /// its category's when it is synced with one, otherwise its own
    pub fn effective_overrides<'a>(
        &'a self,
        server: Option<&'a Server>,
    ) -> Option<(Option<OverrideField>, &'a HashMap<String, OverrideField>)> {
        let Channel::TextChannel {
            default_permissions,
            role_permissions,
            ..
        } = self
        else {
            return None;
        };
        if let Some(category) = server.and_then(|server| self.synced_category(server)) {
            return Some((category.default_permissions, &category.role_permissions));
        }
        Some((*default_permissions, role_permissions))
    }

    /// Stop following the category before the channel's own permissions
    /// are edited. The channel first takes a copy of the category's
    /// overrides, so the edit itself gives or takes nobody's access.
    pub async fn unsync_permissions(&mut self, db: &Database, server: &Server) -> Result<()> {
        if !matches!(
            self,
            Channel::TextChannel {
                permissions_synced: true,
                ..
            }
        ) {
            return Ok(());
        }
        let (default_permissions, role_permissions) = match self.synced_category(server) {
            Some(category) => (category.default_permissions, category.role_permissions.clone()),
            None => (None, HashMap::new()),
        };
        let remove = if default_permissions.is_none() {
            vec![FieldsChannel::DefaultPermissions]
        } else {
            vec![]
        };
        self.update(
            db,
            PartialChannel {
                permissions_synced: Some(false),
                default_permissions,
                role_permissions: Some(role_permissions),
                ..Default::default()
            },
            remove,
        )
        .await
    }

    /// Called when this channel's place in the server's categories changes
    /// (moved, or its category deleted), before the server is saved:
    /// `server` is the server as stored, `destination` the category the
    /// channel lands in. Moving never changes who can see a channel. When
    /// the destination says exactly what applies to the channel now, the
    /// channel follows it; otherwise a channel that followed its old
    /// category keeps a copy of what it had and stops following.
    pub async fn settle_permissions(
        &mut self,
        db: &Database,
        server: &Server,
        destination: Option<&Category>,
    ) -> Result<()> {
        fn tidy(
            default: Option<OverrideField>,
            roles: &HashMap<String, OverrideField>,
        ) -> (Option<OverrideField>, HashMap<String, OverrideField>) {
            (
                default.filter(|value| value.a != 0 || value.d != 0),
                roles
                    .iter()
                    .filter(|(_, value)| value.a != 0 || value.d != 0)
                    .map(|(id, value)| (id.clone(), *value))
                    .collect(),
            )
        }

        let Channel::TextChannel {
            permissions_synced, ..
        } = self
        else {
            return Ok(());
        };
        let synced = *permissions_synced;
        let Some((default, roles)) = self.effective_overrides(Some(server)) else {
            return Ok(());
        };
        let current = tidy(default, roles);

        if let Some(category) = destination {
            if tidy(category.default_permissions, &category.role_permissions) == current {
                return if synced {
                    Ok(())
                } else {
                    self.sync_permissions(db).await
                };
            }
        }
        if !synced {
            return Ok(());
        }

        let (default_permissions, role_permissions) = current;
        let remove = if default_permissions.is_none() {
            vec![FieldsChannel::DefaultPermissions]
        } else {
            vec![]
        };
        self.update(
            db,
            PartialChannel {
                permissions_synced: Some(false),
                default_permissions,
                role_permissions: Some(role_permissions),
                ..Default::default()
            },
            remove,
        )
        .await
    }

    /// Follow the category's permissions again; the channel's own default
    /// and role overrides are cleared (per-member overrides stay)
    pub async fn sync_permissions(&mut self, db: &Database) -> Result<()> {
        if !matches!(self, Channel::TextChannel { .. }) {
            return Err(create_error!(InvalidOperation));
        }
        self.update(
            db,
            PartialChannel {
                permissions_synced: Some(true),
                role_permissions: Some(HashMap::new()),
                ..Default::default()
            },
            vec![FieldsChannel::DefaultPermissions],
        )
        .await
    }

    /// Whether this is a private thread
    pub fn is_private_thread(&self) -> bool {
        matches!(self, Channel::TextChannel { thread: Some(thread), .. } if thread.private)
    }

    /// The people added to a private thread: the ones its own overrides let
    /// see it
    pub fn private_thread_members(&self) -> Vec<String> {
        match self {
            Channel::TextChannel {
                thread: Some(thread),
                member_permissions,
                ..
            } if thread.private => member_permissions
                .iter()
                .filter(|(_, field)| field.a & ChannelPermission::ViewChannel as i64 != 0)
                .map(|(user, _)| user.clone())
                .collect(),
            _ => vec![],
        }
    }

    /// Whether this thread is closed to `user` as far as its own people go: a
    /// private one they were not added to. Who can manage messages in the
    /// parent still gets in; the permission calculators add that.
    pub fn private_thread_excludes(&self, user: &str) -> bool {
        match self {
            Channel::TextChannel {
                thread: Some(thread),
                member_permissions,
                ..
            } if thread.private => member_permissions
                .get(user)
                .is_none_or(|field| field.a & ChannelPermission::ViewChannel as i64 == 0),
            _ => false,
        }
    }

    /// Gets this channel's voice information
    pub fn voice(&self) -> Option<Cow<VoiceInformation>> {
        match self {
            Self::DirectMessage { .. } | Self::Group { .. } => {
                Some(Cow::Owned(VoiceInformation::default()))
            }
            Self::TextChannel {
                voice: Some(voice), ..
            } => Some(Cow::Borrowed(voice)),
            _ => None,
        }
    }

    /// Set role permission on a channel
    pub async fn set_role_permission(
        &mut self,
        db: &Database,
        role_id: &str,
        permissions: OverrideField,
    ) -> Result<()> {
        match self {
            Channel::TextChannel {
                id,
                server,
                role_permissions,
                ..
            } => {
                db.set_channel_role_permission(id, role_id, permissions)
                    .await?;

                role_permissions.insert(role_id.to_string(), permissions);

                let event = EventV1::ChannelUpdate {
                    id: id.clone(),
                    data: PartialChannel {
                        role_permissions: Some(role_permissions.clone()),
                        ..Default::default()
                    }
                    .into(),
                    clear: vec![],
                };

                // Members who cannot see the channel are not subscribed to it,
                // so they also need the server copy to pick up a grant.
                event.clone().p(server.clone()).await;
                event.p(id.clone()).await;

                Ok(())
            }
            _ => Err(create_error!(InvalidOperation)),
        }
    }

    /// Set one member's permissions on a channel; an empty override removes it
    pub async fn set_member_permission(
        &mut self,
        db: &Database,
        user_id: &str,
        permissions: OverrideField,
    ) -> Result<()> {
        match self {
            Channel::TextChannel {
                id,
                server,
                member_permissions,
                thread,
                ..
            } => {
                let empty = permissions.a == 0 && permissions.d == 0;
                // one entry in the database, not the whole map: two changes
                // at once must not bring back somebody just taken out
                let saved = db
                    .set_channel_member_permission(id, user_id, (!empty).then_some(permissions))
                    .await?;
                if let Channel::TextChannel {
                    member_permissions: now,
                    ..
                } = saved
                {
                    *member_permissions = now;
                }

                let event = EventV1::ChannelUpdate {
                    id: id.clone(),
                    data: PartialChannel {
                        member_permissions: Some(member_permissions.clone()),
                        ..Default::default()
                    }
                    .into(),
                    clear: vec![],
                };
                // as for roles: someone who couldn't see the channel isn't
                // subscribed to it yet, so another copy reaches them. The
                // people of a private thread are nobody else's business: that
                // copy goes to the one person, not to the server
                if thread.as_ref().is_some_and(|thread| thread.private) {
                    event.clone().private(user_id.to_string()).await;
                } else {
                    event.clone().p(server.clone()).await;
                }
                event.p(id.clone()).await;

                Ok(())
            }
            _ => Err(create_error!(InvalidOperation)),
        }
    }

    /// Update channel data
    pub async fn update(
        &mut self,
        db: &Database,
        partial: PartialChannel,
        remove: Vec<FieldsChannel>,
    ) -> Result<()> {
        for field in &remove {
            self.remove_field(field);
        }

        self.apply_options(partial.clone());

        let id = self.id().to_string();
        db.update_channel(&id, &partial, remove.clone()).await?;

        let permissions_changed = partial.default_permissions.is_some()
            || partial.role_permissions.is_some()
            || partial.permissions_synced.is_some()
            || remove.contains(&FieldsChannel::DefaultPermissions);

        let event = EventV1::ChannelUpdate {
            id: id.clone(),
            data: partial.into(),
            clear: remove.into_iter().map(|v| v.into()).collect(),
        };

        // As in set_role_permission: members who cannot see the channel need
        // the server copy to pick up a change that lets them in.
        if permissions_changed {
            if let Some(server) = self.server() {
                event.clone().p(server.to_string()).await;
            }
        }

        event.p(id).await;

        Ok(())
    }

    /// Remove a field from Channel object
    pub fn remove_field(&mut self, field: &FieldsChannel) {
        match field {
            FieldsChannel::Description => match self {
                Self::Group { description, .. } | Self::TextChannel { description, .. } => {
                    description.take();
                }
                _ => {}
            },
            FieldsChannel::Icon => match self {
                Self::Group { icon, .. } | Self::TextChannel { icon, .. } => {
                    icon.take();
                }
                _ => {}
            },
            FieldsChannel::DefaultPermissions => match self {
                Self::TextChannel {
                    default_permissions,
                    ..
                } => {
                    default_permissions.take();
                }
                _ => {}
            },
            FieldsChannel::Voice => match self {
                Self::TextChannel { voice, .. } => {
                    voice.take();
                }
                _ => {}
            },
            FieldsChannel::Slowmode => match self {
                Self::TextChannel { slowmode, .. } => {
                    slowmode.take();
                }
                _ => {}
            },
            FieldsChannel::RequestFor => {
                if let Self::DirectMessage { request_for, .. } = self {
                    request_for.take();
                }
            }
            FieldsChannel::RequestSpam => {
                if let Self::DirectMessage { request_spam, .. } = self {
                    *request_spam = false;
                }
            }
        }
    }

    /// Remove multiple fields from Channel object
    pub fn remove_fields(&mut self, partial: Vec<FieldsChannel>) {
        for field in partial {
            self.remove_field(&field)
        }
    }

    /// Apply partial channel to channel
    #[allow(deprecated)]
    pub fn apply_options(&mut self, partial: PartialChannel) {
        match self {
            Self::SavedMessages { .. } => {}
            Self::DirectMessage {
                active,
                request_spam,
                ..
            } => {
                if let Some(v) = partial.active {
                    *active = v;
                }
                if let Some(v) = partial.request_spam {
                    *request_spam = v;
                }
            }
            Self::Group {
                name,
                owner,
                description,
                icon,
                nsfw,
                permissions,
                ..
            } => {
                if let Some(v) = partial.name {
                    *name = v;
                }

                if let Some(v) = partial.owner {
                    *owner = v;
                }

                if let Some(v) = partial.description {
                    description.replace(v);
                }

                if let Some(v) = partial.icon {
                    icon.replace(v);
                }

                if let Some(v) = partial.nsfw {
                    *nsfw = v;
                }

                if let Some(v) = partial.permissions {
                    permissions.replace(v);
                }
            }
            Self::TextChannel {
                name,
                description,
                icon,
                nsfw,
                default_permissions,
                role_permissions,
                member_permissions,
                voice,
                announcement,
                permissions_synced,
                thread,
                forum,
                ticket,
                default_auto_archive_minutes,
                ..
            } => {
                if let Some(v) = partial.default_auto_archive_minutes {
                    default_auto_archive_minutes.replace(v);
                }

                if let Some(v) = partial.ticket {
                    ticket.replace(v);
                }

                if let Some(v) = partial.permissions_synced {
                    *permissions_synced = v;
                }

                if let Some(v) = partial.thread {
                    thread.replace(v);
                }

                if let Some(v) = partial.forum {
                    forum.replace(v);
                }

                if let Some(v) = partial.name {
                    *name = v;
                }

                if let Some(v) = partial.description {
                    description.replace(v);
                }

                if let Some(v) = partial.icon {
                    icon.replace(v);
                }

                if let Some(v) = partial.nsfw {
                    *nsfw = v;
                }

                if let Some(v) = partial.role_permissions {
                    *role_permissions = v;
                }

                if let Some(v) = partial.member_permissions {
                    *member_permissions = v;
                }

                if let Some(v) = partial.default_permissions {
                    default_permissions.replace(v);
                }

                if let Some(v) = partial.voice {
                    voice.replace(v);
                }

                if let Some(v) = partial.announcement {
                    *announcement = v;
                }
            }
        }
    }

    /// Generates a PartialChannel containing the data which has changed in an update
    pub fn generate_diff(
        &self,
        partial: &PartialChannel,
        remove: &[FieldsChannel],
    ) -> PartialChannel {
        let mut before = PartialChannel::default();

        match self {
            Channel::SavedMessages { .. } => {}
            Channel::DirectMessage {
                active,
                last_message_id,
                ..
            } => {
                if partial.active.is_some() {
                    before.active = Some(*active);
                };

                if partial.last_message_id.is_some() {
                    before.last_message_id = last_message_id.clone()
                };
            }
            Channel::Group {
                name,
                owner,
                description,
                icon,
                last_message_id,
                permissions,
                nsfw,
                ..
            } => {
                if partial.name.is_some() {
                    before.name = Some(name.clone());
                };

                if partial.owner.is_some() {
                    before.owner = Some(owner.clone());
                };

                if partial.description.is_some() || remove.contains(&FieldsChannel::Description) {
                    before.description = description.clone();
                };

                if partial.icon.is_some() || remove.contains(&FieldsChannel::Icon) {
                    before.icon = icon.clone();
                };

                if partial.last_message_id.is_some() {
                    before.last_message_id = last_message_id.clone()
                };

                if partial.permissions.is_some() {
                    before.permissions = *permissions;
                };

                if partial.nsfw.is_some() {
                    before.nsfw = Some(*nsfw);
                };
            }
            Channel::TextChannel {
                name,
                description,
                icon,
                last_message_id,
                default_permissions,
                role_permissions,
                member_permissions,
                nsfw,
                voice,
                slowmode,
                announcement,
                default_auto_archive_minutes,
                ..
            } => {
                if partial.default_auto_archive_minutes.is_some() {
                    before.default_auto_archive_minutes = *default_auto_archive_minutes;
                }

                if partial.name.is_some() {
                    before.name = Some(name.clone());
                };

                if partial.description.is_some() || remove.contains(&FieldsChannel::Description) {
                    before.description = description.clone();
                };

                if partial.icon.is_some() || remove.contains(&FieldsChannel::Icon) {
                    before.icon = icon.clone();
                };

                if partial.last_message_id.is_some() {
                    before.last_message_id = last_message_id.clone()
                };

                if partial.default_permissions.is_some()
                    || remove.contains(&FieldsChannel::DefaultPermissions)
                {
                    before.default_permissions = *default_permissions;
                };

                if partial.member_permissions.is_some() {
                    before.member_permissions = Some(member_permissions.clone());
                }

                if partial.role_permissions.is_some() {
                    before.role_permissions = Some(role_permissions.clone());
                };

                if partial.nsfw.is_some() {
                    before.nsfw = Some(*nsfw);
                };

                if partial.voice.is_some() || remove.contains(&FieldsChannel::Voice) {
                    before.voice = voice.clone();
                };

                if partial.slowmode.is_some() {
                    before.slowmode = *slowmode;
                }

                if partial.announcement.is_some() {
                    before.announcement = Some(*announcement);
                }
            }
        }

        before
    }

    /// Acknowledge a message
    pub async fn ack(&self, user: &str, message: &str, amqp: &AMQP) -> Result<()> {
        EventV1::ChannelAck {
            id: self.id().to_string(),
            user: user.to_string(),
            message_id: message.to_string(),
        }
        .p(user.to_string())
        .await;

        crate::util::acker::ack_channel(user, self.id(), message, amqp).await
    }

    /// Remove user from a group
    pub async fn remove_user_from_group(
        &self,
        db: &Database,
        amqp: &AMQP,
        user: &User,
        by_id: Option<&str>,
        silent: bool,
    ) -> Result<()> {
        match &self {
            Channel::Group {
                id,
                name,
                owner,
                recipients,
                ..
            } => {
                if &user.id == owner {
                    if let Some(new_owner) = recipients.iter().find(|x| *x != &user.id) {
                        db.update_channel(
                            id,
                            &PartialChannel {
                                owner: Some(new_owner.into()),
                                ..Default::default()
                            },
                            vec![],
                        )
                        .await?;

                        SystemMessage::ChannelOwnershipChanged {
                            from: owner.to_string(),
                            to: new_owner.to_string(),
                        }
                        .into_message(id.to_string())
                        .send(
                            db,
                            Some(amqp),
                            MessageAuthor::System {
                                username: name,
                                avatar: None,
                            },
                            None,
                            None,
                            self,
                            false,
                        )
                        .await
                        .ok();
                    } else {
                        return self.delete(db).await;
                    }
                }

                db.remove_user_from_group(id, &user.id).await?;
                #[cfg(feature = "voice")]
                if let Err(error) = crate::voice::leave_activity_in(std::slice::from_ref(id), &user.id).await {
                    log::warn!("still in the activity of a group they left: {error:?}");
                }

                EventV1::ChannelGroupLeave {
                    id: id.to_string(),
                    user: user.id.to_string(),
                }
                .p(id.to_string())
                .await;

                if !silent {
                    if let Some(by) = by_id {
                        SystemMessage::UserRemove {
                            id: user.id.to_string(),
                            by: by.to_string(),
                        }
                    } else {
                        SystemMessage::UserLeft {
                            id: user.id.to_string(),
                        }
                    }
                    .into_message(id.to_string())
                    .send(
                        db,
                        Some(amqp),
                        MessageAuthor::System {
                            username: &user.username,
                            avatar: user.avatar.as_ref().map(|file| file.id.as_ref()),
                        },
                        None,
                        None,
                        self,
                        false,
                    )
                    .await
                    .ok();
                }

                Ok(())
            }

            _ => Err(create_error!(InvalidOperation)),
        }
    }

    /// Delete a channel
    pub async fn delete(&self, db: &Database) -> Result<()> {
        // what runs in the room is over at once, whatever LiveKit says
        #[cfg(feature = "voice")]
        if let Err(error) = crate::voice::end_all_in(&[self.id().to_string()]).await {
            log::error!("ending the activity of room {}: {error:?}", self.id());
        }
        // a channel's threads (and forum posts) go with it
        if let Channel::TextChannel { parent: None, .. } = self {
            for archived in [false, true] {
                loop {
                    let threads = db.fetch_threads(self.id(), archived, None, 100, None).await?;
                    if threads.is_empty() {
                        break;
                    }
                    for thread in threads {
                        db.delete_channel(&thread).await?;
                        let id = thread.id().to_string();
                        told(EventV1::ChannelDelete { id: id.clone() }.p(id)).await;
                    }
                }
            }
        }

        // command permission rules about this channel go too
        if let Channel::TextChannel {
            server,
            parent: None,
            ..
        } = self
        {
            db.remove_command_permission_target(
                server,
                revolt_models::v0::CommandPermissionType::Channel,
                self.id(),
            )
            .await?;
        }

        // voice rooms that show this channel beside the call go back to
        // their own messages
        if let Channel::TextChannel {
            server,
            voice: None,
            parent: None,
            ..
        } = self
        {
            if let Err(error) = clear_voice_chat_links(db, server, self.id()).await {
                log::error!(
                    "clearing the voice rooms' chat after deleting {}: {error:?}",
                    self.id()
                );
            }
        }

        // an encrypted chat's group, commits, Welcomes and archive entries
        if matches!(self, Channel::DirectMessage { .. } | Channel::Group { .. }) {
            db.delete_e2ee_channel(self.id()).await?;
        }

        // TODO: missing functionality:
        // - group invites
        db.delete_channel(self).await?;
        // only now: an event that cannot be sent must not keep the room
        let id = self.id().to_string();
        told(EventV1::ChannelDelete { id: id.clone() }.p(id)).await;
        Ok(())
    }
}

#[cfg(feature = "mongodb")]
impl IntoDocumentPath for FieldsChannel {
    fn as_path(&self) -> Option<&'static str> {
        Some(match self {
            FieldsChannel::Description => "description",
            FieldsChannel::Icon => "icon",
            FieldsChannel::DefaultPermissions => "default_permissions",
            FieldsChannel::Voice => "voice",
            FieldsChannel::Slowmode => "slowmode",
            FieldsChannel::RequestFor => "request_for",
            FieldsChannel::RequestSpam => "request_spam",
        })
    }
}

#[cfg(test)]
mod tests {
    use revolt_permissions::{calculate_channel_permissions, ChannelPermission};
    use lapin::{ExchangeKind, options::ExchangeDeclareOptions, types::FieldTable};
    use crate::{fixture, util::permissions::DatabasePermissionQuery};

    #[tokio::test]
    async fn permissions_group_channel() {
        database_test!(|db| async move {
            fixture!(db, "group_with_members",
                owner user 0
                member1 user 1
                member2 user 2
                channel channel 3);

            let mut query = DatabasePermissionQuery::new(&db, &owner).channel(&channel);
            assert!(calculate_channel_permissions(&mut query)
                .await
                .has_channel_permission(ChannelPermission::SendMessage));

            let mut query = DatabasePermissionQuery::new(&db, &member1).channel(&channel);
            assert!(calculate_channel_permissions(&mut query)
                .await
                .has_channel_permission(ChannelPermission::SendMessage));

            let mut query = DatabasePermissionQuery::new(&db, &member2).channel(&channel);
            assert!(!calculate_channel_permissions(&mut query)
                .await
                .has_channel_permission(ChannelPermission::SendMessage));
        });
    }

    #[tokio::test]
    async fn permissions_text_channel() {
        database_test!(|db| async move {
            fixture!(db, "server_with_roles",
                owner user 0
                moderator user 1
                user user 2
                channel channel 3);

            let mut query = DatabasePermissionQuery::new(&db, &owner).channel(&channel);
            assert!(calculate_channel_permissions(&mut query)
                .await
                .has_channel_permission(ChannelPermission::SendMessage));

            let mut query = DatabasePermissionQuery::new(&db, &moderator).channel(&channel);
            assert!(calculate_channel_permissions(&mut query)
                .await
                .has_channel_permission(ChannelPermission::SendMessage));

            let mut query = DatabasePermissionQuery::new(&db, &user).channel(&channel);
            assert!(!calculate_channel_permissions(&mut query)
                .await
                .has_channel_permission(ChannelPermission::SendMessage));
        });
    }

    /// Account deletion leaves every group through a plain cursor, over
    /// more than one batch, on a standalone MongoDB too (K20, fix A); the
    /// members of a server are read the same way
    #[tokio::test]
    async fn leaving_every_group_and_reading_all_members_need_no_transaction() {
        database_test!(|db| async move {
            fixture!(db, "server_with_roles",
                owner user 0
                moderator user 1
                user user 2
                channel channel 3);

            for i in 0..150 {
                let group = crate::Channel::Group {
                    id: format!("G{i:025}"),
                    name: "Trip".to_string(),
                    owner: moderator.id.clone(),
                    description: None,
                    recipients: vec![moderator.id.clone(), owner.id.clone()],
                    icon: None,
                    last_message_id: None,
                    permissions: None,
                    nsfw: false,
                };
                db.insert_channel(&group).await.unwrap();
            }

            let mut groups = db.find_group_message_channels(&owner.id).await.unwrap();
            let mut seen = 0;
            while let Some(batch) = groups.next_n(100).await.unwrap() {
                seen += batch.len();
            }
            assert_eq!(seen, 150);

            owner.remove_from_all_groups(&db).await.unwrap();
            let mut groups = db.find_group_message_channels(&owner.id).await.unwrap();
            assert!(groups.next_n(100).await.unwrap().is_none());
            // safe to run again
            owner.remove_from_all_groups(&db).await.unwrap();
            let mut groups = db.find_group_message_channels(&moderator.id).await.unwrap();
            let mut left = 0;
            while let Some(batch) = groups.next_n(100).await.unwrap() {
                left += batch.len();
            }
            assert_eq!(left, 150);

            let server = channel.server().unwrap().to_string();
            let mut members = db.fetch_all_members_chunked(&server).await.unwrap();
            let mut count = 0;
            while members.next().await.is_some() {
                count += 1;
            }
            assert!(count >= 3, "{count}");
        });
    }
}
