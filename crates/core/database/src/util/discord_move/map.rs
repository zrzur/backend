//! A Discord server as read through the bot, turned into the preview: the
//! layout goes through the same fail-closed mapping as a server template
//! (`server_import::read_template`), the rest is grouped and counted.

use std::collections::HashSet;

use revolt_models::v0;
use serde_json::{json, Value};

use super::source::Source;
use crate::util::server_import::{read_template, ImportError, ImportLimits, Imported};

/// Discord bits that hold control of a server: a role with one of them is
/// never carried over to members (Administrator, Manage Server, Manage
/// Roles, Manage Webhooks, Manage Expressions)
pub const CONTROL_BITS: u64 = (1 << 3) | (1 << 5) | (1 << 28) | (1 << 29) | (1 << 30);

/// Limits of the server the move builds into
#[derive(Clone, Copy, Debug)]
pub struct MoveLimits {
    pub channels: usize,
    pub roles: usize,
    pub emoji: usize,
    pub stickers: usize,
}

/// The layout part of a source, in the shape of a template's
/// `serialized_source_guild`. Stage channels become voice channels.
pub fn template_of(source: &Source) -> Value {
    let roles: Vec<Value> = source
        .guild
        .roles
        .iter()
        .map(|role| {
            let mut value = json!({
                "id": role.id,
                "name": if role.id == source.guild.id { "@everyone" } else { role.name.as_str() },
                "color": role.color,
                "hoist": role.hoist,
                "position": role.position,
                "permissions": role.permissions.to_string(),
                "managed": role.managed,
            });
            if let Some(tags) = &role.tags {
                if tags.bot_id.is_some() {
                    value["tags"] = json!({ "bot_id": tags.bot_id });
                }
            }
            value
        })
        .collect();
    let channels: Vec<Value> = source
        .channels
        .iter()
        .map(|channel| {
            json!({
                "id": channel.id,
                "type": if channel.kind == 13 { 2 } else { channel.kind },
                "name": channel.name,
                "position": channel.position,
                "parent_id": channel.parent_id,
                "topic": channel.topic,
                "nsfw": channel.nsfw,
                "rate_limit_per_user": channel.rate_limit_per_user.unwrap_or(0),
                "user_limit": channel.user_limit.unwrap_or(0),
                "permission_overwrites": channel.permission_overwrites.iter().map(|overwrite| json!({
                    "id": overwrite.id,
                    "type": overwrite.kind,
                    "allow": overwrite.allow.to_string(),
                    "deny": overwrite.deny.to_string(),
                })).collect::<Vec<_>>(),
            })
        })
        .collect();
    json!({
        "name": source.guild.name,
        "description": source.guild.description,
        "system_channel_id": source.guild.system_channel_id,
        "roles": roles,
        "channels": channels,
    })
}

/// The layout of a source, as the template import reads it
pub fn layout_of(source: &Source, limits: MoveLimits) -> Result<Imported, ImportError> {
    let mut imported = read_template(
        &template_of(source).to_string(),
        ImportLimits {
            channels: limits.channels,
            roles: limits.roles,
        },
    )?;
    imported.report.member_overrides += source.member_overwrites;
    Ok(imported)
}

fn kind_name(kind: u8) -> &'static str {
    match kind {
        0 => "text",
        2 => "voice",
        4 => "category",
        5 => "announcement",
        13 => "stage",
        15 => "forum",
        16 => "media",
        _ => "other",
    }
}

/// Roles of the source that hold control there, by Discord id
pub fn held_back_roles(source: &Source) -> HashSet<String> {
    source
        .guild
        .roles
        .iter()
        .filter(|role| role.permissions & CONTROL_BITS != 0)
        .map(|role| role.id.clone())
        .collect()
}

/// Emoji that can come over: available ones with a name Zrzur takes
pub fn movable_emoji(source: &Source) -> impl Iterator<Item = &super::source::SourceEmoji> {
    source.guild.emojis.iter().filter(|emoji| emoji.available)
}

/// Stickers that can come over: available, not Lottie (Discord's own format)
pub fn movable_stickers(source: &Source) -> impl Iterator<Item = &super::source::SourceSticker> {
    source.guild.stickers.iter().filter(|sticker| {
        sticker.available && super::sticker_path(&sticker.id, sticker.format_type).is_some()
    })
}

/// Events still to come or running
pub fn movable_events(source: &Source) -> impl Iterator<Item = &super::source::SourceEvent> {
    source
        .events
        .iter()
        .filter(|event| matches!(event.status, 1 | 2))
}

