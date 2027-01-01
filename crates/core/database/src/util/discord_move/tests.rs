//! The Discord side of a move, against a local stand-in (`mock`): reading
//! and what is never kept, the mapping of every item, rate limits, and the
//! sweeper. No call goes to the real Discord.

use std::time::{Duration, Instant};

use iso8601_timestamp::Timestamp;
use revolt_models::v0;

use super::{
    map::{automod_rule, emoji_name, preview, MoveLimits},
    mock::{self, *},
    source::{read, ReadError, Source},
    *,
};

fn api(base: &str) -> DiscordApi {
    let discord = revolt_config::Discord {
        client_id: "test-client".into(),
        client_secret: "test-secret".into(),
        bot_token: "test-bot".into(),
        return_origins: vec!["http://localhost:5173".into()],
        api_base: base.into(),
        auth_base: base.into(),
        cdn_base: base.into(),
        pkce: true,
    };
    let features = revolt_config::FeaturesDiscordMove {
        enabled: true,
        global_per_second: 0,
        max_image_bytes: 100_000,
        ..Default::default()
    };
    DiscordApi::new(&discord, &features)
}

const LIMITS: MoveLimits = MoveLimits {
    channels: 500,
    roles: 250,
    emoji: 1,
    stickers: 5,
};

async fn read_mock(manage_server: bool) -> (Source, mock::Shared) {
    forget_rate_limits();
    let (base, state) = mock::start().await;
    let source = read(&api(&base), GUILD, Some(OWNER), manage_server)
        .await
        .expect("read");
    (source, state)
}

#[test]
fn ids_and_paths_are_checked() {
    assert!(snowflake(GUILD));
    assert!(!snowflake("../users/@me"));
    assert!(!snowflake(""));
    assert!(!snowflake("123456789012345678901"));
    assert!(image_hash("a_abc123"));
    assert!(!image_hash("ABC/../x"));
    assert_eq!(emoji_path("../x", false), None);
    assert_eq!(emoji_path("12", true).as_deref(), Some("/emojis/12.gif"));
    assert_eq!(
        sticker_path("12", 3),
        None,
        "Lottie stickers have no picture"
    );
    assert_eq!(sticker_path("12", 4).as_deref(), Some("/stickers/12.gif"));
    assert_eq!(guild_image_path("icons", GUILD, "../../x"), None);
    assert_eq!(guild_image_path("avatars", GUILD, "abc"), None);
    assert!(guild_image_path("banners", GUILD, "a_x")
        .unwrap()
        .ends_with(".gif?size=1024"));
    // the guild or channel right after `guilds/` or `channels/` is part of
    // the route (Discord's major parameter); other ids are not
    assert_eq!(
        route_key("GET", &format!("/guilds/{GUILD}/members/{MEMBER}")),
        format!("GET /guilds/{GUILD}/members/{{id}}")
    );
    assert_eq!(
        route_key("GET", &format!("/guilds/{GUILD}/emojis/{EMOJI_STILL}?x=1")),
        format!("GET /guilds/{GUILD}/emojis/{{id}}")
    );
    assert_eq!(image_type(PNG), Some("image/png"));
    assert_eq!(image_type(b"<html>"), None);
}

#[test]
fn owner_or_admin_only() {
    let guild = |owner: bool, permissions: &str| PartialGuild {
        id: "1".into(),
        name: "x".into(),
        icon: None,
        owner,
        permissions: Some(permissions.into()),
    };
    assert_eq!(guild(true, "0").role(), Some(v0::DiscordGuildRole::Owner));
    assert_eq!(guild(false, "8").role(), Some(v0::DiscordGuildRole::Admin));
    // Manage Server alone is not enough to speak for a community
    assert_eq!(guild(false, "32").role(), None);
    assert_eq!(guild(false, "not a number").role(), None);
}

