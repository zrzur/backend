use revolt_models::v0::RoomApp;
use revolt_result::Result;
use ulid::Ulid;

use crate::{
    events::client::EventV1, BotInformation, Database, PartialUser, RatelimitEvent,
    RatelimitEventType, RemovalIntention, User,
};

auto_derived_partial!(
    /// Bot
    pub struct Bot {
        /// Bot Id
        ///
        /// This equals the associated bot user's id.
        #[serde(rename = "_id")]
        pub id: String,
        /// User Id of the bot owner
        pub owner: String,
        /// The token, only right after it was made (creation or reset) so it
        /// can be shown once; never stored
        #[serde(skip)]
        pub token: String,
        /// SHA-256 of the token (hex); the only form that is stored
        #[serde(default)]
        pub token_hash: String,
        /// Whether the bot is public
        /// (may be invited by anyone)
        pub public: bool,
        /// The permissions the bot will ask to have upon being invited to a server,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub default_permissions: Option<i64>,

        /// Whether to enable analytics
        #[serde(skip_serializing_if = "crate::if_false", default)]
        pub analytics: bool,
        /// Whether this bot should be publicly discoverable
        #[serde(skip_serializing_if = "crate::if_false", default)]
        pub discoverable: bool,
        /// Reserved; URL for handling interactions
        #[serde(skip_serializing_if = "String::is_empty", default)]
        pub interactions_url: String,
        /// URL for terms of service
        #[serde(skip_serializing_if = "String::is_empty", default)]
        pub terms_of_service_url: String,
        /// URL for privacy policy
        #[serde(skip_serializing_if = "String::is_empty", default)]
        pub privacy_policy_url: String,
        /// Website or documentation
        #[serde(skip_serializing_if = "String::is_empty", default)]
        pub website_url: String,
        /// Where users get help
        #[serde(skip_serializing_if = "String::is_empty", default)]
        pub support_url: String,

        /// Enum of bot flags
        #[serde(skip_serializing_if = "Option::is_none")]
        pub flags: Option<i32>,

        /// Privileged gateway intents the owner has enabled
        /// (`v0::GatewayIntents`); bots from before intents get all three
        /// in migration 66
        #[serde(default)]
        pub privileged_intents: i64,
        /// Privileged intents Trust & Safety approved; past
        /// [UNVERIFIED_BOT_SERVER_LIMIT] servers only these stay on
        #[serde(default)]
        pub approved_intents: i64,

        /// Checked HTTPS address that receives this bot's interactions
        /// instead of the gateway
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub interactions_endpoint: Option<String>,
        /// Generation of the signing secret, 0 for none yet. The secret
        /// itself is derived (`interactions_secret`), never stored.
        #[serde(default)]
        pub interactions_secret_version: i32,

        /// The owner chose to show who made the bot on its public page
        #[serde(skip_serializing_if = "crate::if_false", default)]
        pub show_creator: bool,

        /// The bot's official server, linked by its owner once the bot is
        /// verified; the server gets the custom invite link named after the
        /// bot (`VanityPath::VerifiedBot`)
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub official_server: Option<String>,

        /// The bot's activity, a page people open together in a room
        /// (proposal 0067). Changed only through `save_room_app`.
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub room_app: Option<RoomApp>,
    },
    "PartialBot"
);

/// Servers an unverified bot may be in
pub const UNVERIFIED_BOT_SERVER_LIMIT: usize = 100;

auto_derived!(
    /// Optional fields on bot object
    pub enum FieldsBot {
        Token,
        InteractionsURL,
        InteractionsEndpoint,
        PrivacyPolicyURL,
        TermsOfServiceURL,
        WebsiteURL,
        SupportURL,
        OfficialServer,
    }
);

#[allow(clippy::derivable_impls)]
impl Default for Bot {
    fn default() -> Self {
        Self {
            id: Default::default(),
            owner: Default::default(),
            token: Default::default(),
            token_hash: Default::default(),
            public: Default::default(),
            default_permissions: Default::default(),
            analytics: Default::default(),
            discoverable: Default::default(),
            interactions_url: Default::default(),
            terms_of_service_url: Default::default(),
            privacy_policy_url: Default::default(),
            website_url: Default::default(),
            support_url: Default::default(),
            flags: Default::default(),
            privileged_intents: Default::default(),
            approved_intents: Default::default(),
            interactions_endpoint: Default::default(),
            interactions_secret_version: Default::default(),
            room_app: None,
            show_creator: Default::default(),
            official_server: Default::default(),
        }
    }
}

