use std::collections::HashSet;

use iso8601_timestamp::{Duration, Timestamp};
use revolt_config::config;
use revolt_database::{
    AuditLogEntryAction, Database, FieldsMember, File, PartialMember, Server, User,
    events::client::EventV1,
    util::{
        permissions::{DatabasePermissionQuery, perms},
        reference::Reference,
    },
    voice::{
        UserVoiceChannel, VoiceClient, clear_voice_reentry, delete_voice_state, finish_closing, get_channel_node,
        get_user_voice_channel_in_server, get_user_voice_channels_in_server, get_voice_channel_members,
        claim_channel_node, note_moved_in, remove_user_from_voice_channel, revoke_voice_reentry,
        set_user_moved_from_voice, set_user_moved_to_voice, sync_user_voice_permissions,
        take_out_of_room, voice_room_limit, VOICE_ROOM_MAX_USERS,
    },
};
use revolt_models::v0;

use revolt_permissions::{
    ChannelPermission, PermissionValue, calculate_channel_permissions, calculate_server_permissions,
};
use revolt_result::{Result, create_error};
use rocket::{State, form::validate::Contains, serde::json::Json};
use validator::Validate;

use crate::util::audit_log_reason::AuditLogReason;

/// # Edit Member
///
/// Edit a member by their id.
#[openapi(tag = "Server Members")]
#[patch("/<server_id>/members/<member_id>", data = "<data>")]
pub async fn edit(
    db: &State<Database>,
    voice_client: &State<VoiceClient>,
    user: User,
    reason: AuditLogReason,
    server_id: Reference<'_>,
    member_id: Reference<'_>,
    data: Json<v0::DataMemberEdit>,
) -> Result<Json<v0::Member>> {
    let mut data = data.into_inner();
    data.validate().map_err(|error| revolt_database::util::validation::validation_failed(&error))?;

    // Fetch server and member
    let server = server_id.as_server(db).await?;
    let target_user = member_id.as_user(db).await?;
    let mut member = member_id.as_member(db, &server.id).await?;

    // Fetch our currrent permissions
    let mut query = DatabasePermissionQuery::new(db, &user).server(&server);
    let permissions = calculate_server_permissions(&mut query).await;

    // Nobody may pass for Zrzur; a nickname kept from before this rule may be
    // sent back unchanged
    if data.nickname.as_deref().is_some_and(|name| {
        revolt_database::passes_for_official(name) && member.nickname.as_deref() != Some(name)
    }) {
        return Err(create_error!(InvalidUsername));
    }

    // Check permissions in server
    if data.nickname.is_some() || data.remove.contains(&v0::FieldsMember::Nickname) {
        if user.id == member.id.user {
            permissions.throw_if_lacking_channel_permission(ChannelPermission::ChangeNickname)?;
        } else {
            permissions.throw_if_lacking_channel_permission(ChannelPermission::ManageNicknames)?;
        }
    }

    if (data.pronouns.is_some() || data.remove.contains(&v0::FieldsMember::Pronouns))
        && user.id != member.id.user
    {
        return Err(create_error!(InvalidOperation));
    }

    if data.avatar.is_some() || data.remove.contains(&v0::FieldsMember::Avatar) {
        if user.id == member.id.user {
            permissions.throw_if_lacking_channel_permission(ChannelPermission::ChangeAvatar)?;
        } else if data.remove.contains(&v0::FieldsMember::Avatar) {
            permissions.throw_if_lacking_channel_permission(ChannelPermission::RemoveAvatars)?;
        } else {
            return Err(create_error!(InvalidOperation));
        }
    }

    if data.roles.is_some() || data.remove.contains(&v0::FieldsMember::Roles) {
        permissions.throw_if_lacking_channel_permission(ChannelPermission::AssignRoles)?;
    }

    if data.timeout.is_some() || data.remove.contains(&v0::FieldsMember::Timeout) {
        if data.timeout.is_some() {
            if member.id.user == user.id {
                return Err(create_error!(CannotTimeoutYourself));
            }
        }

        // A timeout ends in the future and at most `max_timeout_days` from
        // now. Who may be timed out is decided by the rank check below.
        if let Some(until) = data.timeout {
            let now = Timestamp::now_utc();
            let max_days = config().await.features.limits.global.max_timeout_days as i64;
            if until <= now || until > now + Duration::days(max_days) {
                return Err(create_error!(InvalidProperty));
            }
        }

        permissions.throw_if_lacking_channel_permission(ChannelPermission::TimeoutMembers)?;

        // A timeout doesn't hold an administrator, so refuse it rather than
        // pretend it worked
        if data.timeout.is_some() {
            let mut target = DatabasePermissionQuery::new(db, &target_user)
                .server(&server)
                .member(&member);
            if calculate_server_permissions(&mut target).await.is_administrator() {
                return Err(create_error!(InvalidOperation));
            }
        }
    }

    if data.can_publish.is_some() {
        permissions.throw_if_lacking_channel_permission(ChannelPermission::MuteMembers)?;
    }

    if data.can_receive.is_some() {
        permissions.throw_if_lacking_channel_permission(ChannelPermission::DeafenMembers)?;
    }

    if data.voice_channel.is_some() && data.remove.contains(&v0::FieldsMember::VoiceChannel) {
        return Err(create_error!(InvalidOperation));
    }

    let current_voice_channel =
        get_user_voice_channel_in_server(&target_user.id, &server.id).await?;
    // the rooms a disconnect takes them out of: all of the server (a bot may
    // sit in several)
    let mut leaving = get_user_voice_channels_in_server(&target_user.id, &server.id).await?;

    if data.voice_channel.is_some() || data.remove.contains(&v0::FieldsMember::VoiceChannel) {
        if !voice_client.is_enabled() {
            return Err(create_error!(LiveKitUnavailable));
        };

        if member.id.user != user.id {
            // Moving or disconnecting someone needs Move Members in the channel
            // they are in, so a channel override can grant or deny it there.
            match &current_voice_channel {
                Some(source_id) if data.voice_channel.is_some() => {
                    assert_may_take_out(db, &query, permissions, source_id).await?;
                }
                Some(_) => {
                    // out of the rooms where they may; refused if that is none
                    let mut refusal = None;
                    let mut allowed = Vec::new();
                    for seat in leaving {
                        match assert_may_take_out(db, &query, permissions, &seat.id).await {
                            Ok(()) => allowed.push(seat),
                            Err(error) => refusal = Some(error),
                        }
                    }
                    if let (true, Some(error)) = (allowed.is_empty(), refusal) {
                        return Err(error);
                    }
                    leaving = allowed;
                }
                None => permissions
                    .throw_if_lacking_channel_permission(ChannelPermission::MoveMembers)?,
            }
        }
    }

    let new_voice_channel = if let Some(new_channel) = &data.voice_channel {
        // ensure the channel we are moving them to is in the server and is a voice channel

        let channel = Reference::from_unchecked(new_channel)
            .as_channel(db)
            .await
            .map_err(|_| create_error!(UnknownChannel))?;

        if channel.server().is_none_or(|v| v != member.id.server) {
            Err(create_error!(UnknownChannel))?
        }

        if channel.voice().is_none() {
            return Err(create_error!(NotAVoiceChannel));
        }

        let channel_permissions =
            calculate_channel_permissions(&mut query.clone().channel(&channel)).await;
        channel_permissions.throw_if_lacking_channel_permission(ChannelPermission::Connect)?;
        if member.id.user != user.id {
            channel_permissions
                .throw_if_lacking_channel_permission(ChannelPermission::MoveMembers)?;
        }

        let mut target_query = perms(db, &target_user).server(&server).channel(&channel);
        calculate_channel_permissions(&mut target_query)
            .await
            .throw_if_lacking_channel_permission(ChannelPermission::Connect)?;
        // as when they join by themselves (`join_call`): a move opens no room
        // that is closed to them
        revolt_database::util::age::assert_can_view_channel(db, &target_user, &channel).await?;
        revolt_database::util::verification::assert_can_talk(db, &target_user, &channel).await?;

        match &current_voice_channel {
            None => Err(create_error!(NotConnected))?,
            Some(current) if current == channel.id() => Err(create_error!(AlreadyConnected))?,
            // a bot that sits there already, beside the room it is moved from
            Some(_) if leaving.iter().any(|seat| seat.id == channel.id()) => {
                Err(create_error!(AlreadyConnected))?
            }
            Some(_) => {}
        };

        {
            let occupancy = get_voice_channel_members(&UserVoiceChannel::from_channel(&channel))
                .await?
                .map(|members| {
                    members
                        .iter()
                        .filter(|id| id.as_str() != target_user.id)
                        .count()
                })
                .unwrap_or(0);

            // a full room (VOICE_ROOM_MAX_USERS) takes nobody, moved or not
            if occupancy >= VOICE_ROOM_MAX_USERS {
                return Err(create_error!(CannotJoinCall));
            }
            let max_users = voice_room_limit(channel.voice().and_then(|voice| voice.max_users));
            // moving oneself is joining: the same people get past the limit
            let past_limit = if member.id.user == user.id {
                channel_permissions.has(ChannelPermission::MoveMembers as u64)
                    || channel.voice().is_some_and(|voice| voice.temporary.as_deref() == Some(user.id.as_str()))
            } else {
                channel_permissions.has(ChannelPermission::ManageChannel as u64)
            };
            if occupancy >= max_users && !past_limit {
                return Err(create_error!(CannotJoinCall));
            }
        }

        Some(channel)
    } else {
        None
    };

    // The owner may hold no roles. get_ranking is then i64::MAX, which is a
    // worse rank than every role, so a moderator would pass the check below.
    // Kick and ban already refuse this target.
    if member.id.user == server.owner && user.id != server.owner {
        return Err(create_error!(InvalidOperation));
    }

    // Resolve our ranking
    let our_ranking = query.get_member_rank().unwrap_or(i64::MIN);

    // Check that we have permissions to act against this member
    if member.id.user != user.id
        && member.get_ranking(query.server_ref().as_ref().unwrap()) <= our_ranking
    {
        return Err(create_error!(NotElevated));
    }

    // Check permissions against roles in diff
    if let Some(roles) = &data.roles {
        let current_roles = member.roles.iter().collect::<HashSet<&String>>();

        let new_roles = roles.iter().collect::<HashSet<&String>>();
        let added_roles: Vec<&&String> = new_roles.difference(&current_roles).collect();

        for role_id in added_roles {
            if let Some(role) = server.roles.get(*role_id) {
                if role.rank <= our_ranking {
                    return Err(create_error!(NotElevated));
                }

                if role.is_managed() {
                    return Err(create_error!(InvalidOperation));
                }
            } else {
                return Err(create_error!(InvalidRole));
            }
        }

        // A bot's managed role cannot be given by hand, so it cannot be taken
        // away by hand either: nobody could restore it afterwards.
        for role_id in current_roles.difference(&new_roles) {
            if server.roles.get(*role_id).is_some_and(|role| role.is_managed()) {
                return Err(create_error!(InvalidOperation));
            }
        }

        data.roles = Some(new_roles.into_iter().cloned().collect()) // deduplicate the roles.
    }

    if data.remove.contains(&v0::FieldsMember::Roles)
        && member
            .roles
            .iter()
            .any(|id| server.roles.get(id).is_some_and(|role| role.is_managed()))
    {
        return Err(create_error!(InvalidOperation));
    }

    if data.remove.contains(&v0::FieldsMember::VoiceChannel)
        && leaving.is_empty()
    {
        return Err(create_error!(NotConnected));
    }

    // Apply edits to the member object
    let v0::DataMemberEdit {
        nickname,
        pronouns,
        avatar,
        roles,
        timeout,
        remove,
        can_publish,
        can_receive,
        voice_channel: _,
    } = data;

    // roles and a timeout change what this member may do in a call too
    let voice_rights_changed = roles.is_some()
        || timeout.is_some()
        || remove.contains(&v0::FieldsMember::Roles)
        || remove.contains(&v0::FieldsMember::Timeout);

    let timed_out = timeout.is_some();

    let mut partial = PartialMember {
        nickname,
        pronouns,
        roles,
        timeout,
        can_publish,
        can_receive,
        ..Default::default()
    };

    // 1. Remove fields from object
    if remove.contains(&v0::FieldsMember::Avatar)
        && let Some(avatar) = &member.avatar
    {
        db.mark_attachment_as_deleted(&avatar.id).await?;
    }

    // 2. Apply new avatar
    if let Some(avatar) = avatar {
        partial.avatar = Some(File::use_user_avatar(db, &avatar, &user.id, &user.id).await?);
    }

    let remove = remove
        .into_iter()
        .map(Into::into)
        .collect::<Vec<FieldsMember>>();

    // whether they could talk before this edit (see `bot_voice_back`)
    let could_publish = member.can_publish;
    let before = member.generate_diff(&partial, &remove);

    member.update(db, partial.clone(), remove.clone()).await?;

    if timed_out {
        revolt_database::voice::leave_activity_in(&server.channels, &target_user.id).await?;
    }

    // out of the activity of their voice room at once, whatever LiveKit says
    if timed_out {
        for seat in get_user_voice_channels_in_server(&target_user.id, &server.id).await? {
            revolt_database::voice::leave_room_activity(&seat.id, &target_user.id).await?;
        }
    }

    AuditLogEntryAction::MemberEdit {
        user: member.id.user.clone(),
        before,
        after: partial,
    }
    .insert(
        db,
        server.id.clone(),
        reason,
        user.id.clone(),
        Some(member.id.user.clone()),
    )
    .await;

    if let Some(new_voice_channel) = new_voice_channel {
        if let Some(channel) = get_user_voice_channel_in_server(&target_user.id, &server.id).await?
        {
            let old_node = get_channel_node(&channel)
                .await?
                .ok_or_else(|| create_error!(NotConnected))?;

            let new_node = match get_channel_node(new_voice_channel.id()).await? {
                Some(node) => node,
                None => claim_channel_node(new_voice_channel.id(), &old_node).await?,
            };

            let new_user_voice_channel = UserVoiceChannel::from_channel(&new_voice_channel);
            let old_user_voice_channel = UserVoiceChannel {
                id: channel.clone(),
                server_id: new_user_voice_channel.server_id.clone(),
            };

            set_user_moved_from_voice(&channel, &new_user_voice_channel, &target_user.id).await?;
            set_user_moved_to_voice(
                new_voice_channel.id(),
                &old_user_voice_channel,
                &target_user.id,
            )
            .await?;

            let mut query = perms(db, &target_user).channel(&new_voice_channel);
            let permissions = calculate_channel_permissions(&mut query).await;

            finish_closing(voice_client, new_voice_channel.id()).await?;
            voice_client
                .create_room(&new_node, &new_voice_channel)
                .await?;
            let token = voice_client
                .create_token(&new_node, db, &target_user, permissions, &new_voice_channel)
                .await?;

            revoke_voice_reentry(&channel, &target_user.id).await?;
            clear_voice_reentry(new_voice_channel.id(), &target_user.id).await?;
            if target_user.id != user.id {
                note_moved_in(new_voice_channel.id(), &target_user.id).await?;
            }

            // A seat LiveKit no longer knows is stale: drop it here, since no
            // participant_left webhook will follow. One it did not answer for
            // is dropped too, and it is asked again until it does.
            if !take_out_of_room(voice_client, Some(&old_node), &channel, &target_user.id, None).await? {
                delete_voice_state(&old_user_voice_channel, &target_user.id).await?;
            }

            EventV1::UserMoveVoiceChannel {
                node: new_node,
                from: channel,
                to: new_voice_channel.id().to_string(),
                token,
            }
            .p(target_user.id.clone())
            .await;
        };
    } else if (voice_rights_changed
        || can_publish.is_some()
        || can_receive.is_some()
        || remove.contains(FieldsMember::CanPublish)
        || remove.contains(FieldsMember::CanReceive))
    {
        // in every room they sit in: one that fails must not leave the others
        // with the rights of before; the first failure is returned at the end
        let mut result = Ok(());
        for seat in get_user_voice_channels_in_server(&target_user.id, &server.id).await? {
            let synced = apply_rights_in_call(
                db,
                voice_client,
                &server,
                &target_user,
                &seat,
                bot_voice_back(target_user.bot.is_some(), could_publish, member.can_publish),
                target_user.id != user.id,
            )
            .await;
            if result.is_ok() {
                result = synced;
            }
        }
        result?;
    };

    if remove.contains(&FieldsMember::VoiceChannel) {
        for seat in &leaving {
            revoke_voice_reentry(&seat.id, &target_user.id).await?;
            remove_user_from_voice_channel(voice_client, seat, &target_user.id).await?;
        }
    };

    Ok(Json(member.into()))
}