/// Nothing about a person is kept: no owner, no uploaders, no event
/// creators, no overwrite for a single member
#[tokio::test]
async fn reading_keeps_nothing_about_people() {
    let (source, state) = read_mock(false).await;
    let stored = serde_json::to_string(&source).unwrap();
    for person in [OWNER, MEMBER] {
        assert!(!stored.contains(person), "{person} was kept");
    }
    assert!(!stored.contains("uploader") && !stored.contains("user_count"));
    assert_eq!(source.member_overwrites, 1);
    // read as the bot, REST only, nothing else
    let seen = state.lock().unwrap().seen.clone();
    assert!(seen.iter().all(|seen| seen.authorization == "Bot test-bot"));
    assert!(seen.iter().all(|seen| seen.method == "GET"));
    assert!(!seen
        .iter()
        .any(|seen| seen.path.contains("/members") || seen.path.contains("/messages")));
    // AutoMod only with Manage Server; the welcome screen refused is a note
    assert!(!seen
        .iter()
        .any(|seen| seen.path.contains("auto-moderation")));
    assert!(source
        .warnings
        .contains(&"welcome_screen_not_readable".to_string()));
    assert_eq!(source.automod, None);
}

/// Someone who says they own a server they don't is refused
#[tokio::test]
async fn not_the_owner_is_refused() {
    forget_rate_limits();
    let (base, _) = mock::start().await;
    let refused = read(&api(&base), GUILD, Some(STRANGER), false).await;
    assert_eq!(refused, Err(ReadError::NotOwner));
}

/// Every group of the preview, from one realistic server
#[tokio::test]
async fn the_preview_maps_every_item() {
    let (source, _) = read_mock(true).await;
    let preview = preview(&source, LIMITS).unwrap();
    // the name loses its direction mark
    assert_eq!(preview.name, "Arabic Gamers");

    // roles: highest first, the bot's role gone, control held back
    let names: Vec<&str> = preview
        .structure
        .roles
        .iter()
        .map(|role| role.name.as_str())
        .collect();
    assert_eq!(names, ["Admins", "Mods", "Members"]);
    let admins = &preview.structure.roles[0];
    assert_eq!(admins.allow, 0, "Administrator never comes over");
    assert_eq!(admins.colour.as_deref(), Some("#e74c3c"));
    assert!(admins.hoist);
    let held: Vec<&str> = preview
        .groups
        .roles
        .items
        .iter()
        .filter(|item| item.held_back)
        .map(|item| item.name.as_str())
        .collect();
    assert_eq!(held, ["Admins"]);
    assert!(preview.report.held_back.contains(&"Admins".to_string()));
    assert_eq!(preview.structure.roles[1].key, format!("r{ROLE_MOD}"));

    // channels: categories, a private room, slow mode, the stage as voice
    assert_eq!(preview.structure.categories.len(), 1);
    assert_eq!(preview.structure.categories[0].title, "Info");
    let rooms: Vec<&v0::StructureChannel> = preview
        .structure
        .channels
        .iter()
        .chain(
            preview
                .structure
                .categories
                .iter()
                .flat_map(|c| &c.channels),
        )
        .collect();
    assert_eq!(rooms.len(), 7);
    let room = |id: &str| {
        rooms
            .iter()
            .find(|room| room.key == format!("c{id}"))
            .unwrap()
    };
    assert_eq!(room(CH_GENERAL).slowmode, Some(30));
    assert_eq!(room(CH_VOICE).max_users, Some(10));
    assert!(room(CH_NEWS).announcement);
    assert!(matches!(
        room(CH_STAGE).channel_type,
        v0::LegacyServerChannelType::Voice
    ));
    assert!(matches!(
        room(CH_FORUM).channel_type,
        v0::LegacyServerChannelType::Forum
    ));
    let staff = room(CH_STAFF);
    assert!(
        staff.default_permissions.as_ref().unwrap().deny
            & revolt_permissions::ChannelPermission::ViewChannel as u64
            != 0
    );
    assert!(staff.role_permissions.contains_key(&format!("r{ROLE_MOD}")));
    assert_eq!(
        preview.structure.system_channel.as_deref(),
        Some(format!("c{CH_GENERAL}").as_str())
    );
    assert_eq!(preview.report.member_overrides, 1);
    assert_eq!(preview.report.private_channels, 1);

    // look, emoji (one slot), stickers (no Lottie), welcome, safety, events
    assert!(
        preview.groups.look.icon && preview.groups.look.banner && preview.groups.look.description
    );
    assert_eq!(preview.groups.emoji.count, 2);
    assert_eq!(preview.groups.emoji.fits, Some(1));
    assert_eq!(preview.groups.emoji.items[0].name, "pepe_happy");
    assert_eq!(preview.groups.stickers.count, 1);
    assert_eq!(
        preview.groups.welcome.rules_channel.as_deref(),
        Some(format!("c{CH_RULES}").as_str())
    );
    assert_eq!(preview.groups.welcome.onboarding_questions, 1);
    assert!(preview.groups.safety.read);
    assert_eq!(preview.groups.safety.automod_rules, 2);
    assert_eq!(preview.groups.events.count, 1, "only events still to come");
    for warning in [
        "emoji_over_limit",
        "lottie_stickers_skipped",
        "stage_channels_as_voice",
        "member_overwrites_dropped",
        "held_back_roles",
        "welcome_screen_not_readable",
    ] {
        assert!(preview.warnings.contains(&warning.to_string()), "{warning}");
    }
}