#[allow(clippy::disallowed_methods)]
impl Bot {
    /// Create a new bot
    pub async fn create<D>(
        db: &Database,
        username: String,
        owner: &User,
        data: D,
    ) -> Result<(Bot, User)>
    where
        D: Into<Option<PartialBot>>,
    {
        Bot::create_with_display_name(db, username, None, owner, data).await
    }

    /// [`Bot::create`] with the name people see set in the same write as the
    /// bot's user, so a failure never leaves a bot without it
    pub async fn create_with_display_name<D>(
        db: &Database,
        username: String,
        display_name: Option<String>,
        owner: &User,
        data: D,
    ) -> Result<(Bot, User)>
    where
        D: Into<Option<PartialBot>>,
    {
        if owner.bot.is_some() {
            return Err(create_error!(IsBot));
        }

        // the Zrzur team has no cap and no pace
        let team = crate::has_unlimited_designs(db, owner).await?;
        if !team && db.get_number_of_bots_by_user(&owner.id).await? >= owner.limits().await.bots {
            return Err(create_error!(ReachedMaximumBots));
        }

        // making bots is paced, per day and per week (deleting one doesn't
        // give a creation back)
        let config = revolt_config::config().await;
        let global = &config.features.limits.global;
        if team {
            RatelimitEvent::create(db, owner.id.clone(), RatelimitEventType::BotCreation).await?;
        } else {
            // counted and checked in one step: two at once can't both take
            // the last place
            let limits = [
                (crate::PACE_DAY, global.bot_creations_per_day),
                (crate::PACE_WEEK, global.bot_creations_per_week),
            ];
            if let crate::RatelimitClaim::Over { index, resets_at } = RatelimitEvent::claim(
                db,
                &owner.id,
                RatelimitEventType::BotCreation,
                &limits,
            )
            .await?
            {
                let days = if index == 0 { 1u32 } else { 7 };
                return Err(create_error!(TooManyBotCreations {
                    max: limits[index].1,
                    resets_at,
                    days: (days != 7).then_some(days)
                }));
            }
        }

        let id = Ulid::new().to_string();

        let user = User::create(
            db,
            username,
            Some(id.to_string()),
            Some(PartialUser {
                bot: Some(BotInformation {
                    owner: owner.id.to_string(),
                    verified: false,
                }),
                display_name,
                ..Default::default()
            }),
        )
        .await?;

        let (token, token_hash) = Bot::new_token(&id);
        let mut bot = Bot {
            id,
            owner: owner.id.to_string(),
            token,
            token_hash,
            ..Default::default()
        };

        if let Some(data) = data.into() {
            bot.apply_options(data);
        }

        db.insert_bot(&bot).await?;
        Ok((bot, user))
    }

    /// A new token and its hash. The token starts with `zrzur_bot_` and the
    /// bot's id, so a leaked one is easy to recognise (and scanners can
    /// match it); the secret part is 48 random characters.
    pub fn new_token(id: &str) -> (String, String) {
        let token = format!("zrzur_bot_{id}.{}", nanoid::nanoid!(48));
        let hash = hash_token(&token);
        (token, hash)
    }

    /// Remove a field from this object
    pub fn remove_field(&mut self, field: &FieldsBot) {
        match field {
            // a new token is made in `update`
            FieldsBot::Token => {}
            FieldsBot::InteractionsURL => {
                self.interactions_url = String::new();
            }
            FieldsBot::InteractionsEndpoint => {
                self.interactions_endpoint = None;
            }
            FieldsBot::PrivacyPolicyURL => self.privacy_policy_url = String::new(),
            FieldsBot::TermsOfServiceURL => self.terms_of_service_url = String::new(),
            FieldsBot::WebsiteURL => self.website_url = String::new(),
            FieldsBot::SupportURL => self.support_url = String::new(),
            FieldsBot::OfficialServer => self.official_server = None,
        }
    }

