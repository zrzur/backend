use std::{
    collections::HashSet,
    future::Future,
    sync::{Arc, OnceLock},
    time::Duration,
};

use crate::events::{client::EventV1, rabbit::*};
use crate::User;
use lapin::{
    options::{BasicPublishOptions, ExchangeDeclareOptions},
    protocol::basic::AMQPProperties,
    types::{AMQPValue, FieldTable},
    BasicProperties, Channel, Connection, ConnectionProperties, Error as AMQPError, ExchangeKind,
};
use revolt_config::config;
use revolt_models::v0::PushNotification;
use revolt_result::Result;

use serde_json::to_string;

static AMQP_INSTANCE: OnceLock<AMQP> = OnceLock::new();

pub fn get_amqp() -> &'static AMQP {
    AMQP_INSTANCE.get().expect("No AMQP instance set.")
}

/// The AMQP instance, when this process has one (a notice is dropped,
/// never a panic, where none was set up)
pub fn try_get_amqp() -> Option<&'static AMQP> {
    AMQP_INSTANCE.get()
}

/// How long a starting service waits for RabbitMQ
const CONNECT_PATIENCE: Duration = Duration::from_secs(60);

/// Connect to the RabbitMQ of the configuration.
///
/// After a restart of the whole server RabbitMQ needs longer to come up than
/// the services: they used to panic at once and were restarted over and over
/// until it was there. They now try again for a minute; after that they fail
/// as before, so a wrong address or password still shows.
///
/// This connection does not come back by itself when it is lost: a service
/// that reads from queues exits then and is started again (see pushd).
pub async fn connect_rabbit() -> Connection {
    connect_with(ConnectionProperties::default()).await
}

async fn connect_with(properties: ConnectionProperties) -> Connection {
    let config = config().await;
    let uri = format!(
        "amqp://{}:{}@{}:{}",
        &config.rabbit.username,
        &config.rabbit.password,
        &config.rabbit.host,
        &config.rabbit.port,
    );

    retry_for(CONNECT_PATIENCE, || {
        Connection::connect(&uri, properties.clone())
    })
    .await
    .expect("Failed to connect to RabbitMQ")
}

/// Run `attempt` until it succeeds or `patience` is over (then its last
/// error); the pause between two tries doubles from half a second to four.
async fn retry_for<T, E, F, Fut>(patience: Duration, mut attempt: F) -> std::result::Result<T, E>
where
    E: std::fmt::Display,
    F: FnMut() -> Fut,
    Fut: Future<Output = std::result::Result<T, E>>,
{
    let started = tokio::time::Instant::now();
    let mut pause = Duration::from_millis(500);

    loop {
        match attempt().await {
            Ok(value) => return Ok(value),
            Err(error) if started.elapsed() + pause > patience => return Err(error),
            Err(error) => {
                warn!("RabbitMQ is not ready, trying again in {pause:?}: {error}");
                tokio::time::sleep(pause).await;
                pause = (pause * 2).min(Duration::from_secs(4));
            }
        }
    }
}

#[derive(Clone)]
pub struct AMQP {
    friend_request_accepted: Arc<Channel>,
    friend_request_received: Arc<Channel>,
    generic_message: Arc<Channel>,
    message_sent: Arc<Channel>,
    mass_mention_message_sent: Arc<Channel>,
    ack_notification_message: Arc<Channel>,
    dm_call_updated: Arc<Channel>,
    process_ack: Arc<Channel>,
    publish_event: Arc<Channel>,
    #[allow(unused)]
    connection: Arc<Connection>,
}

impl AMQP {
    pub async fn new(connection: Arc<Connection>) -> Self {
        Self::declare_exchanges(&connection).await;

        let this = Self {
            friend_request_accepted: Self::create_channel(&connection).await,
            friend_request_received: Self::create_channel(&connection).await,
            generic_message: Self::create_channel(&connection).await,
            message_sent: Self::create_channel(&connection).await,
            mass_mention_message_sent: Self::create_channel(&connection).await,
            ack_notification_message: Self::create_channel(&connection).await,
            dm_call_updated: Self::create_channel(&connection).await,
            process_ack: Self::create_channel(&connection).await,
            publish_event: Self::create_channel(&connection).await,
            connection,
        };

        let _ = AMQP_INSTANCE.set(this.clone());

        this
    }