/// Whether the acting member may take someone out of this room of the server
async fn assert_may_take_out(
    db: &Database,
    query: &DatabasePermissionQuery<'_>,
    permissions: PermissionValue,
    source_id: &str,
) -> Result<()> {
    let source = Reference::from_unchecked(source_id).as_channel(db).await?;
    calculate_channel_permissions(&mut query.clone().channel(&source))
        .await
        .throw_if_lacking_channel_permission(ChannelPermission::MoveMembers)?;
    // out of a member's temporary room: only the server's moderators. The
    // room's owner removes people with the room's own controls (older rooms
    // still give their owner Move Members there).
    if source.voice().is_some_and(|voice| voice.temporary.is_some()) {
        permissions.throw_if_lacking_channel_permission(ChannelPermission::MoveMembers)?;
    }
    Ok(())
}

/// What a member may do in a call they are in, after their roles, a timeout
/// or the server's mute changed. `voice_back`: a bot that can talk again;
/// `by_other`: not by its own hand.
async fn apply_rights_in_call(
    db: &Database,
    voice_client: &VoiceClient,
    server: &Server,
    target_user: &User,
    seat: &UserVoiceChannel,
    voice_back: bool,
    by_other: bool,
) -> Result<()> {
    // no node (the call just ended): nothing live to update
    let Some(node) = get_channel_node(&seat.id).await? else {
        return Ok(());
    };
    let channel = Reference::from_unchecked(&seat.id).as_channel(db).await?;

    sync_user_voice_permissions(db, voice_client, &node, target_user, &channel, Some(server), None)
        .await?;

    // A bot unmuted in a call: the voice server took its track down with
    // the mute and lets it talk again, but a bot never puts its track
    // back by itself (owner, 2026-12-01: Melzo stayed silent). The same
    // room again with a fresh pass, as a move: the bot reconnects and
    // publishes (see the bot docs of `UserMoveVoiceChannel`).
    if voice_back {
        let mut query = perms(db, target_user).channel(&channel);
        let permissions = calculate_channel_permissions(&mut query).await;
        let token = voice_client
            .create_token(&node, db, target_user, permissions, &channel)
            .await?;
        if by_other {
            note_moved_in(channel.id(), &target_user.id).await?;
        }
        EventV1::UserMoveVoiceChannel {
            node,
            from: channel.id().to_string(),
            to: channel.id().to_string(),
            token,
        }
        .p(target_user.id.clone())
        .await;
    }
    Ok(())
}