    /// Update this bot
    pub async fn update(
        &mut self,
        db: &Database,
        mut partial: PartialBot,
        remove: Vec<FieldsBot>,
    ) -> Result<()> {
        let reset = remove.contains(&FieldsBot::Token);
        if reset {
            let (token, hash) = Bot::new_token(&self.id);
            self.token = token;
            partial.token_hash = Some(hash);
        }

        for field in &remove {
            self.remove_field(field);
        }
        let remove: Vec<FieldsBot> = remove.into_iter().filter(|f| f != &FieldsBot::Token).collect();

        db.update_bot(&self.id, &partial, remove).await?;

        // the old token stops working everywhere at once
        if reset {
            EventV1::Logout.p(self.id.clone()).await;
        }

        // a bot that is stopped leaves its calls
        #[cfg(feature = "voice")]
        if partial.flags.is_some_and(|flags| flags & crate::BOT_FLAG_SUSPENDED != 0) {
            if let Err(error) = Box::pin(crate::voice::leave_all_voice(&self.id)).await {
                log::warn!("could not end the calls of the bot {}: {error:?}", self.id);
            }
        }

        self.apply_options(partial);
        Ok(())
    }

    /// Delete this bot: it leaves every server and group, its open
    /// connections close, and its user is marked deleted
    pub async fn delete(&self, db: &Database) -> Result<()> {
        for member in db.fetch_all_memberships(&self.id).await? {
            let server = match db.fetch_server(&member.id.server).await {
                Ok(server) => server,
                // a membership left behind by a server that is gone: drop it,
                // or the bot could never be deleted
                Err(error) if matches!(error.error_type, revolt_result::ErrorType::NotFound) => {
                    db.force_delete_member(&member.id).await?;
                    continue;
                }
                Err(error) => return Err(error),
            };

            member
                .remove(db, &server, RemovalIntention::Leave, true)
                .await?;

            server.cleanup_managed_bot_role(db, &self.id).await?;
        }

        // its official server's custom link goes with it
        crate::release_bot_official_server(db, self).await?;

        let user = db.fetch_user(&self.id).await?;
        // group DMs it was added to
        user.remove_from_all_groups(db).await?;

        let mut user = user;
        user.mark_deleted(db).await?;
        // its paid Discover places go to whoever waits next
        db.delete_promotions_for_target(&self.id).await?;
        // its slash commands go with it, in every server
        db.delete_all_application_commands(&self.id).await?;
        db.delete_oauth_application(&self.id).await?;
        // its activity: open sessions, the picture and what people allowed it
        #[cfg(feature = "voice")]
        if self.room_app.is_some() {
            crate::voice::end_app_sessions(&self.id).await?;
        }
        for id in self.room_app.iter().flat_map(crate::room_app_files) {
            db.mark_attachment_as_deleted(&id).await?;
        }
        db.delete_room_app_consents(&self.id).await?;
        db.delete_room_app_days(&self.id).await?;
        for link in db.delete_room_app_links(Some(&self.id), 0).await? {
            if let Some(picture) = link.picture {
                db.mark_attachment_as_deleted(&picture.id).await?;
            }
        }
        db.delete_bot(&self.id).await?;
        // its Verified Bot application ends, and the owner's Verified Bot
        // Developer badge follows (through the badge gate)
        crate::bot_programs_ended(db, &self.id, &self.owner, "bot_deleted").await;
        // its gateway connections end now, not at the next request. Only
        // after the bot is gone: a connection that reconnects at once must
        // find its token refused, not log in again.
        EventV1::Logout.p(self.id.clone()).await;
        Ok(())
    }
}

#[cfg(test)]
mod tests {

use lapin::{ExchangeKind, options::ExchangeDeclareOptions, types::FieldTable};
use crate::{Bot, FieldsBot, PartialBot, User};

