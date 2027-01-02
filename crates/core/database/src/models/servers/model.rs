use std::collections::{HashMap, HashSet};

use redis_kiss::{
    get_connection,
    redis::{SetExpiry, SetOptions},
    AsyncCommands,
};
use iso8601_timestamp::Timestamp;
use revolt_models::v0::{self, DataCreateServerChannel};
use revolt_permissions::{ChannelPermission, OverrideField, DEFAULT_PERMISSION_SERVER};
use revolt_result::Result;
use ulid::Ulid;

use crate::{events::client::EventV1, Channel, Database, File, User};

/// Which role and channel each key of a built layout became
#[derive(Debug, Clone, Default)]
pub struct StructureKeys {
    /// Layout role key → role id
    pub roles: HashMap<String, String>,
    /// Layout channel key → channel id
    pub channels: HashMap<String, String>,
}

auto_derived_partial!(
    /// Server
    pub struct Server {
        /// Unique Id
        #[serde(rename = "_id")]
        pub id: String,
        /// User id of the owner
        pub owner: String,

        /// Name of the server
        pub name: String,
        /// Description for the server
        #[serde(skip_serializing_if = "Option::is_none")]
        pub description: Option<String>,

        /// Channels within this server
        // TODO: investigate if this is redundant and can be removed
        pub channels: Vec<String>,
        /// Categories for this server
        #[serde(skip_serializing_if = "Option::is_none")]
        pub categories: Option<Vec<Category>>,
        /// Configuration for sending system event messages
        #[serde(skip_serializing_if = "Option::is_none")]
        pub system_messages: Option<SystemMessageChannels>,

        /// Roles for this server
        #[serde(
            default = "HashMap::<String, Role>::new",
            skip_serializing_if = "HashMap::<String, Role>::is_empty"
        )]
        pub roles: HashMap<String, Role>,
        /// Default set of server and channel permissions
        pub default_permissions: i64,

        /// Icon attachment
        #[serde(skip_serializing_if = "Option::is_none")]
        pub icon: Option<File>,
        /// Banner attachment
        #[serde(skip_serializing_if = "Option::is_none")]
        pub banner: Option<File>,

        /// Bitfield of server flags
        #[serde(skip_serializing_if = "Option::is_none")]
        pub flags: Option<i32>,

        /// Whether this server is flagged as not safe for work
        #[serde(skip_serializing_if = "crate::if_false", default)]
        pub nsfw: bool,
        /// Whether to enable analytics
        #[serde(skip_serializing_if = "crate::if_false", default)]
        pub analytics: bool,
        /// Whether this server should be publicly discoverable
        #[serde(skip_serializing_if = "crate::if_false", default)]
        pub discoverable: bool,
        /// Who can become a member (missing = open, the old behaviour);
        /// separate from Discover listing
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub access: Option<v0::ServerAccess>,
        /// What members without a role need before they can talk (missing = none)
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub verification_level: Option<v0::ServerVerificationLevel>,
        /// Security action: every invite and Discover join is refused until then
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub invites_paused_until: Option<Timestamp>,
        /// Security action: members who aren't friends can't DM each other until then
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub dms_paused_until: Option<Timestamp>,
        /// AutoMod rules; only for people who manage the server (never
        /// part of the server object members receive)
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub automod: Option<Vec<v0::AutoModRule>>,
        /// Rules screening: members who joined since then accept the rules
        /// before they can talk (missing = off)
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub rules_screening_since: Option<Timestamp>,

        /// Supercharges on the server and the level they reach
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub supercharge: Option<v0::ServerSupercharge>,
        /// Perks chosen to buy with Wings, in order (proposal 0025);
        /// `supercharge.perks` are the active ones
        #[serde(skip_serializing_if = "Vec::is_empty", default)]
        pub perks: Vec<String>,
        /// The server tag (kept while the `server_tag` perk is off)
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub tag: Option<v0::ServerTag>,
        /// Custom invite link, a Wings level perk
        #[serde(skip_serializing_if = "Option::is_none")]
        pub vanity_invite: Option<v0::ServerVanityInvite>,

        /// Channel that holds the server rules
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub rules_channel: Option<String>,
        /// Live counters shown at the top of the channel list, in order
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub stats: Option<Vec<v0::ServerStat>>,
        /// Welcome page shown before the channels
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub lobby: Option<v0::ServerLobby>,
        /// Tickets: members open a private channel with the staff
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub tickets: Option<v0::ServerTickets>,
        /// Applications: forms people apply with (missing = off)
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub applications: Option<v0::ServerApplications>,
        /// Roles given to everyone who joins, and the welcome message
        /// (`/servers/{id}/on_join`). Stored whole; switched off, it is an
        /// empty object, never removed.
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub on_join: Option<v0::ServerOnJoin>,

        /// Threads are switched off on this server: nothing new, the
        /// threads it has stay readable
        #[serde(skip_serializing_if = "crate::if_false", default)]
        pub threads_disabled: bool,
        /// Role name styles are switched off: every member shows their own
        /// name style (proposal 0052; missing = role styles win)
        #[serde(skip_serializing_if = "crate::if_false", default)]
        pub role_name_styles_disabled: bool,
        /// Forums are switched off on this server: nothing new, the forums
        /// and posts it has stay readable
        #[serde(skip_serializing_if = "crate::if_false", default)]
        pub forums_disabled: bool,
        /// Scheduled events are switched on in this server by a manager
        /// (missing = off; events made before stay stored)
        #[serde(skip_serializing_if = "crate::if_false", default)]
        pub events_enabled: bool,
        /// Activities (games and watching together) may be opened in the
        /// voice rooms of this server (proposal 0067; missing = off)
        #[serde(skip_serializing_if = "crate::if_false", default)]
        pub activities_enabled: bool,
        /// Activities of bots: the switch and those not wanted here
        /// (proposal 0067; missing = off)
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub room_apps: Option<v0::ServerRoomApps>,
        /// Members' apps blur pictures their on-device check flags, also
        /// for members who chose to see them (proposal 0026; missing = off)
        #[serde(skip_serializing_if = "crate::if_false", default)]
        pub media_filter: bool,
        /// Tournament settings (missing = tournaments off)
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub tournaments: Option<v0::ServerTournaments>,
        /// Where the server was moved from (the owner-linked move from Discord)
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub moved_from: Option<v0::ServerMovedFrom>,
        /// Notifications for members who never chose a level for this
        /// server (missing = mentions only)
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub default_notifications: Option<v0::ServerNotificationLevel>,
    },
    "PartialServer"
);

