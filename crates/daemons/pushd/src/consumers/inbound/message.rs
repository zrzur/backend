use std::{collections::HashMap, sync::Arc};

use crate::utils::{
    preferences::{self, MentionKind, PushContext},
    render_notification_content, Consumer,
};
use anyhow::Result;
use async_trait::async_trait;
use lapin::{message::Delivery, Channel, Connection};
use log::debug;
use revolt_database::{events::rabbit::*, Database};

#[derive(Clone)]
#[allow(unused)]
pub struct MessageConsumer {
    db: Database,
    connection: Arc<Connection>,
    channel: Arc<Channel>,
}

#[async_trait]
impl Consumer for MessageConsumer {
    async fn create(
        db: Database,
        connection: Arc<Connection>,
        channel: Arc<Channel>,
    ) -> Self {
        Self {
            db,
            connection,
            channel,
        }
    }

    fn channel(&self) -> &Arc<Channel> {
        &self.channel
    }

    /// This consumer handles delegating messages into their respective platform queues.
    async fn consume(&self, delivery: Delivery) -> Result<()> {
        let mut payload: MessageSentPayload = serde_json::from_slice(&delivery.data)?;

        if let Ok(body) = render_notification_content(&payload.notification, &self.db).await {
            payload.notification.raw_body = Some(payload.notification.body);
            payload.notification.body = body;
        }

        debug!("Received message event on origin");

        // only the people who want it: their mutes, levels and status
        // (utils/preferences.rs)
        let channel = &payload.notification.channel;
        let channel_id = channel.id();
        let server_id = match channel {
            revolt_models::v0::Channel::TextChannel { server, .. } => Some(server.as_str()),
            _ => None,
        };
        let mentioned = payload
            .notification
            .message
            .mentions
            .clone()
            .unwrap_or_default();
        let users = preferences::wanted(&self.db, &payload.users, |user| PushContext {
            channel_id,
            server_id,
            // in a server channel the push goes only to the people the
            // message mentions; in a conversation to everyone in it
            mentions_me: server_id.is_some() || mentioned.iter().any(|id| id == user),
            kind: MentionKind::Direct,
            unaccepted_request: matches!(
                channel,
                revolt_models::v0::Channel::DirectMessage { request_for: Some(id), .. } if id == user
            ),
        })
        .await;

        if let Ok(sessions) = revolt_database::Session::fetch_for_push(&self.db, &users).await
        {
            let config = revolt_config::config().await;
            for session in sessions {
                if let Some(sub) = session.subscription {
                    let mut sendable = PayloadToService {
                        notification: PayloadKind::MessageNotification(
                            payload.notification.clone(),
                        ),
                        token: sub.auth,
                        user_id: session.user_id,
                        session_id: session.id,
                        extras: HashMap::new(),
                    };

                    let routing_key = match sub.endpoint.as_str() {
                        "apn" => &config.pushd.apn.queue,
                        "fcm" => &config.pushd.fcm.queue,
                        endpoint => {
                            sendable.extras.insert("p256dh".to_string(), sub.p256dh);
                            sendable
                                .extras
                                .insert("endpoint".to_string(), endpoint.to_string());

                            &config.pushd.vapid.queue
                        }
                    };

                    let payload = serde_json::to_string(&sendable)?;
                    self.publish_message(payload.as_bytes(), &config.pushd.exchange, routing_key)
                        .await?;
                }
            }
        }

        Ok(())
    }
}