/// An emoji name as Zrzur keeps it: `a-z`, `0-9`, `_`, 1 to 32
pub fn emoji_name(name: &str) -> String {
    let cleaned: String = name
        .to_lowercase()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(32)
        .collect();
    if cleaned.trim_matches('_').is_empty() {
        "emoji".to_string()
    } else {
        cleaned
    }
}

/// The preview of a move
pub fn preview(source: &Source, limits: MoveLimits) -> Result<v0::DiscordMovePreview, ImportError> {
    let imported = layout_of(source, limits)?;
    let structure = imported.structure;
    let report = imported.report;
    let held = held_back_roles(source);
    let mut warnings: Vec<String> = source.warnings.clone();
    let mut warn = |text: &str| {
        if !warnings.iter().any(|w| w == text) {
            warnings.push(text.to_string());
        }
    };

    let kind_of = |key: &str| {
        source
            .channels
            .iter()
            .find(|channel| format!("c{}", channel.id) == key)
            .map(|channel| kind_name(channel.kind).to_string())
    };
    let rooms: Vec<&v0::StructureChannel> = structure
        .channels
        .iter()
        .chain(
            structure
                .categories
                .iter()
                .flat_map(|category| &category.channels),
        )
        .collect();
    let channels = v0::DiscordMoveGroup {
        count: rooms.len() as u32,
        fits: None,
        items: rooms
            .iter()
            .map(|room| v0::DiscordMoveItem {
                id: room.key.clone(),
                name: room.name.clone(),
                kind: kind_of(&room.key),
                held_back: false,
                starts_at: None,
            })
            .collect(),
    };
    if source.channels.iter().any(|channel| channel.kind == 13) {
        warn("stage_channels_as_voice");
    }
    if source.member_overwrites > 0 {
        warn("member_overwrites_dropped");
    }

    let roles = v0::DiscordMoveGroup {
        count: structure.roles.len() as u32,
        fits: None,
        items: structure
            .roles
            .iter()
            .map(|role| v0::DiscordMoveItem {
                id: role.key.clone(),
                name: role.name.clone(),
                kind: None,
                held_back: held.contains(role.key.trim_start_matches('r')),
                starts_at: None,
            })
            .collect(),
    };
    if roles.items.iter().any(|item| item.held_back) {
        warn("held_back_roles");
    }

    let emoji: Vec<_> = movable_emoji(source).collect();
    if emoji.len() > limits.emoji {
        warn("emoji_over_limit");
    }
    let emoji = v0::DiscordMoveGroup {
        count: emoji.len() as u32,
        fits: Some(emoji.len().min(limits.emoji) as u32),
        items: emoji
            .iter()
            .map(|emoji| v0::DiscordMoveItem {
                id: emoji.id.clone(),
                name: emoji_name(&emoji.name),
                kind: Some(if emoji.animated { "animated" } else { "still" }.to_string()),
                held_back: false,
                starts_at: None,
            })
            .collect(),
    };

    if source
        .guild
        .stickers
        .iter()
        .any(|sticker| sticker.format_type == 3)
    {
        warn("lottie_stickers_skipped");
    }
    let stickers: Vec<_> = movable_stickers(source).collect();
    if stickers.len() > limits.stickers {
        warn("stickers_over_limit");
    }
    let stickers = v0::DiscordMoveGroup {
        count: stickers.len() as u32,
        fits: Some(stickers.len().min(limits.stickers) as u32),
        items: stickers
            .iter()
            .map(|sticker| v0::DiscordMoveItem {
                id: sticker.id.clone(),
                name: sticker.name.chars().take(30).collect(),
                kind: Some(
                    match sticker.format_type {
                        2 => "apng",
                        4 => "gif",
                        _ => "png",
                    }
                    .to_string(),
                ),
                held_back: false,
                starts_at: None,
            })
            .collect(),
    };

    let channel_keys: HashSet<&str> = rooms.iter().map(|room| room.key.as_str()).collect();
    let rules_channel = source
        .guild
        .rules_channel_id
        .as_ref()
        .map(|id| format!("c{id}"))
        .filter(|key| channel_keys.contains(key.as_str()));
    let welcome = v0::DiscordMoveWelcome {
        rules_channel,
        welcome_screen: source.welcome.as_ref().is_some_and(|welcome| {
            welcome
                .description
                .as_ref()
                .is_some_and(|text| !text.trim().is_empty())
                || !welcome.welcome_channels.is_empty()
        }),
        onboarding_questions: source
            .onboarding
            .as_ref()
            .map(|onboarding| onboarding.prompts.len() as u32)
            .unwrap_or(0),
    };
    let safety = v0::DiscordMoveSafety {
        automod_rules: source
            .automod
            .as_ref()
            .map(|rules| rules.len() as u32)
            .unwrap_or(0),
        read: source.automod.is_some(),
    };
    let events: Vec<_> = movable_events(source).collect();
    let events = v0::DiscordMoveGroup {
        count: events.len() as u32,
        fits: None,
        items: events
            .iter()
            .map(|event| v0::DiscordMoveItem {
                id: event.id.clone(),
                name: event.name.chars().take(100).collect(),
                kind: None,
                held_back: false,
                starts_at: Some(event.scheduled_start_time.clone()),
            })
            .collect(),
    };

    Ok(v0::DiscordMovePreview {
        name: imported.name,
        structure,
        report,
        groups: v0::DiscordMoveGroups {
            channels,
            roles,
            emoji,
            stickers,
            look: v0::DiscordMoveLook {
                icon: source.guild.icon.is_some(),
                banner: source.guild.banner.is_some(),
                description: source
                    .guild
                    .description
                    .as_ref()
                    .is_some_and(|text| !text.trim().is_empty()),
            },
            welcome,
            safety,
            events,
        },
        warnings,
    })
}

