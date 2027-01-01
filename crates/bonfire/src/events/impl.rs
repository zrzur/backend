use std::collections::{HashMap, HashSet};

use revolt_database::util::status_emoji;
use futures::future::join_all;
use revolt_database::{
    events::client::{EventV1, ReadyPayloadFields},
    util::{
        age::{mature_access, may_open_mature},
        permissions::DatabasePermissionQuery,
    },
    voice::{get_channel_voice_state, UserVoiceChannel},
    Channel, Database, Member, MemberCompositeKey, Presence, Relationship, RelationshipStatus,
    Role, Server, User,
};
use revolt_models::v0::{self, GatewayIntents};
use revolt_permissions::{calculate_channel_permissions, ChannelPermission};
use revolt_presence::filter_online;
use revolt_result::Result;

use super::state::{Cache, State};

/// Put a relationship from a UserRelationship event into the session's own
/// cached user: replaced, added, or removed when it is None.
fn set_cached_relationship(me: &mut User, other: &str, status: &v0::RelationshipStatus) {
    let status = match status {
        v0::RelationshipStatus::None => None,
        v0::RelationshipStatus::User => return,
        v0::RelationshipStatus::Friend => Some(RelationshipStatus::Friend),
        v0::RelationshipStatus::Outgoing => Some(RelationshipStatus::Outgoing),
        v0::RelationshipStatus::Incoming => Some(RelationshipStatus::Incoming),
        v0::RelationshipStatus::Blocked => Some(RelationshipStatus::Blocked),
        v0::RelationshipStatus::BlockedOther => Some(RelationshipStatus::BlockedOther),
    };
    let relations = me.relations.get_or_insert_with(Vec::new);
    relations.retain(|relation| relation.id != other);
    if let Some(status) = status {
        relations.push(Relationship {
            id: other.to_string(),
            status,
            spam: false,
        });
    }
}

/// Channels whose private threads this user may see without having been added
/// to them, as far as the server's and the channel's roles say. Only narrows
/// what is read for Ready (nobody downloads the private threads of a whole
/// server); every thread still goes through the permission check.
fn moderated_channels(
    user: &User,
    servers: &[Server],
    members: &[Member],
    channels: &[Channel],
) -> Vec<String> {
    const MODERATES: i64 =
        ChannelPermission::ManageMessages as i64 | ChannelPermission::Administrator as i64;
    let servers: HashMap<&str, (&Server, &Member)> = servers
        .iter()
        .filter_map(|server| {
            let member = members.iter().find(|member| member.id.server == server.id)?;
            Some((server.id.as_str(), (server, member)))
        })
        .collect();
    let everywhere: HashSet<&str> = servers
        .iter()
        .filter(|(_, (server, member))| {
            user.privileged
                || server.owner == user.id
                || server.default_permissions & MODERATES != 0
                || member
                    .roles
                    .iter()
                    .filter_map(|role| server.roles.get(role))
                    .any(|role| role.permissions.a & MODERATES != 0)
        })
        .map(|(id, _)| *id)
        .collect();

    channels
        .iter()
        .filter(|channel| {
            let Some((id, (server, member))) =
                channel.server().and_then(|id| servers.get_key_value(id))
            else {
                return false;
            };
            if everywhere.contains(id) {
                return true;
            }
            let own = matches!(channel, Channel::TextChannel { member_permissions, .. }
                if member_permissions.get(&user.id).is_some_and(|field| field.a & MODERATES != 0));
            own || channel
                .effective_overrides(Some(*server))
                .is_some_and(|(default, roles)| {
                    default.is_some_and(|field| field.a & MODERATES != 0)
                        || member
                            .roles
                            .iter()
                            .filter_map(|role| roles.get(role))
                            .any(|field| field.a & MODERATES != 0)
                })
        })
        .map(|channel| channel.id().to_string())
        .collect()
}

/// Cache Manager
impl Cache {
    /// Check whether the current user can view a channel
    pub async fn can_view_channel(&self, db: &Database, channel: &Channel) -> bool {
        self.can_view_channel_in(db, channel, None).await
    }

    /// Whether this user may see a channel's webhooks. Only checked for
    /// webhook events, which are rare.
    pub async fn can_manage_webhooks(&self, db: &Database, channel_id: &str) -> bool {
        let Some(channel) = self.channels.get(channel_id) else {
            return false;
        };
        let mut query = DatabasePermissionQuery::new(db, self.users.get(&self.user_id).unwrap())
            .channel(channel);
        if let Channel::TextChannel { server, .. } = channel {
            if let Some(member) = self.members.get(server) {
                query = query.member(member);
            }
            if let Some(server) = self.servers.get(server) {
                query = query.server(server);
            }
        }
        calculate_channel_permissions(&mut query)
            .await
            .has_channel_permission(ChannelPermission::ManageWebhooks)
    }

    /// The categories of a cached server as this user is told about them
    /// (a private category is left out for people outside it); `None` when
    /// the server is not cached
    pub async fn categories_for(
        &self,
        db: &Database,
        server_id: &str,
    ) -> Option<Option<Vec<v0::Category>>> {
        let server = self.servers.get(server_id)?;
        let user = self.users.get(&self.user_id)?;
        Some(
            revolt_database::util::category_view::categories_for(
                db,
                user,
                server,
                self.members.get(server_id),
            )
            .await
            .map(|categories| categories.into_iter().map(Into::into).collect()),
        )
    }

    /// Whether a cached server has a category that is hidden from somebody
    fn has_restricted_categories(&self, server_id: &str) -> bool {
        self.servers.get(server_id).is_some_and(|server| {
            server
                .categories
                .as_ref()
                .is_some_and(|categories| categories.iter().any(|c| c.has_overrides()))
        })
    }

    /// As can_view_channel; a thread's parent may be passed when known
    pub async fn can_view_channel_in(
        &self,
        db: &Database,
        channel: &Channel,
        parent: Option<&Channel>,
    ) -> bool {
        // a thread's parent is usually cached already
        let parent = parent.or_else(|| match channel {
            Channel::TextChannel {
                parent: Some(parent),
                ..
            } => self.channels.get(parent),
            _ => None,
        });
        #[allow(deprecated)]
        match &channel {
            Channel::TextChannel { server, .. } => {
                let member = self.members.get(server);
                let server = self.servers.get(server);
                let mut query =
                    DatabasePermissionQuery::new(db, self.users.get(&self.user_id).unwrap())
                        .channel(channel);

                if let Some(parent) = parent {
                    query = query.parent(parent);
                }
                // let mut perms = perms(self.users.get(&self.user_id).unwrap()).channel(channel);

                if let Some(member) = member {
                    query = query.member(member);
                }

                if let Some(server) = server {
                    query = query.server(server);
                }

                calculate_channel_permissions(&mut query)
                    .await
                    .has_channel_permission(ChannelPermission::ViewChannel)
            }
            _ => true,
        }
    }

    /// Filter a given vector of channels to only include the ones we can access
    pub async fn filter_accessible_channels(
        &self,
        db: &Database,
        channels: Vec<Channel>,
    ) -> Vec<Channel> {
        let mut viewable_channels = vec![];
        let mut threads = vec![];
        for channel in channels {
            if matches!(channel, Channel::TextChannel { parent: Some(_), .. }) {
                threads.push(channel);
            } else if self.can_view_channel(db, &channel).await {
                viewable_channels.push(channel);
            }
        }

        // a thread is only visible with its parent, which is in this list
        for thread in threads {
            let Channel::TextChannel {
                parent: Some(parent_id),
                ..
            } = &thread
            else {
                continue;
            };
            let parent = viewable_channels.iter().find(|c| c.id() == parent_id).cloned();
            if let Some(parent) = parent {
                if self.can_view_channel_in(db, &thread, Some(&parent)).await {
                    viewable_channels.push(thread);
                }
            }
        }

        viewable_channels
    }

    /// Whether messages of a channel may reach this connection: mature
    /// channels, and channels of mature Servers, only reach declared adults
    pub fn may_receive(&self, channel: &Channel) -> bool {
        if self.is_bot || self.mature_allowed {
            return true;
        }

        !channel.is_nsfw()
            && !channel
                .server()
                .and_then(|id| self.servers.get(id))
                .is_some_and(|server| server.nsfw)
    }