/// A bot that couldn't talk and now can, while it sits in a call: it is sent
/// to the same room again (its track came down with the mute)
fn bot_voice_back(is_bot: bool, could_publish: bool, can_publish: bool) -> bool {
    is_bot && !could_publish && can_publish
}

#[cfg(test)]
mod bot_voice_back_test {
    use super::bot_voice_back;

    #[test]
    fn only_a_bot_whose_mute_is_lifted_rejoins() {
        // unmuted bot: back in the room with a fresh pass
        assert!(bot_voice_back(true, false, true));
        // muted, or nothing changed: nothing sent
        assert!(!bot_voice_back(true, true, false));
        assert!(!bot_voice_back(true, true, true));
        assert!(!bot_voice_back(true, false, false));
        // people put their own track back: never moved
        assert!(!bot_voice_back(false, false, true));
    }
}

#[cfg(test)]
mod test {
    use crate::{
        rocket,
        util::test::{PubSubTestHelper, TestHarness},
    };
    use iso8601_timestamp::Timestamp;
    use revolt_database::{
        Channel, Member, PartialMember, Server, Session, User,
        events::client::EventV1,
        voice::{
            UserVoiceChannel, create_voice_state, get_user_voice_channel_in_server,
            set_channel_node,
        },
    };
    use revolt_models::v0;
    use revolt_permissions::{ChannelPermission, OverrideField};
    use rocket::http::{ContentType, Header, Status};