/// A Discord AutoMod rule as a Zrzur one, when it has a match here.
/// `channel` and `role` turn Discord ids into Zrzur ids.
pub fn automod_rule(
    rule: &super::source::SourceAutoMod,
    index: usize,
    channel: impl Fn(&str) -> Option<String>,
    role: impl Fn(&str) -> Option<String>,
) -> Option<v0::AutoModRule> {
    let clean = |words: &[String]| -> Vec<String> {
        words
            .iter()
            .map(|word| word.trim().chars().take(60).collect::<String>())
            .filter(|word| !word.is_empty())
            .take(1000)
            .collect()
    };
    let trigger = match rule.trigger_type {
        1 => {
            let words = clean(&rule.trigger_metadata.keyword_filter);
            if words.is_empty() {
                return None;
            }
            v0::AutoModTrigger::Keywords {
                words,
                allow: clean(&rule.trigger_metadata.allow_list),
            }
        }
        4 => {
            let presets: Vec<v0::AutoModPreset> = rule
                .trigger_metadata
                .presets
                .iter()
                .filter_map(|preset| match preset {
                    1 => Some(v0::AutoModPreset::SevereProfanity),
                    2 => Some(v0::AutoModPreset::SexualContent),
                    3 => Some(v0::AutoModPreset::InsultsAndSlurs),
                    _ => None,
                })
                .collect();
            if presets.is_empty() {
                return None;
            }
            v0::AutoModTrigger::Preset {
                presets,
                allow: clean(&rule.trigger_metadata.allow_list),
            }
        }
        5 => v0::AutoModTrigger::MentionSpam {
            max: rule
                .trigger_metadata
                .mention_total_limit
                .unwrap_or(10)
                .clamp(1, 50),
        },
        // spam (3) and member profile (6) have no match here
        _ => return None,
    };
    let mut actions = v0::AutoModActions {
        block: false,
        alert_channel: None,
        timeout_minutes: None,
    };
    for action in &rule.actions {
        match action.kind {
            1 => actions.block = true,
            2 => {
                actions.alert_channel = action
                    .metadata
                    .channel_id
                    .as_deref()
                    .and_then(|id| channel(id))
            }
            3 => {
                actions.timeout_minutes = action
                    .metadata
                    .duration_seconds
                    .map(|seconds| (seconds.div_ceil(60)).clamp(1, 40_320) as u32)
            }
            _ => {}
        }
    }
    if !actions.block && actions.alert_channel.is_none() && actions.timeout_minutes.is_none() {
        actions.block = true;
    }
    let name: String = rule.name.trim().chars().take(64).collect();
    Some(v0::AutoModRule {
        id: format!("d{index}"),
        name: if name.is_empty() {
            format!("Rule {}", index + 1)
        } else {
            name
        },
        enabled: rule.enabled,
        trigger,
        actions,
        exempt_roles: rule.exempt_roles.iter().filter_map(|id| role(id)).collect(),
        exempt_channels: rule
            .exempt_channels
            .iter()
            .filter_map(|id| channel(id))
            .collect(),
    })
}
