//! Reading a Discord server through the bot, over REST.
//!
//! What is read is parsed into the types below and nothing else: any field
//! Discord adds that is not named here is dropped on reading. Nothing about a
//! person is kept: no member list, no message, no uploader of an emoji or
//! sticker, no event creator, and overwrites for single members are counted
//! and dropped. The guild's owner id is only compared, never stored.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{snowflake, DiscordApi, Fault};

fn yes() -> bool {
    true
}

/// A number Discord may give as a number or a string
fn flexible_u64<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<u64, D::Error> {
    let value = Value::deserialize(deserializer)?;
    Ok(match value {
        Value::Number(number) => number.as_u64().unwrap_or(0),
        Value::String(text) => text.parse::<u128>().map(|n| n as u64).unwrap_or(0),
        _ => 0,
    })
}

#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
pub struct RoleTags {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub integration_id: Option<String>,
}

#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
pub struct SourceRole {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub color: u64,
    #[serde(default)]
    pub hoist: bool,
    #[serde(default)]
    pub position: i64,
    #[serde(default, deserialize_with = "flexible_u64")]
    pub permissions: u64,
    #[serde(default)]
    pub managed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tags: Option<RoleTags>,
}

#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
pub struct SourceEmoji {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub animated: bool,
    #[serde(default = "yes")]
    pub available: bool,
}

#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
pub struct SourceSticker {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// 1 PNG, 2 APNG, 3 Lottie, 4 GIF
    #[serde(default)]
    pub format_type: u8,
    #[serde(default = "yes")]
    pub available: bool,
}

#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
pub struct SourceGuild {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub banner: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_channel_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rules_channel_id: Option<String>,
    #[serde(default)]
    pub verification_level: u8,
    #[serde(default)]
    pub roles: Vec<SourceRole>,
    #[serde(default)]
    pub emojis: Vec<SourceEmoji>,
    #[serde(default)]
    pub stickers: Vec<SourceSticker>,
    /// Compared with the linked account, never stored
    #[serde(default, skip_serializing)]
    pub owner_id: Option<String>,
}

#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
pub struct SourceOverwrite {
    pub id: String,
    /// 0 role, 1 member
    #[serde(rename = "type", default, deserialize_with = "flexible_u64")]
    pub kind: u64,
    #[serde(default, deserialize_with = "flexible_u64")]
    pub allow: u64,
    #[serde(default, deserialize_with = "flexible_u64")]
    pub deny: u64,
}

#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
pub struct SourceTag {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub emoji_name: Option<String>,
}

#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
pub struct SourceChannel {
    pub id: String,
    #[serde(rename = "type", default)]
    pub kind: u8,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub position: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub topic: Option<String>,
    #[serde(default)]
    pub nsfw: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate_limit_per_user: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_limit: Option<u64>,
    #[serde(default)]
    pub permission_overwrites: Vec<SourceOverwrite>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub available_tags: Vec<SourceTag>,
}

#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
pub struct OnboardingOption {
    #[serde(default)]
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default)]
    pub role_ids: Vec<String>,
}

#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
pub struct OnboardingPrompt {
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub single_select: bool,
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub options: Vec<OnboardingOption>,
}

#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
pub struct SourceOnboarding {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub prompts: Vec<OnboardingPrompt>,
}

#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
pub struct WelcomeChannel {
    pub channel_id: String,
    #[serde(default)]
    pub description: String,
}

#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
pub struct SourceWelcome {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default)]
    pub welcome_channels: Vec<WelcomeChannel>,
}

#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
pub struct AutoModMetadata {
    #[serde(default)]
    pub keyword_filter: Vec<String>,
    #[serde(default)]
    pub presets: Vec<u8>,
    #[serde(default)]
    pub allow_list: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mention_total_limit: Option<u32>,
}

#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
pub struct AutoModActionMetadata {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_seconds: Option<u64>,
}

#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
pub struct AutoModAction {
    /// 1 block, 2 alert, 3 timeout, 4 block member interaction
    #[serde(rename = "type", default)]
    pub kind: u8,
    #[serde(default)]
    pub metadata: AutoModActionMetadata,
}

#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
pub struct SourceAutoMod {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub enabled: bool,
    /// 1 keyword, 3 spam, 4 keyword preset, 5 mention spam, 6 member profile
    #[serde(default)]
    pub trigger_type: u8,
    #[serde(default)]
    pub trigger_metadata: AutoModMetadata,
    #[serde(default)]
    pub actions: Vec<AutoModAction>,
    #[serde(default)]
    pub exempt_roles: Vec<String>,
    #[serde(default)]
    pub exempt_channels: Vec<String>,
}

#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
pub struct EventMetadata {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<String>,
}

#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
pub struct SourceEvent {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub scheduled_start_time: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scheduled_end_time: Option<String>,
    /// 1 stage, 2 voice, 3 external
    #[serde(default)]
    pub entity_type: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entity_metadata: Option<EventMetadata>,
    /// 1 scheduled, 2 active, 3 completed, 4 cancelled
    #[serde(default)]
    pub status: u8,
}

