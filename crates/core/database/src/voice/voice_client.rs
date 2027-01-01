use crate::{
    models::{Channel, User},
    voice::RoomMetadata,
    Database,
};
use livekit_api::{
    access_token::{AccessToken, VideoGrants},
    services::{
        room::{CreateRoomOptions, RoomClient as InnerRoomClient, UpdateParticipantOptions},
        ServiceError, ServiceResult, TwirpError, TwirpErrorCode,
    },
};
use livekit_protocol::{ParticipantInfo, ParticipantPermission, Room};
use revolt_config::{config, LiveKitNode};
use revolt_permissions::{ChannelPermission, PermissionValue};
use revolt_result::{create_error, Result, ToRevoltError};
use std::{collections::HashMap, future::Future, time::Duration};

use super::get_allowed_sources;

/// How long a join token opens its room. It is used at once: the clients ask
/// for one per join, also after a drop, and the voice server hands connected
/// people fresh ones itself (every five minutes, for ten). This leaves room
/// for a slow phone, a permission prompt and a moderator's move.
pub const JOIN_TOKEN_SECS: u64 = 10 * 60;

/// How long the voice server may take to take somebody out or close a room.
/// Whoever kicks or bans waits no longer; it is tried again (removals.rs).
const REMOVAL_WAIT: Duration = Duration::from_secs(3);

/// What the voice server said; None: it does not know the room or the person
async fn known<T>(answer: impl Future<Output = ServiceResult<T>>) -> Result<Option<T>> {
    match tokio::time::timeout(REMOVAL_WAIT, answer).await {
        Ok(Ok(it)) => Ok(Some(it)),
        Ok(Err(ServiceError::Twirp(TwirpError::Twirp(error)))) if error.code == TwirpErrorCode::NOT_FOUND => {
            Ok(None)
        }
        Ok(Err(error)) => {
            log::warn!("the voice server did not remove: {error:?}");
            Err(create_error!(LiveKitUnavailable))
        }
        Err(_) => Err(create_error!(LiveKitUnavailable)),
    }
}

/// Whether someone came in after they were to be taken out: another session
/// than the one meant, and a younger one
fn came_later(person: &ParticipantInfo, session: &str, asked_ms: i64) -> bool {
    let joined = match person.joined_at_ms {
        // an older voice server knows the second only: its end
        0 => person.joined_at * 1000 + 999,
        at => at,
    };
    person.sid != session && joined > asked_ms
}

#[derive(Debug)]
pub struct RoomClient {
    pub client: InnerRoomClient,
    pub node: LiveKitNode,
}

#[derive(Debug)]
pub struct VoiceClient {
    pub rooms: HashMap<String, RoomClient>,
}

impl VoiceClient {
    pub fn new(nodes: HashMap<String, LiveKitNode>) -> Self {
        Self {
            rooms: nodes
                .into_iter()
                .map(|(name, node)| {
                    (
                        name,
                        RoomClient {
                            client: InnerRoomClient::with_api_key(
                                &node.url,
                                &node.key,
                                &node.secret,
                            ),
                            node,
                        },
                    )
                })
                .collect(),
        }
    }

    pub fn is_enabled(&self) -> bool {
        !self.rooms.is_empty()
    }

    pub async fn from_revolt_config() -> Self {
        let config = config().await;

        Self::new(config.api.livekit.nodes.clone())
    }

    pub fn get_node(&self, name: &str) -> Result<&RoomClient> {
        self.rooms
            .get(name)
            .ok_or_else(|| create_error!(UnknownNode))
    }

