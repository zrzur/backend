use std::{
    collections::{BTreeMap, HashSet},
    str::FromStr,
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};

use crate::{
    events::client::EventV1,
    Database, File, RatelimitEvent, UserPlus, AMQP,
};

use futures::future::join_all;
use iso8601_timestamp::Timestamp;
use once_cell::sync::Lazy;
use rand::seq::SliceRandom;
use regex::{Regex, RegexBuilder};
use revolt_config::{config, FeaturesLimits};
use revolt_models::v0::{self, UserBadges, UserFlags};
use revolt_presence::filter_online;
use revolt_result::{create_error, Result};
use ulid::Ulid;

/// Most times an hour a user's avatar and names are sent to every server
/// they are in (see [`User::announce_appearance`])
pub const APPEARANCE_FANOUTS_PER_HOUR: usize = 5;

/// The window of that limit in seconds (an hour; tests make it shorter)
pub static APPEARANCE_FANOUT_WINDOW_SECS: AtomicU64 = AtomicU64::new(60 * 60);

/// How often a held-back fan-out asks again whether the window has room
pub static APPEARANCE_FANOUT_RETRY_SECS: AtomicU64 = AtomicU64::new(60);

/// The limit is looked at and counted as one step (per process)
static APPEARANCE_FANOUT_GATE: Lazy<futures::lock::Mutex<()>> =
    Lazy::new(|| futures::lock::Mutex::new(()));

/// Users with a trailing fan-out waiting for the window to open
static APPEARANCE_FANOUT_TRAILING: Lazy<futures::lock::Mutex<HashSet<String>>> =
    Lazy::new(|| futures::lock::Mutex::new(HashSet::new()));

auto_derived_partial!(
    /// # User
    pub struct User {
        /// Unique Id
        #[serde(rename = "_id")]
        pub id: String,
        /// Username
        pub username: String,
        /// Discriminator
        pub discriminator: String,
        /// Display name
        #[serde(skip_serializing_if = "Option::is_none")]
        pub display_name: Option<String>,
        /// User's pronouns
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub pronouns: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        /// Avatar attachment
        pub avatar: Option<File>,
        /// Relationships with other users
        #[serde(skip_serializing_if = "Option::is_none")]
        pub relations: Option<Vec<Relationship>>,

        /// Bitfield of user badges
        #[serde(skip_serializing_if = "Option::is_none")]
        pub badges: Option<i32>,
        /// User's current status
        #[serde(skip_serializing_if = "Option::is_none")]
        pub status: Option<UserStatus>,
        /// User's profile page
        #[serde(skip_serializing_if = "Option::is_none")]
        pub profile: Option<UserProfile>,

        /// Enum of user flags
        #[serde(skip_serializing_if = "Option::is_none")]
        pub flags: Option<i32>,
        /// Whether this user is privileged
        #[serde(skip_serializing_if = "crate::if_false", default)]
        pub privileged: bool,
        /// Whether this is an official Zrzur account. Written only by the
        /// seed and the two-person staff route, never by a public API
        #[serde(skip_serializing_if = "crate::if_false", default)]
        pub official: bool,
        /// Whether this is a verified official bot: a bot Zrzur runs itself.
        /// Not the same as `official`; people use it like any bot. Written
        /// only by `zrzur-staff` on the server, never by an API
        #[serde(skip_serializing_if = "crate::if_false", default)]
        pub official_bot: bool,
        /// Name of an official account per language (`ar`, `en`, `de`);
        /// `display_name` is the fallback
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub official_names: Option<BTreeMap<String, String>>,
        /// Bot information
        #[serde(skip_serializing_if = "Option::is_none")]
        pub bot: Option<BotInformation>,
        /// Profile look (theme, name style, decoration)
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub style: Option<v0::UserStyle>,
        /// The server tag worn beside the name (proposal 0025): a copy of
        /// the server's tag, kept in step (or taken off) when it changes, so
        /// no message or member list looks the server up
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub server_tag: Option<v0::WornServerTag>,
        /// Zrzur Feather subscription state (never sent to other users)
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub plus: Option<UserPlus>,
        /// Who can message this user or add them to groups (never sent to other users)
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub privacy: Option<v0::UserPrivacy>,
        /// Language the person uses the app in, e.g. `ar` or `de` (never
        /// sent to other users); messages from Zrzur are written in it
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub locale: Option<String>,
        /// People this user ignores: no notifications, pings or ringing
        /// from them. Never sent to anyone, the ignored person included
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub ignored: Option<Vec<String>>,

        /// Time until user is unsuspended
        #[serde(skip_serializing_if = "Option::is_none")]
        pub suspended_until: Option<Timestamp>,
        /// Last acknowledged policy change
        pub last_acknowledged_policy_change: Timestamp,
    },
    "PartialUser"
);

auto_derived!(
    /// Optional fields on user object
    pub enum FieldsUser {
        Avatar,
        StatusText,
        StatusPresence,
        ProfileContent,
        ProfileBackground,
        DisplayName,
        Pronouns,
        Style,
        ServerTag,

        // internal fields
        Suspension,
        None,
    }

    /// User's relationship with another user (or themselves)
    pub enum RelationshipStatus {
        None,
        User,
        Friend,
        Outgoing,
        Incoming,
        Blocked,
        BlockedOther,
    }

    /// Relationship entry indicating current status with other user
    pub struct Relationship {
        #[serde(rename = "_id")]
        pub id: String,
        pub status: RelationshipStatus,
        /// An incoming friend request in the Spam folder (`util::dm_spam`
        /// in delta); any change of status clears it
        #[serde(skip_serializing_if = "crate::if_false", default)]
        pub spam: bool,
    }

    /// Presence status
    pub enum Presence {
        /// User is online
        Online,
        /// User is not currently available
        Idle,
        /// User is focusing / will only receive mentions
        Focus,
        /// User is busy / will not receive any notifications
        Busy,
        /// User appears to be offline
        Invisible,
    }

    /// User's active status
    #[derive(Default)]
    pub struct UserStatus {
        /// Custom status text
        #[serde(skip_serializing_if = "Option::is_none")]
        pub text: Option<String>,
        /// Emoji before the text: unicode or a custom emoji id
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub emoji: Option<String>,
        /// When the text and emoji run out
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub expires_at: Option<Timestamp>,
        /// Current presence option
        #[serde(skip_serializing_if = "Option::is_none")]
        pub presence: Option<Presence>,
    }

    /// User's profile
    #[derive(Default)]
    pub struct UserProfile {
        /// Text content on user's profile
        #[serde(skip_serializing_if = "Option::is_none")]
        pub content: Option<String>,
        /// Background visible on user's profile
        #[serde(skip_serializing_if = "Option::is_none")]
        pub background: Option<File>,
        /// Links to other sites, checked on the way in
        #[serde(skip_serializing_if = "Vec::is_empty", default)]
        pub links: Vec<String>,
        /// Interest ids from the fixed list, for showing only
        #[serde(skip_serializing_if = "Vec::is_empty", default)]
        pub interests: Vec<String>,
        /// Section ids in the order the person chose
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub sections: Option<Vec<String>>,
        /// Section ids the person turned off
        #[serde(skip_serializing_if = "Vec::is_empty", default)]
        pub hidden_sections: Vec<String>,
    }

    /// Bot information for if the user is a bot
    pub struct BotInformation {
        /// Id of the owner of this bot
        pub owner: String,
        /// Verified by Trust & Safety (shown on the profile)
        #[serde(skip_serializing_if = "crate::if_false", default)]
        pub verified: bool,
    }

    /// Enumeration providing a hint to the type of user we are handling
    pub enum UserHint {
        /// Could be either a user or a bot
        Any,
        /// Only match bots
        Bot,
        /// Only match users
        User,
    }
);

pub use revolt_models::v0::UNIQUE_DISCRIMINATOR;

pub static DISCRIMINATOR_SEARCH_SPACE: Lazy<HashSet<String>> = Lazy::new(|| {
    let mut set = (2..9999)
        .map(|v| format!("{:0>4}", v))
        .collect::<HashSet<String>>();

    for discrim in [
        123, 1234, 1111, 2222, 3333, 4444, 5555, 6666, 7777, 8888, 9999, 1488,
    ] {
        set.remove(&format!("{:0>4}", discrim));
    }

    set.into_iter().collect()
});

static BLOCKED_USERNAME_PATTERNS: Lazy<Regex> = Lazy::new(|| {
    RegexBuilder::new("`{3}|(discord|rvlt|guilded|stt)\\.gg|(revolt|stoat)\\.chat|https?:\\/\\/")
        .case_insensitive(true)
        .build()
        .unwrap()
});

/// A username is Latin letters, digits, `_` and `.` (as on Discord): the
/// display name is where any script goes. Owner, 2026-12-09: Arabic
/// usernames "will cause problems" (look-alikes, typing a name to add a
/// friend on a keyboard without Arabic, mixed-direction tags).
static USERNAME_CODEPOINT_REGEX: Lazy<Regex> = Lazy::new(|| {
    RegexBuilder::new("^[a-z0-9_.]+$")
        .case_insensitive(true)
        .build()
        .unwrap()
});

/// A bot's username comes from the name its owner gives it (spaces become
/// `_`, see `v0::bot_username`) and keeps the earlier rule: letters of any
/// script, digits, `_`, `.` and `-`. The Latin rule is for people's
/// usernames (owner, 2026-12-09); bots carry a number tag and are found by
/// their id, not typed by name.
static BOT_USERNAME_CODEPOINT_REGEX: Lazy<Regex> = Lazy::new(|| {
    RegexBuilder::new("^(\\p{L}|[\\d_.-])+$")
        .case_insensitive(true)
        .build()
        .unwrap()
});

#[allow(clippy::derivable_impls)]
impl Default for User {
    fn default() -> Self {
        Self {
            id: Default::default(),
            username: Default::default(),
            discriminator: Default::default(),
            display_name: Default::default(),
            pronouns: Default::default(),
            avatar: Default::default(),
            relations: Default::default(),
            badges: Default::default(),
            status: Default::default(),
            profile: Default::default(),
            flags: Default::default(),
            privileged: Default::default(),
            official: Default::default(),
            official_bot: Default::default(),
            official_names: Default::default(),
            bot: Default::default(),
            style: Default::default(),
            server_tag: None,
            plus: None,
            privacy: None,
            locale: None,
            ignored: None,
            suspended_until: Default::default(),
            last_acknowledged_policy_change: Timestamp::UNIX_EPOCH,
        }
    }
}