auto_derived_partial!(
    /// Role
    pub struct Role {
        /// Unique Id
        #[serde(rename = "_id")]
        pub id: String,
        /// Role name
        pub name: String,
        /// Permissions available to this role
        pub permissions: OverrideField,
        /// Colour used for this role
        ///
        /// This can be any valid CSS colour
        #[serde(skip_serializing_if = "Option::is_none")]
        pub colour: Option<String>,
        /// Whether this role should be shown separately on the member sidebar
        #[serde(skip_serializing_if = "crate::if_false", default)]
        pub hoist: bool,
        /// Ranking of this role
        #[serde(default)]
        pub rank: i64,
        /// Custom icon attachment
        #[serde(skip_serializing_if = "Option::is_none")]
        pub icon: Option<File>,
        /// Id of the bot that owns this role, if it is a managed role
        ///
        /// Managed roles are created automatically (e.g. via bot invite) and
        /// should be hidden from "assign role" UI and cleaned up when the
        /// owning bot leaves the server.
        #[serde(skip_serializing_if = "Option::is_none")]
        pub owner: Option<String>,
        /// How members' names look in this server (proposal 0052)
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub name_style: Option<v0::RoleNameStyle>,
    },
    "PartialRole"
);

auto_derived!(
    /// Channel category
    #[derive(Default)]
    pub struct Category {
        /// Unique ID for this category
        pub id: String,
        /// Title for this category
        pub title: String,
        /// Channels in this category
        pub channels: Vec<String>,
        /// A short note about this category
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub description: Option<String>,
        /// Default permissions for the channels synced with this category
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub default_permissions: Option<OverrideField>,
        /// Role permissions for the channels synced with this category
        #[serde(
            default = "HashMap::<String, OverrideField>::new",
            skip_serializing_if = "HashMap::<String, OverrideField>::is_empty"
        )]
        pub role_permissions: HashMap<String, OverrideField>,
    }

    /// System message channel assignments
    pub struct SystemMessageChannels {
        /// ID of channel to send user join messages in
        #[serde(skip_serializing_if = "Option::is_none")]
        pub user_joined: Option<String>,
        /// ID of channel to send user left messages in
        #[serde(skip_serializing_if = "Option::is_none")]
        pub user_left: Option<String>,
        /// ID of channel to send user kicked messages in
        #[serde(skip_serializing_if = "Option::is_none")]
        pub user_kicked: Option<String>,
        /// ID of channel to send user banned messages in
        #[serde(skip_serializing_if = "Option::is_none")]
        pub user_banned: Option<String>,
    }

    /// Optional fields on server object
    pub enum FieldsServer {
        Description,
        Categories,
        SystemMessages,
        Icon,
        Banner,
        RulesChannel,
        RulesScreening,
        Stats,
        Lobby,
        VanityInvite,
        Tickets,
        Tag,
    }

    /// Optional fields on server object
    pub enum FieldsRole {
        Colour,
        Icon,
        NameStyle,
    }
);

#[allow(clippy::disallowed_methods)]
impl Server {
    /// A security action refuses every invite and Discover join right now
    pub fn invites_paused(&self) -> bool {
        self.invites_paused_until
            .is_some_and(|until| until > Timestamp::now_utc())
    }

    /// A security action stops DMs between members who aren't friends
    pub fn dms_paused(&self) -> bool {
        self.dms_paused_until
            .is_some_and(|until| until > Timestamp::now_utc())
    }

    /// A role a member may pick for themselves in the lobby and that holds
    /// nothing beyond the ordinary member permissions, here or in a category
    pub fn is_self_assignable_role(&self, id: &str) -> bool {
        let Some(role) = self.roles.get(id) else {
            return false;
        };
        let offered = self.lobby.as_ref().is_some_and(|lobby| {
            lobby
                .onboarding
                .iter()
                .flat_map(|question| &question.options)
                .any(|option| option.role == id)
        });
        let ordinary = |p: &OverrideField| (p.a as u64 & !*DEFAULT_PERMISSION_SERVER) == 0;
        offered
            && !role.is_managed()
            && ordinary(&role.permissions)
            && self
                .categories
                .iter()
                .flatten()
                .all(|category| category.role_permissions.get(id).is_none_or(ordinary))
    }

    /// Shown on Discover: listed, anyone can join (a server listed before it
    /// was locked or set to approval stays off the list) and it has what a
    /// listing needs (K34: icon, banner and description)
    pub fn is_listed(&self) -> bool {
        self.discoverable
            && self.access.unwrap_or_default() == v0::ServerAccess::Open
            && self.listing_missing().is_empty()
    }