    #[tokio::test]
    async fn crud() {
        database_test!(|db| async move {
            let owner = User::create(&db, "BotOwner".to_string(), None, None)
                .await
                .unwrap();

            let (bot, _) = Bot::create(
                &db,
                "Bot-Name".to_string(),
                &owner,
                PartialBot {
                    token: Some("my token".to_string()),
                    interactions_url: Some("some url".to_string()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();

            assert!(!bot.interactions_url.is_empty());

            let mut updated_bot = bot.clone();
            updated_bot
                .update(
                    &db,
                    PartialBot {
                        public: Some(true),
                        ..Default::default()
                    },
                    vec![FieldsBot::Token, FieldsBot::InteractionsURL],
                )
                .await
                .unwrap();

            let fetched_bot1 = db.fetch_bot(&bot.id).await.unwrap();
            // only the hash is stored: the new token is known right after the reset
            let fetched_bot2 = db.fetch_bot_by_token(&updated_bot.token).await.unwrap();
            assert!(fetched_bot1.token.is_empty());
            let fetched_bots = db.fetch_bots_by_user(&owner.id).await.unwrap();

            assert!(!bot.public);
            assert!(fetched_bot1.public);
            assert!(!bot.interactions_url.is_empty());
            assert!(fetched_bot1.interactions_url.is_empty());
            assert_ne!(bot.token, updated_bot.token);
            assert!(db.fetch_bot_by_token(&bot.token).await.is_err());
            let mut stored = updated_bot.clone();
            stored.token = String::new();
            assert_eq!(stored, fetched_bot1);
            assert_eq!(fetched_bot1, fetched_bot2);
            assert_eq!(fetched_bot1, fetched_bots[0]);
            assert_eq!(1, db.get_number_of_bots_by_user(&owner.id).await.unwrap());

            bot.delete(&db).await.unwrap();
            assert!(db.fetch_bot(&bot.id).await.is_err());
            assert_eq!(0, db.get_number_of_bots_by_user(&owner.id).await.unwrap());
            assert_eq!(db.fetch_user(&bot.id).await.unwrap().flags, Some(2))
        });
    }

    #[tokio::test]
    async fn past_the_server_limit_a_connection_gets_approved_intents_only() {
        use crate::{Member, MemberCompositeKey};
        use revolt_models::v0::GatewayIntents as I;

        database_test!(|db| async move {
            let owner = User::create(&db, "BotOwner".to_string(), None, None)
                .await
                .unwrap();
            let (mut bot, user) = Bot::create(&db, "Bot-Name".to_string(), &owner, None)
                .await
                .unwrap();
            let wanted = I::DEFAULT | I::MESSAGE_CONTENT;
            bot.update(
                &db,
                PartialBot {
                    privileged_intents: Some(I::MESSAGE_CONTENT as i64),
                    ..Default::default()
                },
                vec![],
            )
            .await
            .unwrap();
            assert_eq!(
                crate::connection_intents(&db, &user, Some(wanted)).await,
                Ok(wanted)
            );

            for n in 0..=crate::UNVERIFIED_BOT_SERVER_LIMIT {
                db.insert_or_merge_member(&Member {
                    id: MemberCompositeKey {
                        server: format!("server{n}"),
                        user: user.id.clone(),
                    },
                    ..Default::default()
                })
                .await
                .unwrap();
            }
            // left out, not refused: a running bot keeps its connection
            assert_eq!(
                crate::connection_intents(&db, &user, Some(wanted)).await,
                Ok(I::DEFAULT)
            );
            // an intent the owner never switched on still closes it
            // and says what is switched on, so the owner sees what was read
            assert_eq!(
                crate::connection_intents(&db, &user, Some(I::PRESENCE)).await,
                Err(crate::IntentRefusal::Missing {
                    missing: vec!["PRESENCE"],
                    switched_on: vec!["MESSAGE_CONTENT"],
                })
            );

            bot.update(
                &db,
                PartialBot {
                    approved_intents: Some(I::MESSAGE_CONTENT as i64),
                    ..Default::default()
                },
                vec![],
            )
            .await
            .unwrap();
            assert_eq!(
                crate::connection_intents(&db, &user, Some(wanted)).await,
                Ok(wanted)
            );
        });
    }

    #[tokio::test]
    async fn presence_is_hidden_from_bots_without_the_intent() {
        use revolt_models::v0::GatewayIntents as I;

        database_test!(|db| async move {
            let owner = User::create(&db, "BotOwner".to_string(), None, None)
                .await
                .unwrap();
            let (mut bot, reader) = Bot::create(&db, "Bot-Name".to_string(), &owner, None)
                .await
                .unwrap();

            let seen = |id: &str| -> revolt_models::v0::User {
                serde_json::from_value(serde_json::json!({
                    "_id": id,
                    "username": "someone",
                    "discriminator": "0001",
                    "relationship": "None",
                    "online": true,
                    "status": { "text": "away" },
                }))
                .unwrap()
            };

            let mut users = [seen("someone"), seen(&reader.id)];
            crate::hide_presence(&db, &reader, &mut users).await;
            assert!(!users[0].online && users[0].status.is_none());
            assert!(users[1].online, "a bot always sees itself");

            // people always see it
            let mut users = [seen("someone")];
            crate::hide_presence(&db, &owner, &mut users).await;
            assert!(users[0].online);

            bot.update(
                &db,
                PartialBot {
                    privileged_intents: Some(I::PRESENCE as i64),
                    ..Default::default()
                },
                vec![],
            )
            .await
            .unwrap();
            let mut users = [seen("someone")];
            crate::hide_presence(&db, &reader, &mut users).await;
            assert!(users[0].online && users[0].status.is_some());
        });
    }
}

/// Privileged gateway intents a user's requests may use: every one for
/// people, the ones the owner enabled for bots
pub async fn enabled_intents(db: &Database, user: &User) -> u64 {
    if user.bot.is_none() {
        return revolt_models::v0::GatewayIntents::ALL;
    }
    let Ok(bot) = db.fetch_bot(&user.id).await else {
        return 0;
    };
    let mut intents = bot.privileged_intents as u64;
    // past the limit only what Trust & Safety approved stays on
    let unapproved = intents
        & !(bot.approved_intents as u64)
        & revolt_models::v0::GatewayIntents::PRIVILEGED;
    if unapproved != 0
        && db.fetch_server_count(&bot.id).await.unwrap_or(usize::MAX) > UNVERIFIED_BOT_SERVER_LIMIT
    {
        intents &= !unapproved;
    }
    intents
}

/// The intents a bot's gateway connection gets: what it asked for (the free
/// ones if nothing), or the names of the privileged ones its owner has not
/// switched on. Past the server limit an unapproved intent is left out, not
/// refused: a running bot gets less, it is not cut off.
pub async fn connection_intents(
    db: &Database,
    user: &User,
    requested: Option<u64>,
) -> std::result::Result<u64, IntentRefusal> {
    use revolt_models::v0::GatewayIntents;
    // A bot that can't be read is not a bot without intents: refusing with
    // 4014 here told bots "switched off" (and made them stop) when only the
    // read failed
    let switched_on = match db.fetch_bot(&user.id).await {
        Ok(bot) => bot.privileged_intents,
        Err(error) if matches!(error.error_type, revolt_result::ErrorType::NotFound) => 0,
        Err(_) => return Err(IntentRefusal::Unavailable),
    };
    let intents = GatewayIntents::resolve(requested, switched_on).map_err(|missing| {
        IntentRefusal::Missing {
            missing,
            switched_on: GatewayIntents::privileged_names(switched_on as u64),
        }
    })?;
    Ok(intents & (!GatewayIntents::PRIVILEGED | enabled_intents(db, user).await))
}

/// Why a bot's gateway connection can't have the intents it asked for
#[derive(Debug, PartialEq, Eq)]
pub enum IntentRefusal {
    /// Privileged intents asked for but not switched on, and the ones that
    /// are switched on (as read for this connection)
    Missing {
        missing: Vec<&'static str>,
        switched_on: Vec<&'static str>,
    },
    /// The bot could not be read; try again later
    Unavailable,
}

impl IntentRefusal {
    /// The names asked for but not switched on
    pub fn missing(&self) -> &[&'static str] {
        match self {
            IntentRefusal::Missing { missing, .. } => missing,
            IntentRefusal::Unavailable => &[],
        }
    }
}

/// Hide who is online, and their status, from a bot without the Presence
/// intent; a bot always sees itself. The gateway does the same to events.
pub async fn hide_presence(db: &Database, reader: &User, users: &mut [revolt_models::v0::User]) {
    if reader.bot.is_none()
        || enabled_intents(db, reader).await & revolt_models::v0::GatewayIntents::PRESENCE != 0
    {
        return;
    }
    for user in users.iter_mut().filter(|user| user.id != reader.id) {
        user.online = false;
        user.status = None;
        user.activities.clear();
    }
}

impl Bot {
    /// Whether Trust & Safety verified the bot
    pub fn is_verified(&self) -> bool {
        self.flags.unwrap_or_default() & revolt_models::v0::BotFlags::Verified as i32 != 0
    }
}

/// Hide what a bot without the Message Content intent may not read: every
/// message except its own, the ones in its DMs and the ones that mention it
pub fn hide_message_content(
    messages: &mut [revolt_models::v0::Message],
    reader: &str,
    direct_message: bool,
    intents: u64,
) {
    if direct_message || intents & revolt_models::v0::GatewayIntents::MESSAGE_CONTENT != 0 {
        return;
    }
    for message in messages {
        let mentioned = message
            .mentions
            .as_ref()
            .is_some_and(|m| m.iter().any(|id| id == reader));
        if message.author != reader && !mentioned {
            message.hide_content();
        }
    }
}

/// SHA-256 of a bot token (hex), as stored
pub fn hash_token(token: &str) -> String {
    crate::sha256_hex(token.as_bytes())
}

/// Compare two token hashes without leaking where they differ
pub fn same_token_hash(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}
