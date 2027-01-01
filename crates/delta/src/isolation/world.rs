//! Two communities with the same content, and the people around them.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};

use revolt_database::{AccountAge, CreatorStanding, File, MFATicket, Metadata, PlatformPermission, PlatformRole};
use revolt_models::v0;
use rocket::http::{ContentType, Header, Method};
use serde_json::Value;

use super::{Answer, fill};
use crate::util::test::TestHarness;

/// In every name and text of A; nothing outside A has it
pub const MARK_A: &str = "zqax";
const MARK_B: &str = "zqbx";

pub struct Ask<'a> {
    pub actor: &'a str,
    pub method: Method,
    pub uri: &'a str,
    pub body: Option<String>,
    pub ticket: bool,
}

enum Pass {
    Session(String),
    Bot(String),
}

pub struct World {
    pub harness: TestHarness,
    /// Ids and codes of A and B by name
    pub a: HashMap<String, String>,
    b: HashMap<String, String>,
    /// Header and user id by actor
    passes: HashMap<String, (Pass, String)>,
    sent: AtomicU32,
}

/// Percent-encode what goes into a path or query
pub fn encode(text: &str) -> String {
    text.bytes()
        .map(|b| match b {
            b if b.is_ascii_alphanumeric() || b"-._~".contains(&b) => (b as char).to_string(),
            b => format!("%{b:02X}"),
        })
        .collect()
}

/// Names that mean the same on both sides
pub fn is_common(name: &str) -> bool {
    matches!(name, "new" | "soon" | "later" | "latest" | "past" | "soon_ms" | "png")
}

fn common(name: &str) -> Option<String> {
    let at = |hours: i64| (chrono::Utc::now() + chrono::Duration::hours(hours)).to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    Some(match name {
        "new" => ulid::Ulid::new().to_string(),
        "soon" => at(24),
        "later" => at(48),
        "latest" => at(72),
        "past" => at(-24),
        "soon_ms" => (chrono::Utc::now().timestamp_millis() + 86_400_000).to_string(),
        // the smallest picture there is
        "png" => "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==".into(),
        _ => return None,
    })
}

/// The activity of a bot while its owner tries it out: nobody else may know
fn activity(mark: &str) -> v0::RoomApp {
    let host = format!("{mark}.birds.org");
    v0::RoomApp {
        state: v0::RoomAppState::Testing,
        developer: format!("{mark} games"),
        description: format!("{mark} draws"),
        max_people: 8,
        mappings: vec![v0::RoomAppMapping { prefix: "/".into(), target: format!("https://{host}") }],
        platforms: vec![v0::RoomAppPlatform::Desktop],
        places: vec![v0::RoomAppPlace::Voice],
        verified_hosts: vec![v0::RoomAppVerifiedHost { host, method: v0::RoomAppProof::Dns, at: 1, lost_at: None }],
        revision: 1,
        ..Default::default()
    }
}

/// A server with everything switched on: a route that answers "switched off"
/// says nothing about who may use it
pub async fn harness() -> TestHarness {
    revolt_config::overwrite_config(|config| {
        let features = &mut config.features;
        features.webhooks_enabled = true;
        features.plugins_enabled = true;
        features.message_forwarding_enabled = true;
        features.polls_enabled = true;
        features.server_events_enabled = true;
        features.server_event_public_links = true;
        features.join_by_link_enabled = true;
        features.bot_dms_enabled = true;
        features.voice_clips_enabled = true;
        features.voice_recordings_enabled = true;
        features.saved_reminders.enabled = true;
        features.e2ee.enabled = true;
    })
    .await;
    TestHarness::new().await
}