#[allow(clippy::disallowed_methods)]
impl User {
    /// Create a new user
    pub async fn create<I, D>(
        db: &Database,
        username: String,
        account_id: I,
        data: D,
    ) -> Result<User>
    where
        I: Into<Option<String>>,
        D: Into<Option<PartialUser>>,
    {
        // a person owns their username; a bot gets a number tag as before
        let data: Option<PartialUser> = data.into();
        let is_bot = data.as_ref().is_some_and(|data| data.bot.is_some());

        let new_username = User::sanitise_username_as(&username, false, is_bot).await?;
        User::validate_username_shape(&new_username, is_bot)?;
        User::validate_username_kept(&new_username)?;
        if crate::is_reserved_username(&new_username, is_bot) {
            return Err(create_error!(InvalidUsername));
        }
        let discriminator = if is_bot {
            User::find_discriminator(db, &new_username, None).await?
        } else {
            User::claim_username(db, &new_username, None).await?
        };

        let mut user = User {
            id: account_id.into().unwrap_or_else(|| Ulid::new().to_string()),
            discriminator,
            username: new_username.clone(),
            last_acknowledged_policy_change: Timestamp::now_utc(),
            ..Default::default()
        };

        if let Some(data) = data {
            user.apply_options(data);
        }

        db.insert_user(&user).await?;
        Ok(user)
    }

    /// Whether Plus is active for this user: bought Plus while the store
    /// is on, Plus given by staff while grants are on
    pub async fn has_plus(&self) -> bool {
        let billing = config().await.features.billing;
        if billing.staff_plus && self.is_zrzur_staff() {
            return true;
        }
        // sandbox or simulated Plus never counts on a live server, and
        // live Plus never on a test server
        self.plus.as_ref().is_some_and(|plus| {
            plus.active()
                && if plus.grant {
                    // given by staff: works while the store is off
                    billing.perks_on()
                } else {
                    billing.counts(!plus.live)
                }
        })
    }

    /// Whether the account holds the Zrzur Staff badge (shown, or hidden
    /// by its holder). Founder alone doesn't count.
    pub fn is_zrzur_staff(&self) -> bool {
        self.bot.is_none()
            && (self.badges.unwrap_or_default() as u32 & UserBadges::Staff as u32 != 0
                || self.plus.as_ref().is_some_and(|plus| plus.staff))
    }

    /// Plus comes with the Zrzur Staff badge right now (not bought or given)
    pub async fn staff_plus(&self) -> bool {
        config().await.features.billing.staff_plus && self.is_zrzur_staff()
    }

    /// Whether the account is younger than `new_user_hours`
    pub async fn is_new_account(&self) -> bool {
        let hours = config().await.features.limits.global.new_user_hours as u64;
        ulid::Ulid::from_str(&self.id)
            .ok()
            .and_then(|id| id.datetime().elapsed().ok())
            .is_some_and(|age| age <= Duration::from_secs(3600 * hours))
    }

    /// Get limits for this user
    pub async fn limits(&self) -> FeaturesLimits {
        let config = config().await;
        if self.has_plus().await {
            if let Some(plus) = config.features.limits.roles.get("plus") {
                return plus.clone();
            }
        }

        if self.is_new_account().await {
            config.features.limits.new_user
        } else {
            config.features.limits.default
        }
    }

    /// Get the relationship with another user
    pub fn relationship_with(&self, user_b: &str) -> RelationshipStatus {
        if self.id == user_b {
            return RelationshipStatus::User;
        }

        if let Some(relations) = &self.relations {
            if let Some(relationship) = relations.iter().find(|x| x.id == user_b) {
                return relationship.status.clone();
            }
        }

        RelationshipStatus::None
    }

    /// How many friends this person has
    pub fn friend_count(&self) -> usize {
        self.relations.as_ref().map_or(0, |relations| {
            relations
                .iter()
                .filter(|r| matches!(r.status, RelationshipStatus::Friend))
                .count()
        })
    }

    pub fn is_friends_with(&self, user_b: &str) -> bool {
        matches!(
            self.relationship_with(user_b),
            RelationshipStatus::Friend | RelationshipStatus::User
        )
    }

    /// Check whether two users have a mutual connection
    ///
    /// This will check if user and user_b share a server or a group.
    pub async fn has_mutual_connection(&self, db: &Database, user_b: &str) -> Result<bool> {
        Ok(!db
            .fetch_mutual_server_ids(&self.id, user_b)
            .await?
            .is_empty()
            || !db
                .fetch_mutual_channel_ids(&self.id, user_b)
                .await?
                .is_empty())
    }

    /// Check whether two users share a server or a group
    ///
    /// Unlike [User::has_mutual_connection], a direct message between
    /// them does not count.
    pub async fn shares_server_or_group(&self, db: &Database, user_b: &str) -> Result<bool> {
        if !db
            .fetch_mutual_server_ids(&self.id, user_b)
            .await?
            .is_empty()
        {
            return Ok(true);
        }

        // Two users have at most one direct message, so any second
        // channel is a group
        let channels = db.fetch_mutual_channel_ids(&self.id, user_b).await?;
        match channels.len() {
            0 => Ok(false),
            1 => Ok(matches!(
                db.fetch_channel(&channels[0]).await?,
                crate::Channel::Group { .. }
            )),
            _ => Ok(true),
        }
    }

    /// This user's stored privacy settings (defaults if never set)
    pub fn privacy(&self) -> v0::UserPrivacy {
        self.privacy.clone().unwrap_or_default()
    }

    /// This user's privacy settings as enforced. People under 18, with no
    /// stated age, or whose age cannot be read (fails closed, GDPR Art. 25,
    /// DSA Art. 28) only get direct messages from friends and friend
    /// requests from people they share a server or group with, whatever is
    /// saved (privacy policy, PR-9); narrower choices stay theirs. Sharing
    /// what you do is off until chosen, for everyone (legal RP-01); only
    /// friends see it for the same people (RP-02). Message requests can't
    /// be turned off for them.
    pub async fn effective_privacy(&self, db: &Database) -> v0::UserPrivacy {
        let mut privacy = self.age_privacy(db).await;
        if privacy.private_account {
            narrow_to_private(&mut privacy);
        }
        privacy
    }

    /// The privacy settings with the age rules applied, but not the private
    /// account: what is saved, so turning the private account off brings
    /// back the person's own choices
    pub async fn age_privacy(&self, db: &Database) -> v0::UserPrivacy {
        let mut privacy = self.privacy();
        let band = if self.bot.is_some() {
            None
        } else {
            Some(db.fetch_account(&self.id).await.map(|account| account.age_band()))
        };
        // bots have no age; everyone else counts as young until they
        // state an age of 18 or more
        let young = !matches!(band, None | Some(Ok(v0::AgeBand::AdultDeclared)));
        if young {
            privacy.direct_messages = v0::DirectMessagePrivacy::Friends;
            // first messages from people who aren't friends always wait
            // in message requests under 18
            privacy.message_requests_off = false;
            // no requests from strangers who only know the username
            if privacy.friend_requests == v0::FriendRequestPrivacy::Everyone {
                privacy.friend_requests = v0::FriendRequestPrivacy::Mutual;
            }
            // only friends may ask to join their game
            if privacy.join_requests == v0::JoinRequestPrivacy::Mutual {
                privacy.join_requests = v0::JoinRequestPrivacy::Friends;
            }
            // flagged pictures are never shown unblurred (proposal 0026)
            privacy.media_filter = privacy.media_filter.for_young();
        }
        privacy.share_activity = Some(self.bot.is_none() && privacy.share_activity.unwrap_or(false));
        privacy.activity_friends_only = match band {
            None => false,
            Some(Ok(v0::AgeBand::AdultDeclared)) => false,
            Some(_) => true,
        };
        privacy
    }

    /// Whether `by` may start a direct message with this user
    ///
    /// Friendship, blocks and bots are handled by the permission
    /// calculation; this only looks at the privacy setting.
    pub async fn accepts_direct_messages_from(&self, db: &Database, by: &User) -> bool {
        match self.effective_privacy(db).await.direct_messages {
            v0::DirectMessagePrivacy::Everyone => true,
            v0::DirectMessagePrivacy::Mutual => self
                .shares_server_or_group(db, &by.id)
                .await
                .unwrap_or_default(),
            v0::DirectMessagePrivacy::Friends => self.is_friends_with(&by.id),
        }
    }

    /// Whether `viewer` falls inside `audience` for this user: always the
    /// user themselves, friends unless it is `Nobody`, others only for
    /// `Mutual` (the caller has already checked they may see the profile)
    pub fn audience_includes(&self, audience: &v0::PrivacyAudience, viewer: &str) -> bool {
        if self.id == viewer {
            return true;
        }
        match audience {
            v0::PrivacyAudience::Mutual => true,
            v0::PrivacyAudience::Friends => self.is_friends_with(viewer),
            v0::PrivacyAudience::Nobody => false,
        }
    }

    /// Check whether `by` may send this user a friend request
    pub async fn accepts_friend_requests_from(&self, db: &Database, by: &User) -> Result<()> {
        let allowed = match self.effective_privacy(db).await.friend_requests {
            v0::FriendRequestPrivacy::Everyone => true,
            v0::FriendRequestPrivacy::Mutual => {
                self.shares_server_or_group(db, &by.id).await?
            }
            v0::FriendRequestPrivacy::Nobody => false,
        };
        if allowed {
            Ok(())
        } else {
            Err(create_error!(FriendRequestsRestricted))
        }
    }

    /// Check whether `by` may add this user to a group chat
    pub fn can_be_added_to_group_by(&self, by: &User) -> Result<()> {
        if self.id == by.id {
            return Ok(());
        }

        if matches!(
            by.relationship_with(&self.id),
            RelationshipStatus::Blocked | RelationshipStatus::BlockedOther
        ) {
            return Err(create_error!(GroupInvitesRestricted));
        }

        let mut group_invites = self.privacy().group_invites;
        // a private account: friends at most
        if self.privacy().private_account && group_invites == v0::GroupInvitePrivacy::Everyone {
            group_invites = v0::GroupInvitePrivacy::Friends;
        }
        let allowed = match group_invites {
            v0::GroupInvitePrivacy::Everyone => true,
            v0::GroupInvitePrivacy::Friends => by.is_friends_with(&self.id),
            v0::GroupInvitePrivacy::Nobody => false,
        };

        if allowed {
            Ok(())
        } else {
            Err(create_error!(GroupInvitesRestricted))
        }
    }

    /// Check if this user can acquire another server
    pub async fn can_acquire_server(&self, db: &Database) -> Result<()> {
        // checked before joining or making one: at the cap, no more
        if db.fetch_server_count(&self.id).await? < self.limits().await.servers {
            Ok(())
        } else {
            Err(create_error!(TooManyServers {
                max: self.limits().await.servers
            }))
        }
    }

    /// Take a place to make (create or import) another server now: they own
    /// fewer than `owned_servers`, and made fewer than the day's and the
    /// week's pace (a new account: `new_user_server_creations_per_day` a
    /// day). The Zrzur team is neither capped nor paced (still counted).
    /// The creation is counted and checked in one step, so two at once can't
    /// both take the last place; give the returned claim back with
    /// [`User::release_server_creation`] if the server is not made after all.
    pub async fn claim_server_creation(&self, db: &Database) -> Result<String> {
        if crate::has_unlimited_designs(db, self).await? {
            return self.claim_server_creation_within(db, 0, 0, 0).await;
        }
        let config = config().await;
        let global = &config.features.limits.global;
        let per_day = if self.is_new_account().await {
            global.new_user_server_creations_per_day
        } else {
            global.server_creations_per_day
        };
        self.claim_server_creation_within(
            db,
            global.owned_servers,
            per_day,
            global.server_creations_per_week,
        )
        .await
    }