    pub async fn new_auto() -> Self {
        // only sends: a queue that restarts, or a channel it closes, comes
        // back by itself. Before, everything sent through it (notifications,
        // calls, read states) failed until this service was restarted
        //
        // Once in the plain way first: it ends after a minute and says why (a
        // wrong password, say), which the endless tries below never would
        let _ = connect_rabbit().await.close(200, "it answers".into()).await;

        // by itself the library gives up for good after 16 tries (about a
        // quarter of an hour) and waits up to a minute between two of them
        let properties = ConnectionProperties::default()
            .configure_backoff(|tries| {
                tries
                    .with_min_delay(Duration::from_millis(500))
                    .with_max_delay(Duration::from_secs(5))
                    .without_max_times()
            })
            .enable_auto_recover();
        Self::new(Arc::new(connect_with(properties).await)).await
    }

    /// Make sure the exchanges we publish to exist.
    ///
    /// Publishing to a missing exchange makes RabbitMQ close the channel, after
    /// which every publish on it fails (events, acks, voice leave…). The
    /// notifications exchange is normally declared by pushd, which is not
    /// always running (e.g. local development). Declaring is idempotent; the
    /// kinds match those used by crond (topic) and pushd (direct).
    async fn declare_exchanges(connection: &Connection) {
        let config = revolt_config::config().await;

        let channel = match connection.create_channel().await {
            Ok(channel) => channel,
            Err(error) => {
                error!("Failed to open channel to declare exchanges: {error:?}");
                return;
            }
        };

        for (exchange, kind) in [
            (config.rabbit.default_exchange.clone(), ExchangeKind::Topic),
            (config.pushd.exchange.clone(), ExchangeKind::Direct),
        ] {
            if let Err(error) = channel
                .exchange_declare(
                    exchange.clone().into(),
                    kind,
                    ExchangeDeclareOptions {
                        durable: true,
                        ..Default::default()
                    },
                    FieldTable::default(),
                )
                .await
            {
                error!("Failed to declare exchange {exchange}: {error:?}");
                // a failed declare closes the channel
                return;
            }
        }

        let _ = channel.close(200, "exchanges declared".into()).await;
    }

    async fn create_channel(connection: &Connection) -> Arc<Channel> {
        Arc::new(
            connection
                .create_channel()
                .await
                .expect("Failed to create channel"),
        )
    }

    pub fn connection(&self) -> &Arc<Connection> {
        &self.connection
    }

    pub async fn friend_request_accepted(
        &self,
        accepted_request_user: &User,
        sent_request_user: &User,
    ) -> Result<(), AMQPError> {
        let config = revolt_config::config().await;
        let payload = FRAcceptedPayload {
            accepted_user: accepted_request_user.to_owned(),
            user: sent_request_user.id.clone(),
        };
        let payload = to_string(&payload).unwrap();

        debug!(
            "Sending friend request accept payload on channel {}: {}",
            config.pushd.get_fr_accepted_routing_key(),
            payload
        );

        self.friend_request_accepted
            .basic_publish(
                config.pushd.exchange.clone().into(),
                config.pushd.get_fr_accepted_routing_key().into(),
                BasicPublishOptions::default(),
                payload.as_bytes(),
                AMQPProperties::default()
                    .with_content_type("application/json".into())
                    .with_delivery_mode(2),
            )
            .await?;

        Ok(())
    }

    pub async fn friend_request_received(
        &self,
        received_request_user: &User,
        sent_request_user: &User,
    ) -> Result<(), AMQPError> {
        let config = revolt_config::config().await;
        let payload = FRReceivedPayload {
            from_user: sent_request_user.to_owned(),
            user: received_request_user.id.clone(),
        };
        let payload = to_string(&payload).unwrap();

        debug!(
            "Sending friend request received payload on channel {}: {}",
            config.pushd.get_fr_received_routing_key(),
            payload
        );

        self.friend_request_received
            .basic_publish(
                config.pushd.exchange.clone().into(),
                config.pushd.get_fr_received_routing_key().into(),
                BasicPublishOptions::default(),
                payload.as_bytes(),
                AMQPProperties::default()
                    .with_content_type("application/json".into())
                    .with_delivery_mode(2),
            )
            .await?;

        Ok(())
    }