    /// A moderator role (Move Members), a plain member and a target member
    /// sitting in the first of two voice channels.
    struct VoiceServer {
        server: Server,
        from: Channel,
        to: Channel,
        moderator: Session,
        member: Session,
        target: User,
        moderator_role: String,
    }

    async fn voice_channel(
        harness: &TestHarness,
        server: &mut Server,
        max_users: Option<usize>,
    ) -> Channel {
        Channel::create_server_channel(
            &harness.db,
            server,
            v0::DataCreateServerChannel {
                channel_type: v0::LegacyServerChannelType::Voice,
                name: "Voice".to_string(),
                description: None,
                nsfw: Some(false),
                voice: Some(v0::VoiceInformation { max_users, stage: false, ..Default::default() }),
                announcement: None,
                category: None,
                private: None,
            },
            true,
        )
        .await
        .expect("`Channel`")
    }

    async fn setup(harness: &TestHarness, max_users: Option<usize>) -> VoiceServer {
        let (_, _, owner) = harness.new_user().await;
        let (mut server, _) = harness.new_server(&owner).await;
        let from = voice_channel(harness, &mut server, None).await;
        let to = voice_channel(harness, &mut server, max_users).await;

        let role = harness
            .new_role(
                &server,
                1,
                Some(OverrideField {
                    a: ChannelPermission::MoveMembers as i64,
                    d: 0,
                }),
            )
            .await;
        let server = harness.db.fetch_server(&server.id).await.unwrap();

        let (_, moderator, moderator_user) = harness.new_user().await;
        let (mut moderator_member, _) = Member::create(&harness.db, &server, &moderator_user, None)
            .await
            .unwrap();
        moderator_member
            .update(
                &harness.db,
                PartialMember {
                    roles: Some(vec![role.id.clone()]),
                    ..Default::default()
                },
                vec![],
            )
            .await
            .unwrap();

        let (_, member, member_user) = harness.new_user().await;
        Member::create(&harness.db, &server, &member_user, None)
            .await
            .unwrap();

        let (_, _, target) = harness.new_user().await;
        Member::create(&harness.db, &server, &target, None)
            .await
            .unwrap();

        set_channel_node(from.id(), "voicetest").await.unwrap();
        create_voice_state(
            &UserVoiceChannel::from_channel(&from),
            &target.id,
            Timestamp::now_utc(),
        )
        .await
        .unwrap();

        VoiceServer {
            server,
            from,
            to,
            moderator,
            member,
            target,
            moderator_role: role.id,
        }
    }