    /// [`User::claim_server_creation`] with the numbers given (0: none)
    pub async fn claim_server_creation_within(
        &self,
        db: &Database,
        owned_servers: usize,
        per_day: usize,
        per_week: usize,
    ) -> Result<String> {
        if owned_servers > 0 && db.fetch_owned_servers(&self.id).await?.len() >= owned_servers {
            return Err(create_error!(TooManyOwnedServers { max: owned_servers }));
        }
        let limits = [(crate::PACE_DAY, per_day), (crate::PACE_WEEK, per_week)];
        match RatelimitEvent::claim(
            db,
            &self.id,
            crate::RatelimitEventType::ServerCreation,
            &limits,
        )
        .await?
        {
            crate::RatelimitClaim::Counted(claim) => Ok(claim),
            crate::RatelimitClaim::Over { index, resets_at } => {
                Err(create_error!(TooManyServerCreations {
                    max: limits[index].1,
                    days: if index == 0 { 1 } else { 7 },
                    resets_at
                }))
            }
        }
    }

    /// Give back a place taken with [`User::claim_server_creation`]: the
    /// server was not made
    pub async fn release_server_creation(&self, db: &Database, claim: &str) {
        if let Err(error) = RatelimitEvent::release(db, claim).await {
            log::warn!(
                "server creation claim not given back for {}: {:?}",
                self.id,
                error.error_type
            );
        }
    }

    /// Validate a username
    ///
    /// This will check if the username is a blocked name or contains a blocked pattern.
    fn validate_username(username: &str) -> Result<()> {
        User::validate_username_shape(username, false)?;
        User::validate_username_kept(username)
    }