impl World {
    pub async fn build(setup: &[(usize, String)]) -> World {
        let harness = harness().await;
        let mut world =
            World { harness, a: HashMap::new(), b: HashMap::new(), passes: HashMap::new(), sent: AtomicU32::new(0) };
        let mut failed = vec![];
        let stranger = world.person("stranger").await;
        for side in ['a', 'b'] {
            let mark = if side == 'a' { MARK_A } else { MARK_B };
            world.set(side, "mark", mark);
            world.set(side, "stranger", &stranger);
            for person in ["owner", "member", "friend", "banned", "removed"] {
                let id = world.person(&format!("{person}_{side}")).await;
                world.set(side, person, &id);
            }
            let owner = world.harness.db.fetch_user(&world.value(side, "owner")).await.unwrap();
            world.make_creator(&owner.id).await;
            let name = format!("{}{}", TestHarness::rand_string(), side);
            let (bot, _) = revolt_database::Bot::create(&world.harness.db, name, &owner, None).await.expect("bot");
            world.harness.describe_bot(&bot.id).await;
            let saved = world.harness.db.save_room_app(&bot.id, None, Some(&activity(mark))).await;
            assert!(saved.expect("activity"), "the bot has an activity");
            world.set(side, "bot", &bot.id);
            world.passes.insert(format!("bot_{side}"), (Pass::Bot(bot.token.clone()), bot.id.clone()));
            for (number, line) in setup {
                if let Err(problem) = world.step(side, line).await {
                    failed.push(format!("SETUP {side} line {number}: {problem}"));
                }
            }
        }
        for line in &failed {
            println!("{line}");
        }
        assert!(failed.is_empty() || std::env::var("ISOLATION_ONLY").is_ok(), "setup: {failed:#?}");
        world.sent.store(0, Ordering::Relaxed);
        world
    }

    pub fn sent(&self) -> u32 {
        self.sent.load(Ordering::Relaxed)
    }

    /// Ids and codes long enough that finding one in a record is no accident
    pub fn ids(&self, side: char) -> Vec<String> {
        let map = if side == 'a' { &self.a } else { &self.b };
        // the banned and the removed one are outside: their own things are not A's
        let outside = ["stranger", "banned", "removed"];
        map.iter().filter(|(name, id)| !outside.contains(&name.as_str()) && id.len() >= 20).map(|(_, id)| id.clone()).collect()
    }

    async fn person(&mut self, name: &str) -> String {
        let (_, session, user) = self.harness.new_user().await;
        self.passes.insert(name.to_string(), (Pass::Session(session.token), user.id.clone()));
        user.id
    }

    /// The owners also design profile decorations
    async fn make_creator(&self, user: &str) {
        let role = PlatformRole {
            id: user.to_string(),
            permissions: vec![PlatformPermission::CosmeticsSubmit, PlatformPermission::CosmeticsManageOwn],
            creator: Some(CreatorStanding::Active),
            show_public_name: false,
            updated_at: 0,
            updated_by: "test".to_string(),
        };
        self.harness.db.save_platform_role(&role).await.expect("role");
        let mut account = self.harness.db.fetch_account(user).await.expect("account");
        account.age = Some(AccountAge::declare((1990, 1)));
        account.save(&self.harness.db).await.expect("account");
    }

    fn set(&mut self, side: char, name: &str, value: &str) {
        let map = if side == 'a' { &mut self.a } else { &mut self.b };
        map.insert(name.to_string(), value.to_string());
    }

    pub fn value(&self, side: char, name: &str) -> String {
        let map = if side == 'a' { &self.a } else { &self.b };
        common(name).or_else(|| map.get(name).cloned()).unwrap_or_else(|| format!("missing-{name}"))
    }