    async fn edit_target(
        harness: &TestHarness,
        session: &Session,
        setup: &VoiceServer,
        body: serde_json::Value,
    ) -> (Status, String) {
        let response = harness
            .client
            .patch(format!(
                "/servers/{}/members/{}",
                setup.server.id, setup.target.id
            ))
            .header(ContentType::JSON)
            .header(Header::new("x-session-token", session.token.to_string()))
            .body(body.to_string())
            .dispatch()
            .await;
        let status = response.status();
        (status, response.into_string().await.unwrap_or_default())
    }

    async fn deny_move_members(harness: &TestHarness, channel: &mut Channel, role: &str) {
        channel
            .set_role_permission(
                &harness.db,
                role,
                OverrideField {
                    a: 0,
                    d: ChannelPermission::MoveMembers as i64,
                },
            )
            .await
            .unwrap();
    }

    #[rocket::async_test]
    async fn member_without_move_members_cannot_move() {
        let harness = TestHarness::new().await;
        let setup = setup(&harness, None).await;

        let (status, body) = edit_target(
            &harness,
            &setup.member,
            &setup,
            json!({ "voice_channel": setup.to.id() }),
        )
        .await;

        assert_eq!(status, Status::Forbidden, "{body}");
        assert!(body.contains("MissingPermission"), "{body}");
        assert_eq!(
            get_user_voice_channel_in_server(&setup.target.id, &setup.server.id)
                .await
                .unwrap()
                .as_deref(),
            Some(setup.from.id())
        );
    }

