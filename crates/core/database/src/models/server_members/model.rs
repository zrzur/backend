use iso8601_timestamp::Timestamp;
use revolt_permissions::{calculate_channel_permissions, ChannelPermission};
use revolt_result::{create_error, Result};

use crate::{
    events::client::EventV1, util::permissions::DatabasePermissionQuery, Channel, Database, File,
    Server, SystemMessage, User,
};

fn default_true() -> bool {
    true
}

fn is_true(x: &bool) -> bool {
    *x
}

auto_derived_partial!(
    /// Server Member
    pub struct Member {
        /// Unique member id
        #[serde(rename = "_id")]
        pub id: MemberCompositeKey,

        /// Time at which this user joined the server
        pub joined_at: Timestamp,

        /// Member's nickname
        #[serde(skip_serializing_if = "Option::is_none")]
        pub nickname: Option<String>,
        /// Member's pronouns
        #[serde(skip_serializing_if = "Option::is_none")]
        pub pronouns: Option<String>,
        /// Avatar attachment
        #[serde(skip_serializing_if = "Option::is_none")]
        pub avatar: Option<File>,

        /// Member's roles
        #[serde(skip_serializing_if = "Vec::is_empty", default)]
        pub roles: Vec<String>,
        /// Timestamp this member is timed out until
        #[serde(skip_serializing_if = "Option::is_none")]
        pub timeout: Option<Timestamp>,

        /// Whether the member is server-wide voice muted
        #[serde(skip_serializing_if = "is_true", default = "default_true")]
        pub can_publish: bool,
        /// Whether the member is server-wide voice deafened
        #[serde(skip_serializing_if = "is_true", default = "default_true")]
        pub can_receive: bool,
        /// When the member accepted the server rules (rules screening)
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub accepted_rules_at: Option<Timestamp>,
        // This value only exists in the database, not the models.
        // If it is not-None, the database layer should return None to member fetching queries.
        // pub pending_deletion_at: Option<Timestamp>
    },
    "PartialMember"
);

auto_derived!(
    /// Composite primary key consisting of server and user id
    #[derive(Hash, Default)]
    pub struct MemberCompositeKey {
        /// Server Id
        pub server: String,
        /// User Id
        pub user: String,
    }

    /// Optional fields on server member object
    pub enum FieldsMember {
        Nickname,
        Pronouns,
        Avatar,
        Roles,
        Timeout,
        CanReceive,
        CanPublish,
        JoinedAt,
        VoiceChannel,
    }

    /// Member removal intention
    pub enum RemovalIntention {
        Leave,
        Kick,
        Ban,
    }
);

impl Default for Member {
    fn default() -> Self {
        Self {
            id: Default::default(),
            joined_at: Timestamp::now_utc(),
            nickname: None,
            pronouns: None,
            avatar: None,
            roles: vec![],
            timeout: None,
            can_publish: true,
            can_receive: true,
            accepted_rules_at: None,
        }
    }
}

#[allow(clippy::disallowed_methods)]
impl Member {
    /// Create a new member in a server
    pub async fn create(
        db: &Database,
        server: &Server,
        user: &User,
        channels: Option<Vec<Channel>>,
    ) -> Result<(Member, Vec<Channel>)> {
        Self::create_from(db, server, user, channels, crate::InsightJoinSource::Other).await
    }