    /// Whether this connection receives events of an intent (people always do)
    pub fn has_intent(&self, intent: u64) -> bool {
        !self.is_bot || self.intents & intent == intent
    }

    /// Whether a channel is a direct message or group (else a server channel)
    fn is_private_channel(&self, channel: &str) -> bool {
        matches!(
            self.channels.get(channel),
            Some(Channel::DirectMessage { .. } | Channel::Group { .. })
        )
    }

    /// Without the Message Content intent a bot still sees its own messages,
    /// messages in its DMs and messages that mention it
    fn sees_content(&self, author: Option<&str>, mentions: Option<&[String]>, channel: &str) -> bool {
        self.has_intent(GatewayIntents::MESSAGE_CONTENT)
            || author == Some(self.user_id.as_str())
            || matches!(self.channels.get(channel), Some(Channel::DirectMessage { .. }))
            || mentions.is_some_and(|m| m.iter().any(|id| id == &self.user_id))
    }

    /// Without the Presence intent a bot sees nobody online, and no status
    fn limit_user(&self, user: &mut v0::User) {
        if user.id != self.user_id && !self.has_intent(GatewayIntents::PRESENCE) {
            user.online = false;
            user.status = None;
            user.activities.clear();
        }
    }

    /// Whether this bot wrote or is mentioned in a stored message
    async fn is_party_to(&self, db: &Database, message: &str) -> bool {
        db.fetch_message(message).await.is_ok_and(|message| {
            message.author == self.user_id
                || message
                    .mentions
                    .is_some_and(|mentions| mentions.contains(&self.user_id))
        })
    }

    /// Whether this user's online changes may be told to others (not while invisible)
    pub fn shows_presence(&self) -> bool {
        match self.users.get(&self.user_id) {
            Some(user) => user
                .status
                .as_ref()
                .is_none_or(|status| status.presence != Some(Presence::Invisible)),
            None => false,
        }
    }

    /// Check whether we can subscribe to another user
    pub fn can_subscribe_to_user(&self, user_id: &str) -> bool {
        if let Some(user) = self.users.get(&self.user_id) {
            match user.relationship_with(user_id) {
                RelationshipStatus::Friend
                | RelationshipStatus::Incoming
                | RelationshipStatus::Outgoing
                | RelationshipStatus::User => true,
                _ => {
                    let user_id = &user_id.to_string();
                    for channel in self.channels.values() {
                        match channel {
                            Channel::DirectMessage { recipients, .. }
                            | Channel::Group { recipients, .. } => {
                                if recipients.contains(user_id) {
                                    return true;
                                }
                            }
                            _ => {}
                        }
                    }

                    false
                }
            }
        } else {
            false
        }
    }

    /// Of a server's channel ids, the ones this user may see (the others are
    /// not told: an id alone shows that a hidden channel exists, and when)
    pub async fn visible_channel_ids(&self, db: &Database, ids: Vec<String>) -> Vec<String> {
        let mut visible: HashSet<String> = HashSet::new();
        let mut unknown = vec![];
        for id in &ids {
            match self.channels.get(id) {
                Some(channel) => {
                    if self.can_view_channel(db, channel).await {
                        visible.insert(id.clone());
                    }
                }
                None => unknown.push(id.clone()),
            }
        }
        if !unknown.is_empty() {
            if let Ok(channels) = db.fetch_channels(&unknown).await {
                for channel in self.filter_accessible_channels(db, channels).await {
                    visible.insert(channel.id().to_string());
                }
            }
        }
        ids.into_iter().filter(|id| visible.contains(id)).collect()
    }

    /// Whether the topic of another user is still justified: a relationship,
    /// a shared DM or group, or a voice room this user still sees
    pub fn keeps_user_topic(&self, user_id: &str) -> bool {
        self.can_subscribe_to_user(user_id)
            || self
                .voice_partners
                .get(user_id)
                .is_some_and(|rooms| rooms.iter().any(|room| self.channels.contains_key(room)))
    }

    /// People who are followed through these rooms (see `voice_partners`)
    pub fn voice_partners_of(&self, rooms: &HashSet<String>) -> Vec<String> {
        self.voice_partners
            .iter()
            .filter(|(_, theirs)| theirs.iter().any(|room| rooms.contains(room)))
            .map(|(user, _)| user.clone())
            .collect()
    }
}

/// State Manager
impl State {
    /// Stop following the topics of people this session reached only through
    /// something it has lost (a group it left, a server whose voice rooms it
    /// saw): their presence and profile changes are not theirs to get any more
    pub async fn drop_partner_topics(&mut self, candidates: impl IntoIterator<Item = String>) {
        for user in candidates {
            if user != self.cache.user_id && !self.cache.keeps_user_topic(&user) {
                self.remove_subscription(&user).await;
            }
        }
    }