    #[rocket::async_test]
    async fn member_without_move_members_cannot_disconnect() {
        let harness = TestHarness::new().await;
        let setup = setup(&harness, None).await;

        let (status, body) = edit_target(
            &harness,
            &setup.member,
            &setup,
            json!({ "remove": ["VoiceChannel"] }),
        )
        .await;

        assert_eq!(status, Status::Forbidden, "{body}");
    }

    #[rocket::async_test]
    async fn move_needs_move_members_in_target_channel() {
        let harness = TestHarness::new().await;
        let mut setup = setup(&harness, None).await;
        let role = setup.moderator_role.clone();
        deny_move_members(&harness, &mut setup.to, &role).await;

        let (status, body) = edit_target(
            &harness,
            &setup.moderator,
            &setup,
            json!({ "voice_channel": setup.to.id() }),
        )
        .await;

        assert_eq!(status, Status::Forbidden, "{body}");
        assert!(body.contains("MissingPermission"), "{body}");
    }

    #[rocket::async_test]
    async fn move_needs_move_members_in_source_channel() {
        let harness = TestHarness::new().await;
        let mut setup = setup(&harness, None).await;
        let role = setup.moderator_role.clone();
        deny_move_members(&harness, &mut setup.from, &role).await;

        let (status, body) = edit_target(
            &harness,
            &setup.moderator,
            &setup,
            json!({ "voice_channel": setup.to.id() }),
        )
        .await;

        assert_eq!(status, Status::Forbidden, "{body}");
        assert!(body.contains("MissingPermission"), "{body}");
    }

    #[rocket::async_test]
    async fn move_respects_user_limit() {
        let harness = TestHarness::new().await;
        let setup = setup(&harness, Some(1)).await;

        let (_, _, sitting) = harness.new_user().await;
        Member::create(&harness.db, &setup.server, &sitting, None)
            .await
            .unwrap();
        create_voice_state(
            &UserVoiceChannel::from_channel(&setup.to),
            &sitting.id,
            Timestamp::now_utc(),
        )
        .await
        .unwrap();

        let (status, body) = edit_target(
            &harness,
            &setup.moderator,
            &setup,
            json!({ "voice_channel": setup.to.id() }),
        )
        .await;

        assert!(body.contains("CannotJoinCall"), "{status} {body}");
    }

    #[rocket::async_test]
    async fn move_to_current_channel_is_rejected() {
        let harness = TestHarness::new().await;
        let setup = setup(&harness, None).await;

        let (status, body) = edit_target(
            &harness,
            &setup.moderator,
            &setup,
            json!({ "voice_channel": setup.from.id() }),
        )
        .await;

        assert!(body.contains("AlreadyConnected"), "{status} {body}");
    }

    #[rocket::async_test]
    async fn moderator_moves_member_to_other_channel() {
        let harness = TestHarness::new().await;
        let setup = setup(&harness, None).await;
        // private user events are published on "<user>!"
        let mut pubsub = PubSubTestHelper::new(&format!("{}!", setup.target.id)).await;

        let (status, body) = edit_target(
            &harness,
            &setup.moderator,
            &setup,
            json!({ "voice_channel": setup.to.id() }),
        )
        .await;

        assert_eq!(status, Status::Ok, "{body}");

        let event = pubsub
            .wait_for_event(|event| matches!(event, EventV1::UserMoveVoiceChannel { .. }))
            .await;
        let EventV1::UserMoveVoiceChannel {
            from, to, token, ..
        } = event
        else {
            unreachable!()
        };
        assert_eq!(from, setup.from.id());
        assert_eq!(to, setup.to.id());
        assert!(!token.is_empty());
    }

