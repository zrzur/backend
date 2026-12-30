//! One Redis reader for the whole gateway.
//!
//! Every session used to open a Redis connection of its own: Redis takes
//! 10,000 by default, each had nine queues of its own (some megabytes for a
//! person in many servers), and an event for a busy room was read from JSON
//! once for every person in it. Now one connection follows each topic once,
//! an event is read once, and every session that follows its topic gets a
//! handle to the same event.
//!
//! One connection, not several: a session relies on events of different
//! topics arriving in the order they were sent.

use std::{
    collections::{HashMap, HashSet},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex as SyncMutex,
    },
};

use fred::{
    clients::SubscriberClient,
    error::{RedisError, RedisErrorKind},
    interfaces::{ClientLike, EventInterface, PubsubInterface},
    types::{Message, ReconnectPolicy, RedisConfig},
};
use redis_kiss::{PayloadType, REDIS_PAYLOAD_TYPE, REDIS_URI};
use revolt_config::report_internal_error;
use revolt_database::events::client::EventV1;
use sentry::Level;
use tokio::sync::{broadcast::error::RecvError, mpsc, Mutex};

/// Messages the one reader may be behind before some are lost. It does
/// little for each one, so this is seconds of a very busy service.
const READER_QUEUE: usize = 16_384;

/// Events that may wait for one session. An update about someone is
/// published once to each server they are in, so a person in many servers
/// gets it many times over (the copies are dropped by event id): 32 was too
/// few, 512 held for a person in 221 servers (2026-11-23). Room is only
/// taken for what really waits.
const SESSION_QUEUE: usize = 2048;

static HUB: Mutex<Option<Arc<Hub>>> = Mutex::const_new(None);

/// An event and the topic it was heard on
#[derive(Clone)]
pub struct Heard {
    pub topic: Arc<str>,
    pub event: Arc<EventV1>,
}

/// What a session's queue gave
pub enum Received {
    Message(Heard),
    /// The queue was full: this many events were lost
    Lagged(u64),
    /// The connection to Redis is gone for good
    Closed,
}

/// The way to one session
#[derive(Clone)]
struct Mailbox {
    queue: mpsc::Sender<Heard>,
    lost: Arc<AtomicU64>,
}

#[derive(Default)]
struct Directory {
    /// Every session, also one that follows nothing right now
    sessions: HashMap<u64, Mailbox>,
    /// Who follows a topic. A topic without followers is not in here
    topics: HashMap<Arc<str>, HashMap<u64, Mailbox>>,
    closed: bool,
}

impl Directory {
    /// Note `id` as a follower; the topics nobody followed before
    fn add(&mut self, id: u64, topics: &[Arc<str>]) -> Vec<Arc<str>> {
        let Some(mailbox) = self.sessions.get(&id).cloned() else {
            return vec![];
        };
        topics
            .iter()
            .filter(|topic| {
                let followers = self.topics.entry((*topic).clone()).or_default();
                let first = followers.is_empty();
                followers.insert(id, mailbox.clone());
                first
            })
            .cloned()
            .collect()
    }

    /// Take `id` off; the topics nobody follows any more
    fn remove(&mut self, id: u64, topics: &[Arc<str>]) -> Vec<Arc<str>> {
        topics
            .iter()
            .filter(|topic| {
                let Some(followers) = self.topics.get_mut(*topic) else {
                    return false;
                };
                followers.remove(&id);
                if !followers.is_empty() {
                    return false;
                }
                self.topics.remove(*topic);
                true
            })
            .cloned()
            .collect()
    }