    /// What this server still needs before Discover lists it: `icon`,
    /// `banner`, `description` (K34)
    pub fn listing_missing(&self) -> Vec<&'static str> {
        crate::util::discover_listing::missing(
            self.icon.is_some(),
            self.banner.is_some(),
            self.description.as_deref(),
            "icon",
        )
    }

    /// Create a server
    pub async fn create(
        db: &Database,
        mut data: v0::DataCreateServer,
        owner: &User,
        create_default_channels: bool,
    ) -> Result<(Server, Vec<Channel>)> {
        let (mut server, blueprint) = Server::build(data, owner);
        let channels =
            Server::create_built(db, &mut server, blueprint, owner, create_default_channels).await?;
        Ok((server, channels))
    }

    /// A new server as it starts, not saved, and the blueprint it came with
    fn build(
        mut data: v0::DataCreateServer,
        owner: &User,
    ) -> (Server, Option<v0::DataServerBlueprint>) {
        let blueprint = data.blueprint.take();
        let server = Server {
            id: ulid::Ulid::new().to_string(),
            owner: owner.id.to_string(),
            name: data.name,
            description: data.description,
            channels: vec![],
            nsfw: data.nsfw.unwrap_or(false),
            default_permissions: *DEFAULT_PERMISSION_SERVER as i64,

            analytics: false,
            banner: None,
            categories: None,
            // never listed at creation, whatever the access choice
            discoverable: false,
            access: data.access,
            verification_level: None,
            default_notifications: None,
            invites_paused_until: None,
            dms_paused_until: None,
            automod: None,
            rules_screening_since: None,
            flags: None,
            icon: None,
            roles: HashMap::new(),
            system_messages: None,
            rules_channel: None,
            stats: None,
            lobby: None,
            tickets: None,
            applications: None,
            on_join: None,
            threads_disabled: false,
            role_name_styles_disabled: false,
            forums_disabled: false,
            events_enabled: false,
            activities_enabled: false,
            room_apps: None,
            media_filter: false,
            tournaments: None,
            moved_from: None,
            supercharge: None,
            perks: vec![],
            tag: None,
            vanity_invite: None,
        };
        (server, blueprint)
    }

    async fn create_built(
        db: &Database,
        server: &mut Server,
        blueprint: Option<v0::DataServerBlueprint>,
        owner: &User,
        create_default_channels: bool,
    ) -> Result<Vec<Channel>> {
        let mut channels = match &blueprint {
            Some(blueprint) => server.apply_blueprint(blueprint),
            None => vec![],
        };
        if channels.is_empty() && create_default_channels {
            let general = DataCreateServerChannel {
                channel_type: v0::LegacyServerChannelType::Text,
                name: "General".to_string(),
                ..Default::default()
            };
            let id = Ulid::new().to_string();
            channels.push(Channel::build_server_channel(&server.id, id, general, None, false));
        }
        server.channels = channels.iter().map(|c| c.id().to_string()).collect();

        // first, so a refused picture costs nothing
        if let Some(icon) = blueprint.and_then(|blueprint| blueprint.icon) {
            server.icon = Some(File::use_server_icon(db, &icon, &server.id, &owner.id).await?);
        }

        if let Err(error) = server.save_with_channels(db, &channels).await {
            if let Some(icon) = &server.icon {
                if let Err(error) = db.mark_attachment_as_deleted(&icon.id).await {
                    log::error!("icon of a server that failed: {error:?}");
                }
            }
            return Err(error);
        }
        Ok(channels)
    }

    /// Create a server from a whole layout: it exists complete, or the
    /// request fails and nothing is left behind
    pub async fn create_from_structure(
        db: &Database,
        data: v0::DataImportServer,
        owner: &User,
    ) -> Result<(Server, Vec<Channel>)> {
        Server::create_from_structure_keyed(db, data, owner)
            .await
            .map(|(server, channels, _)| (server, channels))
    }

    /// `create_from_structure`, also telling which role and channel each
    /// layout key became
    pub async fn create_from_structure_keyed(
        db: &Database,
        data: v0::DataImportServer,
        owner: &User,
    ) -> Result<(Server, Vec<Channel>, StructureKeys)> {
        let base = v0::DataCreateServer {
            name: data.name,
            access: data.access,
            ..Default::default()
        };
        let (mut server, _) = Server::build(base, owner);
        let (channels, keys) = server.apply_structure_keyed(&data.structure);
        server.channels = channels.iter().map(|c| c.id().to_string()).collect();

        if let Some(icon) = data.icon {
            server.icon = Some(File::use_server_icon(db, &icon, &server.id, &owner.id).await?);
        }
        if let Err(error) = server.save_with_channels(db, &channels).await {
            if let Some(icon) = &server.icon {
                if let Err(error) = db.mark_attachment_as_deleted(&icon.id).await {
                    log::error!("icon of a server that failed: {error:?}");
                }
            }
            return Err(error);
        }
        Ok((server, channels, keys))
    }

    /// Nothing was built here yet: no roles, no categories, and at most
    /// the one channel a new server starts with, never written in
    pub fn is_unbuilt(&self, channels: &[Channel]) -> bool {
        self.roles.is_empty()
            && self.categories.as_ref().is_none_or(|categories| categories.is_empty())
            && self.channels.len() <= 1
            && channels.len() == self.channels.len()
            && channels.iter().all(|channel| {
                matches!(
                    channel,
                    Channel::TextChannel { last_message_id: None, thread: None, .. }
                )
            })
    }

    /// Build a layout into this server, which must be unbuilt. The channel
    /// it started with is taken away. Returns the new channels.
    pub async fn fill_from_structure(
        &mut self,
        db: &Database,
        structure: &v0::DataServerStructure,
        starting: Vec<Channel>,
    ) -> Result<Vec<Channel>> {
        self.fill_from_structure_keyed(db, structure, starting)
            .await
            .map(|(channels, _)| channels)
    }

    /// `fill_from_structure`, also telling which role and channel each
    /// layout key became
    pub async fn fill_from_structure_keyed(
        &mut self,
        db: &Database,
        structure: &v0::DataServerStructure,
        starting: Vec<Channel>,
    ) -> Result<(Vec<Channel>, StructureKeys)> {
        let (channels, keys) = self.apply_structure_keyed(structure);
        let ids: Vec<String> = channels.iter().map(|c| c.id().to_string()).collect();
        for (saved, channel) in channels.iter().enumerate() {
            if let Err(error) = db.insert_channel(channel).await {
                if let Err(error) = db.delete_unattached_channels(&ids[..saved]).await {
                    log::error!("channels {ids:?} of a failed import: {error:?}");
                }
                return Err(error);
            }
        }
        let partial = PartialServer {
            channels: Some(ids.clone()),
            categories: self.categories.clone(),
            roles: Some(self.roles.clone()),
            default_permissions: Some(self.default_permissions),
            description: self.description.clone(),
            system_messages: self.system_messages.clone(),
            ..Default::default()
        };
        if let Err(error) = db.update_server(&self.id, &partial, vec![]).await {
            if let Err(error) = db.delete_unattached_channels(&ids).await {
                log::error!("channels {ids:?} of a failed import: {error:?}");
            }
            return Err(error);
        }
        self.channels = ids;
        for channel in &channels {
            EventV1::ChannelCreate(channel.clone().into())
                .p(self.id.clone())
                .await;
        }
        EventV1::ServerUpdate {
            id: self.id.clone(),
            data: partial.into(),
            clear: vec![],
        }
        .p(self.id.clone())
        .await;
        for channel in starting {
            if let Err(error) = channel.delete(db).await {
                log::error!("starting channel {} after an import: {error:?}", channel.id());
            }
        }
        Ok((channels, keys))
    }

    /// Put a layout on a server and return its channels, not saved. Roles
    /// and categories live in the server document and every channel carries
    /// its rights in its own, so nothing is ever stored open or half-built.
    fn apply_structure(&mut self, structure: &v0::DataServerStructure) -> Vec<Channel> {
        self.apply_structure_keyed(structure).0
    }

    /// `apply_structure`, also telling which role and channel each layout
    /// key became
    fn apply_structure_keyed(
        &mut self,
        structure: &v0::DataServerStructure,
    ) -> (Vec<Channel>, StructureKeys) {
        let mut channel_ids: HashMap<String, String> = HashMap::new();
        let mut role_ids = HashMap::new();
        for (rank, role) in structure.roles.iter().enumerate() {
            let id = Ulid::new().to_string();
            role_ids.insert(role.key.clone(), id.clone());
            self.roles.insert(
                id.clone(),
                Role {
                    id,
                    name: role.name.clone(),
                    rank: rank as i64,
                    colour: role.colour.clone(),
                    hoist: role.hoist,
                    permissions: OverrideField { a: role.allow as i64, d: 0 },
                    icon: None,
                    owner: None,
                    name_style: None,
                },
            );
        }
        if let Some(rights) = structure.default_permissions {
            self.default_permissions = rights as i64;
        }
        if self.description.is_none() {
            self.description.clone_from(&structure.description);
        }

        let per_role = |rights: &HashMap<String, revolt_permissions::Override>| {
            rights
                .iter()
                .filter_map(|(key, field)| {
                    role_ids
                        .get(key)
                        .map(|id| (id.clone(), OverrideField::from(field.clone())))
                })
                .collect::<HashMap<String, OverrideField>>()
        };
        let server = self.id.clone();
        let mut system = None;
        let mut build = |room: &v0::StructureChannel, category: Option<&v0::StructureCategory>| {
            let id = Ulid::new().to_string();
            channel_ids.insert(room.key.clone(), id.clone());
            if structure.system_channel.as_ref() == Some(&room.key) {
                system = Some(id.clone());
            }
            let data = DataCreateServerChannel {
                channel_type: room.channel_type.clone(),
                name: room.name.clone(),
                description: room.description.clone(),
                nsfw: Some(room.nsfw),
                voice: room
                    .max_users
                    .map(|max_users| v0::VoiceInformation {
                        max_users: Some(max_users),
                        ..Default::default()
                    }),
                announcement: Some(room.announcement),
                ..Default::default()
            };
            // a channel that follows its category carries a copy of its rights
            let (default, roles) = match (room.synced, category) {
                (true, Some(category)) => {
                    (&category.default_permissions, &category.role_permissions)
                }
                _ => (&room.default_permissions, &room.role_permissions),
            };
            let default = default.clone().map(OverrideField::from);
            let synced = room.synced && category.is_some();
            let mut channel = Channel::build_server_channel(&server, id, data, default, synced);
            if let Channel::TextChannel { role_permissions, slowmode, .. } = &mut channel {
                *role_permissions = per_role(roles);
                *slowmode = room.slowmode;
            }
            channel
        };

        let mut channels: Vec<Channel> =
            structure.channels.iter().map(|room| build(room, None)).collect();
        let mut categories = Vec::with_capacity(structure.categories.len());
        for category in &structure.categories {
            let rooms: Vec<Channel> = category
                .channels
                .iter()
                .map(|room| build(room, Some(category)))
                .collect();
            categories.push(Category {
                id: Ulid::new().to_string(),
                title: category.title.clone(),
                channels: rooms.iter().map(|c| c.id().to_string()).collect(),
                description: None,
                default_permissions: category
                    .default_permissions
                    .clone()
                    .map(OverrideField::from),
                role_permissions: per_role(&category.role_permissions),
            });
            channels.extend(rooms);
        }
        if !categories.is_empty() {
            self.categories = Some(categories);
        }
        if let Some(id) = system {
            self.system_messages = Some(SystemMessageChannels {
                user_joined: Some(id),
                user_left: None,
                user_kicked: None,
                user_banned: None,
            });
        }
        (
            channels,
            StructureKeys {
                roles: role_ids,
                channels: channel_ids,
            },
        )
    }

    /// Put a blueprint on a server that isn't saved yet and return its rooms,
    /// not saved either. Roles and categories live in the server document,
    /// and a read-only room carries its deny in its own document, so nothing
    /// is ever stored in an open or half-built state.
    fn apply_blueprint(&mut self, blueprint: &v0::DataServerBlueprint) -> Vec<Channel> {
        let send = ChannelPermission::SendMessage as i64;
        let mut writers = HashMap::new();
        for (rank, role) in blueprint.roles.iter().enumerate() {
            let id = Ulid::new().to_string();
            if role.posts_in_read_only {
                writers.insert(id.clone(), OverrideField { a: send, d: 0 });
            }
            self.roles.insert(
                id.clone(),
                Role {
                    id,
                    name: role.name.clone(),
                    rank: rank as i64,
                    colour: role.colour.clone(),
                    hoist: role.hoist,
                    permissions: OverrideField { a: role.allow as i64, d: 0 },
                    icon: None,
                    owner: None,
                    name_style: None,
                },
            );
        }
        if blueprint.member_invites == Some(false) {
            self.default_permissions &= !(ChannelPermission::InviteOthers as i64);
        }

        let server = self.id.clone();
        let mut rules = None;
        let mut build = |room: &v0::BlueprintChannel, in_category: bool| {
            let id = Ulid::new().to_string();
            if room.rules {
                rules = Some(id.clone());
            }
            let data = DataCreateServerChannel {
                channel_type: room.channel_type.clone(),
                name: room.name.clone(),
                ..Default::default()
            };
            let closed = room.read_only.then_some(OverrideField { a: 0, d: send });
            // like a channel made in a category, unless it has its own rights
            let synced = in_category && !room.read_only;
            let mut channel = Channel::build_server_channel(&server, id, data, closed, synced);
            if let (true, Channel::TextChannel { role_permissions, .. }) =
                (room.read_only, &mut channel)
            {
                role_permissions.clone_from(&writers);
            }
            channel
        };

        let mut channels: Vec<Channel> = blueprint.channels.iter().map(|room| build(room, false)).collect();
        let mut categories = Vec::with_capacity(blueprint.categories.len());
        for category in &blueprint.categories {
            let rooms: Vec<Channel> = category.channels.iter().map(|room| build(room, true)).collect();
            categories.push(Category {
                id: Ulid::new().to_string(),
                title: category.title.clone(),
                channels: rooms.iter().map(|c| c.id().to_string()).collect(),
                description: None,
                default_permissions: None,
                role_permissions: HashMap::new(),
            });
            channels.extend(rooms);
        }
        if !categories.is_empty() {
            self.categories = Some(categories);
        }
        self.rules_channel = rules;
        channels
    }

    /// Save a new server and its rooms. The rooms come first: until the
    /// server exists nobody can reach them, and if a step fails the rooms
    /// saved so far are taken back, so no part of it stays.
    pub async fn save_with_channels(&self, db: &Database, channels: &[Channel]) -> Result<()> {
        let mut saved = 0;
        let mut result = Ok(());
        for channel in channels {
            result = db.insert_channel(channel).await;
            if result.is_err() {
                break;
            }
            saved += 1;
        }
        if result.is_ok() {
            result = db.insert_server(self).await;
        }
        if result.is_err() {
            let ids: Vec<String> = channels[..saved].iter().map(|c| c.id().to_string()).collect();
            if let Err(error) = db.delete_unattached_channels(&ids).await {
                log::error!("rooms {ids:?} of a failed server: {error:?}");
            }
        }
        result
    }

    /// Take away a server that could not be finished, with its rooms
    pub async fn discard(self, db: &Database, channels: &[Channel]) {
        let id = self.id.clone();
        for channel in channels {
            if let Err(error) = db.delete_channel(channel).await {
                log::error!("room {} of a failed server: {error:?}", channel.id());
            }
        }
        if let Err(error) = self.delete(db).await {
            log::error!("failed server {id}: {error:?}");
        }
    }

    /// Update server data
    pub async fn update(
        &mut self,
        db: &Database,
        partial: PartialServer,
        remove: Vec<FieldsServer>,
    ) -> Result<()> {
        for field in &remove {
            self.remove_field(field);
        }

        self.apply_options(partial.clone());

        db.update_server(&self.id, &partial, remove.clone()).await?;

        EventV1::ServerUpdate {
            id: self.id.clone(),
            data: partial.into(),
            clear: remove.into_iter().map(|v| v.into()).collect(),
        }
        .p(self.id.clone())
        .await;

        Ok(())
    }

    /// Delete a server
    pub async fn delete(self, db: &Database) -> Result<()> {
        // an event that cannot be sent must not keep the server
        let gone = EventV1::ServerDelete { id: self.id.clone() };
        crate::events::client::told(gone.p(self.id.clone())).await;

        // free its custom link (zrzur.cc/<name>) at once, so another server
        // can claim the name; not only through its landing channel's invites.
        // Only the invite of this server: a field left stale (a repoint that
        // failed) must never take another server's link with it.
        if let Some(vanity) = &self.vanity_invite {
            if let Ok(crate::Invite::Server { server, .. }) = db.fetch_invite(&vanity.code).await {
                if server == self.id {
                    db.delete_server_invite(&vanity.code, &self.id).await.ok();
                }
            }
        }
        // a bot that had it as its official server is unlinked
        db.clear_official_server(&self.id).await?;
        db.unplace_supercharges_from_server(&self.id).await?;
        // its paid Discover places go to whoever waits next
        db.delete_promotions_for_target(&self.id).await?;
        // its insights go with it, not at the end of their retention
        db.delete_server_insights_of(&self.id).await?;
        // forms and the answers people sent with them go with the server
        db.delete_applications_of_server(&self.id).await?;
        // its events are called off and kept for their retention time
        crate::ServerEvent::close_all_of_server(db, &self.id).await?;
        // its teams stay, without a home (and its level) until their
        // captains pick a new one
        crate::home_server_gone(db, &self.id).await?;
        // nobody wears its tag any more
        crate::clear_server_tag_wearers(db, &self.id).await?;
        // its tournaments go with it: entries, matches, log and votes (their
        // match and commentary rooms are its channels and go below)
        crate::delete_tournaments_of_server(db, &self.id).await?;
        db.delete_server(&self.id).await?;
        // activities in its voice rooms; a room without one costs one look
        #[cfg(feature = "voice")]
        if let Err(error) = crate::voice::end_all_in(&self.channels).await {
            log::error!("ending the activities of server {}: {error:?}", self.id);
        }
        // its Partner and Verified Server programs end (no owner badge
        // follows: Verified Server Owner was cancelled, holders keep it)
        crate::server_programs_gone(db, &self.id).await;
        Ok(())
    }

    /// Remove a field from Server
    pub fn remove_field(&mut self, field: &FieldsServer) {
        match field {
            FieldsServer::Description => self.description = None,
            FieldsServer::Categories => self.categories = None,
            FieldsServer::SystemMessages => self.system_messages = None,
            FieldsServer::Icon => self.icon = None,
            FieldsServer::Banner => self.banner = None,
            FieldsServer::RulesChannel => self.rules_channel = None,
            FieldsServer::RulesScreening => self.rules_screening_since = None,
            FieldsServer::Stats => self.stats = None,
            FieldsServer::Lobby => self.lobby = None,
            FieldsServer::Tickets => self.tickets = None,
            FieldsServer::VanityInvite => self.vanity_invite = None,
            FieldsServer::Tag => self.tag = None,
        }
    }

    /// Generates a PartialServer containing the data which has changed in an update
    pub fn generate_diff(&self, partial: &PartialServer, remove: &[FieldsServer]) -> PartialServer {
        let mut before = PartialServer::default();

        generate_diff!(
            self, before, partial, remove,
            (
                owner,
                name,
                (FieldsServer::Description) description,
                (FieldsServer::Categories) categories,
                (FieldsServer::SystemMessages) system_messages,
                roles,
                default_permissions,
                (FieldsServer::Icon) icon,
                (FieldsServer::Banner) banner,
                nsfw,
                analytics,
                discoverable,
                (FieldsServer::RulesChannel) rules_channel,
                (FieldsServer::Stats) stats,
                (FieldsServer::Lobby) lobby,
                (FieldsServer::Tickets) tickets,
                threads_disabled,
                role_name_styles_disabled,
                forums_disabled,
                events_enabled,
                activities_enabled,
                media_filter,
            )
        );

        if partial.tournaments.is_some() {
            before.tournaments = self.tournaments.clone();
        }
        if partial.room_apps.is_some() {
            before.room_apps = Some(self.room_apps.clone().unwrap_or_default());
        }

        // optional without a remove field, so outside the macro
        if partial.applications.is_some() {
            before.applications = self.applications.clone();
        }
        if partial.access.is_some() {
            before.access = self.access;
        }
        if partial.verification_level.is_some() {
            before.verification_level = self.verification_level;
        }
        if partial.default_notifications.is_some() {
            before.default_notifications = self.default_notifications;
        }
        if partial.invites_paused_until.is_some() {
            before.invites_paused_until = self.invites_paused_until;
        }
        if partial.dms_paused_until.is_some() {
            before.dms_paused_until = self.dms_paused_until;
        }
        if partial.rules_screening_since.is_some() {
            before.rules_screening_since = self.rules_screening_since;
        }
        if partial.automod.is_some() {
            before.automod = self.automod.clone();
        }
        if partial.tag.is_some() || remove.contains(&FieldsServer::Tag) {
            before.tag = self.tag.clone();
        }

        before
    }

    /// Ordered roles list
    pub fn ordered_roles(&self) -> Vec<(String, Role)> {
        let mut ordered_roles = self.roles.clone().into_iter().collect::<Vec<_>>();
        ordered_roles.sort_by(|(_, role_a), (_, role_b)| role_a.rank.cmp(&role_b.rank));
        ordered_roles
    }

    /// Set role permission on a server
    pub async fn set_role_permission(
        &mut self,
        db: &Database,
        role_id: &str,
        permissions: OverrideField,
    ) -> Result<()> {
        if let Some(role) = self.roles.get_mut(role_id) {
            role.update(
                db,
                &self.id,
                PartialRole {
                    permissions: Some(permissions),
                    ..Default::default()
                },
                vec![],
            )
            .await?;

            Ok(())
        } else {
            Err(create_error!(NotFound))
        }
    }

    /// Reorders the server's roles rankings
    pub async fn set_role_ordering(&mut self, db: &Database, new_order: Vec<String>) -> Result<()> {
        // New order must always contain every role
        debug_assert_eq!(self.roles.len(), new_order.len());

        // Set the role's ranks to the positions in the vec
        for (rank, id) in new_order.iter().enumerate() {
            self.roles.get_mut(id).unwrap().rank = rank as i64;
        }

        db.update_server(
            &self.id,
            &PartialServer {
                roles: Some(self.roles.clone()),
                ..Default::default()
            },
            Vec::new(),
        )
        .await?;

        // Publish bulk update event
        EventV1::ServerRoleRanksUpdate {
            id: self.id.clone(),
            ranks: new_order,
        }
        .p(self.id.clone())
        .await;

        Ok(())
    }

    /// Delete the managed role owned by the given bot in this server, if one exists.
    /// No-op if the bot never had a managed role.
    pub async fn cleanup_managed_bot_role(&self, db: &Database, bot_id: &str) -> Result<()> {
        if let Some(role) = self
            .roles
            .values()
            .find(|role| role.owner.as_deref() == Some(bot_id))
        {
            role.delete(db, &self.id).await?;
        }

        Ok(())
    }

    /// Gets a approximate count of the members in this server
    ///
    /// this value is cached for one hour
    pub async fn get_approximate_member_count(&self, db: &Database) -> usize {
        let Ok(mut redis) = get_connection().await else {
            return 0;
        };
        let key = format!("member_count:{}", &self.id);

        if let Some(count) = redis.get::<_, Option<usize>>(&key).await.ok().flatten() {
            count
        } else {
            let count = db.fetch_member_count(&self.id).await.unwrap_or(0);
            let _ = redis
                .set_options::<_, _, ()>(
                    &key,
                    count,
                    SetOptions::default().with_expiration(SetExpiry::EX(60 * 60)),
                )
                .await;
            count
        }
    }

    /// Drop the cached member count after a join or a leave, so the next
    /// read counts again (one indexed count). Errors are ignored (a cache).
    pub async fn forget_cached_member_count(server_id: &str) {
        if let Ok(mut redis) = get_connection().await {
            let _ = redis
                .del::<_, ()>(format!("member_count:{server_id}"))
                .await;
        }
    }

    /// Gets an approximate count of the members online right now, for
    /// public pages such as Discover.
    ///
    /// Privacy rules (owner, 2026-11-03): members who chose Invisible are
    /// never counted; servers with fewer than `MIN_MEMBERS` members get no
    /// number at all; the number is rounded here, in the API, so no client
    /// can show the exact value. `None` also for servers too big to check
    /// cheaply. The result (including `None`) is cached for five minutes.
    pub async fn get_approximate_online_count(&self, db: &Database) -> Option<usize> {
        const MAX_CHECKED: usize = 5000;
        const MIN_MEMBERS: usize = 10;

        let mut redis = get_connection().await.ok()?;
        let key = format!("online_count:{}", &self.id);
        if let Some(count) = redis.get::<_, Option<i64>>(&key).await.ok().flatten() {
            return usize::try_from(count).ok();
        }

        let members = self.get_approximate_member_count(db).await;
        let count = if !(MIN_MEMBERS..=MAX_CHECKED).contains(&members) {
            None
        } else {
            let ids: Vec<String> = db
                .fetch_all_members(&self.id)
                .await
                .ok()?
                .into_iter()
                .map(|member| member.id.user)
                .collect();
            let online = revolt_presence::filter_online(&ids).await;
            let mut visible = 0;
            let online: Vec<String> = online.into_iter().collect();
            for chunk in online.chunks(500) {
                let users = db.fetch_users(chunk).await.ok()?;
                visible += users
                    .iter()
                    .filter(|user| {
                        user.status.as_ref().and_then(|s| s.presence.as_ref())
                            != Some(&crate::Presence::Invisible)
                    })
                    .count();
            }
            Some(round_online(visible))
        };

        let _ = redis
            .set_options::<_, _, ()>(
                &key,
                count.map(|c| c as i64).unwrap_or(-1),
                SetOptions::default().with_expiration(SetExpiry::EX(5 * 60)),
            )
            .await;
        count
    }
}