    /// A notification from Zrzur itself to a user: every session, or only
    /// `session_id`; a click opens `url` (relative), else the app
    pub async fn generic_message(
        &self,
        user: &User,
        title: String,
        body: String,
        icon: Option<String>,
        session_id: Option<String>,
        url: Option<String>,
    ) -> Result<(), AMQPError> {
        let config = revolt_config::config().await;
        let payload = GenericPayload {
            title,
            body,
            icon,
            user: user.to_owned(),
            session_id,
            url,
        };
        let payload = to_string(&payload).unwrap();

        debug!(
            "Sending generic payload on channel {}: {}",
            config.pushd.get_generic_routing_key(),
            payload
        );

        self.generic_message
            .basic_publish(
                config.pushd.exchange.clone().into(),
                config.pushd.get_generic_routing_key().into(),
                BasicPublishOptions::default(),
                payload.as_bytes(),
                AMQPProperties::default()
                    .with_content_type("application/json".into())
                    .with_delivery_mode(2),
            )
            .await?;

        Ok(())
    }

    pub async fn message_sent(
        &self,
        recipients: Vec<String>,
        payload: PushNotification,
    ) -> Result<(), AMQPError> {
        if recipients.is_empty() {
            return Ok(());
        }

        let config = revolt_config::config().await;

        // Everyone is sent the push, online or not. Being online is any open
        // connection anywhere: a tab forgotten on a computer kept a locked
        // phone silent (owner, 2026-11-29). An open, visible page shows its
        // own notification and the service worker then shows none
        // (serviceWorker.ts, pageHandlesPush); one tag per channel keeps a
        // second one from piling up.
        let recipients = recipients
            .into_iter()
            .collect::<HashSet<String>>()
            .into_iter()
            .collect::<Vec<String>>();

        let payload = MessageSentPayload {
            notification: payload,
            users: recipients,
        };
        let payload = to_string(&payload).unwrap();

        debug!(
            "Sending message payload on channel {}: {}",
            config.pushd.get_message_routing_key(),
            payload
        );

        self.message_sent
            .basic_publish(
                config.pushd.exchange.clone().into(),
                config.pushd.get_message_routing_key().into(),
                BasicPublishOptions::default(),
                payload.as_bytes(),
                AMQPProperties::default()
                    .with_content_type("application/json".into())
                    .with_delivery_mode(2),
            )
            .await?;

        Ok(())
    }

    pub async fn mass_mention_message_sent(
        &self,
        server_id: String,
        payload: Vec<PushNotification>,
    ) -> Result<(), AMQPError> {
        let config = revolt_config::config().await;

        let payload = MassMessageSentPayload {
            notifications: payload,
            server_id,
        };
        let payload = to_string(&payload).unwrap();

        let routing_key = config.pushd.get_mass_mention_routing_key();

        debug!(
            "Sending mass mention payload on channel {}: {}",
            routing_key, payload
        );

        self.mass_mention_message_sent
            .basic_publish(
                config.pushd.exchange.clone().into(),
                routing_key.into(),
                BasicPublishOptions::default(),
                payload.as_bytes(),
                AMQPProperties::default()
                    .with_content_type("application/json".into())
                    .with_delivery_mode(2),
            )
            .await?;

        Ok(())
    }