    /// Generate a Ready packet for the current user
    pub async fn generate_ready_payload(
        &mut self,
        db: &Database,
        fields: &ReadyPayloadFields,
    ) -> Result<EventV1> {
        let user = self.clone_user();
        self.cache.is_bot = user.bot.is_some();
        // unknown or failed lookups count as not allowed
        self.cache.mature_allowed = may_open_mature(db, &user).await.unwrap_or(false);

        // Fetch pending policy changes.
        let policy_changes = if user.bot.is_some() || !fields.policy_changes {
            None
        } else {
            Some(
                db.fetch_policy_changes()
                    .await?
                    .into_iter()
                    .filter(|policy| policy.created_time > user.last_acknowledged_policy_change)
                    .map(Into::into)
                    .collect(),
            )
        };

        // Find all relationships to the user.
        let mut user_ids: HashSet<String> = user
            .relations
            .as_ref()
            .map(|arr| arr.iter().map(|x| x.id.to_string()).collect())
            .unwrap_or_default();

        // Fetch all memberships with their corresponding servers.
        let mut members: Vec<Member> = db.fetch_all_memberships(&user.id).await?;

        let server_ids: Vec<String> = members.iter().map(|x| x.id.server.clone()).collect();
        let servers = db.fetch_servers(&server_ids).await?;
        self.cache.servers = servers.iter().cloned().map(|x| (x.id.clone(), x)).collect();
        // before any right is worked out below: by the roles of now, not those
        // this session knew when it was last told everything
        self.cache.members =
            members.iter().cloned().map(|x| (x.id.server.clone(), x)).collect();

        // Collect channel ids from servers.
        let mut channel_ids = vec![];
        for server in &servers {
            channel_ids.append(&mut server.channels.clone());
        }

        // Fetch DMs and server channels.
        let mut channels = db.find_direct_messages(&user.id).await?;
        channels.append(&mut db.fetch_channels(&channel_ids).await?);

        // Active threads, so their messages reach this session (the same
        // permission check below hides those of channels it can't see)
        let moderated = moderated_channels(&user, &servers, &members, &channels);
        channels.append(
            &mut db
                .fetch_active_threads(&channel_ids, 1000, &user.id, &moderated)
                .await?,
        );

        // Filter server channels by permission.
        let channels = self.cache.filter_accessible_channels(db, channels).await;

        // Append known user IDs from DMs.
        for channel in &channels {
            match channel {
                Channel::DirectMessage { recipients, .. } | Channel::Group { recipients, .. } => {
                    user_ids.extend(&mut recipients.clone().into_iter());
                }
                _ => {}
            }
        }

        self.cache.voice_partners.clear();
        let voice_states = if self.wants_voice_states(fields) {
            let mut voice_state_server_members: HashMap<String, HashSet<String>> = HashMap::new();

            // fetch voice states for all the channels we can see
            let mut voice_states = Vec::new();
            // what Ready says about each room, for the catch-up once the
            // session follows its topics (a room read in error counts as
            // empty, as clients treat it)
            let mut snapshot = Vec::new();

            for channel in channels.iter().filter(|c| {
                matches!(
                    c,
                    Channel::DirectMessage { .. }
                        | Channel::Group { .. }
                        | Channel::TextChannel { voice: Some(_), .. }
                )
            }) {
                let voice_state = get_channel_voice_state(&UserVoiceChannel::from_channel(channel))
                    .await
                    .inspect_err(|error| {
                        // Clients treat a room missing from Ready as empty: make a read failure visible.
                        log::warn!("Ready: could not read the voice state of {}: {error:?}", channel.id());
                    });
                snapshot.push((
                    channel.clone(),
                    voice_state
                        .as_ref()
                        .ok()
                        .and_then(|state| state.as_ref())
                        .map(|state| state.participants.clone())
                        .unwrap_or_default(),
                ));
                if let Ok(Some(voice_state)) = voice_state {
                    for participant in &voice_state.participants {
                        self.cache
                            .voice_partners
                            .entry(participant.id.clone())
                            .or_default()
                            .insert(channel.id().to_string());
                    }
                    if let Some(server) = channel.server() {
                        let set = voice_state_server_members
                            .entry(server.to_string())
                            .or_default();

                        for participant in &voice_state.participants {
                            user_ids.insert(participant.id.clone());
                            set.insert(participant.id.clone());
                        }
                    } else {
                        for participant in &voice_state.participants {
                            user_ids.insert(participant.id.clone());
                        }
                    }

                    voice_states.push(voice_state);
                }
            }

            // Fetch all the members for for the participants who are in a server
            for (server, user_ids) in voice_state_server_members {
                let user_ids = user_ids.into_iter().collect::<Vec<_>>();
                let voice_members = db.fetch_members(&server, &user_ids).await?;

                members.extend(voice_members);
            }

            self.ready_voice = Some(snapshot);
            Some(voice_states)
        } else {
            None
        };

        // Fetch presence data for known users.
        let online_ids = filter_online(&user_ids.iter().cloned().collect::<Vec<String>>()).await;

        // Fetch user data.
        let users = db
            .fetch_users(
                &user_ids
                    .into_iter()
                    .filter(|x| x != &user.id)
                    .collect::<Vec<String>>(),
            )
            .await?;

        // `members` also holds the people in voice rooms by now. The cache
        // keeps this person's own memberships only, as set above: it is read
        // for what they may see.

        // Fetch customisations.
        let emojis = if fields.emojis {
            Some(
                db.fetch_emoji_by_parent_ids(
                    &servers
                        .iter()
                        .map(|x| x.id.to_string())
                        .collect::<Vec<String>>(),
                )
                .await?
                .into_iter()
                .map(|emoji| emoji.into())
                .collect(),
            )
        } else {
            None
        };

        // Fetch user settings
        let user_settings = if !fields.user_settings.is_empty() {
            Some(
                db.fetch_user_settings(&user.id, &fields.user_settings)
                    .await?,
            )
        } else {
            None
        };

        // Fetch channel unreads
        let channel_unreads = if fields.channel_unreads {
            Some(
                db.fetch_unreads(&user.id)
                    .await?
                    .into_iter()
                    .map(|unread| unread.into())
                    .collect(),
            )
        } else {
            None
        };

        // Copy data into local state cache.
        self.cache.blocked_by = user
            .relations
            .iter()
            .flatten()
            .filter(|relation| {
                matches!(
                    relation.status,
                    revolt_database::RelationshipStatus::BlockedOther
                        | revolt_database::RelationshipStatus::Blocked
                )
            })
            .map(|relation| relation.id.clone())
            .collect();
        self.cache.users = users.iter().cloned().map(|x| (x.id.clone(), x)).collect();
        self.cache
            .users
            .insert(self.cache.user_id.clone(), user.clone());
        self.cache.channels = channels
            .iter()
            .cloned()
            .map(|x| (x.id().to_string(), x))
            .collect();

        // Make all users appear from our perspective. A custom status emoji
        // shows only from a server we share: our side is the servers list.
        let our_servers: HashSet<String> = servers.iter().map(|server| server.id.clone()).collect();
        let mut users: Vec<v0::User> = join_all(users.into_iter().map(|other_user| async {
            let is_online = online_ids.contains(&other_user.id);
            let mut known = other_user.into_known(&user, is_online).await;
            status_emoji::hide_for_member_of(
                db,
                &mut known.status,
                &known.id,
                &user.id,
                &|server| our_servers.contains(server),
            )
            .await;
            known
        }))
        .await;

        // what the people shown online are doing right now
        revolt_database::util::activity::fill(&mut users, Some(&user)).await;

        // Make sure we see our own user correctly.
        users.push(user.into_self(true).await);

        // Set subscription state internally.
        self.reset_state().await;
        self.insert_subscription(self.private_topic.clone()).await;
        // the public Designs gallery updates live; bots have no gallery
        if !self.cache.is_bot {
            self.insert_subscription(revolt_database::DESIGNS_TOPIC.to_string())
                .await;
        }

        for user in &users {
            self.insert_subscription(user.id.clone()).await;
        }

        for server in &servers {
            self.insert_subscription(server.id.clone()).await;

            if self.cache.is_bot && self.cache.has_intent(GatewayIntents::SERVER_MEMBERS) {
                self.insert_subscription(format!("{}u", server.id)).await;
            }
        }

        for channel in &channels {
            self.insert_subscription(channel.id().to_string()).await;
        }

        // the channels of a server are told as far as this user sees them
        let accessible: HashSet<String> = channels.iter().map(|c| c.id().to_string()).collect();
        let mut ready = EventV1::Ready {
            users: if fields.users { Some(users) } else { None },
            servers: if fields.servers {
                let cache = &self.cache;
                let accessible = &accessible;
                Some(
                    join_all(servers.into_iter().map(|server| async move {
                        let categories = cache.categories_for(db, &server.id).await;
                        let mut server = server.into(db).await;
                        server.channels.retain(|id| accessible.contains(id));
                        if let Some(categories) = categories {
                            server.categories = categories;
                        }
                        server
                    }))
                    .await,
                )
            } else {
                None
            },
            channels: if fields.channels {
                Some(channels.into_iter().map(Into::into).collect())
            } else {
                None
            },
            members: if fields.members {
                Some(members.into_iter().map(Into::into).collect())
            } else {
                None
            },
            voice_states,

            emojis,
            user_settings,
            channel_unreads,

            policy_changes,
            session_id: None,
        };
        self.limit_ready(&mut ready);
        Ok(ready)
    }

    /// Whether what the person may see changed between Ready and now. A ban
    /// or a role taken away in that time was told to nobody here: the
    /// session followed nothing yet. `all`: read servers and channels again
    /// too, not only the memberships.
    pub async fn rights_changed(&self, db: &Database, all: bool) -> bool {
        self.compare_rights(db, all).await.unwrap_or_else(|error| {
            log::warn!("could not read the rights again: {error:?}");
            false
        })
    }