/// Round a public online count: nearest 5 under 100, 10 under 1,000, else 50
fn round_online(count: usize) -> usize {
    let step = match count {
        0..=99 => 5,
        100..=999 => 10,
        _ => 50,
    };
    (count + step / 2) / step * step
}

#[cfg(test)]
mod online_rounding {
    use super::round_online;

    #[test]
    fn rounds_in_steps() {
        assert_eq!(round_online(0), 0);
        assert_eq!(round_online(2), 0);
        assert_eq!(round_online(3), 5);
        assert_eq!(round_online(47), 45);
        assert_eq!(round_online(123), 120);
        assert_eq!(round_online(1234), 1250);
    }
}

impl Role {
    /// Into optional struct
    pub fn into_optional(self) -> PartialRole {
        PartialRole {
            id: Some(self.id),
            name: Some(self.name),
            permissions: Some(self.permissions),
            colour: self.colour,
            hoist: Some(self.hoist),
            rank: Some(self.rank),
            icon: self.icon,
            owner: self.owner,
            name_style: self.name_style,
        }
    }

    /// Create a role
    pub async fn create(db: &Database, server: &Server, name: String) -> Result<Self> {
        Self::create_inner(db, server, name, None).await
    }

    /// Create a role owned/managed by a bot
    pub async fn create_managed(
        db: &Database,
        server: &Server,
        name: String,
        owner_bot_id: String,
    ) -> Result<Self> {
        Self::create_inner(db, server, name, Some(owner_bot_id)).await
    }