    /// # Sends an ack to pushd to update badges on iPhones.
    /// Not to be confused with the process_ack function, which handles sending all acks to crond for processing.
    pub async fn ack_notification_message(
        &self,
        user_id: String,
        channel_id: String,
        message_id: String,
    ) -> Result<(), AMQPError> {
        let config = revolt_config::config().await;

        let payload = AckPayload {
            user_id: user_id.clone(),
            channel_id: channel_id.clone(),
            message_id,
        };
        let payload = to_string(&payload).unwrap();

        info!(
            "Sending ack payload on channel {}: {}",
            config.pushd.ack_queue, payload
        );

        let mut headers = FieldTable::default();
        headers.insert(
            "x-deduplication-header".into(),
            AMQPValue::LongString(format!("{}-{}", &user_id, &channel_id).into()),
        );

        self.ack_notification_message
            .basic_publish(
                config.pushd.exchange.clone().into(),
                config.pushd.ack_queue.into(),
                BasicPublishOptions::default(),
                payload.as_bytes(),
                AMQPProperties::default()
                    .with_content_type("application/json".into())
                    .with_delivery_mode(2),
            )
            .await?;

        Ok(())
    }

    /// # DM Call Update
    /// Used to send an update about a DM call, eg. start or end of a call.
    /// Recipients can be used to narrow the scope of recipients, otherwise all recipients will be notified.
    /// `ended` refers to the ringing period, not necessarily the call itself.
    pub async fn dm_call_updated(
        &self,
        initiator_id: &str,
        channel_id: &str,
        started_at: Option<&str>,
        ended: bool,
        recipients: Option<Vec<String>>,
    ) -> Result<(), AMQPError> {
        let config = revolt_config::config().await;

        let payload = InternalDmCallPayload {
            payload: DmCallPayload {
                initiator_id: initiator_id.to_string(),
                channel_id: channel_id.to_string(),
                started_at: started_at.map(|f| f.to_string()),
                ended,
                reason: None,
            },
            recipients,
        };
        let payload = to_string(&payload).unwrap();

        debug!(
            "Sending dm call update payload on channel {}: {}",
            config.pushd.get_dm_call_routing_key(),
            payload
        );

        self.dm_call_updated
            .basic_publish(
                config.pushd.exchange.clone().into(),
                config.pushd.get_dm_call_routing_key().into(),
                BasicPublishOptions::default(),
                payload.as_bytes(),
                AMQPProperties::default()
                    .with_content_type("application/json".into())
                    .with_delivery_mode(2),
            )
            .await?;

        Ok(())
    }

    /// # Ringing ended for these people (declined, answered, missed, …)
    ///
    /// Their call notification is replaced by one that says why, instead of
    /// a second "is calling you".
    pub async fn dm_call_ring_ended(
        &self,
        initiator_id: &str,
        channel_id: &str,
        reason: crate::events::client::RingEndReason,
        recipients: Vec<String>,
    ) -> Result<(), AMQPError> {
        if recipients.is_empty() {
            return Ok(());
        }
        let config = revolt_config::config().await;

        let payload = to_string(&InternalDmCallPayload {
            payload: DmCallPayload {
                initiator_id: initiator_id.to_string(),
                channel_id: channel_id.to_string(),
                started_at: None,
                ended: true,
                reason: Some(reason),
            },
            recipients: Some(recipients),
        })
        .unwrap();

        self.dm_call_updated
            .basic_publish(
                config.pushd.exchange.clone().into(),
                config.pushd.get_dm_call_routing_key().into(),
                BasicPublishOptions::default(),
                payload.as_bytes(),
                AMQPProperties::default()
                    .with_content_type("application/json".into())
                    .with_delivery_mode(2),
            )
            .await?;

        Ok(())
    }

    /// # Send an ack to crond for processing
    pub async fn process_ack(
        &self,
        user_id: &str,
        channel_id: Option<&str>,
        server_id: Option<&str>,
    ) -> Result<(), AMQPError> {
        let config = revolt_config::config().await;

        let payload = AckEventPayload {
            user_id: user_id.to_string(),
            channel_id: channel_id.map(|value| value.to_string()),
            server_id: server_id.map(|value| value.to_string()),
        };
        let payload = to_string(&payload).unwrap();

        info!(
            "Sending ack processor event on exchange {}, channel {}: {}",
            config.rabbit.default_exchange, config.rabbit.queues.acks, payload
        );

        self.process_ack
            .basic_publish(
                config.rabbit.default_exchange.clone().into(),
                config.rabbit.queues.acks.into(),
                BasicPublishOptions::default(),
                payload.as_bytes(),
                AMQPProperties::default()
                    .with_content_type("application/json".into())
                    .with_delivery_mode(2),
            )
            .await?;

        Ok(())
    }