    /// The characters a username may have: a person's or a bot's
    fn username_rule(bot: bool) -> &'static Regex {
        if bot {
            &BOT_USERNAME_CODEPOINT_REGEX
        } else {
            &USERNAME_CODEPOINT_REGEX
        }
    }

    /// The characters and length of a username
    fn validate_username_shape(username: &str, bot: bool) -> Result<()> {
        if !User::username_rule(bot).is_match(username)
            || !validator::validate_length(username, Some(2), Some(32), None)
            // no two dots in a row (Discord's rule too), for people
            || (!bot && username.contains(".."))
        {
            return Err(create_error!(InvalidUsername));
        }
        Ok(())
    }

    /// The names kept for Zrzur and the patterns that pass for it
    fn validate_username_kept(username: &str) -> Result<()> {
        let username_lowercase = username.to_lowercase();

        const BLOCKED_USERNAMES: &[&str] = &["admin", "revolt", "stoat", "zrzur"];
        if BLOCKED_USERNAMES.contains(&username_lowercase.as_str())
            // names that pass for Zrzur
            || crate::passes_for_official(username)
            || BLOCKED_USERNAME_PATTERNS.is_match(username)
        {
            return Err(create_error!(InvalidUsername));
        }

        Ok(())
    }

    /// Sanitise a username
    ///
    /// This will clean up Unicode homoglyphs and pad to the min username length with underscores.
    async fn sanitise_username(username: &str) -> Result<String> {
        User::sanitise_username_as(username, false, false).await
    }

    /// [`User::sanitise_username`]; the platform's owner may take a name
    /// that passes for an official one
    async fn sanitise_username_as(username: &str, owner: bool, bot: bool) -> Result<String> {
        // the cure below turns Arabic letters into something else, so the
        // name rule looks at what the person typed as well
        if !owner && crate::passes_for_official(username) {
            return Err(create_error!(InvalidUsername));
        }

        // only the characters a username may have, checked on what was
        // typed: the cure below would otherwise turn other letters into
        // Latin lookalikes ("ليلى" came out as "sjsj") and accept them
        if !User::username_rule(bot).is_match(username) {
            return Err(create_error!(InvalidUsername));
        }

        let mut options = decancer::Options::default()
            .retain_capitalization()
            .disable_bidi();
        // a bot's Arabic name stays Arabic (the cure would turn it into
        // Latin lookalikes)
        if bot {
            options = options.retain_arabic();
        }
        let mut username = decancer::cure(username, options)
            .map_err(|_| create_error!(InvalidUsername))?
            .to_string();

        let config = revolt_config::config().await;
        let username_length_diff = config
            .api
            .users
            .min_username_length
            .saturating_sub(username.len());
        if username_length_diff > 0 {
            username.push_str(&"_".repeat(username_length_diff))
        }

        Ok(username)
    }

    /// A username cleaned up and checked exactly as [`User::update_username`]
    /// does (lookalike characters cured, blocked names and patterns refused),
    /// for a staff rename that sets the tag itself
    pub async fn checked_username(username: &str) -> Result<String> {
        let username = User::sanitise_username(username).await?;
        User::validate_username(&username)?;
        Ok(username)
    }

    /// What a failed token lookup means to the caller: a token nothing
    /// matches is an invalid session; anything else (the database is down)
    /// stays the error it is, so a good session is never reported as refused
    pub(crate) fn token_lookup_error(error: revolt_result::Error) -> revolt_result::Error {
        match error.error_type {
            revolt_result::ErrorType::NotFound => create_error!(InvalidSession),
            _ => error,
        }
    }

    /// Drop the `privileged` flag for this request unless it is in effect:
    /// never for a bot token (`session_id` = `None`), and for a person only
    /// with an open Owner staff session from the same sign-in
    /// ([`crate::privileged_in_effect`]).
    pub async fn confirm_privileged(mut self, db: &Database, session_id: Option<&str>) -> User {
        if self.privileged {
            let confirmed = match session_id {
                Some(session_id) if self.bot.is_none() => {
                    crate::privileged_in_effect(db, &self.id, session_id).await
                }
                _ => false,
            };
            if !confirmed {
                self.privileged = false;
            }
        }
        self
    }

    /// Find a user and session ID from a given token and hint
    #[async_recursion]
    pub async fn from_token(db: &Database, token: &str, hint: UserHint) -> Result<(User, String)> {
        match hint {
            UserHint::Bot => {
                let bot = db
                    .fetch_bot_by_token(token)
                    .await
                    .map_err(User::token_lookup_error)?;
                // a disabled bot, or one whose owner was suspended or banned
                if !crate::bot_may_act(db, &bot).await? {
                    return Err(create_error!(InvalidSession));
                }
                let user = db.fetch_user(&bot.id).await?.confirm_privileged(db, None).await;
                Ok((user, String::new()))
            }
            UserHint::User => {
                let session = crate::Session::from_token(db, token).await?;
                let user = db
                    .fetch_user(&session.user_id)
                    .await?
                    .confirm_privileged(db, Some(&session.id))
                    .await;
                Ok((user, session.id))
            }
            UserHint::Any => {
                match User::from_token(db, token, UserHint::User).await {
                    Ok(result) => Ok(result),
                    // not a user session: it may be a bot token
                    Err(error) if User::may_be_bot_token(&error) => {
                        User::from_token(db, token, UserHint::Bot).await
                    }
                    // the lookup itself failed: say so instead of guessing
                    Err(error) => Err(error),
                }
            }
        }
    }

    /// Whether a failed user lookup only means "no such session", so a bot
    /// token is worth trying (a database failure is not)
    pub(crate) fn may_be_bot_token(error: &revolt_result::Error) -> bool {
        matches!(
            error.error_type,
            revolt_result::ErrorType::InvalidSession | revolt_result::ErrorType::NotFound
        )
    }

    /// Helper function to fetch many users as a mutually connected user
    /// (while optimising the online ID query)
    pub async fn fetch_many_ids_as_mutuals(
        db: &Database,
        perspective: &User,
        ids: &[String],
    ) -> Result<Vec<v0::User>> {
        let online_ids = filter_online(ids).await;

        let mut users = join_all(db.fetch_users(ids).await?.into_iter().map(|user| async {
            let is_online = online_ids.contains(&user.id);
            user.into_known(perspective, is_online).await
        }))
        .await;
        crate::util::activity::fill(&mut users, Some(perspective)).await;

        // a custom status emoji shows only from a server the viewer shares:
        // the viewer's servers are looked up once, and only when needed
        use crate::util::status_emoji;
        if status_emoji::any_custom(users.iter().map(|user| user.status.as_ref())) {
            let ours: HashSet<String> = db
                .fetch_all_memberships(&perspective.id)
                .await?
                .into_iter()
                .map(|member| member.id.server)
                .collect();
            for user in &mut users {
                let owner = user.id.clone();
                status_emoji::hide_for_member_of(
                    db,
                    &mut user.status,
                    &owner,
                    &perspective.id,
                    &|server| ours.contains(server),
                )
                .await;
            }
        }

        Ok(users)
    }

    /// Find a free discriminator for a given username
    pub async fn find_discriminator(
        db: &Database,
        username: &str,
        preferred: Option<(String, String)>,
    ) -> Result<String> {
        let search_space: &HashSet<String> = &DISCRIMINATOR_SEARCH_SPACE;
        let used_discriminators: HashSet<String> = db
            .fetch_discriminators_in_use(username)
            .await?
            .into_iter()
            .collect();

        let available_discriminators: Vec<&String> =
            search_space.difference(&used_discriminators).collect();

        if available_discriminators.is_empty() {
            return Err(create_error!(UsernameTaken));
        }

        if let Some((preferred, target_id)) = preferred {
            if available_discriminators.contains(&&preferred) {
                return Ok(preferred);
            } else {
                // counted and checked in one step: two at once can't both pass
                if let crate::RatelimitClaim::Over { .. } = RatelimitEvent::claim(
                    db,
                    &target_id,
                    crate::RatelimitEventType::DiscriminatorChange,
                    &[(Duration::from_secs(60 * 60 * 24), 1)],
                )
                .await?
                {
                    return Err(create_error!(DiscriminatorChangeRatelimited));
                }
            }
        }

        let mut rng = rand::thread_rng();
        Ok(available_discriminators
            .choose(&mut rng)
            .expect("we can assert this has an element")
            .to_string())
    }

    /// Take a username as one's own and return the tag that goes with it
    /// ([`UNIQUE_DISCRIMINATOR`]). Upper and lower case count as the same.
    ///
    /// Only people count; a bot with the same name is no obstacle.
    ///
    /// * A name another person already owns is taken.
    /// * A new account, or an account moving to a different name, cannot take
    ///   a name any other person still holds with an old tag: that name is
    ///   theirs to keep.
    /// * An account keeping its own name may take it while nobody else owns
    ///   it, also when others share it with old tags (the first one wins).
    pub async fn claim_username(
        db: &Database,
        username: &str,
        claimant: Option<&User>,
    ) -> Result<String> {
        // the database decides which names are the same name, so the
        // claimant is found among the holders by id, not by comparing text
        let holders = db.fetch_people_with_username(username).await?;
        let keeps_own_name =
            claimant.is_some_and(|user| holders.iter().any(|(id, _)| id == &user.id));
        let held_by_others: Vec<&String> = holders
            .iter()
            .filter(|(id, _)| claimant.is_none_or(|user| id != &user.id))
            .map(|(_, discriminator)| discriminator)
            .collect();

        let owned = held_by_others
            .iter()
            .any(|discriminator| discriminator.as_str() == UNIQUE_DISCRIMINATOR);
        if owned || (!keeps_own_name && !held_by_others.is_empty()) {
            return Err(create_error!(UsernameTaken));
        }

        Ok(UNIQUE_DISCRIMINATOR.to_string())
    }

    /// Update a user's username
    ///
    /// The new name becomes the account's own ([`User::claim_username`]) and
    /// the old four-digit tag goes. Moving to a different name is allowed
    /// twice in 24 hours; taking one's own name, or changing its capitals,
    /// is not counted.
    pub async fn update_username(&mut self, db: &Database, username: String) -> Result<()> {
        if self.update_username_held(db, username).await? {
            self.announce_appearance(db);
        }
        Ok(())
    }

    /// [`User::update_username`] without telling the servers (see
    /// [`User::update_held`]); whether the name changed
    pub async fn update_username_held(&mut self, db: &Database, username: String) -> Result<bool> {
        // the owner of the platform may take the names kept for Zrzur
        // (owner, 2026-12-09); everyone else is held to them
        let owner = self.bot.is_none() && crate::is_platform_owner(db, &self.id).await;
        let bot = self.bot.is_some();
        let new_username = User::sanitise_username_as(&username, owner, bot).await?;
        User::validate_username_shape(&new_username, bot)?;
        if !owner {
            User::validate_username_kept(&new_username)?;
        }

        // a reserved name cannot be taken; an account that already carries
        // one keeps it (and may change its capitals)
        if !owner
            && self.username.to_lowercase() != new_username.to_lowercase()
            && crate::is_reserved_username(&new_username, self.bot.is_some())
        {
            return Err(create_error!(InvalidUsername));
        }

        // a bot keeps the number tag: same tag if it is free under the new
        // name, another one if not
        if self.bot.is_some() {
            let discriminator = if self.username.to_lowercase() == new_username.to_lowercase() {
                self.discriminator.clone()
            } else {
                User::find_discriminator(
                    db,
                    &new_username,
                    Some((self.discriminator.to_string(), self.id.clone())),
                )
                .await?
            };
            return self
                .update_held(
                    db,
                    PartialUser {
                        discriminator: Some(discriminator),
                        username: Some(new_username),
                        ..Default::default()
                    },
                    vec![],
                )
                .await;
        }

        let discriminator = User::claim_username(db, &new_username, Some(self)).await?;

        if self.username.to_lowercase() != new_username.to_lowercase() {
            // counted and checked in one step: two at once can't both pass
            if let crate::RatelimitClaim::Over { .. } = RatelimitEvent::claim(
                db,
                &self.id,
                crate::RatelimitEventType::DiscriminatorChange,
                &[(Duration::from_secs(60 * 60 * 24), 2)],
            )
            .await?
            {
                return Err(create_error!(DiscriminatorChangeRatelimited));
            }
        }

        self.update_held(
            db,
            PartialUser {
                discriminator: Some(discriminator),
                username: Some(new_username),
                ..Default::default()
            },
            vec![],
        )
        .await
    }

    /// Set a relationship to another user
    pub async fn set_relationship(
        &mut self,
        db: &Database,
        user_b: &User,
        status: RelationshipStatus,
    ) -> Result<()> {
        db.set_relationship(&self.id, &user_b.id, &status).await?;

        if let RelationshipStatus::None | RelationshipStatus::User = status {
            if let Some(relations) = &mut self.relations {
                relations.retain(|relation| relation.id != user_b.id);
            }
        } else {
            let relation = Relationship {
                id: user_b.id.to_string(),
                status,
                spam: false,
            };

            if let Some(relations) = &mut self.relations {
                relations.retain(|relation| relation.id != user_b.id);
                relations.push(relation);
            } else {
                self.relations = Some(vec![relation]);
            }
        }

        Ok(())
    }

    /// Apply a certain relationship between two users
    pub async fn apply_relationship(
        &mut self,
        db: &Database,
        target: &mut User,
        local: RelationshipStatus,
        remote: RelationshipStatus,
    ) -> Result<()> {
        target.set_relationship(db, self, remote).await?;
        self.set_relationship(db, target, local).await?;

        EventV1::UserRelationship {
            id: target.id.clone(),
            user: self.clone().into(db, Some(&*target)).await,
        }
        .p(target.id.clone())
        .await;

        EventV1::UserRelationship {
            id: self.id.clone(),
            user: target.clone().into(db, Some(&*self)).await,
        }
        .p(self.id.clone())
        .await;

        // a private account shows its badges, pronouns, look and status to
        // friends only: becoming or ceasing to be friends brings them to the
        // other person or takes them away, without a reload
        if self.privacy().private_account {
            self.send_view_to(db, target).await;
        }
        if target.privacy().private_account {
            target.send_view_to(db, self).await;
        }

        Ok(())
    }

    /// Tell `viewer` the parts of this user that depend on whether they are
    /// friends: the badges, pronouns, profile look, status and presence
    async fn send_view_to(&self, db: &Database, viewer: &User) {
        let view = self.clone().into(db, Some(viewer)).await;
        let mut clear = vec![];
        if view.pronouns.is_none() {
            clear.push(v0::FieldsUser::Pronouns);
        }
        if view.style.is_none() {
            clear.push(v0::FieldsUser::Style);
        }
        if view.status.is_none() {
            clear.push(v0::FieldsUser::StatusText);
            clear.push(v0::FieldsUser::StatusPresence);
        }
        EventV1::UserUpdate {
            id: self.id.clone(),
            data: v0::PartialUser {
                badges: Some(view.badges),
                pronouns: view.pronouns,
                style: view.style,
                status: view.status,
                online: Some(view.online),
                ..Default::default()
            },
            clear,
            event_id: Some(Ulid::new().to_string()),
        }
        .private(viewer.id.clone())
        .await;
    }

    /// Add another user as a friend
    pub async fn add_friend(
        &mut self,
        db: &Database,
        amqp: &AMQP,
        target: &mut User,
    ) -> Result<()> {
        self.add_friend_marked(db, amqp, target, false).await
    }

    /// [`User::add_friend`]; a new request with `spam` goes to the other
    /// person's Spam folder, without a notification
    pub async fn add_friend_marked(
        &mut self,
        db: &Database,
        amqp: &AMQP,
        target: &mut User,
        spam: bool,
    ) -> Result<()> {
        // official accounts take no friends
        if target.official || self.official {
            return Err(create_error!(OfficialAccount));
        }
        match self.relationship_with(&target.id) {
            RelationshipStatus::User => Err(create_error!(NoEffect)),
            RelationshipStatus::Friend => Err(create_error!(AlreadyFriends)),
            RelationshipStatus::Outgoing => Err(create_error!(AlreadySentRequest)),
            RelationshipStatus::Blocked => Err(create_error!(Blocked)),
            RelationshipStatus::BlockedOther => Err(create_error!(BlockedByOther)),
            RelationshipStatus::Incoming => {
                // both must have room for one more friend (a request can
                // still wait, as on Discord)
                let max = config().await.features.limits.global.friends;
                if max > 0 {
                    if self.friend_count() >= max {
                        return Err(create_error!(TooManyFriends { max }));
                    }
                    if target.friend_count() >= max {
                        return Err(create_error!(FriendHasTooManyFriends { max }));
                    }
                }

                // Accept incoming friend request
                _ = amqp.friend_request_accepted(self, target).await;

                self.apply_relationship(
                    db,
                    target,
                    RelationshipStatus::Friend,
                    RelationshipStatus::Friend,
                )
                .await
            }
            RelationshipStatus::None => {
                // the other person decides who may ask (bots never send
                // requests; a request they sent first is answered above)
                target.accepts_friend_requests_from(db, self).await?;

                // Get this user's current count of outgoing friend requests
                let count = self
                    .relations
                    .as_ref()
                    .map(|relations| {
                        relations
                            .iter()
                            .filter(|r| matches!(r.status, RelationshipStatus::Outgoing))
                            .count()
                    })
                    .unwrap_or_default();

                // If we're over the limit, don't allow creating more requests
                if count >= self.limits().await.outgoing_friend_requests {
                    return Err(create_error!(TooManyPendingFriendRequests {
                        max: self.limits().await.outgoing_friend_requests
                    }));
                }

                if !spam {
                    _ = amqp.friend_request_received(target, self).await;
                }

                // Send the friend request
                self.apply_relationship(
                    db,
                    target,
                    RelationshipStatus::Outgoing,
                    RelationshipStatus::Incoming,
                )
                .await?;
                if spam {
                    db.mark_friend_request_spam(&target.id, &self.id).await?;
                    if let Some(relation) = target
                        .relations
                        .iter_mut()
                        .flatten()
                        .find(|relation| relation.id == self.id)
                    {
                        relation.spam = true;
                    }
                }
                Ok(())
            }
        }
    }

    /// Remove another user as a friend
    pub async fn remove_friend(&mut self, db: &Database, target: &mut User) -> Result<()> {
        match self.relationship_with(&target.id) {
            RelationshipStatus::Friend
            | RelationshipStatus::Outgoing
            | RelationshipStatus::Incoming => {
                self.apply_relationship(
                    db,
                    target,
                    RelationshipStatus::None,
                    RelationshipStatus::None,
                )
                .await
            }
            _ => Err(create_error!(NoEffect)),
        }
    }

    /// Block another user
    pub async fn block_user(&mut self, db: &Database, target: &mut User) -> Result<()> {
        // official messages always reach the person (they can mute them)
        if target.official {
            return Err(create_error!(OfficialAccount));
        }
        match self.relationship_with(&target.id) {
            RelationshipStatus::User | RelationshipStatus::Blocked => Err(create_error!(NoEffect)),
            RelationshipStatus::BlockedOther => {
                self.apply_relationship(
                    db,
                    target,
                    RelationshipStatus::Blocked,
                    RelationshipStatus::Blocked,
                )
                .await
            }
            RelationshipStatus::None
            | RelationshipStatus::Friend
            | RelationshipStatus::Incoming
            | RelationshipStatus::Outgoing => {
                self.apply_relationship(
                    db,
                    target,
                    RelationshipStatus::Blocked,
                    RelationshipStatus::BlockedOther,
                )
                .await
            }
        }
    }

    /// Unblock another user
    pub async fn unblock_user(&mut self, db: &Database, target: &mut User) -> Result<()> {
        match self.relationship_with(&target.id) {
            RelationshipStatus::Blocked => match target.relationship_with(&self.id) {
                RelationshipStatus::Blocked => {
                    self.apply_relationship(
                        db,
                        target,
                        RelationshipStatus::BlockedOther,
                        RelationshipStatus::Blocked,
                    )
                    .await
                }
                RelationshipStatus::BlockedOther => {
                    self.apply_relationship(
                        db,
                        target,
                        RelationshipStatus::None,
                        RelationshipStatus::None,
                    )
                    .await
                }
                _ => Err(create_error!(InternalError)),
            },
            _ => Err(create_error!(NoEffect)),
        }
    }

    /// Flags of an account that is suspended, banned or deleted
    pub const HELD: i32 = UserFlags::SuspendedUntil as i32
        | UserFlags::Banned as i32
        | UserFlags::Deleted as i32;

    /// Update user data; a new avatar or name also goes to every server
    /// the user is in (see [`User::announce_appearance`])
    pub async fn update(
        &mut self,
        db: &Database,
        partial: PartialUser,
        remove: Vec<FieldsUser>,
    ) -> Result<()> {
        if self.update_held(db, partial, remove).await? {
            self.announce_appearance(db);
        }
        Ok(())
    }

    /// Update user data and tell the user's own topic (the user, friends,
    /// DM and group partners), not the servers. Returns whether the avatar or
    /// a name changed, so a caller making several changes in a row (a bot
    /// rename) announces them to the servers once.
    pub async fn update_held(
        &mut self,
        db: &Database,
        partial: PartialUser,
        remove: Vec<FieldsUser>,
    ) -> Result<bool> {
        for field in &remove {
            self.remove_field(field);
        }

        self.apply_options(partial.clone());
        db.update_user(&self.id, &partial, remove.clone()).await?;
        // suspended, banned or deleted: what they follow in other servers ends
        if partial.flags.is_some_and(|flags| flags & Self::HELD != 0) {
            db.delete_channel_follows_by(None, &self.id).await?;
        }

        // suspended, banned, removed as spam or deleted, whoever did it: their
        // calls end, and those of their bots
        #[cfg(feature = "voice")]
        if partial.flags.is_some_and(|flags| flags & crate::voice::CLOSED_ACCOUNT != 0) {
            Box::pin(crate::voice::end_calls_of_account(db, &self.id)).await;
        }

        let appearance = Self::changes_appearance(&partial, &remove);

        // a private account: everything but the picture and names goes to
        // friends (and the person's own sessions) only, not to everyone
        // following the user's topic (DM and group partners)
        let mut partial = partial;
        let mut remove = remove;
        if self.privacy().private_account {
            let public = PartialUser {
                avatar: partial.avatar.take(),
                display_name: partial.display_name.take(),
                username: partial.username.take(),
                discriminator: partial.discriminator.take(),
                flags: partial.flags.take(),
                // the tag shows beside the name wherever the name does
                server_tag: partial.server_tag.take(),
                ..Default::default()
            };
            let (public_remove, private_remove): (Vec<FieldsUser>, Vec<FieldsUser>) =
                remove.into_iter().partition(|field| {
                    matches!(
                        field,
                        FieldsUser::Avatar | FieldsUser::DisplayName | FieldsUser::ServerTag
                    )
                });
            if partial != PartialUser::default() || !private_remove.is_empty() {
                EventV1::UserUpdate {
                    id: self.id.clone(),
                    data: partial.into(),
                    clear: private_remove.into_iter().map(|v| v.into()).collect(),
                    event_id: Some(Ulid::new().to_string()),
                }
                .private_broadcast(self.friends_and_self())
                .await;
            }
            partial = public;
            remove = public_remove;
            if partial == PartialUser::default() && remove.is_empty() {
                return Ok(appearance);
            }
        }

        EventV1::UserUpdate {
            id: self.id.clone(),
            data: partial.into(),
            clear: remove.into_iter().map(|v| v.into()).collect(),
            event_id: Some(Ulid::new().to_string()),
        }
        .p(self.id.clone())
        .await;

        Ok(appearance)
    }

    /// The private account was switched on or off: people outside the
    /// friends drop (or get back) the badges, pronouns, profile look and
    /// status they already hold, without a reload. Everyone following the
    /// user (their topic and servers) gets the change; friends and the
    /// person's own sessions then get the full values again.
    pub async fn announce_private_switch(&self, db: &Database, private: bool) {
        let full = self.clone().into_self(false).await;
        let full_partial = v0::PartialUser {
            badges: Some(full.badges),
            pronouns: full.pronouns.clone(),
            style: full.style.clone(),
            status: full.status.clone(),
            online: Some(full.online),
            ..Default::default()
        };
        let mut topics: Vec<String> = db
            .fetch_all_memberships(&self.id)
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|member| member.id.server)
            .collect();
        topics.push(self.id.clone());

        let everyone = if private {
            EventV1::UserUpdate {
                id: self.id.clone(),
                data: v0::PartialUser {
                    badges: Some(0),
                    online: Some(false),
                    ..Default::default()
                },
                clear: vec![
                    v0::FieldsUser::Pronouns,
                    v0::FieldsUser::Style,
                    v0::FieldsUser::StatusText,
                    v0::FieldsUser::StatusPresence,
                ],
                event_id: Some(Ulid::new().to_string()),
            }
        } else {
            let mut clear = vec![];
            if full_partial.pronouns.is_none() {
                clear.push(v0::FieldsUser::Pronouns);
            }
            if full_partial.style.is_none() {
                clear.push(v0::FieldsUser::Style);
            }
            EventV1::UserUpdate {
                id: self.id.clone(),
                data: full_partial.clone(),
                clear,
                event_id: Some(Ulid::new().to_string()),
            }
        };
        // one event id for every topic, so a session in several takes it once
        join_all(topics.into_iter().map(|topic| everyone.clone().p(topic))).await;

        if private {
            EventV1::UserUpdate {
                id: self.id.clone(),
                data: full_partial,
                clear: vec![],
                event_id: Some(Ulid::new().to_string()),
            }
            .private_broadcast(self.friends_and_self())
            .await;
        }
    }

    /// Friends and the person themself: who sees all of a private account
    pub fn friends_and_self(&self) -> Vec<String> {
        let mut people: Vec<String> = self
            .relations
            .iter()
            .flatten()
            .filter(|relation| matches!(relation.status, RelationshipStatus::Friend))
            .map(|relation| relation.id.clone())
            .collect();
        people.push(self.id.clone());
        people
    }

    /// Send the user's current avatar and names to every server they are in,
    /// in the background (the request that changed them does not wait).
    ///
    /// The user's own topic reaches only them, friends and DM or group
    /// partners; everyone else who shares a server saw the old picture and
    /// name until they reloaded (bug #10, 2026-11-22). Presence already goes
    /// to every server the same way. At most [`APPEARANCE_FANOUTS_PER_HOUR`]
    /// times in the window: a change past that still reaches the user's own
    /// topic at once, and one trailing fan-out per user goes out when the
    /// window opens again, with the look the user has then.
    pub fn announce_appearance(&self, db: &Database) {
        let db = db.clone();
        let id = self.id.clone();
        tokio::spawn(async move {
            User::fan_out_appearance(&db, &id).await;
        });
    }

    /// The fan-out itself; whether it was sent now
    pub async fn fan_out_appearance(db: &Database, user_id: &str) -> bool {
        match Self::take_fanout_slot(db, user_id).await {
            Some(true) => Self::publish_appearance(db, user_id).await,
            Some(false) => {
                Self::schedule_trailing_fanout(db, user_id).await;
                false
            }
            None => false,
        }
    }

    /// Count one fan-out if the window has room: `Some(true)` counted,
    /// `Some(false)` over the limit, `None` the lookup failed (logged). The
    /// look and the count are one step inside this process, so two changes
    /// at once never both take the last slot.
    async fn take_fanout_slot(db: &Database, user_id: &str) -> Option<bool> {
        let _one_at_a_time = APPEARANCE_FANOUT_GATE.lock().await;
        let window = Duration::from_secs(APPEARANCE_FANOUT_WINDOW_SECS.load(Ordering::Relaxed));
        match db
            .has_ratelimited(
                user_id,
                crate::RatelimitEventType::AppearanceFanOut,
                window,
                APPEARANCE_FANOUTS_PER_HOUR,
            )
            .await
        {
            Ok(true) => return Some(false),
            Ok(false) => {}
            Err(error) => {
                log::error!("appearance fan-out: rate limit lookup failed: {error:?}");
                return None;
            }
        }
        if let Err(error) = RatelimitEvent::create(
            db,
            user_id.to_string(),
            crate::RatelimitEventType::AppearanceFanOut,
        )
        .await
        {
            log::error!("appearance fan-out: could not count it: {error:?}");
        }
        Some(true)
    }

    /// One trailing fan-out per user while the window is full: it waits
    /// until a slot is free, then sends the look the user has at that time
    /// (read again), so the last change of a busy hour is not lost. More
    /// changes meanwhile add nothing.
    async fn schedule_trailing_fanout(db: &Database, user_id: &str) {
        if !APPEARANCE_FANOUT_TRAILING
            .lock()
            .await
            .insert(user_id.to_string())
        {
            return;
        }
        log::debug!("appearance: over the limit, sent when the window opens");
        let db = db.clone();
        let id = user_id.to_string();
        tokio::spawn(async move {
            // the window is at most an hour; a failing lookup is retried a
            // bounded number of times
            let mut failures = 0;
            loop {
                let wait = APPEARANCE_FANOUT_RETRY_SECS.load(Ordering::Relaxed);
                tokio::time::sleep(Duration::from_secs(wait.max(1))).await;
                match User::take_fanout_slot(&db, &id).await {
                    Some(true) => break,
                    Some(false) => {}
                    None => {
                        failures += 1;
                        if failures >= 10 {
                            APPEARANCE_FANOUT_TRAILING.lock().await.remove(&id);
                            return;
                        }
                    }
                }
            }
            APPEARANCE_FANOUT_TRAILING.lock().await.remove(&id);
            User::publish_appearance(&db, &id).await;
        });
    }

    /// Read the user again and send their look to every server they are in
    /// (an older task never sends an older look after a newer one)
    async fn publish_appearance(db: &Database, user_id: &str) -> bool {
        let user = match db.fetch_user(user_id).await {
            Ok(user) => user,
            Err(error) => {
                log::error!("appearance fan-out: user lookup failed: {error:?}");
                return false;
            }
        };
        let members = match db.fetch_all_memberships(user_id).await {
            Ok(members) => members,
            Err(error) => {
                log::error!("appearance fan-out: membership lookup failed: {error:?}");
                return false;
            }
        };
        if members.is_empty() {
            return false;
        }
        // one event id for every server, so a session in several takes it once
        let event = user.appearance_event();
        join_all(
            members
                .into_iter()
                .map(|member| event.clone().p(member.id.server)),
        )
        .await;
        true
    }

    /// The user's current avatar and names as a `UserUpdate`: what people
    /// who share a server see anyway, nothing else
    pub fn appearance_event(&self) -> EventV1 {
        let mut clear = vec![];
        if self.avatar.is_none() {
            clear.push(v0::FieldsUser::Avatar);
        }
        if self.display_name.is_none() {
            clear.push(v0::FieldsUser::DisplayName);
        }
        if self.server_tag.is_none() {
            clear.push(v0::FieldsUser::ServerTag);
        }
        EventV1::UserUpdate {
            id: self.id.clone(),
            data: PartialUser {
                avatar: self.avatar.clone(),
                display_name: self.display_name.clone(),
                username: Some(self.username.clone()),
                discriminator: Some(self.discriminator.clone()),
                server_tag: self.server_tag.clone(),
                ..Default::default()
            }
            .into(),
            clear,
            event_id: Some(Ulid::new().to_string()),
        }
    }

    /// Whether a change touches what people sharing a server see: the
    /// avatar, the display name or the username
    pub fn changes_appearance(partial: &PartialUser, remove: &[FieldsUser]) -> bool {
        partial.avatar.is_some()
            || partial.display_name.is_some()
            || partial.username.is_some()
            || partial.discriminator.is_some()
            || partial.server_tag.is_some()
            || remove.iter().any(|field| {
                matches!(
                    field,
                    FieldsUser::Avatar | FieldsUser::DisplayName | FieldsUser::ServerTag
                )
            })
    }

    /// Clear custom statuses whose expiry has passed, at most 1000 a pass
    /// (crond runs it every minute), and tell the gateway about each one
    /// this pass really cleared, so other clients drop it too. Reads already
    /// hide an expired status, so this only tidies storage and clients that
    /// hold the old value. Safe to run twice.
    pub async fn clear_expired_statuses(db: &Database) -> Result<usize> {
        let now = Timestamp::now_utc();
        let mut cleared = 0;
        for id in db.fetch_expired_status_ids(now, 1000).await? {
            // only a status this pass really cleared is announced: one set
            // between the look and the write stays, and so does its event
            if !db.clear_expired_status(&id, now).await? {
                continue;
            }
            cleared += 1;
            EventV1::UserUpdate {
                id: id.clone(),
                data: v0::PartialUser::default(),
                clear: vec![v0::FieldsUser::StatusText],
                event_id: Some(Ulid::new().to_string()),
            }
            .p(id)
            .await;
        }
        Ok(cleared)
    }

    /// Remove a field from User object
    pub fn remove_field(&mut self, field: &FieldsUser) {
        match field {
            FieldsUser::Avatar => self.avatar = None,
            // the emoji and expiry belong to the text and go with it
            FieldsUser::StatusText => {
                if let Some(x) = self.status.as_mut() {
                    x.text = None;
                    x.emoji = None;
                    x.expires_at = None;
                }
            }
            FieldsUser::StatusPresence => {
                if let Some(x) = self.status.as_mut() {
                    x.presence = None;
                }
            }
            FieldsUser::ProfileContent => {
                if let Some(x) = self.profile.as_mut() {
                    x.content = None;
                }
            }
            FieldsUser::ProfileBackground => {
                if let Some(x) = self.profile.as_mut() {
                    x.background = None;
                }
            }
            FieldsUser::DisplayName => self.display_name = None,
            FieldsUser::Pronouns => self.pronouns = None,
            FieldsUser::Style => self.style = None,
            FieldsUser::ServerTag => self.server_tag = None,
            FieldsUser::Suspension => self.suspended_until = None,
            FieldsUser::None => {}
        }
    }

    /// Suspend the user
    ///
    /// - If a duration is specified, the user will be automatically unsuspended after the given time.
    /// - The person is told by Trust & Safety (`official::action_taken` in
    ///   delta: a private message and the suspension email).
    pub async fn suspend(&mut self, db: &Database, duration_days: Option<usize>) -> Result<()> {
        let mut account = db.fetch_account(&self.id).await?;

        account.disable(db).await?;

        account.delete_all_sessions(db, None).await?;

        // what else the account is marked with (a ban) stays, and a
        // suspension already running is never cut short by a later one
        let flags = self.flags.unwrap_or_default();
        let mut until = duration_days.and_then(|dur| {
            Timestamp::now_utc().checked_add(iso8601_timestamp::Duration::days(dur as i64))
        });
        if flags & UserFlags::SuspendedUntil as i32 != 0
            && let (Some(running), Some(new)) = (self.suspended_until, until)
            && running > new
        {
            until = Some(running);
        }
        self.update(
            db,
            PartialUser {
                flags: Some(flags | UserFlags::SuspendedUntil as i32),
                suspended_until: until,
                ..Default::default()
            },
            vec![],
        )
        .await?;

        Ok(())
    }

    /// Unsuspend the user
    pub async fn unsuspend(&mut self, db: &Database) -> Result<()> {
        let mut account = db.fetch_account(&self.id).await?;
        // a banned account stays closed: ending a suspension (or its time
        // running out) is no unban
        let banned = self.flags.unwrap_or_default() & UserFlags::Banned as i32 != 0;
        if account.disabled && !banned {
            account.disabled = false;
            account.save(db).await?;
        }

        self.update(
            db,
            PartialUser {
                flags: Some(self.flags.unwrap_or(0) & !(UserFlags::SuspendedUntil as i32)),
                suspended_until: None,
                ..Default::default()
            },
            vec![FieldsUser::Suspension],
        )
        .await
    }

    /// Permanently ban the user
    ///
    /// - If a reason is specified, an email will be sent.
    pub async fn ban(&mut self, _db: &Database, _reason: Option<String>) -> Result<()> {
        // Send ban email (if reason provided)
        unimplemented!()
    }

    /// Mark as deleted
    pub async fn mark_deleted(&mut self, db: &Database) -> Result<()> {
        // The picture and banner files go to the file clean-up (crond)
        let files: Vec<String> = self
            .avatar
            .iter()
            .chain(self.profile.as_ref().and_then(|p| p.background.as_ref()))
            .map(|file| file.id.clone())
            .collect();
        for id in files {
            db.mark_attachment_as_deleted(&id).await.ok();
        }

        self.update(
            db,
            PartialUser {
                username: Some(format!("Deleted User {}", self.id)),
                discriminator: Some("0000".to_string()),
                flags: Some(2),
                relations: Some(Vec::new()),
                ..Default::default()
            },
            vec![
                FieldsUser::Avatar,
                FieldsUser::StatusText,
                FieldsUser::StatusPresence,
                FieldsUser::ProfileContent,
                FieldsUser::ProfileBackground,
                FieldsUser::DisplayName,
                FieldsUser::Pronouns,
                FieldsUser::Style,
                FieldsUser::ServerTag,
                FieldsUser::Suspension,
            ],
        )
        .await?;

        // Own settings, language, privacy choices, Feather state and badges.
        // A failure must surface: the account then stays due and crond retries.
        db.delete_user_settings(&self.id).await?;
        db.scrub_user_fields(&self.id).await?;
        // Applications to join the team go with the account
        db.delete_team_applications_of(&self.id).await?;
        // Volunteer identity, memberships and activity counts too
        db.delete_team_identity(&self.id).await?;
        db.delete_team_members_of(&self.id).await?;
        db.delete_team_activity_of(&self.id).await?;
        // Own stickers leave the list (their files stay with the messages
        // that carried them)
        db.delete_user_stickers_of(&self.id).await?;
        // Player teams (proposal 0008): out of every team; a team they
        // captained goes to its next member, or ends with nobody left
        crate::leave_all_teams(db, self).await?;
        self.locale = None;
        self.privacy = None;
        self.profile = None;
        self.plus = None;
        self.badges = None;

        Ok(())
    }

    /// Gets the user's badges along with calculating any dynamic badges.
    /// Everyone sees the same set, the account itself too.
    pub async fn get_badges(&self) -> u32 {
        let config = config().await;
        let mut badges = self.badges.unwrap_or_default() as u32
            & !(UserBadges::Plus as u32 | crate::ACCOUNT_AGE_BADGES);

        if self.has_plus().await && !self.plus.as_ref().is_some_and(|plus| plus.hide_badge) {
            badges |= UserBadges::Plus as u32;
        }

        // Founder follows `[api.users] founder_id` alone once it is set
        badges = crate::founder_bit(badges, config.api.users.founder(), &self.id);

        // Early Adopter and the time badges come from the account's age, and
        // only while "Member since" shows on the profile
        if !self.hides_member_since() {
            badges |= crate::account_age_badges(
                self,
                config.api.users.early_adopter_cutoff,
                crate::epoch_ms(Timestamp::now_utc()),
            );
        }

        badges
    }

    /// Whether the person turned off the "Member since" profile section
    pub fn hides_member_since(&self) -> bool {
        self.profile
            .as_ref()
            .is_some_and(|profile| profile.hidden_sections.iter().any(|s| s == "member_since"))
    }

    /// Removes all relationships which include the user
    pub async fn clear_relationships(&self, db: &Database) -> Result<()> {
        let user_ids = self
            .relations
            .iter()
            .flatten()
            .map(|relation| relation.id.clone())
            .collect();

        db.clear_user_relationships(&self.id, user_ids).await
    }

    /// Removes user from all joined groups
    pub async fn remove_from_all_groups(&self, db: &Database) -> Result<()> {
        let mut generator = db.find_group_message_channels(&self.id).await?;

        while let Some(groups) = generator.next_n(100).await? {
            let ids: Vec<String> = groups
                .into_iter()
                .map(|channel| channel.id().to_string())
                .collect();

            db.remove_user_from_groups(ids.clone(), &self.id).await?;

            // the other members see the leave and take this person's
            // devices out of the group's end-to-end encryption (0023)
            for id in ids {
                EventV1::ChannelGroupLeave {
                    id: id.clone(),
                    user: self.id.clone(),
                }
                .p(id)
                .await;
            }
        }

        Ok(())
    }

    /// Deletes the user along with:
    /// - deletes owned bots, servers and messages
    /// - removes user from all groups
    /// - clears relationships
    pub async fn delete(&mut self, db: &Database) -> Result<()> {
        for bot in db.fetch_bots_by_user(&self.id).await? {
            bot.delete(db).await?;
        }

        for server in db.fetch_owned_servers(&self.id).await? {
            server.delete(db).await?;
        }

        self.remove_from_all_groups(db).await?;
        // end-to-end encryption: the locked bundle and every device go
        db.delete_e2ee_devices_of(&self.id, None).await?;
        db.delete_e2ee_bundle(&self.id).await?;
        db.delete_e2ee_archive_of(&self.id).await?;
        // Plus ends and supercharges come off their servers
        crate::end_billing_for_user(db, &self.id).await?;
        // each server they were in counts a leave (insights), and its
        // member count is read again
        for member in db.fetch_all_memberships(&self.id).await? {
            crate::Server::forget_cached_member_count(&member.id.server).await;
            // once per server even when the deletion is tried again
            crate::ServerInsightDay::count_account_leave(db, &member.id.server, &self.id).await;
        }
        // their answers to events go before the memberships: a seat they
        // held goes to the next waiting person
        crate::ServerEvent::forget_user(db, &self.id).await?;
        // tournament answers go, MVP votes stay without their voter
        crate::forget_tournament_user(db, &self.id).await?;
        db.clear_memberships(&self.id).await?;
        self.clear_relationships(db).await?;
        // their files first, as each message would on its own (forwarded
        // copies of them included), then the messages
        let published = db.fetch_published_ids(&self.id, None, None).await?;
        crate::published_messages_deleted(db, &published).await?;
        crate::Message::remove_files_of_author(db, &self.id, None, None, 500).await?;
        db.delete_messages_by_user(&self.id).await?;
        self.mark_deleted(db).await?;

        Ok(())
    }
}