    fn hand_out(&self, topic: &str, event: EventV1) {
        let Some((topic, followers)) = self.topics.get_key_value(topic) else {
            return;
        };
        let heard = Heard {
            topic: topic.clone(),
            event: Arc::new(event),
        };
        for mailbox in followers.values() {
            // never wait for one session: the others would wait with it
            if mailbox.queue.try_send(heard.clone()).is_err() {
                mailbox.lost.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
}

struct Hub {
    client: SubscriberClient,
    directory: SyncMutex<Directory>,
    /// Held while topics are followed or left at Redis: a session that finds
    /// a topic followed already can rely on it
    changing: Mutex<()>,
    next_id: AtomicU64,
}

impl Hub {
    async fn start() -> Result<Arc<Self>, RedisError> {
        let url = revolt_config::config()
            .await
            .database
            .redis_pubsub
            .unwrap_or(REDIS_URI.to_string());

        let mut builder = fred::types::Builder::from_config(RedisConfig::from_url(&url)?);
        builder.set_policy(ReconnectPolicy::new_exponential(8, 100, 30_000, 2));
        builder.with_performance_config(|performance| {
            performance.broadcast_channel_capacity = READER_QUEUE;
        });
        let client = builder.build_subscriber_client()?;
        client.init().await?;

        // Let Fred automatically re-subscribe to tracked channels on reconnect.
        client.manage_subscriptions();

        let hub = Arc::new(Self {
            client,
            directory: Default::default(),
            changing: Default::default(),
            next_id: Default::default(),
        });

        let closing = hub.clone();
        hub.client.on_error(move |error| {
            warn!("Redis subscriber error: {error:?}");
            // Transient errors (IO, timeout) are handled by the reconnect policy.
            if let RedisErrorKind::Canceled = error.kind() {
                closing.close();
            }
            Ok(())
        });

        let mut messages = hub.client.message_rx();
        let reading = hub.clone();
        tokio::spawn(async move {
            loop {
                match messages.recv().await {
                    Ok(message) => reading.read(message),
                    Err(RecvError::Lagged(missed)) => {
                        // whose they were is not known: every session starts again
                        error!("The event reader fell behind and lost {missed} events");
                        for mailbox in reading.directory().sessions.values() {
                            mailbox.lost.fetch_add(missed, Ordering::Relaxed);
                        }
                    }
                    Err(RecvError::Closed) => break reading.close(),
                }
            }
        });

        Ok(hub)
    }

    fn directory(&self) -> std::sync::MutexGuard<'_, Directory> {
        self.directory
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Redis is gone for good: every session ends, the next one to come
    /// starts a new hub
    fn close(&self) {
        *self.directory() = Directory {
            closed: true,
            ..Default::default()
        };
    }

    fn read(&self, message: Message) {
        let topic: &str = &message.channel;
        if !self.directory().topics.contains_key(topic) {
            return;
        }

        let event = match *REDIS_PAYLOAD_TYPE {
            PayloadType::Json => message.value.as_str().and_then(|s| {
                report_internal_error!(serde_json::from_str::<EventV1>(s.as_ref())).ok()
            }),
            PayloadType::Msgpack => message
                .value
                .as_bytes()
                .and_then(|b| report_internal_error!(rmp_serde::from_slice::<EventV1>(b)).ok()),
            PayloadType::Bincode => message
                .value
                .as_bytes()
                .and_then(|b| report_internal_error!(bincode::deserialize::<EventV1>(b)).ok()),
        };

        match event {
            Some(event) => self.directory().hand_out(topic, event),
            None => {
                let text = format!("Failed to deserialise an event for {topic}");
                error!("{text}");
                sentry::capture_message(&text, Level::Error);
            }
        }
    }

    async fn follow(&self, id: u64, topics: Vec<Arc<str>>) -> Result<(), RedisError> {
        let _changing = self.changing.lock().await;
        let fresh = self.directory().add(id, &topics);
        if fresh.is_empty() {
            return Ok(());
        }
        let result = self.client.subscribe(names(&fresh)).await;
        if result.is_err() {
            self.directory().remove(id, &topics);
        }
        result
    }

    async fn leave(&self, id: u64, topics: Vec<Arc<str>>, session_over: bool) -> Result<(), RedisError> {
        let _changing = self.changing.lock().await;
        let empty = {
            let mut directory = self.directory();
            if session_over {
                directory.sessions.remove(&id);
            }
            directory.remove(id, &topics)
        };
        // never without topics: that would leave every one
        if empty.is_empty() {
            return Ok(());
        }
        self.client.unsubscribe(names(&empty)).await
    }
}

fn names(topics: &[Arc<str>]) -> Vec<String> {
    topics.iter().map(|topic| topic.to_string()).collect()
}

/// A session's ear: follows topics and gives their events
pub struct Listener {
    hub: Arc<Hub>,
    id: u64,
    topics: HashSet<Arc<str>>,
    queue: mpsc::Receiver<Heard>,
    lost: Arc<AtomicU64>,
}

impl Listener {
    pub async fn new() -> Result<Self, RedisError> {
        let hub = {
            let mut current = HUB.lock().await;
            match &*current {
                Some(hub) if !hub.directory().closed => hub.clone(),
                _ => {
                    let hub = Hub::start().await?;
                    *current = Some(hub.clone());
                    hub
                }
            }
        };

        let id = hub.next_id.fetch_add(1, Ordering::Relaxed);
        let (sender, queue) = mpsc::channel(SESSION_QUEUE);
        let lost = Arc::new(AtomicU64::new(0));
        {
            let mut directory = hub.directory();
            // (closed in this very moment: the queue has no sender and ends)
            if !directory.closed {
                directory.sessions.insert(
                    id,
                    Mailbox {
                        queue: sender,
                        lost: lost.clone(),
                    },
                );
            }
        }
        Ok(Self {
            hub,
            id,
            topics: HashSet::new(),
            queue,
            lost,
        })
    }

    /// Follow these too. Once this returns, nothing sent to them is missed.
    pub async fn follow(&mut self, topics: impl IntoIterator<Item = String>) -> Result<(), RedisError> {
        let topics: Vec<Arc<str>> = topics
            .into_iter()
            .map(Arc::from)
            .filter(|topic| self.topics.insert(Arc::clone(topic)))
            .collect();
        if topics.is_empty() {
            return Ok(());
        }
        let (hub, id) = (self.hub.clone(), self.id);
        // a task of its own: a session that ends meanwhile must not leave a
        // topic noted as followed that is not
        tokio::spawn(async move { hub.follow(id, topics).await })
            .await
            .unwrap_or_else(|error| Err(RedisError::new(RedisErrorKind::Unknown, error.to_string())))
    }

    pub async fn leave(&mut self, topics: impl IntoIterator<Item = String>) -> Result<(), RedisError> {
        let topics: Vec<Arc<str>> = topics
            .into_iter()
            .filter_map(|topic| self.topics.take(topic.as_str()))
            .collect();
        if topics.is_empty() {
            return Ok(());
        }
        let (hub, id) = (self.hub.clone(), self.id);
        tokio::spawn(async move { hub.leave(id, topics, false).await })
            .await
            .unwrap_or_else(|error| Err(RedisError::new(RedisErrorKind::Unknown, error.to_string())))
    }

    /// Follow exactly these
    pub async fn follow_only(&mut self, topics: HashSet<String>) -> Result<(), RedisError> {
        let gone: Vec<String> = self
            .topics
            .iter()
            .filter(|topic| !topics.contains(&***topic))
            .map(|topic| topic.to_string())
            .collect();
        self.leave(gone).await?;
        self.follow(topics).await
    }

    /// The next event. (Dropping the future loses none.)
    pub async fn next(&mut self) -> Received {
        match self.queue.recv().await {
            None => Received::Closed,
            Some(heard) => match self.lost.load(Ordering::Relaxed) {
                0 => Received::Message(heard),
                lost => Received::Lagged(lost),
            },
        }
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        let (hub, id) = (self.hub.clone(), self.id);
        let topics = self.topics.drain().collect();
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                report_internal_error!(hub.leave(id, topics, true).await).ok();
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use revolt_database::events::client::Ping;

    fn event(n: usize) -> EventV1 {
        EventV1::Pong {
            data: Ping::Number(n),
        }
    }

    fn mailbox(size: usize) -> (Mailbox, mpsc::Receiver<Heard>) {
        let (queue, receiver) = mpsc::channel(size);
        (
            Mailbox {
                queue,
                lost: Default::default(),
            },
            receiver,
        )
    }

    /// Redis is asked once for a topic, and left with its last follower; a
    /// full queue costs only its own session events
    #[tokio::test]
    async fn a_topic_is_followed_once_for_everybody() {
        let mut directory = Directory::default();
        let (first, mut first_queue) = mailbox(8);
        let (second, mut second_queue) = mailbox(1);
        directory.sessions.insert(1, first);
        directory.sessions.insert(2, second.clone());
        let topics: Vec<Arc<str>> = vec!["a".into(), "b".into()];

        assert_eq!(directory.add(1, &topics).len(), 2);
        assert!(directory.add(2, &topics[..1]).is_empty());
        assert!(directory.add(3, &topics).is_empty(), "a session that is gone");

        for n in 0..3 {
            directory.hand_out("a", event(n));
        }
        directory.hand_out("nobody", event(9));
        for _ in 0..3 {
            assert_eq!(&*first_queue.try_recv().unwrap().topic, "a");
        }
        assert!(second_queue.try_recv().is_ok() && second_queue.try_recv().is_err());
        assert_eq!(second.lost.load(Ordering::Relaxed), 2);

        assert_eq!(&*directory.remove(1, &topics)[0], "b");
        assert_eq!(directory.remove(2, &topics).len(), 1);
        assert!(directory.topics.is_empty());
    }

    async fn heard(listener: &mut Listener) -> usize {
        let next = tokio::time::timeout(std::time::Duration::from_secs(5), listener.next());
        match next.await.expect("an event in time") {
            Received::Message(heard) => match &*heard.event {
                EventV1::Pong {
                    data: Ping::Number(n),
                } => *n,
                other => panic!("{other:?}"),
            },
            Received::Lagged(_) | Received::Closed => panic!("the queue ended"),
        }
    }

    /// Against a real Redis: two sessions on one connection
    #[tokio::test]
    async fn sessions_share_one_connection() {
        let topic = format!("hub-{}", ulid::Ulid::new());
        let mut stays = Listener::new().await.unwrap();
        let mut goes = Listener::new().await.unwrap();
        assert!(Arc::ptr_eq(&stays.hub, &goes.hub));
        stays.follow([topic.clone()]).await.unwrap();
        goes.follow([topic.clone()]).await.unwrap();

        redis_kiss::publish(topic.clone(), event(1)).await.unwrap();
        assert_eq!((heard(&mut stays).await, heard(&mut goes).await), (1, 1));

        // one leaves: the other goes on hearing
        drop(goes);
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        redis_kiss::publish(topic.clone(), event(2)).await.unwrap();
        assert_eq!(heard(&mut stays).await, 2);

        // and what is left is really left
        let other = format!("{topic}-other");
        stays.follow_only(HashSet::from([other.clone()])).await.unwrap();
        redis_kiss::publish(topic.clone(), event(3)).await.unwrap();
        redis_kiss::publish(other, event(4)).await.unwrap();
        assert_eq!(heard(&mut stays).await, 4);

        let hub = stays.hub.clone();
        drop(stays);
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        let directory = hub.directory();
        assert!(directory.topics.is_empty() && directory.sessions.is_empty());
    }
}