    /// Helper function to avoid code duplication between `create` and `create_managed`
    async fn create_inner(
        db: &Database,
        server: &Server,
        name: String,
        owner: Option<String>,
    ) -> Result<Self> {
        let role = Role {
            id: Ulid::new().to_string(),
            name,
            // Rank of the new role should be below the lowest role; ranks
            // keep gaps after a deletion, so count from the highest number
            rank: server
                .roles
                .values()
                .map(|role| role.rank.saturating_add(1))
                .max()
                .unwrap_or(0),
            colour: None,
            hoist: false,
            permissions: Default::default(),
            icon: None,
            owner,
            name_style: None,
        };

        db.insert_role(&server.id, &role).await?;

        EventV1::ServerRoleUpdate {
            id: server.id.clone(),
            role_id: role.id.clone(),
            data: role.clone().into_optional().into(),
            clear: vec![],
        }
            .p(server.id.clone())
            .await;

        Ok(role)
    }

    pub fn is_managed(&self) -> bool {
        self.owner.is_some()
    }

    /// Update server data
    pub async fn update(
        &mut self,
        db: &Database,
        server_id: &str,
        partial: PartialRole,
        remove: Vec<FieldsRole>,
    ) -> Result<()> {
        for field in &remove {
            self.remove_field(field);
        }

        self.apply_options(partial.clone());

        db.update_role(server_id, &self.id, &partial, remove.clone())
            .await?;

        EventV1::ServerRoleUpdate {
            id: server_id.to_string(),
            role_id: self.id.clone(),
            data: partial.into(),
            clear: remove.into_iter().map(Into::into).collect(),
        }
        .p(server_id.to_string())
        .await;

        Ok(())
    }