    async fn compare_rights(&self, db: &Database, all: bool) -> Result<bool> {
        let cache = &self.cache;
        let members = db.fetch_all_memberships(&cache.user_id).await?;
        let same = members.len() == cache.members.len()
            && members.iter().all(|now| {
                cache.members.get(&now.id.server).is_some_and(|before| {
                    before.roles == now.roles && before.timeout == now.timeout
                })
            });
        if !same || !all {
            return Ok(!same);
        }

        let ids: Vec<String> = cache.servers.keys().cloned().collect();
        let servers = db.fetch_servers(&ids).await?;
        let same = servers.len() == cache.servers.len()
            && servers.iter().all(|now| {
                cache.servers.get(&now.id).is_some_and(|before| {
                    before.owner == now.owner
                        && before.default_permissions == now.default_permissions
                        && before.roles == now.roles
                })
            });
        if !same {
            return Ok(true);
        }

        fn rights(channel: &Channel) -> Option<impl PartialEq + '_> {
            match channel {
                Channel::TextChannel {
                    default_permissions,
                    role_permissions,
                    member_permissions,
                    nsfw,
                    ..
                } => Some((default_permissions, role_permissions, member_permissions, nsfw)),
                _ => None,
            }
        }
        let ids: Vec<String> = cache.channels.keys().cloned().collect();
        let channels = db.fetch_channels(&ids).await?;
        Ok(channels.iter().any(|now| {
            cache
                .channels
                .get(now.id())
                .is_some_and(|before| rights(before) != rights(now))
        }))
    }

    /// What happened in the voice rooms between Ready and the moment this
    /// session followed their topics, as events (once, right after the
    /// first subscribe). Ready is read and sent before the session listens,
    /// so a join, leave or mute in that time reached nobody: the person was
    /// missing from a room until a reload (owner, 2026-12-01).
    pub async fn voice_catch_up(&mut self) -> Option<EventV1> {
        let snapshot = self.ready_voice.take()?;
        let mut events = Vec::new();
        for (channel, before) in snapshot {
            match get_channel_voice_state(&UserVoiceChannel::from_channel(&channel)).await {
                Ok(now) => events.extend(voice_changes(
                    channel.id(),
                    &before,
                    now.map(|state| state.participants).unwrap_or_default(),
                )),
                Err(error) => log::warn!(
                    "voice catch-up: could not read the voice state of {}: {error:?}",
                    channel.id()
                ),
            }
        }
        (!events.is_empty()).then_some(EventV1::Bulk { v: events })
    }

    /// Voice states bring their participants into `users` and `members`, so
    /// a bot without the intent must not even look them up
    pub fn wants_voice_states(&self, fields: &ReadyPayloadFields) -> bool {
        fields.voice_states && self.cache.has_intent(GatewayIntents::VOICE_STATES)
    }

    /// Take out of a Ready packet what a bot's intents don't cover. The
    /// connection's own cache keeps everything: permission checks need it.
    pub fn limit_ready(&self, ready: &mut EventV1) {
        let cache = &self.cache;
        if !cache.is_bot {
            return;
        }
        let EventV1::Ready {
            users,
            servers,
            channels,
            members,
            emojis,
            voice_states,
            ..
        } = ready
        else {
            return;
        };

        if !cache.has_intent(GatewayIntents::SERVERS) {
            *servers = None;
            *emojis = None;
            if let Some(channels) = channels {
                channels.retain(|channel| {
                    matches!(
                        channel,
                        v0::Channel::DirectMessage { .. } | v0::Channel::Group { .. }
                    )
                });
            }
        }
        if !cache.has_intent(GatewayIntents::VOICE_STATES) {
            *voice_states = None;
        }
        if !cache.has_intent(GatewayIntents::SERVER_MEMBERS) {
            if let Some(members) = members {
                members.retain(|member| member.id.user == cache.user_id);
            }
        }
        if let Some(users) = users {
            for user in users {
                cache.limit_user(user);
            }
        }
    }

    /// Stop following a server this user left or that was deleted, with
    /// every channel of it: threads and forum posts are not in
    /// `server.channels`, so they are found by their server
    pub async fn forget_server(&mut self, id: &str) {
        self.remove_subscription(id).await;
        self.remove_subscription(&format!("{id}u")).await;

        let mut channels: HashSet<String> = self
            .cache
            .servers
            .remove(id)
            .map(|server| server.channels.into_iter().collect())
            .unwrap_or_default();
        channels.extend(
            self.cache
                .channels
                .iter()
                .filter(|(_, channel)| channel.server() == Some(id))
                .map(|(channel_id, _)| channel_id.clone()),
        );
        let partners = self.cache.voice_partners_of(&channels);
        for channel in channels {
            self.remove_subscription(&channel).await;
            self.cache.channels.remove(&channel);
        }
        self.cache.members.remove(id);
        self.drop_partner_topics(partners).await;
    }

    /// Re-determine the currently accessible server channels
    pub async fn recalculate_server(&mut self, db: &Database, id: &str, event: &mut EventV1) {
        if let Some(server) = self.cache.servers.get(id) {
            let mut channel_ids = HashSet::new();
            let mut added_channels = vec![];
            let mut removed_channels = vec![];

            let id = &id.to_string();
            for (channel_id, channel) in &self.cache.channels {
                if channel.server() == Some(id) {
                    channel_ids.insert(channel_id.clone());

                    if self.cache.can_view_channel(db, channel).await {
                        added_channels.push(channel_id.clone());
                    } else {
                        removed_channels.push(channel_id.clone());
                    }
                }
            }

            let known_ids = server.channels.iter().cloned().collect::<HashSet<String>>();

            let mut bulk_events = vec![];

            for id in added_channels {
                self.insert_subscription(id).await;
            }

            let hidden: HashSet<String> = removed_channels.iter().cloned().collect();
            let partners = self.cache.voice_partners_of(&hidden);
            for id in removed_channels {
                self.remove_subscription(&id).await;
                self.cache.channels.remove(&id);

                bulk_events.push(EventV1::ChannelDelete { id });
            }
            self.drop_partner_topics(partners).await;

            // * NOTE: currently all channels should be cached
            // * provided that a server was loaded from payload
            let unknowns = known_ids
                .difference(&channel_ids)
                .cloned()
                .collect::<Vec<String>>();

            if !unknowns.is_empty() {
                if let Ok(channels) = db.fetch_channels(&unknowns).await {
                    let viewable_channels =
                        self.cache.filter_accessible_channels(db, channels).await;

                    for channel in viewable_channels {
                        self.cache
                            .channels
                            .insert(channel.id().to_string(), channel.clone());

                        self.insert_subscription(channel.id().to_string()).await;
                        let joins = if self.cache.has_intent(GatewayIntents::VOICE_STATES) {
                            voice_joins(&channel).await
                        } else {
                            Vec::new()
                        };
                        bulk_events.push(EventV1::ChannelCreate(channel.into()));
                        // the people already inside come with it
                        bulk_events.extend(joins);
                    }
                }
            }

            if !bulk_events.is_empty() {
                let mut new_event = EventV1::Bulk { v: bulk_events };
                std::mem::swap(&mut new_event, event);

                if let EventV1::Bulk { v } = event {
                    v.push(new_event);
                }
            }
        }
    }

    /// Tell this user the server's categories as they may know them, in or
    /// after the event being handled
    async fn send_categories(&mut self, db: &Database, id: &str, event: &mut EventV1) {
        let Some(categories) = self.cache.categories_for(db, id).await else {
            return;
        };
        // a server with no category list left: its field is cleared
        let (categories, clear) = match categories {
            Some(categories) => (Some(categories), vec![]),
            None => (None, vec![v0::FieldsServer::Categories]),
        };

        // the update being handled carries them itself
        if let EventV1::ServerUpdate {
            id: updated,
            data,
            clear: cleared,
        } = event
        {
            if updated == id {
                data.categories = categories;
                cleared.extend(clear);
                return;
            }
        }

        let update = EventV1::ServerUpdate {
            id: id.to_string(),
            data: v0::PartialServer {
                categories,
                ..Default::default()
            },
            clear,
        };
        if let EventV1::Bulk { v } = event {
            // recalculate_server put the original event last
            v.push(update);
        } else {
            let mut bulk = EventV1::Bulk { v: vec![] };
            std::mem::swap(&mut bulk, event);
            if let EventV1::Bulk { v } = event {
                v.push(bulk);
                v.push(update);
            }
        }
    }

    /// Push presence change to the user and all associated server topics.
    ///
    /// `while_listening`: the session already follows those topics (a drop or
    /// a resume), so about one event per server comes straight back to it.
    /// Its listener has to keep reading them meanwhile, so they are published
    /// from a task of its own. Published inline, they overflowed the session's
    /// subscriber buffer (32 messages) for anyone in more than about 30
    /// servers, and the session ended at every drop: no resume could find it.
    /// At the start and the end of a session nothing is followed yet or any
    /// more, and they are published inline, as before.
    /// `private`: a private account, whose friends alone (and the person's
    /// own sessions) are told, never the servers.
    pub async fn broadcast_presence_change(&self, target: bool, while_listening: bool, private: bool) {
        let config = revolt_config::config().await;
        if config.disable_events_dont_use {
            return;
        }

        if self.cache.shows_presence() {
            let event = EventV1::UserUpdate {
                id: self.cache.user_id.clone(),
                data: v0::PartialUser {
                    online: Some(target),
                    // offline: nothing they were doing stays on show
                    activities: (!target && config.features.rich_presence.enabled)
                        .then(Vec::new),
                    ..Default::default()
                },
                clear: vec![],
                event_id: Some(ulid::Ulid::new().to_string()),
            };

            let topics: Vec<String> = if private {
                vec![]
            } else {
                self.cache
                    .servers
                    .keys()
                    .cloned()
                    .chain(std::iter::once(self.cache.user_id.clone()))
                    .collect()
            };
            // a private account: friends and the person's own sessions only
            let people: Vec<String> = if private {
                self.cache
                    .users
                    .get(&self.cache.user_id)
                    .map(|me| {
                        me.relations
                            .iter()
                            .flatten()
                            .filter(|relation| matches!(relation.status, RelationshipStatus::Friend))
                            .map(|relation| relation.id.clone())
                            .collect::<Vec<String>>()
                    })
                    .unwrap_or_default()
                    .into_iter()
                    .chain(std::iter::once(self.cache.user_id.clone()))
                    .collect()
            } else {
                vec![]
            };

            let publish = async move {
                for topic in topics {
                    event.clone().p(topic).await;
                }
                if !people.is_empty() {
                    event.private_broadcast(people).await;
                }
            };
            if while_listening {
                tokio::spawn(publish);
            } else {
                publish.await;
            }
        }
    }

    /// Handle an incoming event for protocol version 1
    ///
    /// `topic` is the pub/sub topic the event arrived on.
    pub async fn handle_incoming_event_v1(
        &mut self,
        db: &Database,
        event: &mut EventV1,
        topic: &str,
    ) -> bool {
        /* Superseded by private topics.
          if match event {
            EventV1::UserRelationship { id, .. }
            | EventV1::UserSettingsUpdate { id, .. }
            | EventV1::ChannelAck { id, .. } => id != &self.cache.user_id,
            EventV1::ServerCreate { server, .. } => server.owner != self.cache.user_id,
            EventV1::ChannelCreate(channel) => match channel {
                Channel::SavedMessages { user, .. } => user != &self.cache.user_id,
                Channel::DirectMessage { recipients, .. } | Channel::Group { recipients, .. } => {
                    !recipients.contains(&self.cache.user_id)
                }
                _ => false,
            },
            _ => false,
        } {
            return false;
        }*/

        // A change of age group, or a channel or Server being marked (or
        // unmarked) as mature, changes which channels may be followed
        // the state changes below forget a channel that is deleted
        let private_channel = match event {
            EventV1::ChannelUpdate { id, .. } | EventV1::ChannelDelete { id } => {
                self.cache.is_private_channel(id)
            }
            _ => false,
        };

        let refresh_mature = match event {
            EventV1::AccountAgeUpdate { .. } => true,
            EventV1::ChannelUpdate { data, .. } => {
                data.nsfw.is_some() && !self.cache.mature_allowed && !self.cache.is_bot
            }
            EventV1::ServerUpdate { data, .. } => {
                data.nsfw.is_some() && !self.cache.mature_allowed && !self.cache.is_bot
            }
            _ => false,
        };
        if let EventV1::AccountAgeUpdate { band } = event {
            if !self.cache.is_bot {
                let setting = revolt_config::config()
                    .await
                    .features
                    .age_safety
                    .mature_content;
                self.cache.mature_allowed =
                    mature_access(*band, setting) == v0::MatureAccess::Allowed;
            }
        }

        if self.cache.is_bot && !self.allowed_by_intents(db, event, topic).await {
            return false;
        }

        // a custom status emoji never tells this viewer about a server they
        // are not in (see revolt_database::util::status_emoji)
        // (this connection's servers are the viewer's side; only the
        // owner's membership is looked up, cached)
        if let EventV1::UserUpdate { id, data, clear, .. } = event {
            // what someone is doing, and whether they are online, is hidden
            // between people who blocked each other, as in their profile
            if id != &self.cache.user_id && self.cache.blocked_by.contains(id) {
                let presence = data.activities.is_some()
                    || data.online.is_some()
                    || data.status.is_some()
                    || clear.iter().any(|field| {
                        matches!(field, v0::FieldsUser::StatusText | v0::FieldsUser::StatusPresence)
                    });
                data.activities = None;
                data.online = None;
                data.status = None;
                clear.retain(|field| {
                    !matches!(field, v0::FieldsUser::StatusText | v0::FieldsUser::StatusPresence)
                });
                if presence && *data == v0::PartialUser::default() && clear.is_empty() {
                    return false;
                }
            }
            if id != &self.cache.user_id {
                let servers = &self.cache.servers;
                status_emoji::hide_for_member_of(
                    db,
                    &mut data.status,
                    id,
                    &self.cache.user_id,
                    &|server| servers.contains_key(server),
                )
                .await;
            }
        }

        // Webhooks are for those who manage them, not all who read the channel
        if let EventV1::WebhookCreate(v0::Webhook { channel_id, .. })
        | EventV1::WebhookUpdate { channel_id, .. }
        | EventV1::WebhookDelete { channel_id, .. } = event
        {
            if !self.cache.can_manage_webhooks(db, channel_id).await {
                return false;
            }
        }

        // An event may trigger recalculation of an entire server's permission.
        // Keep track of whether we need to do anything.
        let mut queue_server = None;
        // a server whose category list this user must get anew
        let mut refresh_categories: Option<String> = None;

        // It may also need to sub or unsub a single value.
        let mut queue_add = None;
        let mut queue_remove = None;

        // Second line of defence behind the subscriptions: nothing from a
        // channel of a server this user has left (a thread or forum post
        // still cached would otherwise keep streaming)
        let channel_of_event = match &*event {
            EventV1::Message(message) => Some(message.channel.as_str()),
            EventV1::MessageUpdate { channel, .. }
            | EventV1::MessageAppend { channel, .. }
            | EventV1::MessageDelete { channel, .. }
            | EventV1::BulkMessageDelete { channel, .. } => Some(channel.as_str()),
            EventV1::MessageReact { channel_id, .. }
            | EventV1::MessageUnreact { channel_id, .. }
            | EventV1::MessageRemoveReaction { channel_id, .. } => Some(channel_id.as_str()),
            EventV1::ChannelStartTyping { id, .. } | EventV1::ChannelStopTyping { id, .. } => {
                Some(id.as_str())
            }
            _ => None,
        };
        if let Some(Channel::TextChannel { server, .. }) =
            channel_of_event.and_then(|id| self.cache.channels.get(id))
        {
            if !self.cache.servers.contains_key(server) {
                return false;
            }
        }

        match event {
            EventV1::ChannelCreate(channel) => {
                // Server channels are announced to the whole server, so only
                // follow (and forward) the ones this user can see, as on Ready.
                let mut channel: Channel = channel.clone().into();
                if let Channel::TextChannel {
                    parent: Some(parent),
                    ..
                } = &channel
                {
                    // a thread of a channel this user can't see: said here,
                    // so not every such session asks the database for it
                    if !self.cache.channels.contains_key(parent) {
                        return false;
                    }
                }
                if !self.cache.can_view_channel(db, &channel).await {
                    return false;
                }
                // the people of a private thread may have changed while this
                // event was on its way: only the stored thread decides
                if channel.is_private_thread() {
                    channel = match db.fetch_channel(channel.id()).await {
                        Ok(now) if self.cache.can_view_channel(db, &now).await => now,
                        _ => return false,
                    };
                }

                // cache first, so the subscription sees whether it is mature
                let id = channel.id().to_string();
                // a reopened thread is announced again for those who connected
                // while it was archived; who follows it already knows it
                let known = matches!(channel, Channel::TextChannel { thread: Some(_), .. })
                    && self.cache.channels.contains_key(&id);
                self.cache.channels.insert(id.clone(), channel);
                self.insert_subscription(id).await;
                if known {
                    return false;
                }
            }
            EventV1::ChannelUpdate {
                id, data, clear, ..
            } => {
                let could_view: bool = if let Some(channel) = self.cache.channels.get(id) {
                    self.cache.can_view_channel(db, channel).await
                } else {
                    false
                };

                if let Some(channel) = self.cache.channels.get_mut(id) {
                    for field in clear.iter() {
                        channel.remove_field(&field.clone().into());
                    }

                    channel.apply_options(data.clone().into());
                }
                let rights_moved = data.default_permissions.is_some()
                    || data.role_permissions.is_some()
                    || data.member_permissions.is_some()
                    || data.permissions_synced.is_some()
                    || clear.contains(&v0::FieldsChannel::DefaultPermissions);

                if !self.cache.channels.contains_key(id) {
                    match db.fetch_channel(id).await {
                        Ok(channel) => {
                            self.cache.channels.insert(id.clone(), channel);
                        }
                        // gone or unreadable: nothing to tell this user about
                        Err(_) => return false,
                    }
                }

                let channel_id = id.clone();
                let mut hidden = false;
                let mut now_hidden = false;
                let mut lost_threads: Vec<String> = vec![];
                if let Some(channel) = self.cache.channels.get(id) {
                    let can_view = self.cache.can_view_channel(db, channel).await;
                    if could_view != can_view {
                        // a channel coming into or going out of sight can
                        // take its category's heading with it
                        if let Some(server) = channel.server() {
                            if self.cache.has_restricted_categories(server) {
                                refresh_categories = Some(server.to_string());
                            }
                        }
                        if can_view {
                            queue_add = Some(id.clone());
                            // with the people already inside: a room that
                            // came into sight showed empty until a reload
                            let joins = if self.cache.has_intent(GatewayIntents::VOICE_STATES) {
                                voice_joins(channel).await
                            } else {
                                Vec::new()
                            };
                            let create = EventV1::ChannelCreate(channel.clone().into());
                            *event = if joins.is_empty() {
                                create
                            } else {
                                EventV1::Bulk {
                                    v: std::iter::once(create).chain(joins).collect(),
                                }
                            };
                        } else {
                            queue_remove = Some(id.clone());
                            *event = EventV1::ChannelDelete { id: id.clone() };
                            now_hidden = true;
                        }
                    } else if !can_view {
                        hidden = true;
                    } else if can_view && rights_moved && !channel.is_private_thread() {
                        // still in sight, but who no longer manages messages
                        // here loses the private threads they were not added to
                        for (id, thread) in &self.cache.channels {
                            if thread.is_private_thread()
                                && matches!(thread, Channel::TextChannel { parent: Some(parent), .. } if parent == &channel_id)
                                && !self.cache.can_view_channel(db, thread).await
                            {
                                lost_threads.push(id.clone());
                            }
                        }
                        if lost_threads.is_empty() && topic != channel_id {
                            return false;
                        }
                    } else if topic != channel_id {
                        // Permission changes are also sent to the server topic so
                        // members without access can pick up a grant; everyone who
                        // can see the channel gets the channel topic copy instead.
                        return false;
                    }
                }

                if !lost_threads.is_empty() {
                    let mut v = Vec::with_capacity(lost_threads.len() + 1);
                    for id in lost_threads {
                        self.remove_subscription(&id).await;
                        self.cache.channels.remove(&id);
                        v.push(EventV1::ChannelDelete { id });
                    }
                    // (the copy on the channel's own topic brings the update)
                    if topic == channel_id {
                        v.push(event.clone());
                    }
                    *event = EventV1::Bulk { v };
                }

                if hidden {
                    // Not visible before or after: keep it out of the cache, as
                    // on Ready, and say nothing about it.
                    self.cache.channels.remove(&channel_id);
                    return false;
                }

                if now_hidden {
                    // The cache holds only channels this user can see. A hidden
                    // one left behind would be "known" to recalculate_server,
                    // which then never announces it when a role reopens it.
                    self.cache.channels.remove(&channel_id);

                    // Its threads and forum posts use its permissions, so they
                    // go out of sight with it (a role change re-checks them in
                    // recalculate_server; an override on the channel did not)
                    let threads: Vec<String> = self
                        .cache
                        .channels
                        .iter()
                        .filter(|(_, channel)| {
                            matches!(channel, Channel::TextChannel { parent: Some(parent), .. } if parent == &channel_id)
                        })
                        .map(|(id, _)| id.clone())
                        .collect();
                    if !threads.is_empty() {
                        let mut v = Vec::with_capacity(threads.len() + 1);
                        for thread in threads {
                            self.remove_subscription(&thread).await;
                            self.cache.channels.remove(&thread);
                            v.push(EventV1::ChannelDelete { id: thread });
                        }
                        v.push(EventV1::ChannelDelete {
                            id: channel_id.clone(),
                        });
                        *event = EventV1::Bulk { v };
                    }
                }
            }
            EventV1::ChannelDelete { id } => {
                self.remove_subscription(id).await;
                let gone = self.cache.channels.remove(id);
                let mut partners = self
                    .cache
                    .voice_partners_of(&HashSet::from([id.clone()]));
                if let Some(Channel::DirectMessage { recipients, .. } | Channel::Group { recipients, .. }) = gone {
                    partners.extend(recipients);
                }
                self.drop_partner_topics(partners).await;
            }
            EventV1::ChannelGroupJoin { id, user, .. } => {
                if let Some(Channel::Group { recipients, .. }) = self.cache.channels.get_mut(id) {
                    if !recipients.contains(user) {
                        recipients.push(user.clone());
                    }
                }
                self.insert_subscription(user.clone()).await;
            }
            EventV1::ChannelGroupLeave { id, user, .. } => {
                // the cached group follows its members: who may still be
                // followed through it is read from there
                if user == &self.cache.user_id {
                    self.remove_subscription(id).await;
                    let mut partners = self.cache.voice_partners_of(&HashSet::from([id.clone()]));
                    if let Some(Channel::Group { recipients, .. }) = self.cache.channels.remove(id) {
                        partners.extend(recipients);
                    }
                    self.drop_partner_topics(partners).await;
                } else {
                    if let Some(Channel::Group { recipients, .. }) = self.cache.channels.get_mut(id) {
                        recipients.retain(|recipient| recipient != user);
                    }
                    self.drop_partner_topics([user.clone()]).await;
                }
            }

            EventV1::ServerCreate {
                id,
                server,
                channels,
                emojis: _,
                voice_states: _,
            } => {
                self.insert_subscription(id.clone()).await;

                if self.cache.is_bot && self.cache.has_intent(GatewayIntents::SERVER_MEMBERS) {
                    self.insert_subscription(format!("{}u", id)).await;
                }

                self.cache.servers.insert(id.clone(), server.clone().into());
                // The member already has its join roles (and Plus roles), and
                // no update is sent for them: a role-less member here would
                // ignore their channel denies until reconnect
                let member = match db.fetch_member(id, &self.cache.user_id).await {
                    Ok(member) => member,
                    Err(_) => Member {
                        id: MemberCompositeKey {
                            server: server.id.clone(),
                            user: self.cache.user_id.clone(),
                        },
                        ..Default::default()
                    },
                };
                self.cache.members.insert(id.clone(), member);

                for channel in channels.iter() {
                    self.cache
                        .channels
                        .insert(channel.id().to_string(), channel.clone().into());
                }

                // the cache keeps the whole server; this user gets the
                // categories they are told about
                if let Some(categories) = self.cache.categories_for(db, id).await {
                    server.categories = categories;
                }

                // the channels of the event are the ones this user sees
                server.channels.retain(|id| channels.iter().any(|channel| channel.id() == id));

                queue_server = Some(id.clone());
            }
            EventV1::ServerUpdate {
                id, data, clear, ..
            } => {
                if let Some(server) = self.cache.servers.get_mut(id) {
                    for field in clear {
                        server.remove_field(&field.clone().into());
                    }

                    server.apply_options(data.clone().into());
                }

                // the cache keeps the whole list; this user is told the
                // channels they see
                if let Some(channels) = data.channels.take() {
                    data.channels = Some(self.cache.visible_channel_ids(db, channels).await);
                }

                // category permissions decide what synced channels show
                // (and an owner who handed the server over sees what their
                // roles say)
                if data.default_permissions.is_some()
                    || data.categories.is_some()
                    || data.owner.is_some()
                {
                    queue_server = Some(id.clone());
                }
                if data.categories.is_some() {
                    // sent as this user is told about them, at the end
                    data.categories = None;
                    refresh_categories = Some(id.clone());
                }
            }
            EventV1::ServerMemberJoin { .. } => {
                // We will always receive ServerCreate when joining a new server.
            }
            EventV1::ServerMemberLeave { id, user, .. } => {
                if user == &self.cache.user_id {
                    self.remove_active_server(id).await;
                    self.forget_server(id).await;
                }
            }
            EventV1::ServerDelete { id } => {
                self.forget_server(id).await;
            }
            EventV1::ServerMemberUpdate { id, data, clear } => {
                if id.user == self.cache.user_id {
                    if let Some(member) = self.cache.members.get_mut(&id.server) {
                        for field in &clear.clone() {
                            member.remove_field(&field.clone().into());
                        }

                        member.apply_options(data.clone().into());
                    }

                    if data.roles.is_some() || clear.contains(&v0::FieldsMember::Roles) {
                        queue_server = Some(id.server.clone());
                    }
                }
            }
            EventV1::ServerRoleUpdate {
                id,
                role_id,
                data,
                clear,
                ..
            } => {
                if let Some(server) = self.cache.servers.get_mut(id) {
                    if let Some(role) = server.roles.get_mut(role_id) {
                        for field in &clear.clone() {
                            role.remove_field(&field.clone().into());
                        }

                        role.apply_options(data.clone().into());
                    } else if let Some(name) = &data.name {
                        // A role created after Ready: Role::create sends the
                        // whole role, so follow it or permission checks that
                        // depend on it will ignore it until reconnect.
                        let mut role = Role {
                            id: role_id.clone(),
                            name: name.clone(),
                            permissions: Default::default(),
                            colour: None,
                            hoist: false,
                            rank: 0,
                            icon: None,
                            owner: None,
                            name_style: None,
                        };

                        role.apply_options(data.clone().into());
                        server.roles.insert(role_id.clone(), role);
                    }
                }

                if data.rank.is_some() || data.permissions.is_some() {
                    if let Some(member) = self.cache.members.get(id) {
                        if member.roles.contains(role_id) {
                            queue_server = Some(id.clone());
                        }
                    }
                }
            }
            EventV1::ServerRoleRanksUpdate { id, ranks } => {
                // A higher role's override wins, so a new order can show or
                // hide channels
                if let Some(server) = self.cache.servers.get_mut(id) {
                    for (rank, role_id) in ranks.iter().enumerate() {
                        if let Some(role) = server.roles.get_mut(role_id) {
                            role.rank = rank as i64;
                        }
                    }
                }
                if self
                    .cache
                    .members
                    .get(id)
                    .is_some_and(|member| !member.roles.is_empty())
                {
                    queue_server = Some(id.clone());
                }
            }
            EventV1::ServerRoleDelete { id, role_id } => {
                if let Some(server) = self.cache.servers.get_mut(id) {
                    server.roles.remove(role_id);
                }

                if let Some(member) = self.cache.members.get(id) {
                    if member.roles.contains(role_id) {
                        queue_server = Some(id.clone());
                    }
                }
            }

            EventV1::UserUpdate { event_id, .. } => {
                if let Some(id) = event_id {
                    if self.cache.seen_events.contains(id) {
                        return false;
                    }

                    self.cache.seen_events.put(id.to_string(), ());
                }

                *event_id = None;
            }
            EventV1::UserRelationship { id, user, .. } => {
                // Sent privately to `id`, this session's user; `user` is the
                // other person. Our own cached user is never replaced: every
                // permission, presence and relationship check reads it.
                if id == &self.cache.user_id && user.id != self.cache.user_id {
                    if let Some(me) = self.cache.users.get_mut(&self.cache.user_id) {
                        set_cached_relationship(me, &user.id, &user.relationship);
                    }
                    if matches!(
                        user.relationship,
                        v0::RelationshipStatus::BlockedOther | v0::RelationshipStatus::Blocked
                    ) {
                        self.cache.blocked_by.insert(user.id.clone());
                    } else {
                        self.cache.blocked_by.remove(&user.id);
                    }
                    self.cache.users.insert(user.id.clone(), user.clone().into());

                    if self.cache.can_subscribe_to_user(&user.id) {
                        self.insert_subscription(user.id.clone()).await;
                    } else {
                        self.remove_subscription(&user.id).await;
                    }
                }
            }

            EventV1::Message(message) => {
                // Second line of defence behind the subscriptions
                if let Some(channel) = self.cache.channels.get(&message.channel) {
                    if !self.cache.may_receive(channel) {
                        return false;
                    }
                }

                // Since Message events are fanned out to many clients,
                // we must reconstruct the relationship value at this end.
                let author_blocked = self.cache.blocked_by.contains(&message.author);
                if let Some(user) = &mut message.user {
                    // built for everyone in the channel with the author's live
                    // presence: not shown to someone with a block between them
                    // and the author (as in the profile)
                    if author_blocked {
                        user.online = false;
                        user.status = None;
                    }
                    user.relationship = self
                        .cache
                        .users
                        .get(&self.cache.user_id)
                        .expect("missing self?")
                        .relationship_with(&message.author)
                        .into();
                }
            }

            _ => {}
        }

        // Calculate server permissions if requested.
        if let Some(server_id) = queue_server {
            self.recalculate_server(db, &server_id, event).await;
            // roles and permissions also decide which categories show
            if refresh_categories.is_none() && self.cache.has_restricted_categories(&server_id) {
                refresh_categories = Some(server_id);
            }
        }

        if let Some(server_id) = refresh_categories {
            self.send_categories(db, &server_id, event).await;
        }

        // Sub / unsub accordingly.
        if let Some(id) = queue_add {
            self.insert_subscription(id).await;
        }

        if let Some(id) = queue_remove {
            self.remove_subscription(&id).await;
        }

        if refresh_mature {
            self.refresh_mature_subscriptions(db).await;
        }

        !self.cache.is_bot || self.keep_after_state(event, private_channel)
    }

    /// The events a connection has to follow itself but a bot only receives
    /// with the Servers intent. Checked after the state changes, so its
    /// cache and subscriptions stay right either way.
    fn keep_after_state(&self, event: &mut EventV1, private_channel: bool) -> bool {
        if self.cache.has_intent(GatewayIntents::SERVERS) {
            if !self.cache.has_intent(GatewayIntents::VOICE_STATES) {
                if let EventV1::ServerCreate { voice_states, .. } = event {
                    voice_states.clear();
                }
            }
            return true;
        }

        let covered = |event: &EventV1| {
            matches!(
                event,
                EventV1::ServerCreate { .. }
                    | EventV1::ServerUpdate { .. }
                    | EventV1::ServerDelete { .. }
                    | EventV1::ServerRoleUpdate { .. }
                    | EventV1::ServerRoleDelete { .. }
                    | EventV1::ServerRoleRanksUpdate { .. }
                    | EventV1::EmojiCreate(_)
                    | EventV1::EmojiUpdate { .. }
                    | EventV1::EmojiDelete { .. }
                    | EventV1::WebhookCreate(_)
                    | EventV1::WebhookUpdate { .. }
                    | EventV1::WebhookDelete { .. }
            ) || match event {
                // direct messages and groups are not a server's
                EventV1::ChannelCreate(channel) => matches!(channel, v0::Channel::TextChannel { .. }),
                EventV1::ChannelUpdate { .. } | EventV1::ChannelDelete { .. } => !private_channel,
                _ => false,
            }
        };

        if let EventV1::Bulk { v } = event {
            v.retain(|event| !covered(event));
            return !v.is_empty();
        }
        !covered(event)
    }

    /// Drop or trim an event a bot's intents don't cover. Only events that
    /// don't change this connection's state are dropped here.
    async fn allowed_by_intents(&self, db: &Database, event: &mut EventV1, topic: &str) -> bool {
        let cache = &self.cache;
        let me = cache.user_id.as_str();
        let messages = |channel: &str| {
            cache.has_intent(if cache.is_private_channel(channel) {
                GatewayIntents::DIRECT_MESSAGES
            } else {
                GatewayIntents::SERVER_MESSAGES
            })
        };

        match event {
            EventV1::Message(message) => {
                if !messages(&message.channel) {
                    return false;
                }
                if !cache.sees_content(Some(&message.author), message.mentions.as_deref(), &message.channel) {
                    message.hide_content();
                }
                if let Some(user) = &mut message.user {
                    cache.limit_user(user);
                }
            }
            EventV1::MessageUpdate { id, channel, data, .. } => {
                if !messages(channel) {
                    return false;
                }
                if !cache.sees_content(None, data.mentions.as_deref(), channel)
                    && !cache.is_party_to(db, id).await
                {
                    data.hide_content();
                }
                if let Some(user) = &mut data.user {
                    cache.limit_user(user);
                }
            }
            EventV1::MessageAppend { id, channel, append } => {
                if !messages(channel) {
                    return false;
                }
                if !cache.sees_content(None, None, channel) && !cache.is_party_to(db, id).await {
                    append.hide_content();
                }
            }
            EventV1::MessageDelete { channel, .. }
            | EventV1::BulkMessageDelete { channel, .. }
            | EventV1::ChannelStartTyping { id: channel, .. }
            | EventV1::ChannelStopTyping { id: channel, .. } => return messages(channel),
            EventV1::MessageReact { .. }
            | EventV1::MessageUnreact { .. }
            | EventV1::MessageRemoveReaction { .. } => {
                return cache.has_intent(GatewayIntents::REACTIONS)
            }
            EventV1::ServerMemberJoin { member, .. } => {
                return member.id.user == me || cache.has_intent(GatewayIntents::SERVER_MEMBERS)
            }
            EventV1::ServerMemberLeave { user, .. } => {
                return user == me || cache.has_intent(GatewayIntents::SERVER_MEMBERS)
            }
            EventV1::ServerMemberUpdate { id, .. } => {
                return id.user == me || cache.has_intent(GatewayIntents::SERVER_MEMBERS)
            }
            EventV1::UserUpdate { id, data, clear, .. } => {
                // another user's avatar and names reach a server topic for
                // every member (bug #10); a bot sees those only with the
                // member intent, as it sees joins and member changes
                if id != me
                    && cache.servers.contains_key(topic)
                    && !cache.has_intent(GatewayIntents::SERVER_MEMBERS)
                {
                    data.avatar = None;
                    data.display_name = None;
                    data.username = None;
                    data.discriminator = None;
                    clear.retain(|field| {
                        !matches!(field, v0::FieldsUser::Avatar | v0::FieldsUser::DisplayName)
                    });
                    if *data == v0::PartialUser::default() && clear.is_empty() {
                        return false;
                    }
                }
                if id != me && !cache.has_intent(GatewayIntents::PRESENCE) {
                    data.online = None;
                    data.status = None;
                    data.activities = None;
                    clear.retain(|field| {
                        !matches!(field, v0::FieldsUser::StatusText | v0::FieldsUser::StatusPresence)
                    });
                    // nothing left but presence
                    if *data == v0::PartialUser::default() && clear.is_empty() {
                        return false;
                    }
                }
            }
            EventV1::UserRelationship { user, .. } => cache.limit_user(user),
            // numbers next to user ids: a bot must not learn who is who. The
            // bot whose activity it is hears of it in `RoomAppSession…`
            EventV1::RoomActivityUpdate { activity: Some(activity), .. } if activity.app.is_some() => return false,
            EventV1::VoiceChannelJoin { .. }
            | EventV1::VoiceChannelLeave { .. }
            | EventV1::VoiceChannelMove { .. }
            | EventV1::VoiceCallUpdate { .. }
            | EventV1::StageUpdate { .. }
            | EventV1::VoiceStatusUpdate { .. }
            | EventV1::VoiceCaptureUpdate { .. }
            | EventV1::RoomActivityUpdate { .. }
            | EventV1::SoundboardPlay { .. }
            | EventV1::VoiceReaction { .. }
            | EventV1::UserVoiceStateUpdate { .. } => {
                return cache.has_intent(GatewayIntents::VOICE_STATES)
            }
            EventV1::InteractionCreate { interaction } => {
                if !cache.has_intent(GatewayIntents::PRESENCE) {
                    interaction.hide_presence();
                }
                return cache.has_intent(GatewayIntents::INTERACTIONS);
            }
            _ => {}
        }
        true
    }

    /// Whether a kept event may be sent again on a resume. It passed every
    /// check when it came in; what the session lost since (a channel it can
    /// no longer see, a server it left, webhooks it no longer manages) is
    /// not sent again. Events that take something away always are.
    pub async fn may_replay<'e>(
        &self,
        db: &Database,
        event: &'e EventV1,
    ) -> Option<std::borrow::Cow<'e, EventV1>> {
        use std::borrow::Cow;
        if let EventV1::Bulk { v } = event {
            let mut kept = Vec::with_capacity(v.len());
            for inner in v {
                if self.still_visible(db, inner).await {
                    kept.push(inner.clone());
                }
            }
            if kept.is_empty() {
                return None;
            }
            if kept.len() == v.len() {
                return Some(Cow::Borrowed(event));
            }
            return Some(Cow::Owned(EventV1::Bulk { v: kept }));
        }
        self.still_visible(db, event)
            .await
            .then_some(Cow::Borrowed(event))
    }

    async fn still_visible(&self, db: &Database, event: &EventV1) -> bool {
        use crate::resume::{scope, Scope};
        match scope(event) {
            Scope::Always => true,
            Scope::Channel(id) => self.follows_channel(id).await,
            Scope::Webhooks(id) => {
                self.follows_channel(id).await && self.cache.can_manage_webhooks(db, id).await
            }
            Scope::Channels(from, to) => {
                self.follows_channel(from).await || self.follows_channel(to).await
            }
            Scope::Server(id) => self.cache.servers.contains_key(id),
            Scope::Emoji(id) => match db.fetch_emoji(id).await {
                Ok(emoji) => match emoji.parent {
                    revolt_database::EmojiParent::Server { id } => {
                        self.cache.servers.contains_key(&id)
                    }
                    revolt_database::EmojiParent::Detached => true,
                },
                // gone since: its EmojiDelete says so
                Err(_) => false,
            },
        }
    }

    /// A channel this session can see and still follows
    async fn follows_channel(&self, id: &str) -> bool {
        self.cache.channels.get(id).is_some_and(|channel| self.cache.may_receive(channel))
            && self.subscribed.read().await.contains(id)
    }

    /// Follow or drop every cached channel by the current age rules; a
    /// channel is only followed again if its permissions still allow it
    pub async fn refresh_mature_subscriptions(&mut self, db: &Database) {
        let mut changes = vec![];
        for (id, channel) in &self.cache.channels {
            let allowed =
                self.cache.may_receive(channel) && self.cache.can_view_channel(db, channel).await;
            changes.push((id.clone(), allowed));
        }

        for (id, allowed) in changes {
            if allowed {
                self.insert_subscription(id).await;
            } else {
                self.remove_subscription(&id).await;
            }
        }
    }
}