#[test]
fn automod_rules_map_where_they_can() {
    let rule = |trigger_type: u8| source::SourceAutoMod {
        id: "1".into(),
        name: "  ".into(),
        enabled: true,
        trigger_type,
        trigger_metadata: source::AutoModMetadata {
            keyword_filter: vec!["bad".into(), " ".into()],
            presets: vec![1, 3, 9],
            allow_list: vec![],
            mention_total_limit: Some(500),
        },
        actions: vec![
            source::AutoModAction {
                kind: 3,
                metadata: source::AutoModActionMetadata {
                    channel_id: None,
                    duration_seconds: Some(61),
                },
            },
            source::AutoModAction {
                kind: 2,
                metadata: source::AutoModActionMetadata {
                    channel_id: Some("5".into()),
                    duration_seconds: None,
                },
            },
        ],
        exempt_roles: vec!["7".into(), "8".into()],
        exempt_channels: vec![],
    };
    let channel = |id: &str| (id == "5").then(|| "C5".to_string());
    let role = |id: &str| (id == "7").then(|| "R7".to_string());
    let keywords = automod_rule(&rule(1), 0, channel, role).unwrap();
    assert_eq!(keywords.name, "Rule 1");
    assert!(
        matches!(&keywords.trigger, v0::AutoModTrigger::Keywords { words, .. } if words == &["bad"])
    );
    assert_eq!(keywords.actions.timeout_minutes, Some(2));
    assert_eq!(keywords.actions.alert_channel.as_deref(), Some("C5"));
    assert_eq!(keywords.exempt_roles, ["R7"], "unknown roles are dropped");
    let presets = automod_rule(&rule(4), 1, channel, role).unwrap();
    assert!(
        matches!(&presets.trigger, v0::AutoModTrigger::Preset { presets, .. } if presets.len() == 2)
    );
    let mentions = automod_rule(&rule(5), 2, channel, role).unwrap();
    assert!(matches!(
        mentions.trigger,
        v0::AutoModTrigger::MentionSpam { max: 50 }
    ));
    assert!(
        automod_rule(&rule(3), 3, channel, role).is_none(),
        "spam has no match"
    );
    assert!(automod_rule(&rule(6), 4, channel, role).is_none());
}

#[test]
fn emoji_names_fit_zrzur() {
    assert_eq!(emoji_name("Pepe-Happy"), "pepe_happy");
    assert_eq!(emoji_name("___"), "emoji");
    assert_eq!(emoji_name(&"x".repeat(40)).len(), 32);
}