    /// Remove field from Role
    pub fn remove_field(&mut self, field: &FieldsRole) {
        match field {
            FieldsRole::Colour => self.colour = None,
            FieldsRole::Icon => self.icon = None,
            FieldsRole::NameStyle => self.name_style = None,
        }
    }

    /// Generates a PartialRole containing the data which has changed in an update
    pub fn generate_diff(&self, partial: &PartialRole, remove: &[FieldsRole]) -> PartialRole {
        let mut before = PartialRole::default();

        generate_diff!(
            self, before, partial, remove,
            (
                name,
                permissions,
                (FieldsRole::Colour) colour,
                hoist,
                rank,
                (FieldsRole::Icon) icon,
                (FieldsRole::NameStyle) name_style,
            )
        );

        before
    }

    /// Delete a role
    pub async fn delete(&self, db: &Database, server_id: &str) -> Result<()> {
        EventV1::ServerRoleDelete {
            id: server_id.to_string(),
            role_id: self.id.clone(),
        }
        .p(server_id.to_string())
        .await;

        db.delete_role(server_id, &self.id).await
    }
}

impl SystemMessageChannels {
    pub fn into_channel_ids(self) -> HashSet<String> {
        let mut ids = HashSet::new();

        if let Some(id) = self.user_joined {
            ids.insert(id);
        }

        if let Some(id) = self.user_left {
            ids.insert(id);
        }

        if let Some(id) = self.user_kicked {
            ids.insert(id);
        }

        if let Some(id) = self.user_banned {
            ids.insert(id);
        }

        ids
    }
}