    pub async fn create_token(
        &self,
        node: &str,
        db: &Database,
        user: &User,
        permissions: PermissionValue,
        channel: &Channel,
    ) -> Result<String> {
        let room = self.get_node(node)?;

        let limits = user.limits().await;
        let (server_can_publish, server_can_receive) =
            super::member_voice_flags(db, channel, &user.id).await?;
        // On a stage only speakers publish: the audience gets a token that
        // can subscribe but never publish, so its seat costs no tracks
        let is_stage = super::is_stage_channel(channel);
        let is_speaker = is_stage && super::is_stage_speaker(channel.id(), &user.id).await?;
        let allowed_sources = super::stage_sources(
            get_allowed_sources(&limits, permissions, server_can_publish),
            is_stage,
            is_speaker,
        );
        let can_publish = !allowed_sources.is_empty();
        let can_subscribe = server_can_receive
            && permissions.has_channel_permission(ChannelPermission::Listen);

        AccessToken::with_api_key(&room.node.key, &room.node.secret)
            .with_name(&revolt_models::v0::user_handle(&user.username, &user.discriminator))
            .with_identity(&user.id)
            .with_metadata(
                &serde_json::to_string(&user.clone().into(db, None).await).to_internal_error()?,
            )
            // Join tokens must outlive UI navigation / permission prompts / WebRTC setup.
            // A 10s TTL caused LiveKit "token is expired" before browsers could connect.
            .with_ttl(Duration::from_secs(JOIN_TOKEN_SECS))
            .with_grants(VideoGrants {
                room_join: true,
                can_publish,
                can_publish_data: false,
                can_publish_sources: allowed_sources
                    .into_iter()
                    .map(ToString::to_string)
                    .collect(),
                can_subscribe,
                room: channel.id().to_string(),
                ..Default::default()
            })
            .to_jwt()
            .to_internal_error()
    }

    pub async fn create_room(&self, node: &str, channel: &Channel) -> Result<Room> {
        let room = self.get_node(node)?;

        let metadata = RoomMetadata {
            server: channel.server().map(|id| id.to_string()),
        };

        room.client
            .create_room(
                channel.id(),
                CreateRoomOptions {
                    empty_timeout: 5 * 60, // 5 minutes,
                    // the voice server holds the same maximum as join_call
                    max_participants: super::VOICE_ROOM_MAX_USERS as u32,
                    metadata: serde_json::to_string(&metadata).to_internal_error()?,
                    ..Default::default()
                },
            )
            .await
            .to_internal_error()
    }

    pub async fn update_permissions(
        &self,
        node: &str,
        user: &User,
        channel_id: &str,
        new_permissions: ParticipantPermission,
        publish_sources: Vec<i32>,
    ) -> Result<ParticipantInfo> {
        let room = self.get_node(node)?;

        room.client
            .update_participant(
                channel_id,
                &user.id,
                UpdateParticipantOptions {
                    permission: Some(ParticipantPermission {
                        can_publish_sources: publish_sources,
                        ..new_permissions
                    }),
                    ..Default::default()
                },
            )
            .await
            .to_internal_error()
    }

    /// Take someone out of a room; false: they were not in it
    pub async fn remove_user(&self, node: &str, user_id: &str, channel_id: &str) -> Result<bool> {
        let room = self.get_node(node)?;

        Ok(known(room.client.remove_participant(channel_id, user_id)).await?.is_some())
    }

    /// Take out the session of someone that was there at `asked_ms`, not one
    /// they came back with since; false: it is gone
    pub async fn remove_session(
        &self,
        node: &str,
        user_id: &str,
        channel_id: &str,
        session: &str,
        asked_ms: i64,
    ) -> Result<bool> {
        let room = self.get_node(node)?;

        match known(room.client.get_participant(channel_id, user_id)).await? {
            Some(person) if !came_later(&person, session, asked_ms) => {
                self.remove_user(node, user_id, channel_id).await
            }
            _ => Ok(false),
        }
    }

    /// Close a room; false: there was none
    pub async fn delete_room(&self, node: &str, channel_id: &str) -> Result<bool> {
        let room = self.get_node(node)?;

        Ok(known(room.client.delete_room(channel_id)).await?.is_some())
    }

    pub async fn get_room_participants(
        &self,
        node: &str,
        channel_id: &str,
    ) -> Result<Vec<ParticipantInfo>> {
        let room = self.get_node(node)?;

        room.client
            .list_participants(channel_id)
            .await
            .to_internal_error()
    }
}