    /// Create a new member in a server, counting where they came from in
    /// the server's insights
    pub async fn create_from(
        db: &Database,
        server: &Server,
        user: &User,
        channels: Option<Vec<Channel>>,
        source: crate::InsightJoinSource,
    ) -> Result<(Member, Vec<Channel>)> {
        if db.fetch_ban(&server.id, &user.id).await.is_ok() {
            return Err(create_error!(Banned));
        }

        if db.fetch_member(&server.id, &user.id).await.is_ok() {
            return Err(create_error!(AlreadyInServer));
        }

        let mut member = Member {
            id: MemberCompositeKey {
                server: server.id.to_string(),
                user: user.id.to_string(),
            },
            ..Default::default()
        };
        // a cached "not a member" must not hide their status emoji
        crate::util::status_emoji::forget_membership(&server.id, &user.id);

        // Plus members joining the official server get its Plus role
        let billing = revolt_config::config().await.features.billing;
        if !billing.plus_role.is_empty()
            && billing.hq_server == server.id
            && user.has_plus().await
        {
            member.roles.push(billing.plus_role.clone());
        }

        // Roles the server gives to everyone who joins (not to bots). A role
        // deleted since it was chosen is skipped.
        let on_join = server.on_join.as_ref().filter(|_| user.bot.is_none());
        if let Some(on_join) = on_join {
            for role in &on_join.roles {
                if server.roles.contains_key(role) && !member.roles.contains(role) {
                    member.roles.push(role.clone());
                }
            }
        }

        // A server moved from Discord: the roles the person held there, if
        // they linked Discord (proposal 0047)
        if user.bot.is_none() {
            for role in crate::util::discord_move::carry::roles_for(db, server, &user.id).await? {
                if !member.roles.contains(&role) {
                    member.roles.push(role);
                }
            }
        }

        if let Some(updated) = db.insert_or_merge_member(&member).await? {
            member = updated;
        }

        // before the count below is read: it counts the new member
        Server::forget_cached_member_count(&server.id).await;
        crate::ServerInsightDay::count(db, &server.id, crate::InsightCounter::Join(source)).await;
        // Community Builder and Big Community are counted by crond
        // (genuine human members), never on a join

        let should_fetch = channels.is_none();
        let mut channels = channels.unwrap_or_default();

        if should_fetch {
            let query = DatabasePermissionQuery::new(db, user).server(server);
            let existing_channels = db.fetch_channels(&server.channels).await?;

            for channel in existing_channels {
                let mut channel_query = query.clone().channel(&channel);

                if calculate_channel_permissions(&mut channel_query)
                    .await
                    .has_channel_permission(ChannelPermission::ViewChannel)
                {
                    channels.push(channel);
                }
            }
        }

        let emojis = db.fetch_emoji_by_parent_id(&server.id).await?;

        #[allow(unused_mut)]
        let mut voice_states = Vec::new();

        #[cfg(feature = "voice")]
        for channel in &channels {
            if let Ok(Some(voice_state)) = crate::voice::get_channel_voice_state(
                &crate::voice::UserVoiceChannel::from_channel(channel),
            )
            .await
            {
                voice_states.push(voice_state)
            }
        }

        EventV1::ServerMemberJoin {
            id: server.id.clone(),
            user: user.id.clone(),
            member: member.clone().into(),
        }
        .p(server.id.clone())
        .await;

        EventV1::ServerCreate {
            id: server.id.clone(),
            server: server.clone().into(db).await,
            channels: channels
                .clone()
                .into_iter()
                .map(|channel| channel.into())
                .collect(),
            emojis: emojis.into_iter().map(|emoji| emoji.into()).collect(),
            voice_states,
        }
        .p(user.id.clone())
        .await;

        if let Some(id) = server
            .system_messages
            .as_ref()
            .and_then(|x| x.user_joined.as_ref())
        {
            SystemMessage::UserJoined {
                id: user.id.clone(),
            }
            .into_message(id.to_string())
            .send_without_notifications(db, None, None, false, false, false)
            .await
            .ok();
        }

        // The server's own welcome, posted by the system: no notification,
        // and no more than a few a minute when many people join at once.
        // A failure here (a deleted channel) never stops someone joining.
        if let Some(welcome) = on_join.and_then(|on_join| on_join.welcome.as_ref()) {
            if crate::util::raid::welcome_allowed(&server.id).await {
                SystemMessage::Text {
                    content: welcome
                        .content
                        .replace("{member}", &format!("<@{}>", user.id))
                        .replace("{server}", &server.name),
                }
                .into_message(welcome.channel.clone())
                .send_without_notifications(db, None, None, false, false, false)
                .await
                .ok();
            }
        }

        // many joins at once: offer to pause invites
        crate::util::raid::record_join(db, server).await;

        Ok((member, channels))
    }

    /// Update member data
    pub async fn update(
        &mut self,
        db: &Database,
        partial: PartialMember,
        remove: Vec<FieldsMember>,
    ) -> Result<()> {
        for field in &remove {
            self.remove_field(field);
        }

        self.apply_options(partial.clone());

        db.update_member(&self.id, &partial, remove.clone()).await?;

        EventV1::ServerMemberUpdate {
            id: self.id.clone().into(),
            data: partial.into(),
            clear: remove.into_iter().map(|field| field.into()).collect(),
        }
        .p(self.id.server.clone())
        .await;

        Ok(())
    }