/// The events that bring a room from `before` to `now`: a join for each
/// person who came or whose state changed (a join replaces the person on
/// clients), a leave for each person who went
pub fn voice_changes(
    channel_id: &str,
    before: &[v0::UserVoiceState],
    now: Vec<v0::UserVoiceState>,
) -> Vec<EventV1> {
    let mut events: Vec<EventV1> = before
        .iter()
        .filter(|old| !now.iter().any(|state| state.id == old.id))
        .map(|old| EventV1::VoiceChannelLeave {
            id: channel_id.to_string(),
            user: old.id.clone(),
        })
        .collect();
    for state in now {
        if !before.contains(&state) {
            events.push(EventV1::VoiceChannelJoin {
                id: channel_id.to_string(),
                state,
            });
        }
    }
    events
}

/// A join for each person in a voice room, for a session that just came to
/// see it (it knows nothing of who is inside)
pub async fn voice_joins(channel: &Channel) -> Vec<EventV1> {
    if !matches!(
        channel,
        Channel::TextChannel { voice: Some(_), .. } | Channel::Group { .. }
    ) {
        return Vec::new();
    }
    match get_channel_voice_state(&UserVoiceChannel::from_channel(channel)).await {
        Ok(Some(state)) => voice_changes(channel.id(), &[], state.participants),
        Ok(None) => Vec::new(),
        Err(error) => {
            log::warn!(
                "could not read the voice state of {} for a session that now sees it: {error:?}",
                channel.id()
            );
            Vec::new()
        }
    }
}