/// A private account: every setting at its narrow choice, a narrower one
/// kept. Only friends may write first, add to groups, see the profile, what
/// you have in common and what you do; friend requests only from people
/// sharing a server or group; first messages from others wait as requests.
pub fn narrow_to_private(privacy: &mut v0::UserPrivacy) {
    privacy.direct_messages = v0::DirectMessagePrivacy::Friends;
    if privacy.group_invites == v0::GroupInvitePrivacy::Everyone {
        privacy.group_invites = v0::GroupInvitePrivacy::Friends;
    }
    if privacy.friend_requests == v0::FriendRequestPrivacy::Everyone {
        privacy.friend_requests = v0::FriendRequestPrivacy::Mutual;
    }
    if privacy.profile == v0::PrivacyAudience::Mutual {
        privacy.profile = v0::PrivacyAudience::Friends;
    }
    if privacy.mutuals == v0::PrivacyAudience::Mutual {
        privacy.mutuals = v0::PrivacyAudience::Friends;
    }
    if privacy.join_requests == v0::JoinRequestPrivacy::Mutual {
        privacy.join_requests = v0::JoinRequestPrivacy::Friends;
    }
    privacy.message_requests_off = false;
    privacy.activity_friends_only = true;
}

#[cfg(test)]
mod tests {
    /// Bug #10: what goes to the servers a user is in is only what their
    /// members see anyway (the current avatar and names), and other changes
    /// do not go there
    #[test]
    fn only_the_picture_and_names_go_to_shared_servers() {
        use crate::{events::client::EventV1, FieldsUser, PartialUser, User, UserStatus};
        use revolt_models::v0;

        let named = PartialUser {
            display_name: Some("Layla".into()),
            status: Some(UserStatus::default()),
            pronouns: Some("she/her".into()),
            ..Default::default()
        };
        assert!(User::changes_appearance(&named, &[FieldsUser::StatusText]));
        assert!(User::changes_appearance(&PartialUser::default(), &[FieldsUser::Avatar]));
        let status_only = PartialUser {
            status: Some(UserStatus::default()),
            ..Default::default()
        };
        assert!(!User::changes_appearance(&status_only, &[FieldsUser::StatusText]));
        assert!(!User::changes_appearance(&PartialUser::default(), &[FieldsUser::Pronouns]));

        // the event carries the whole current look: a fan-out after one the
        // hourly limit held back still brings the newest picture and name
        let user = User {
            id: "u".into(),
            username: "layla".into(),
            discriminator: "0001".into(),
            display_name: Some("Layla".into()),
            pronouns: Some("she/her".into()),
            status: Some(UserStatus {
                text: Some("away".into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let EventV1::UserUpdate { data, clear, .. } = user.appearance_event() else {
            unreachable!()
        };
        assert_eq!(data.display_name.as_deref(), Some("Layla"));
        assert_eq!(data.username.as_deref(), Some("layla"));
        assert_eq!(data.discriminator.as_deref(), Some("0001"));
        assert!(data.status.is_none() && data.pronouns.is_none() && data.online.is_none());
        // no avatar and no server tag now: each is cleared
        assert_eq!(clear, vec![v0::FieldsUser::Avatar, v0::FieldsUser::ServerTag]);
    }

    /// A15: an unknown or reset token is an invalid session wherever it is
    /// looked up (the API, and the file service through the same mapping);
    /// other errors stay what they are
    #[test]
    fn an_unknown_token_is_an_invalid_session() {
        use revolt_result::{create_error, ErrorType};
        let mapped = super::User::token_lookup_error(create_error!(NotFound));
        assert!(matches!(mapped.error_type, ErrorType::InvalidSession));
        let mapped = super::User::token_lookup_error(create_error!(InternalError));
        assert!(matches!(mapped.error_type, ErrorType::InternalError));
    }

    use crate::{User, UserHint};
    use lapin::{options::ExchangeDeclareOptions, types::FieldTable, ExchangeKind};
    use revolt_result::{create_database_error, create_error, ErrorType};

    #[test]
    fn only_a_missing_token_is_an_invalid_session() {
        let missing = User::token_lookup_error(create_error!(NotFound));
        assert!(matches!(missing.error_type, ErrorType::InvalidSession));

        // a database failure is not the client's fault: it must not read as
        // a refused token (the gateway would then drop a good session)
        let broken = User::token_lookup_error(create_database_error!("find_one", "bots"));
        assert!(matches!(broken.error_type, ErrorType::DatabaseError { .. }));
    }

    #[test]
    fn a_failing_database_does_not_fall_through_to_bot_tokens() {
        assert!(User::may_be_bot_token(&create_error!(InvalidSession)));
        assert!(User::may_be_bot_token(&create_error!(NotFound)));
        assert!(!User::may_be_bot_token(&create_database_error!("find_one", "sessions")));
        assert!(!User::may_be_bot_token(&create_error!(InternalError)));
    }

    #[tokio::test]
    async fn unknown_tokens_are_invalid_sessions() {
        database_test!(|db| async move {
            for hint in [UserHint::Any, UserHint::Bot, UserHint::User] {
                let error = User::from_token(&db, "no-such-token", hint)
                    .await
                    .unwrap_err();
                assert!(matches!(error.error_type, ErrorType::InvalidSession));
            }
        });
    }

    #[tokio::test]
    async fn the_gateway_refuses_an_expired_session() {
        database_test!(|db| async move {
            let account = crate::Account::new(
                &db,
                format!("{}@zrzur.cc", ulid::Ulid::new()),
                "password_insecure".to_owned(),
                false,
            )
            .await
            .unwrap();
            let mut session = account.create_session(&db, String::new()).await.unwrap();
            session.last_seen =
                iso8601_timestamp::Timestamp::now_utc() + iso8601_timestamp::Duration::days(-31);
            db.save_session(&session).await.unwrap();

            for hint in [UserHint::Any, UserHint::User] {
                let error = User::from_token(&db, &session.token, hint).await.unwrap_err();
                assert!(matches!(error.error_type, ErrorType::InvalidSession));
            }
        });
    }

    #[test]
    fn username_validation_blocked_names() {
        let username_admin = "Admin";
        let username_revolt = "Revolt";
        let username_stoat = "Stoat";
        let username_allowed = "Allowed";

        assert!(User::validate_username(username_admin).is_err());
        assert!(User::validate_username(username_revolt).is_err());
        assert!(User::validate_username(username_stoat).is_err());
        assert!(User::validate_username(username_allowed).is_ok());
    }

    #[test]
    fn username_validation_blocked_patterns() {
        let username_grave = "```_test";
        let username_discord = "discord.gg_test";
        let username_rvlt = "rvlt.gg_test";
        let username_guilded = "guilded.gg_test";
        let username_stt = "stt.gg_test";
        let username_revolt = "revolt.chat_test";
        let username_stoat = "stoat.chat_test";
        let username_http = "http://_test";
        let username_https = "https://_test";

        assert!(User::validate_username(username_grave).is_err());
        assert!(User::validate_username(username_discord).is_err());
        assert!(User::validate_username(username_rvlt).is_err());
        assert!(User::validate_username(username_guilded).is_err());
        assert!(User::validate_username(username_stt).is_err());
        assert!(User::validate_username(username_revolt).is_err());
        assert!(User::validate_username(username_stoat).is_err());
        assert!(User::validate_username(username_http).is_err());
        assert!(User::validate_username(username_https).is_err());
    }

    #[tokio::test]
    async fn username_sanitisation_clean() {
        let username_clean = "Tester";

        let username_clean_sanitised = User::sanitise_username(username_clean).await;

        assert!(username_clean_sanitised.is_ok());
        assert_eq!(username_clean, username_clean_sanitised.unwrap());
    }

    #[tokio::test]
    async fn username_sanitisation_homoglyphs() {
        let username_homoglyphs = "𝔽𝕌Ňℕｙ";

        // look-alike letters are refused as typed, not turned into "funny":
        // a username is Latin letters, digits, _ and . only
        assert!(User::sanitise_username(username_homoglyphs).await.is_err());
    }

    #[tokio::test]
    async fn username_sanitisation_padding() {
        let username_padding = "a";

        let username = User::sanitise_username(username_padding).await.unwrap();

        assert_eq!("a_", username);
    }

    #[tokio::test]
    async fn create_user() {
        use revolt_result::Result;
        use lapin::{ExchangeKind, options::ExchangeDeclareOptions, types::FieldTable};

        database_test!(|db| async move {
            let mut created_clean = User::create(&db, "Tester".to_string(), None, None)
                .await
                .unwrap();

            assert_eq!("Tester", created_clean.username);

            created_clean
                .update_username(&db, "Tester2".to_string())
                .await
                .unwrap();

            assert_eq!("Tester2", created_clean.username);

            let created_invalid_result: Result<_> =
                User::create(&db, "stoat.chat".to_string(), None, None).await;

            assert!(created_invalid_result.is_err());

            let mut updated_invalid = User::create(&db, "Tester".to_string(), None, None)
                .await
                .unwrap();

            let updated_invalid_update_result = updated_invalid
                .update_username(&db, "http://test".to_string())
                .await;

            assert!(updated_invalid_update_result.is_err());
        });
    }

    #[tokio::test]
    async fn usernames_are_unique() {
        use crate::{PartialUser, UNIQUE_DISCRIMINATOR};
        use revolt_result::ErrorType;

        database_test!(|db| async move {
            // a new account owns its name: no tag
            let mut first = User::create(&db, "Zaid".to_string(), None, None)
                .await
                .unwrap();
            assert_eq!(UNIQUE_DISCRIMINATOR, first.discriminator);

            // the same name in other capitals is taken, for a new account and for a rename
            let taken = User::create(&db, "zaid".to_string(), None, None).await;
            assert!(matches!(taken.unwrap_err().error_type, ErrorType::UsernameTaken));

            let mut second = User::create(&db, "Layla".to_string(), None, None)
                .await
                .unwrap();
            let taken = second.update_username(&db, "ZAID".to_string()).await;
            assert!(matches!(taken.unwrap_err().error_type, ErrorType::UsernameTaken));
            assert_eq!("Layla", second.username);

            // changing the capitals of one's own name is allowed and keeps it one's own
            first.update_username(&db, "ZAID".to_string()).await.unwrap();
            assert_eq!("ZAID", first.username);
            assert_eq!(UNIQUE_DISCRIMINATOR, first.discriminator);

            // a freed name can be taken
            first.update_username(&db, "Zaid2".to_string()).await.unwrap();
            second.update_username(&db, "zaid".to_string()).await.unwrap();
            assert_eq!("zaid", second.username);

            // two accounts from before unique usernames share a name with old tags
            let mut old_a = User::create(&db, "Shared1".to_string(), None, None)
                .await
                .unwrap();
            let mut old_b = User::create(&db, "Shared2".to_string(), None, None)
                .await
                .unwrap();
            for (user, tag) in [(&mut old_a, "1151"), (&mut old_b, "2406")] {
                user.update(
                    &db,
                    PartialUser {
                        username: Some("Omar".to_string()),
                        discriminator: Some(tag.to_string()),
                        ..Default::default()
                    },
                    vec![],
                )
                .await
                .unwrap();
            }

            // nobody else may take a name they still hold
            let taken = User::create(&db, "omar".to_string(), None, None).await;
            assert!(matches!(taken.unwrap_err().error_type, ErrorType::UsernameTaken));
            let taken = first.update_username(&db, "Omar".to_string()).await;
            assert!(matches!(taken.unwrap_err().error_type, ErrorType::UsernameTaken));

            // the first of them to take it owns it; the other keeps the old tag and must pick another
            old_b.update_username(&db, "Omar".to_string()).await.unwrap();
            assert_eq!(UNIQUE_DISCRIMINATOR, old_b.discriminator);
            let taken = old_a.update_username(&db, "Omar".to_string()).await;
            assert!(matches!(taken.unwrap_err().error_type, ErrorType::UsernameTaken));
            assert_eq!("1151", old_a.discriminator);
            old_a.update_username(&db, "Omar_K".to_string()).await.unwrap();
            assert_eq!(UNIQUE_DISCRIMINATOR, old_a.discriminator);

            // by name alone only the owner is found; the stored values agree
            let found = db
                .fetch_user_by_username("OMAR", UNIQUE_DISCRIMINATOR)
                .await
                .unwrap();
            assert_eq!(old_b.id, found.id);
        });
    }

    #[tokio::test]
    async fn reserved_names_cannot_be_taken() {
        use crate::{BotInformation, PartialUser, UNIQUE_DISCRIMINATOR};
        use revolt_result::ErrorType;

        database_test!(|db| async move {
            let bot_data = || PartialUser {
                bot: Some(BotInformation {
                    owner: "owner".to_string(),
                    verified: false,
                }),
                ..Default::default()
            };

            // Zrzur's names, the owner's and company names: nobody, in any spelling
            for name in ["Maher", "ma.her", "Discord", "g_o_o_g_l_e", "support"] {
                let refused = User::create(&db, name.to_string(), None, None).await;
                assert!(
                    matches!(refused.unwrap_err().error_type, ErrorType::InvalidUsername),
                    "{name}"
                );
            }
            for name in ["Maher", "Discord"] {
                let refused = User::create(&db, name.to_string(), None, bot_data()).await;
                assert!(
                    matches!(refused.unwrap_err().error_type, ErrorType::InvalidUsername),
                    "bot {name}"
                );
            }
            // a site word is free for a bot
            User::create(&db, "support".to_string(), None, bot_data())
                .await
                .unwrap();

            // a rename to a reserved name is refused
            let mut person = User::create(&db, "Salma".to_string(), None, None)
                .await
                .unwrap();
            let refused = person.update_username(&db, "Steam".to_string()).await;
            assert!(matches!(refused.unwrap_err().error_type, ErrorType::InvalidUsername));
            assert_eq!("Salma", person.username);

            // an account that carried the name before keeps it and can make it its own
            person
                .update(
                    &db,
                    PartialUser {
                        username: Some("Maher".to_string()),
                        discriminator: Some("0001".to_string()),
                        ..Default::default()
                    },
                    vec![],
                )
                .await
                .unwrap();
            person.update_username(&db, "Maher".to_string()).await.unwrap();
            assert_eq!("Maher", person.username);
            assert_eq!(UNIQUE_DISCRIMINATOR, person.discriminator);
        });
    }

    #[tokio::test]
    async fn the_owner_may_take_a_kept_username() {
        use crate::{StaffGrant, StaffRole};
        use revolt_result::ErrorType;

        database_test!(|db| async move {
            let mut owner = User::create(&db, "Founder1".to_string(), None, None)
                .await
                .unwrap();
            let grant = StaffGrant {
                id: owner.id.clone(),
                roles: vec![StaffRole::Owner],
                disabled: false,
                expires_at: None,
                last_totp_step: 0,
                version: 1,
                updated_at: crate::staff_now(),
                updated_by: "test".to_string(),
                active_since: None,
                activated_by: None,
            };
            assert!(db.save_staff_grant(&grant, None).await.unwrap());

            // a name kept for Zrzur, and one on the reserved lists
            owner.update_username(&db, "Zrzur".to_string()).await.unwrap();
            assert_eq!("Zrzur", owner.username);
            owner.update_username(&db, "Steam".to_string()).await.unwrap();
            assert_eq!("Steam", owner.username);
            // anyone else is refused
            let mut person = User::create(&db, "Salma2".to_string(), None, None)
                .await
                .unwrap();
            let refused = person.update_username(&db, "Zrzur".to_string()).await;
            assert!(matches!(refused.unwrap_err().error_type, ErrorType::InvalidUsername));
        });
    }
    #[tokio::test]
    async fn usernames_follow_the_latin_rule() {
        use revolt_result::ErrorType;

        database_test!(|db| async move {
            // Latin letters, digits, _ and . are kept as typed
            for name in ["layla", "Omar_99", "nour.alhuda", "x2"] {
                let user = User::create(&db, name.to_string(), None, None)
                    .await
                    .unwrap_or_else(|error| panic!("{name}: {error:?}"));
                assert_eq!(name, user.username, "{name} was changed");
            }

            // other scripts, spaces, dashes and two dots in a row are refused,
            // never turned into lookalikes
            for name in ["ليلى", "Reemريم", "سارة99", "khaled-1", "a b", "nour..x", "Ꭺdmin"] {
                let refused = User::create(&db, name.to_string(), None, None).await;
                assert!(
                    matches!(refused.unwrap_err().error_type, ErrorType::InvalidUsername),
                    "{name} was accepted"
                );
            }

            // a rename follows the same rule; an existing name is not touched
            let mut user = User::create(&db, "reem".to_string(), None, None)
                .await
                .unwrap();
            let refused = user.update_username(&db, "ريم".to_string()).await;
            assert!(matches!(refused.unwrap_err().error_type, ErrorType::InvalidUsername));
            assert_eq!("reem", user.username);
            user.update_username(&db, "reem.2001".to_string()).await.unwrap();
            assert_eq!("reem.2001", user.username);
        });
    }

    #[tokio::test]
    async fn bots_keep_number_tags() {
        use crate::{BotInformation, PartialUser, UNIQUE_DISCRIMINATOR};

        database_test!(|db| async move {
            let bot_data = || PartialUser {
                bot: Some(BotInformation {
                    owner: "owner".to_string(),
                    verified: false,
                }),
                ..Default::default()
            };

            // two bots share a name, each with its own number tag
            let mut bot_a = User::create(&db, "Helper".to_string(), None, bot_data())
                .await
                .unwrap();
            let bot_b = User::create(&db, "helper".to_string(), None, bot_data())
                .await
                .unwrap();
            assert_ne!(UNIQUE_DISCRIMINATOR, bot_a.discriminator);
            assert_ne!(UNIQUE_DISCRIMINATOR, bot_b.discriminator);
            assert_ne!(bot_a.discriminator, bot_b.discriminator);

            // a person may own the name bots carry, and a bot may be made after
            let person = User::create(&db, "Helper".to_string(), None, None)
                .await
                .unwrap();
            assert_eq!(UNIQUE_DISCRIMINATOR, person.discriminator);
            let bot_c = User::create(&db, "Helper".to_string(), None, bot_data())
                .await
                .unwrap();
            assert_ne!(UNIQUE_DISCRIMINATOR, bot_c.discriminator);

            // a renamed bot still has a number tag, also under a person's name
            let mut owner_of_name = User::create(&db, "Taken".to_string(), None, None)
                .await
                .unwrap();
            bot_a.update_username(&db, "Taken".to_string()).await.unwrap();
            assert_eq!("Taken", bot_a.username);
            assert_ne!(UNIQUE_DISCRIMINATOR, bot_a.discriminator);

            // and the person's name stays theirs
            owner_of_name.update_username(&db, "TAKEN".to_string()).await.unwrap();
            assert_eq!(UNIQUE_DISCRIMINATOR, owner_of_name.discriminator);
        });
    }

    #[tokio::test]
    async fn username_changes_are_limited() {
        use revolt_result::ErrorType;

        database_test!(|db| async move {
            let mut user = User::create(&db, "Name0".to_string(), None, None)
                .await
                .unwrap();

            user.update_username(&db, "Name1".to_string()).await.unwrap();
            // capitals only: not counted
            user.update_username(&db, "NAME1".to_string()).await.unwrap();
            user.update_username(&db, "Name2".to_string()).await.unwrap();

            let limited = user.update_username(&db, "Name3".to_string()).await;
            assert!(matches!(
                limited.unwrap_err().error_type,
                ErrorType::DiscriminatorChangeRatelimited
            ));
            assert_eq!("Name2", user.username);
        });
    }

    #[tokio::test]
    async fn remove_profile_background() {
        use crate::{FieldsUser, File, Metadata, PartialUser, UserProfile};
        use lapin::{ExchangeKind, options::ExchangeDeclareOptions, types::FieldTable};

        database_test!(|db| async move {
            let mut user = User::create(&db, "Tester".to_string(), None, None)
                .await
                .unwrap();

            let background = File {
                id: "banner_id".to_string(),
                tag: "banners".to_string(),
                filename: "banner.png".to_string(),
                hash: None,
                uploaded_at: None,
                uploader_id: Some(user.id.clone()),
                used_for: None,
                deleted: None,
                reported: None,
                purged: None,
                metadata: Metadata::Image {
                    width: 100,
                    height: 100,
                    thumbhash: None,
                    animated: None,
                },
                content_type: "image/png".to_string(),
                size: 1,
                message_id: None,
                user_id: None,
                server_id: None,
                object_id: None,
                forwarded_from: None,
            };

            user.update(
                &db,
                PartialUser {
                    profile: Some(UserProfile {
                        background: Some(background),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                vec![],
            )
            .await
            .unwrap();

            assert!(user.profile.as_ref().unwrap().background.is_some());

            // Removing the banner without any other field changes used to
            // send MongoDB an empty $set, which it rejects outright.
            user.update(&db, PartialUser::default(), vec![FieldsUser::ProfileBackground])
                .await
                .unwrap();

            assert!(user.profile.as_ref().unwrap().background.is_none());
        });
    }
}