    pub fn remove_field(&mut self, field: &FieldsMember) {
        match field {
            FieldsMember::JoinedAt => {}
            FieldsMember::Avatar => self.avatar = None,
            FieldsMember::Nickname => self.nickname = None,
            FieldsMember::Pronouns => self.pronouns = None,
            FieldsMember::Roles => self.roles.clear(),
            FieldsMember::Timeout => self.timeout = None,
            FieldsMember::CanReceive => self.can_receive = true,
            FieldsMember::CanPublish => self.can_publish = true,
            FieldsMember::VoiceChannel => {}
        }
    }

    /// Generates a PartialMember containing the data which has changed in an update
    pub fn generate_diff(&self, partial: &PartialMember, remove: &[FieldsMember]) -> PartialMember {
        let mut before = PartialMember::default();

        generate_diff!(
            self, before, partial, remove,
            (
                (FieldsMember::Nickname) nickname,
                (FieldsMember::Avatar) avatar,
                (FieldsMember::Timeout) timeout,
                (FieldsMember::Pronouns) pronouns,
                ((default) FieldsMember::Roles) roles,
                ((default) FieldsMember::CanPublish) can_publish,
                ((default) FieldsMember::CanReceive) can_receive,
            )
        );

        before
    }

    /// Get this user's current ranking
    ///
    /// A role anybody may pick for themselves in the lobby (it holds nothing
    /// beyond the ordinary member permissions) puts nobody above anyone: it
    /// is a label, not a place in the hierarchy.
    pub fn get_ranking(&self, server: &Server) -> i64 {
        let mut value = i64::MAX;
        for id in &self.roles {
            if let Some(role) = server.roles.get(id) {
                if role.rank < value && !server.is_self_assignable_role(id) {
                    value = role.rank;
                }
            }
        }

        value
    }

    /// Check whether this member is in timeout
    pub fn in_timeout(&self) -> bool {
        if let Some(timeout) = self.timeout {
            *timeout > *Timestamp::now_utc()
        } else {
            false
        }
    }

    /// Clear one user's entry from `member_permissions` on every channel of
    /// the server, publishing a ChannelUpdate for each channel changed
    pub async fn forget_channel_overrides(
        db: &Database,
        server: &Server,
        user_id: &str,
    ) -> Result<()> {
        // only the channels that hold an entry for them are read, and the
        // private threads they were in (coming back does not bring them back)
        let mut channels = db
            .fetch_channels_with_member_override(&server.channels, user_id)
            .await?;
        channels.extend(db.fetch_private_threads_of_member(&server.id, user_id).await?);
        for mut channel in channels {
            channel
                .set_member_permission(db, user_id, revolt_permissions::OverrideField { a: 0, d: 0 })
                .await?;
        }
        Ok(())
    }