#[cfg(test)]
mod tests {
    use revolt_permissions::{calculate_server_permissions, ChannelPermission};

    use lapin::{ExchangeKind, options::ExchangeDeclareOptions, types::FieldTable};
    use crate::{fixture, util::permissions::DatabasePermissionQuery};

    #[tokio::test]
    async fn permissions() {
        database_test!(|db| async move {
            fixture!(db, "server_with_roles",
                owner user 0
                moderator user 1
                user user 2
                server server 4);

            let mut query = DatabasePermissionQuery::new(&db, &owner).server(&server);
            assert!(calculate_server_permissions(&mut query)
                .await
                .has_channel_permission(ChannelPermission::GrantAllSafe));

            let mut query = DatabasePermissionQuery::new(&db, &moderator).server(&server);
            assert!(calculate_server_permissions(&mut query)
                .await
                .has_channel_permission(ChannelPermission::BanMembers));

            let mut query = DatabasePermissionQuery::new(&db, &user).server(&server);
            assert!(!calculate_server_permissions(&mut query)
                .await
                .has_channel_permission(ChannelPermission::BanMembers));
        });
    }
}

#[cfg(test)]
mod role_name_style_tests {
    use revolt_models::v0;

    use super::{FieldsRole, PartialRole, Role};

    fn role() -> Role {
        Role {
            id: "R".into(),
            name: "Mods".into(),
            permissions: Default::default(),
            colour: Some("#ff0000".into()),
            hoist: false,
            rank: 1,
            icon: None,
            owner: None,
            name_style: Some(v0::RoleNameStyle {
                name_font: Some("kufi".into()),
                name_colour: vec!["#ff7a45".into()],
                name_effect: Some("halo".into()),
            }),
        }
    }