/// A 429 is waited out and tried again; a long one fails at once
#[tokio::test]
async fn rate_limits_are_kept() {
    forget_rate_limits();
    let (base, state) = mock::start().await;
    let api = api(&base);
    queue(
        &state,
        "/guilds/900000000000000001/channels",
        vec![(
            429,
            "x-ratelimit-scope: user\r\n",
            r#"{"retry_after": 0.2, "global": false}"#,
        )],
    );
    let started = Instant::now();
    api.bot_get(&format!("/guilds/{GUILD}/channels"))
        .await
        .expect("tried again");
    assert!(started.elapsed() >= Duration::from_millis(200));
    assert_eq!(seen_with(&state, "/channels").len(), 2);

    queue(
        &state,
        "/guilds/900000000000000001/onboarding",
        vec![(429, "", r#"{"retry_after": 120, "global": false}"#)],
    );
    let started = Instant::now();
    let refused = api.bot_get(&format!("/guilds/{GUILD}/onboarding")).await;
    assert!(matches!(refused, Err(Fault::RateLimited(wait)) if wait >= 120_000));
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "never waits that long"
    );
    // the route stays blocked: the next call fails without asking Discord
    let before = seen_with(&state, "/onboarding").len();
    assert!(matches!(
        api.bot_get(&format!("/guilds/{GUILD}/onboarding")).await,
        Err(Fault::RateLimited(_))
    ));
    assert_eq!(seen_with(&state, "/onboarding").len(), before);
}

/// A used-up bucket makes the next call on that route wait for its reset
#[tokio::test]
async fn buckets_are_waited_for() {
    forget_rate_limits();
    let (base, state) = mock::start().await;
    let api = api(&base);
    queue(
        &state,
        "/guilds/900000000000000001/scheduled-events",
        vec![(
            200,
            "x-ratelimit-remaining: 0\r\nx-ratelimit-reset-after: 0.3\r\nx-ratelimit-bucket: abc\r\n",
            "[]",
        )],
    );
    api.bot_get(&format!("/guilds/{GUILD}/scheduled-events"))
        .await
        .unwrap();
    let started = Instant::now();
    api.bot_get(&format!("/guilds/{GUILD}/scheduled-events"))
        .await
        .unwrap();
    assert!(started.elapsed() >= Duration::from_millis(250));
    // a fault on Discord's side is tried again
    queue(
        &state,
        "/guilds/900000000000000001/welcome-screen",
        vec![(502, "", "{}")],
    );
    assert_eq!(
        api.bot_get(&format!("/guilds/{GUILD}/welcome-screen"))
            .await,
        Err(Fault::Forbidden)
    );
}

/// The CDN gives pictures only: checked by type and size
#[tokio::test]
async fn pictures_are_checked() {
    forget_rate_limits();
    let (base, _) = mock::start().await;
    let mut api = api(&base);
    let (bytes, kind) = api
        .cdn_image("/emojis/930000000000000001.png")
        .await
        .unwrap();
    assert_eq!((bytes.as_slice(), kind), (PNG, "image/png"));
    assert_eq!(
        api.cdn_image("/stickers/940000000000000099.png").await,
        Err(Fault::Refused(415))
    );
    api.max_image_bytes = 10;
    assert_eq!(
        api.cdn_image("/emojis/930000000000000001.png").await,
        Err(Fault::Refused(413))
    );
}

/// Tokens: swapped with the app's credentials, revoked after
#[tokio::test]
async fn tokens_are_swapped_and_revoked() {
    forget_rate_limits();
    let (base, state) = mock::start().await;
    let api = api(&base);
    assert_eq!(
        api.exchange_code("wrong", "http://localhost:5173/discord-move/return", None)
            .await
            .unwrap_err(),
        Fault::Unauthorized
    );
    let token = api
        .exchange_code(
            &format!("code-{OWNER}"),
            "http://localhost:5173/discord-move/return",
            Some("v"),
        )
        .await
        .unwrap();
    assert_eq!(api.me(&token.access_token).await.unwrap().id, OWNER);
    let guilds = api.my_guilds(&token.access_token).await.unwrap();
    assert_eq!(
        guilds.iter().filter(|guild| guild.role().is_some()).count(),
        2
    );
    api.revoke(&token.access_token).await;
    assert!(
        api.me(&token.access_token).await.is_err(),
        "the token is gone"
    );
    let swaps = seen_with(&state, "/oauth2/token");
    assert!(swaps
        .iter()
        .all(|swap| swap.authorization.starts_with("Basic ")));
    assert!(swaps
        .iter()
        .any(|swap| swap.body.contains("code_verifier=v")));
}

fn a_move(state: v0::DiscordMoveState, hours_ago: i64) -> crate::DiscordMove {
    let at = Timestamp::now_utc()
        .checked_sub(iso8601_timestamp::Duration::hours(hours_ago))
        .unwrap();
    crate::DiscordMove {
        id: "M".into(),
        owner_id: "U".into(),
        discord_user_id: OWNER.into(),
        guild_id: GUILD.into(),
        guild_name: "x".into(),
        guild_icon: None,
        role: v0::DiscordGuildRole::Owner,
        manage_server: false,
        origin: "http://localhost:5173".into(),
        state,
        phase: None,
        progress: Default::default(),
        error: None,
        failed_in: None,
        server_id: None,
        created_at: at,
        updated_at: at,
        bot_added_at: Some(at),
        bot_left: false,
        source: Some("{}".into()),
        preview: None,
        build: None,
        done_keys: vec![],
        role_ids: Default::default(),
        channel_ids: Default::default(),
        result: None,
        cancel_requested: false,
        upload_secret: Some("h".into()),
        lease_until: 0,
    }
}

/// The bot leaves at the latest after a day, and what was read goes when
/// a move ends
#[tokio::test]
async fn the_sweeper_makes_the_bot_leave() {
    forget_rate_limits();
    let (base, state) = mock::start().await;
    let api = api(&base);

    // an hour-old preview: nothing happens yet
    let mut fresh = a_move(v0::DiscordMoveState::PreviewReady, 1);
    assert!(!sweep::sweep_one(Some(&api), &mut fresh, 24).await);
    assert!(seen_with(&state, "/users/@me/guilds/").is_empty());

    // a day and more: the bot leaves, the move ends, the copy goes
    let mut old = a_move(v0::DiscordMoveState::PreviewReady, 25);
    assert!(sweep::sweep_one(Some(&api), &mut old, 24).await);
    assert!(old.bot_left);
    assert_eq!(old.state, v0::DiscordMoveState::Failed);
    assert_eq!(old.source, None);
    assert_eq!(old.upload_secret, None);
    let leave = seen_with(&state, "/users/@me/guilds/");
    assert_eq!(leave.len(), 1);
    assert_eq!(leave[0].method, "DELETE");
    assert!(leave[0].path.ends_with(GUILD));

    // waiting for the bot an hour: ends, no call (it was never added)
    let mut waiting = a_move(v0::DiscordMoveState::AwaitingBot, 2);
    waiting.bot_added_at = None;
    assert!(sweep::sweep_one(Some(&api), &mut waiting, 24).await);
    assert_eq!(waiting.state, v0::DiscordMoveState::Failed);
    assert!(waiting.bot_left);
    assert_eq!(seen_with(&state, "/users/@me/guilds/").len(), 1);

    // a worker that vanished: the move can be resumed
    let mut lost = a_move(v0::DiscordMoveState::Building, 1);
    assert!(sweep::sweep_one(Some(&api), &mut lost, 24).await);
    assert_eq!(lost.error.as_ref().map(|e| e.resumable), Some(true));
    assert_eq!(lost.failed_in, Some(v0::DiscordMoveState::Building));
    assert!(lost.source.is_some(), "kept while it can be resumed");
}