/// Everything read from one Discord server
#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
pub struct Source {
    pub guild: SourceGuild,
    pub channels: Vec<SourceChannel>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub onboarding: Option<SourceOnboarding>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub welcome: Option<SourceWelcome>,
    /// `None`: could not be read (needs Manage Server)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub automod: Option<Vec<SourceAutoMod>>,
    #[serde(default)]
    pub events: Vec<SourceEvent>,
    /// Overwrites for single members that were dropped
    #[serde(default)]
    pub member_overwrites: usize,
    #[serde(default)]
    pub warnings: Vec<String>,
}

/// Most of each kind kept from a source (Discord's own limits are lower)
const MAX_ROLES: usize = 300;
const MAX_CHANNELS: usize = 600;
const MAX_EMOJI: usize = 500;
const MAX_STICKERS: usize = 100;
const MAX_EVENTS: usize = 100;

impl Source {
    /// Drop what must not be kept, and anything that is not a proper id
    pub fn clean(&mut self) {
        self.guild.roles.retain(|role| snowflake(&role.id));
        self.guild.roles.truncate(MAX_ROLES);
        self.guild.emojis.retain(|emoji| snowflake(&emoji.id));
        self.guild.emojis.truncate(MAX_EMOJI);
        self.guild.stickers.retain(|sticker| snowflake(&sticker.id));
        self.guild.stickers.truncate(MAX_STICKERS);
        self.channels.retain(|channel| snowflake(&channel.id));
        self.channels.truncate(MAX_CHANNELS);
        let mut dropped = 0;
        for channel in &mut self.channels {
            let before = channel.permission_overwrites.len();
            channel
                .permission_overwrites
                .retain(|overwrite| overwrite.kind == 0 && snowflake(&overwrite.id));
            dropped += before - channel.permission_overwrites.len();
        }
        self.member_overwrites += dropped;
        self.events.retain(|event| snowflake(&event.id));
        self.events.truncate(MAX_EVENTS);
        if let Some(rules) = &mut self.automod {
            rules.retain(|rule| snowflake(&rule.id));
        }
    }
}

/// What read can tell apart
#[derive(Debug, PartialEq, Eq)]
pub enum ReadError {
    Fault(Fault),
    /// The guild's owner is not the linked account
    NotOwner,
}

/// Read a guild as the bot. `owner` is the linked Discord account when the
/// mover said they own it; `manage_server` when the bot was given Manage
/// Server for AutoMod and the welcome screen.
pub async fn read(
    api: &DiscordApi,
    guild_id: &str,
    owner: Option<&str>,
    manage_server: bool,
) -> Result<Source, ReadError> {
    if !snowflake(guild_id) {
        return Err(ReadError::Fault(Fault::NotFound));
    }
    let guild = api
        .bot_get(&format!("/guilds/{guild_id}"))
        .await
        .map_err(ReadError::Fault)?;
    let guild: SourceGuild =
        serde_json::from_value(guild).map_err(|_| ReadError::Fault(Fault::Unavailable))?;
    if guild.id != guild_id {
        return Err(ReadError::Fault(Fault::Unavailable));
    }
    if let Some(owner) = owner {
        if guild.owner_id.as_deref() != Some(owner) {
            return Err(ReadError::NotOwner);
        }
    }
    let channels = api
        .bot_get(&format!("/guilds/{guild_id}/channels"))
        .await
        .map_err(ReadError::Fault)?;
    let channels: Vec<SourceChannel> =
        serde_json::from_value(channels).map_err(|_| ReadError::Fault(Fault::Unavailable))?;

    let mut warnings = vec![];
    // optional parts: a refusal there is a note, not a failure
    let onboarding = match api.bot_get(&format!("/guilds/{guild_id}/onboarding")).await {
        Ok(value) => serde_json::from_value::<SourceOnboarding>(value).ok(),
        Err(Fault::Forbidden | Fault::NotFound | Fault::Refused(_)) => None,
        Err(fault) => return Err(ReadError::Fault(fault)),
    };
    let events = match api
        .bot_get(&format!("/guilds/{guild_id}/scheduled-events"))
        .await
    {
        Ok(value) => serde_json::from_value::<Vec<SourceEvent>>(value).unwrap_or_default(),
        Err(Fault::Forbidden | Fault::NotFound | Fault::Refused(_)) => vec![],
        Err(fault) => return Err(ReadError::Fault(fault)),
    };
    let welcome = match api
        .bot_get(&format!("/guilds/{guild_id}/welcome-screen"))
        .await
    {
        Ok(value) => serde_json::from_value::<SourceWelcome>(value).ok(),
        Err(Fault::Forbidden) => {
            warnings.push("welcome_screen_not_readable".to_string());
            None
        }
        Err(Fault::NotFound | Fault::Refused(_)) => None,
        Err(fault) => return Err(ReadError::Fault(fault)),
    };
    let automod = if manage_server {
        match api
            .bot_get(&format!("/guilds/{guild_id}/auto-moderation/rules"))
            .await
        {
            Ok(value) => {
                Some(serde_json::from_value::<Vec<SourceAutoMod>>(value).unwrap_or_default())
            }
            Err(Fault::Forbidden | Fault::NotFound | Fault::Refused(_)) => {
                warnings.push("automod_needs_manage_server".to_string());
                None
            }
            Err(fault) => return Err(ReadError::Fault(fault)),
        }
    } else {
        None
    };

    let mut source = Source {
        guild,
        channels,
        onboarding,
        welcome,
        automod,
        events,
        member_overwrites: 0,
        warnings,
    };
    source.clean();
    Ok(source)
}