    #[test]
    #[allow(clippy::disallowed_methods)]
    fn a_role_name_style_is_kept_diffed_and_removed() {
        let mut r = role();
        // the API object carries it both ways
        let api: v0::Role = r.clone().into();
        assert_eq!(api.name_style, r.name_style);
        assert_eq!(Role::from(api).name_style, r.name_style);
        // stored as `name_style`; missing reads as none
        let doc = serde_json::to_value(&r).unwrap();
        assert_eq!(doc["name_style"]["name_font"], "kufi");
        let mut old = doc.clone();
        old.as_object_mut().unwrap().remove("name_style");
        assert!(serde_json::from_value::<Role>(old).unwrap().name_style.is_none());

        // the audit log's before: the old style when a new one comes
        let partial = PartialRole {
            name_style: Some(v0::RoleNameStyle { name_font: Some("mono".into()), ..Default::default() }),
            ..Default::default()
        };
        assert_eq!(r.generate_diff(&partial, &[]).name_style, r.name_style);
        assert_eq!(r.generate_diff(&PartialRole::default(), &[FieldsRole::NameStyle]).name_style, r.name_style);

        r.remove_field(&FieldsRole::NameStyle);
        assert!(r.name_style.is_none());
        assert_eq!(r.colour.as_deref(), Some("#ff0000"));
        let field: v0::FieldsRole = FieldsRole::NameStyle.into();
        assert_eq!(serde_json::to_value(field).unwrap(), "NameStyle");
    }
}