    /// Remove member from server
    pub async fn remove(
        &self,
        db: &Database,
        server: &Server,
        intention: RemovalIntention,
        silent: bool,
    ) -> Result<()> {
        // Put out of the server: the follows of its announcement channels they
        // set up elsewhere end. Who leaves by themselves keeps them: a follow
        // belongs to the channel it arrives in and carries only what everyone
        // here sees; a ban later still ends it.
        if !matches!(intention, RemovalIntention::Leave) {
            db.delete_channel_follows_by(Some(&server.id), &self.id.user).await?;
        }
        db.soft_delete_member(&self.id).await?;
        #[cfg(feature = "voice")]
        if let Err(error) = crate::voice::leave_activity_in(&server.channels, &self.id.user).await {
            log::warn!("still in an activity of a server they left: {error:?}");
        }
        // out of every call there, whoever removed them and from wherever
        #[cfg(feature = "voice")]
        if let Err(error) = crate::voice::leave_server_voice(&server.id, &self.id.user).await {
            log::warn!("still in a call of a server they left: {error:?}");
        }
        // nor may a cached "member" keep showing it
        crate::util::status_emoji::forget_membership(&self.id.server, &self.id.user);
        Server::forget_cached_member_count(&server.id).await;
        crate::ServerInsightDay::count(db, &server.id, crate::InsightCounter::Leave).await;
        // their "Interested" marks go too, so counts are members only
        if let Err(error) = crate::ServerEvent::forget_member(db, &server.id, &self.id.user).await {
            log::warn!("Could not remove the event marks of a member who left: {error:?}");
        }
        // a bot that leaves, is kicked or banned is no longer installed: its
        // install record and command permissions go, so the server's Apps
        // list does not show a bot that is gone (both are no-ops for people)
        if let Err(error) = db.delete_app_install(&server.id, &self.id.user).await {
            log::warn!("Could not remove the install record of a member who left: {error:?}");
        }
        if let Err(error) = db.delete_command_permissions(&server.id, &self.id.user).await {
            log::warn!("Could not remove the command permissions of a member who left: {error:?}");
        }

        // their own channel overrides go too: an entry kept for someone who
        // left can't be seen or removed in the app, and would let them back
        // into a private channel on rejoin
        if let Err(error) = Self::forget_channel_overrides(db, server, &self.id.user).await {
            log::warn!("Could not remove the channel overrides of a member who left: {error:?}");
        }

        // supercharges leave with their owner: only the ones still on this
        // server move (compare-and-swap), so a Wing renewed or moved
        // meanwhile is never overwritten with the copy read here
        let mut moved = false;
        let here = crate::WingsTarget::Server(server.id.clone());
        for item in db.fetch_supercharges_by_user(&self.id.user).await? {
            if item.server_id.as_deref() == Some(server.id.as_str())
                && db
                    .move_supercharge(&item.id, &self.id.user, Some(&here), None)
                    .await?
            {
                moved = true;
            }
        }
        if moved {
            crate::sync_server_supercharge(db, &server.id).await?;
        }
        // the server's tag goes with the membership
        crate::clear_server_tag_of(db, &self.id.user, &server.id).await?;

        EventV1::ServerMemberLeave {
            id: self.id.server.to_string(),
            user: self.id.user.to_string(),
            reason: intention.clone().into(),
        }
        .p(self.id.server.to_string())
        .await;

        if !silent {
            if let Some(id) = server
                .system_messages
                .as_ref()
                .and_then(|x| match intention {
                    RemovalIntention::Leave => x.user_left.as_ref(),
                    RemovalIntention::Kick => x.user_kicked.as_ref(),
                    RemovalIntention::Ban => x.user_banned.as_ref(),
                })
            {
                match intention {
                    RemovalIntention::Leave => SystemMessage::UserLeft {
                        id: self.id.user.clone(),
                    },
                    RemovalIntention::Kick => SystemMessage::UserKicked {
                        id: self.id.user.clone(),
                    },
                    RemovalIntention::Ban => SystemMessage::UserBanned {
                        id: self.id.user.clone(),
                    },
                }
                .into_message(id.to_string())
                // TODO: support notifications here in the future?
                .send_without_notifications(db, None, None, false, false, false)
                .await
                .ok();
            }
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use iso8601_timestamp::{Duration, Timestamp};
    use revolt_models::v0::DataCreateServer;
    use lapin::{ExchangeKind, options::ExchangeDeclareOptions, types::FieldTable};
    use crate::{Member, PartialMember, RemovalIntention, Server, User};

    #[tokio::test]
    async fn muted_member_rejoin() {
        database_test!(|db| async move {
            match db {
                crate::Database::Reference(_) => return,
                crate::Database::MongoDb(_) => (),
            }
            let owner = User::create(&db, "ServerOwner".to_string(), None, None)
                .await
                .unwrap();

            let kickable_user = User::create(&db, "KickedOne".to_string(), None, None)
                .await
                .unwrap();

            let server = Server::create(
                &db,
                DataCreateServer {
                    name: "Server".to_string(),
                    description: None,
                    nsfw: None,
                    access: None,
                    blueprint: None,
                },
                &owner,
                false,
            )
            .await
            .unwrap()
            .0;

            Member::create(&db, &server, &owner, None).await.unwrap();
            let mut kickable_member = Member::create(&db, &server, &kickable_user, None)
                .await
                .unwrap()
                .0;

            kickable_member
                .update(
                    &db,
                    PartialMember {
                        timeout: Some(Timestamp::now_utc() + Duration::minutes(5)),
                        ..Default::default()
                    },
                    vec![],
                )
                .await
                .unwrap();

            assert!(kickable_member.in_timeout());

            kickable_member
                .remove(&db, &server, RemovalIntention::Kick, false)
                .await
                .unwrap();

            let kickable_member = Member::create(&db, &server, &kickable_user, None)
                .await
                .unwrap()
                .0;

            assert!(kickable_member.in_timeout())
        });
    }
}