    /// The room `to` for adults only, and the target seventeen
    async fn closed_to_the_target(harness: &TestHarness, setup: &mut VoiceServer) {
        let mature = revolt_database::PartialChannel { nsfw: Some(true), ..Default::default() };
        setup.to.update(&harness.db, mature, vec![]).await.unwrap();
        let mut account = harness.db.fetch_account(&setup.target.id).await.unwrap();
        let now = Timestamp::now_utc();
        account.age = Some(revolt_database::AccountAge::declare((now.year() - 17, u8::from(now.month()))));
        account.save(&harness.db).await.unwrap();
    }

    #[rocket::async_test]
    async fn nobody_is_moved_into_a_room_closed_to_their_age() {
        let harness = TestHarness::new().await;
        let mut setup = setup(&harness, None).await;
        closed_to_the_target(&harness, &mut setup).await;
        let body = json!({ "voice_channel": setup.to.id() });
        let (status, body) = edit_target(&harness, &setup.moderator, &setup, body).await;
        assert_ne!(status, Status::Ok);
        assert!(body.contains("AgeRestricted"), "{body}");
    }

    #[rocket::async_test]
    async fn nobody_moves_themself_past_what_a_join_asks() {
        use revolt_database::voice::was_moved_in;
        let harness = TestHarness::new().await;
        // whoever moves others moves themself, too
        for mature in [true, false] {
            let mut setup = setup(&harness, None).await;
            let roles = PartialMember { roles: Some(vec![setup.moderator_role.clone()]), ..Default::default() };
            let mut member = harness.db.fetch_member(&setup.server.id, &setup.target.id).await.unwrap();
            member.update(&harness.db, roles, vec![]).await.unwrap();
            let (_, session) = harness.account_from_user(setup.target.id.clone()).await;
            if mature {
                closed_to_the_target(&harness, &mut setup).await;
            }
            let body = json!({ "voice_channel": setup.to.id() });
            let (status, body) = edit_target(&harness, &session, &setup, body).await;
            assert_eq!(status == Status::Ok, !mature, "{body}");
            assert!(!was_moved_in(setup.to.id(), &setup.target.id).await.unwrap(), "no pass by one's own hand");
        }
    }

    #[rocket::async_test]
    async fn nobody_is_moved_past_the_verification_level() {
        let harness = TestHarness::new().await;
        let setup = setup(&harness, None).await;
        let mut account = harness.db.fetch_account(&setup.target.id).await.unwrap();
        account.verification = revolt_database::EmailVerification::Pending {
            token: "x".to_string(),
            expiry: Timestamp::now_utc(),
        };
        account.save(&harness.db).await.unwrap();
        let mut server = harness.db.fetch_server(&setup.server.id).await.unwrap();
        let level = revolt_database::PartialServer {
            verification_level: Some(v0::ServerVerificationLevel::Low),
            ..Default::default()
        };
        server.update(&harness.db, level, vec![]).await.unwrap();
        let body = json!({ "voice_channel": setup.to.id() });
        let (status, body) = edit_target(&harness, &setup.moderator, &setup, body).await;
        assert_ne!(status, Status::Ok);
        assert!(body.contains("VerificationRequired"), "{body}");
    }

    /// A bot of its own in the target's place, sitting in both rooms
    async fn bot_in_both(harness: &TestHarness, setup: &mut VoiceServer) {
        let (_, _, owner) = harness.new_user().await;
        let (_, bot) = harness.new_bot(&owner).await;
        Member::create(&harness.db, &setup.server, &bot, None).await.unwrap();
        for room in [&setup.from, &setup.to] {
            // no such voice server: none can be asked, whether or not one
            // runs beside the tests
            set_channel_node(room.id(), "away").await.unwrap();
            create_voice_state(&UserVoiceChannel::from_channel(room), &bot.id, Timestamp::now_utc())
                .await
                .unwrap();
        }
        setup.target = bot;
    }

    async fn assert_out_of_both(setup: &VoiceServer) {
        use revolt_database::voice::{
            get_user_voice_channels, is_voice_reentry_revoked, is_voice_removal_waiting,
        };
        assert!(get_user_voice_channels(&setup.target.id).await.unwrap().is_empty());
        for room in [&setup.from, &setup.to] {
            assert!(is_voice_reentry_revoked(room.id(), &setup.target.id).await.unwrap());
            // the voice server is away in this test: it is asked again later
            assert!(is_voice_removal_waiting(room.id(), &setup.target.id).await.unwrap());
        }
    }