    /// The copy of a live event for a consumer of the operator's own, if
    /// they want it (`rabbit.copy_events`)
    pub async fn publish_event(&self, channel: String, event: &EventV1) -> Result<(), AMQPError> {
        if !config().await.rabbit.copy_events {
            return Ok(());
        }
        self.copy_event(channel, event).await
    }

    async fn copy_event(&self, channel: String, event: &EventV1) -> Result<(), AMQPError> {
        let mut headers = FieldTable::default();
        headers.insert("c".into(), AMQPValue::LongString(channel.into()));

        let config = config().await;

        self.publish_event
            .basic_publish(
                config.rabbit.default_exchange.clone().into(),
                config.rabbit.queues.events.into(),
                BasicPublishOptions::default(),
                &erltf_serde::to_bytes(event).unwrap(),
                BasicProperties::default().with_headers(headers),
            )
            .await?;

        Ok(())
    }

    pub async fn publish_event_broadcast(
        &self,
        channels: Vec<String>,
        event: &EventV1,
    ) -> Result<(), AMQPError> {
        if !config().await.rabbit.copy_events {
            return Ok(());
        }

        let mut headers = FieldTable::default();
        headers.insert(
            "c".into(),
            AMQPValue::FieldArray(
                channels
                    .into_iter()
                    .map(|c| AMQPValue::LongString(c.into()))
                    .collect::<Vec<_>>()
                    .into(),
            ),
        );

        let config = config().await;

        self.publish_event
            .basic_publish(
                config.rabbit.default_exchange.clone().into(),
                config.rabbit.queues.events.into(),
                BasicPublishOptions::default(),
                &erltf_serde::to_bytes(event).unwrap(),
                BasicProperties::default().with_headers(headers),
            )
            .await?;

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn waits_until_it_is_there() {
        let mut tries = 0;
        let result = retry_for(Duration::from_secs(60), || {
            tries += 1;
            let ready = tries == 3;
            async move { if ready { Ok("connected") } else { Err("refused") } }
        })
        .await;

        assert_eq!(result, Ok("connected"));
        assert_eq!(tries, 3);
    }

    #[tokio::test]
    async fn gives_up_with_the_last_error() {
        let started = tokio::time::Instant::now();
        let result: std::result::Result<(), _> =
            retry_for(Duration::from_secs(2), || async { Err("refused") }).await;

        assert_eq!(result, Err("refused"));
        // 0.5 + 1 s waited; the next pause of 2 s would pass the end
        assert!(started.elapsed() >= Duration::from_millis(1500));
    }

    /// Needs a RabbitMQ that is restarted while this runs (by hand):
    /// sending goes on by itself afterwards, and never waits long meanwhile.
    #[tokio::test]
    #[ignore]
    async fn sending_survives_a_restart_of_the_queue() {
        let amqp = AMQP::new_auto().await;
        let (mut sent, mut failed, mut slowest) = (0, 0, Duration::ZERO);
        // it was cut off once, and 25 messages in a row went out afterwards
        let mut in_a_row = 0;
        let end = tokio::time::Instant::now() + Duration::from_secs(120);
        while tokio::time::Instant::now() < end && (failed == 0 || in_a_row < 25) {
            let started = tokio::time::Instant::now();
            let ok = amqp
                .copy_event("trial".to_string(), &EventV1::Pong {
                        data: crate::events::client::Ping::Number(1),
                    })
                .await
                .is_ok();
            slowest = slowest.max(started.elapsed());
            sent += usize::from(ok);
            failed += usize::from(!ok);
            in_a_row = if ok { in_a_row + 1 } else { 0 };
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        println!("sent {sent}, failed {failed}, slowest {slowest:?}, in a row {in_a_row}");
        assert!(failed > 0, "the queue was not restarted");
        assert!(in_a_row >= 25 && slowest < Duration::from_secs(3));
    }
}