    /// One line of `@setup`, for one side:
    /// `<who>[!] <METHOD> <path> [body] > name=path.in.answer …` (`!` with an
    /// MFA ticket) or `file <tag> <who> > name`
    async fn step(&mut self, side: char, line: &str) -> Result<(), String> {
        let (request, wanted) = line.split_once(" > ").unwrap_or((line, ""));
        let mut words = request.splitn(4, ' ');
        let (who, second, third, body) =
            (words.next().unwrap(), words.next().unwrap_or_default(), words.next().unwrap_or_default(), words.next());
        if who == "file" {
            let uploader = self.value(side, third);
            let id = format!("{}{}", TestHarness::rand_string(), ulid::Ulid::new());
            // a sound counts only with the length the file server measured
            let picture = TestHarness::listing_picture(second);
            let metadata = match second {
                "sounds" => Metadata::Audio { duration_ms: Some(1000) },
                _ => picture.metadata.clone(),
            };
            let file = File {
                metadata,
                id: id.clone(),
                uploader_id: Some(uploader),
                filename: format!("{}.png", self.value(side, "mark")),
                hash: Some(id.clone()),
                ..picture
            };
            self.harness.db.insert_attachment(&file).await.map_err(|error| format!("{error:?}"))?;
            self.set(side, wanted.trim(), &id);
            return Ok(());
        }
        let (who, ticket) = who.strip_suffix('!').map_or((who, false), |who| (who, true));
        let actor = format!("{who}_{side}");
        let value = |name: &str| self.value(side, name);
        let uri = fill(third, |name| encode(&value(name)));
        let method = second.parse().map_err(|_| format!("no method {second}"))?;
        let body = body.map(|body| fill(body, value));
        let answer = self.request(Ask { actor: &actor, method, uri: &uri, body, ticket }).await;
        if !(200..300).contains(&answer.status) {
            return Err(format!("{request}: {} {}", answer.status, answer.text.chars().take(400).collect::<String>()));
        }
        let json: Value = serde_json::from_str(&answer.text).unwrap_or_default();
        for pair in wanted.split_whitespace() {
            let (name, path) = pair.split_once('=').expect("name=path");
            let found = path.split('.').try_fold(&json, |at, key| match key.parse::<usize>() {
                Ok(index) => at.get(index),
                // `*` is the first value of an object
                Err(_) if key == "*" => at.as_object().and_then(|object| object.values().next()),
                Err(_) => at.get(key),
            });
            let found = found
                .and_then(|value| value.as_str().map(str::to_string).or_else(|| value.is_number().then(|| value.to_string())))
                .ok_or_else(|| format!("{request}: no {path} in {}", answer.text.chars().take(600).collect::<String>()))?;
            self.set(side, name, &found);
        }
        Ok(())
    }

    /// `owner`, `member` … are those of A; `rival` is the owner of B
    fn pass(&self, actor: &str) -> Option<&(Pass, String)> {
        let name = match actor {
            "anon" => return None,
            "rival" => "owner_b",
            "rivalbot" => "bot_b",
            "stranger" => "stranger",
            side if side.ends_with("_a") || side.ends_with("_b") => side,
            of_a => &format!("{of_a}_a"),
        };
        Some(self.passes.get(name).unwrap_or_else(|| panic!("nobody called {actor}")))
    }

    pub async fn request(&self, send: Ask<'_>) -> Answer {
        let count = self.sent.fetch_add(1, Ordering::Relaxed);
        // a new address each time: too many refusals block an address
        let address = std::net::SocketAddr::from(([10, 77, (count >> 8) as u8, count as u8], 4000));
        let mut request = self.harness.client.req(send.method, send.uri.to_string()).remote(address);
        if let Some((pass, user)) = self.pass(send.actor) {
            request = request.header(match pass {
                Pass::Session(token) => Header::new("x-session-token", token.clone()),
                Pass::Bot(token) => Header::new("x-bot-token", token.clone()),
            });
            if send.ticket {
                let ticket = MFATicket::new(user.clone(), true);
                ticket.save(&self.harness.db).await.expect("ticket");
                request = request.header(Header::new("x-mfa-ticket", ticket.token));
            }
        }
        if let Some(body) = send.body {
            request = request.header(ContentType::JSON).body(body);
        }
        let response = request.dispatch().await;
        let status = response.status().code;
        Answer { status, text: response.into_string().await.unwrap_or_default() }
    }
}
