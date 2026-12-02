use futures_lite::stream::StreamExt;
use lapin::{
    options::*,
    types::FieldTable,
    uri::{AMQPAuthority, AMQPQueryString, AMQPUri, AMQPUserInfo},
    ConnectionBuilder, ConnectionProperties, ExchangeKind,
};
use log::{debug, info, warn};
use redis_kiss::{get_connection, Conn as RedisConnection};
use revolt_config::config;
use revolt_database::{events::rabbit::AckEventPayload, util::acker, Database, AMQP};
use revolt_result::Result;
use serde_json;

pub async fn task(db: Database, amqp: AMQP) -> Result<()> {
    let config = config().await;

    let mut redis = get_connection()
        .await
        .expect("Failed to get redis connection");

    let uri = AMQPUri {
        scheme: lapin::uri::AMQPScheme::AMQP,
        authority: AMQPAuthority {
            userinfo: AMQPUserInfo {
                username: config.rabbit.username,
                password: config.rabbit.password,
            },
            host: config.rabbit.host,
            port: config.rabbit.port,
        },
        vhost: "/".to_string(),
        query: AMQPQueryString::default(),
    };

    let connection = ConnectionBuilder::new()
        .expect("Builder")
        .with_uri(uri)
        .with_properties(ConnectionProperties::default())
        .connect()
        .await
        .expect("Failed to connect to rabbitmq");

    let reader_channel = connection
        .create_channel()
        .await
        .expect("Failed to create channel");

    reader_channel
        .exchange_declare(
            config.rabbit.default_exchange.clone().into(),
            ExchangeKind::Topic,
            ExchangeDeclareOptions {
                durable: true,
                ..Default::default()
            },
            FieldTable::default(),
        )
        .await
        .expect("Failed to declare exchange");

    reader_channel
        .queue_declare(
            config.rabbit.queues.acks.clone().into(),
            QueueDeclareOptions {
                durable: true,
                ..Default::default()
            },
            FieldTable::default(),
        )
        .await
        .expect("Failed to bind queue");

    reader_channel
        .queue_bind(
            config.rabbit.queues.acks.clone().into(),
            config.rabbit.default_exchange.into(),
            config.rabbit.queues.acks.clone().into(),
            QueueBindOptions::default(),
            FieldTable::default(),
        )
        .await
        .expect("Failed to bind channel");

    // at most this many unacknowledged acks are handed to us at once
    reader_channel
        .basic_qos(100, BasicQosOptions::default())
        .await
        .expect("Failed to set prefetch");

    let mut consumer = reader_channel
        .basic_consume(
            config.rabbit.queues.acks.into(),
            "crond-ack-consumer".into(),
            BasicConsumeOptions::default(),
            FieldTable::default(),
        )
        .await
        .expect("Failed to create consumer");

    while let Some(delivery) = consumer.next().await {
        if let Ok(delivery) = delivery {
            let payload = serde_json::from_slice::<AckEventPayload>(&delivery.data);

            if let Ok(payload) = payload {
                debug!("Received ack event: {payload:?}");

                // an ack without a channel can never be processed
                let Some(channel_id) = payload.channel_id else {
                    warn!("Ack event without a channel from {}", payload.user_id);
                    _ = delivery.reject(BasicRejectOptions { requeue: false }).await;
                    continue;
                };

                if let Err(e) = process_channel_ack(
                    &db,
                    &amqp,
                    payload.user_id,
                    channel_id,
                    &mut redis,
                )
                .await
                {
                    revolt_config::capture_error(&e);
                    _ = delivery.reject(BasicRejectOptions { requeue: false }).await;
                } else {
                    _ = delivery.ack(BasicAckOptions { multiple: false }).await;
                }
            } else {
                revolt_config::capture_message(
                    format!("Failed to decode ack data: {:?}", delivery.data).as_str(),
                    revolt_config::Level::Error,
                );
                // it will never decode: drop it rather than leave it unacked
                _ = delivery.reject(BasicRejectOptions { requeue: false }).await;
            }
        }
    }
    Ok(())
}

#[allow(clippy::disallowed_methods)]
async fn process_channel_ack(
    db: &Database,
    amqp: &AMQP,
    user: String,
    channel: String,
    redis: &mut RedisConnection,
) -> Result<()> {
    // None: a queue message sent after its marker expired found the ack
    // already saved by an earlier one; nothing to do
    if let Some(message_id) = acker::take_ack(redis, &user, &channel).await? {
        let unread = db.fetch_unread(&user, &channel).await?;
        let updated = db.acknowledge_message(&channel, &user, &message_id).await?;

        info!("Set new state for ack: {}:{}:{}", channel, user, message_id);

        if let (Some(before), Some(after)) = (unread, updated) {
            let before_mentions = before.mentions.unwrap_or_default().len();
            let after_mentions = after.mentions.unwrap_or_default().len();

            if after_mentions < before_mentions {
                if let Err(err) = amqp
                    .ack_notification_message(user.to_string(), channel.to_string(), message_id)
                    .await
                {
                    revolt_config::capture_error(&err);
                }
            };
        }
    }

    Ok(())
}