    #[rocket::async_test]
    async fn a_disconnect_reaches_every_room_a_bot_sits_in() {
        let harness = TestHarness::new().await;
        let mut setup = setup(&harness, None).await;
        bot_in_both(&harness, &mut setup).await;
        let (status, body) =
            edit_target(&harness, &setup.moderator, &setup, json!({ "remove": ["VoiceChannel"] })).await;
        assert_eq!(status, Status::Ok, "{body}");
        assert_out_of_both(&setup).await;
    }

    #[rocket::async_test]
    async fn a_disconnect_leaves_the_room_the_moderator_has_no_say_in() {
        let harness = TestHarness::new().await;
        let mut setup = setup(&harness, None).await;
        bot_in_both(&harness, &mut setup).await;
        let role = setup.moderator_role.clone();
        deny_move_members(&harness, &mut setup.to, &role).await;
        let (status, body) =
            edit_target(&harness, &setup.moderator, &setup, json!({ "remove": ["VoiceChannel"] })).await;
        assert_eq!(status, Status::Ok, "{body}");
        assert_eq!(
            revolt_database::voice::get_user_voice_channels(&setup.target.id).await.unwrap(),
            [UserVoiceChannel::from_channel(&setup.to)]
        );
    }

    #[rocket::async_test]
    async fn a_ban_and_a_kick_reach_every_room_while_the_voice_server_is_away() {
        let harness = TestHarness::new().await;
        for path in ["bans", "members"] {
            let mut setup = setup(&harness, None).await;
            bot_in_both(&harness, &mut setup).await;
            let owner = harness.db.fetch_user(&setup.server.owner).await.unwrap();
            let (_, session) = harness.account_from_user(owner.id.clone()).await;
            let path = format!("/servers/{}/{path}/{}", setup.server.id, setup.target.id);
            let request = if path.contains("/bans/") {
                harness.client.put(path).header(ContentType::JSON).body("{}")
            } else {
                harness.client.delete(path)
            };
            let response = request
                .header(Header::new("x-session-token", session.token.to_string()))
                .dispatch()
                .await;
            assert!(response.status().class().is_success(), "{:?}", response.status());
            assert_out_of_both(&setup).await;
        }
    }
}

#[cfg(test)]
mod managed_role_test {
    use crate::{rocket, util::test::TestHarness};
    use revolt_database::{Member, PartialMember, Role};
    use rocket::http::{ContentType, Header, Status};
    use serde_json::json;

    /// A bot's managed role cannot be given by hand, so it must not be taken
    /// away by hand either: once removed, nobody could restore it and the bot
    /// would stay without its permissions until it is removed and invited again.
    #[rocket::async_test]
    async fn managed_role_cannot_be_removed() {
        let harness = TestHarness::new().await;
        let (_, owner_session, owner) = harness.new_user().await;
        let (server, _) = harness.new_server(&owner).await;
        let (_, _, bot_user) = harness.new_user().await;
        let managed = Role::create_managed(
            &harness.db,
            &server,
            "bot".to_string(),
            bot_user.id.clone(),
        )
        .await
        .unwrap();
        let other = harness.new_role(&server, 5, None).await;
        let server = harness.db.fetch_server(&server.id).await.unwrap();
        let (mut member, _) = Member::create(&harness.db, &server, &bot_user, None)
            .await
            .unwrap();
        member
            .update(
                &harness.db,
                PartialMember {
                    roles: Some(vec![managed.id.clone(), other.id.clone()]),
                    ..Default::default()
                },
                vec![],
            )
            .await
            .unwrap();

        let edit = |body: serde_json::Value| {
            harness
                .client
                .patch(format!("/servers/{}/members/{}", server.id, bot_user.id))
                .header(ContentType::JSON)
                .header(Header::new("x-session-token", owner_session.token.clone()))
                .body(body.to_string())
                .dispatch()
        };

        // dropping the managed role from the list
        let response = edit(json!({ "roles": [other.id] })).await;
        assert_eq!(response.status(), Status::BadRequest);
        assert!(response
            .into_string()
            .await
            .unwrap_or_default()
            .contains("InvalidOperation"));

        // clearing every role
        let response = edit(json!({ "remove": ["Roles"] })).await;
        assert_eq!(response.status(), Status::BadRequest);

        // other roles can still be changed as long as the managed one stays
        let response = edit(json!({ "roles": [managed.id] })).await;
        assert_eq!(response.status(), Status::Ok);

        let member = harness
            .db
            .fetch_member(&server.id, &bot_user.id)
            .await
            .unwrap();
        assert_eq!(member.roles, vec![managed.id.clone()]);
    }
}
