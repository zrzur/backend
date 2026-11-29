//! A person's own notification choices, read before a push.
//!
//! They live in the app's synced settings (key "notifications", the same
//! rules as the app's `notificationLevels.ts`) and were never read here:
//! a muted conversation, a server set to "nothing", a suppressed @everyone
//! or the Busy status still sent a push to a closed app (owner,
//! 2026-11-29). Settings that cannot be read change nothing: the push goes
//! out as before, nobody is silenced by mistake.

use std::time::{SystemTime, UNIX_EPOCH};

use revolt_database::{Database, Presence};
use serde_json::Value;

/// What brought the message to this person
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum MentionKind {
    /// A message in a conversation, or a mention by name or reply
    Direct,
    /// @everyone or @here
    Everyone,
    /// A role they have
    Role,
}

/// Where the message is and whether it names this person
pub struct PushContext<'a> {
    pub channel_id: &'a str,
    /// None in a direct message or group
    pub server_id: Option<&'a str>,
    /// The message mentions them (by name, reply, @everyone or a role)
    pub mentions_me: bool,
    pub kind: MentionKind,
    /// A message request they have not accepted: it waits with the other
    /// requests, quietly (it rang them like a friend's message)
    pub unaccepted_request: bool,
}

/// Milliseconds since the epoch, as the app writes a mute's end
pub fn now_ms() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as f64)
        .unwrap_or_default()
}

/// A mute is on: set, and no end or an end still to come
fn mute_active(mute: Option<&Value>, now: f64) -> bool {
    match mute {
        None | Some(Value::Null) => false,
        Some(Value::Object(fields)) => match fields.get("until").and_then(Value::as_f64) {
            Some(until) => until > now,
            None => true,
        },
        Some(_) => true,
    }
}

/// One entry of a map in the settings (`settings[map][id]`)
fn entry<'a>(settings: &'a Value, map: &str, id: &str) -> Option<&'a Value> {
    settings.get(map).and_then(|entries| entries.get(id))
}

/// A level the app knows ("all", "mention", "none")
fn level<'a>(settings: &'a Value, map: &str, id: &str) -> Option<&'a str> {
    entry(settings, map, id)
        .and_then(Value::as_str)
        .filter(|level| matches!(*level, "all" | "mention" | "none"))
}

/// A suppress switch: the channel's own, else the server's, else off
fn suppressed(settings: &Value, map: &str, ctx: &PushContext) -> bool {
    entry(settings, map, ctx.channel_id)
        .and_then(Value::as_bool)
        .or_else(|| {
            ctx.server_id
                .and_then(|server| entry(settings, map, server))
                .and_then(Value::as_bool)
        })
        .unwrap_or(false)
}

/// Whether this person wants a push for this message
pub fn wants_push(
    settings: Option<&Value>,
    presence: Option<&Presence>,
    ctx: &PushContext,
    now: f64,
) -> bool {
    if ctx.unaccepted_request {
        return false;
    }
    // Busy: no notifications at all; Focus: mentions only (as in the app)
    if matches!(presence, Some(Presence::Busy)) {
        return false;
    }
    let focus = matches!(presence, Some(Presence::Focus));

    let Some(settings) = settings.filter(|value| value.is_object()) else {
        return !focus || ctx.mentions_me;
    };

    let server_muted = ctx
        .server_id
        .is_some_and(|server| mute_active(entry(settings, "server_mutes", server), now));
    if server_muted || mute_active(entry(settings, "channel_mutes", ctx.channel_id), now) {
        return false;
    }

    match ctx.kind {
        MentionKind::Everyone if suppressed(settings, "suppress_everyone", ctx) => return false,
        MentionKind::Role if suppressed(settings, "suppress_roles", ctx) => return false,
        _ => {}
    }

    // the channel's own level, else the server's; unset: a conversation
    // notifies of everything, a server of mentions (its default allows
    // those either way)
    let chosen = level(settings, "channel", ctx.channel_id).or_else(|| {
        ctx.server_id
            .and_then(|server| level(settings, "server", server))
    });
    let level = chosen.unwrap_or(if ctx.server_id.is_some() { "mention" } else { "all" });

    match level {
        "none" => false,
        "mention" => ctx.mentions_me,
        _ => !focus || ctx.mentions_me,
    }
}

/// Their settings and status, as stored; each None when it can't be read
pub async fn load(db: &Database, user_id: &str) -> (Option<Value>, Option<Presence>) {
    let settings = db
        .fetch_user_settings(user_id, &["notifications".to_string()])
        .await
        .ok()
        .and_then(|stored| {
            stored
                .get("notifications")
                .and_then(|(_, json)| serde_json::from_str::<Value>(json).ok())
        });
    let presence = db
        .fetch_user(user_id)
        .await
        .ok()
        .and_then(|user| user.status)
        .and_then(|status| status.presence);
    (settings, presence)
}

/// The users who want this push, in order
pub async fn wanted<'c>(
    db: &Database,
    users: &[String],
    ctx_for: impl Fn(&str) -> PushContext<'c>,
) -> Vec<String> {
    let now = now_ms();
    let mut kept = Vec::with_capacity(users.len());
    for user in users {
        let (settings, presence) = load(db, user).await;
        if wants_push(settings.as_ref(), presence.as_ref(), &ctx_for(user), now) {
            kept.push(user.clone());
        }
    }
    kept
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const NOW: f64 = 1_000_000.0;

    fn dm(mentions_me: bool) -> PushContext<'static> {
        PushContext {
            channel_id: "D1",
            server_id: None,
            mentions_me,
            kind: MentionKind::Direct,
            unaccepted_request: false,
        }
    }

    fn server(kind: MentionKind) -> PushContext<'static> {
        PushContext {
            channel_id: "C1",
            server_id: Some("S1"),
            mentions_me: true,
            kind,
            unaccepted_request: false,
        }
    }

    #[test]
    fn a_request_not_yet_accepted_sends_nothing() {
        let request = PushContext { unaccepted_request: true, ..dm(true) };
        assert!(!wants_push(None, None, &request, NOW));
        // the one who sent it is not held back by it
        assert!(wants_push(None, None, &dm(false), NOW));
    }

    #[test]
    fn nothing_set_changes_nothing() {
        assert!(wants_push(None, None, &dm(false), NOW));
        assert!(wants_push(Some(&json!({})), None, &server(MentionKind::Direct), NOW));
        // settings that are not an object are not read
        assert!(wants_push(Some(&json!("broken")), None, &dm(false), NOW));
    }

    #[test]
    fn a_muted_conversation_or_server_sends_nothing() {
        let muted = json!({ "channel_mutes": { "D1": {} } });
        assert!(!wants_push(Some(&muted), None, &dm(true), NOW));
        let server_muted = json!({ "server_mutes": { "S1": {} } });
        assert!(!wants_push(Some(&server_muted), None, &server(MentionKind::Direct), NOW));
    }

    #[test]
    fn a_mute_that_ended_counts_no_more() {
        let ended = json!({ "channel_mutes": { "D1": { "until": NOW - 1.0 } } });
        assert!(wants_push(Some(&ended), None, &dm(false), NOW));
        let running = json!({ "channel_mutes": { "D1": { "until": NOW + 60_000.0 } } });
        assert!(!wants_push(Some(&running), None, &dm(false), NOW));
        // the app's "not muted" is an absent or null entry
        let cleared = json!({ "channel_mutes": { "D1": null } });
        assert!(wants_push(Some(&cleared), None, &dm(false), NOW));
    }

    #[test]
    fn levels_none_and_mentions_only() {
        let none = json!({ "channel": { "D1": "none" } });
        assert!(!wants_push(Some(&none), None, &dm(true), NOW));
        let mentions = json!({ "channel": { "D1": "mention" } });
        assert!(!wants_push(Some(&mentions), None, &dm(false), NOW));
        assert!(wants_push(Some(&mentions), None, &dm(true), NOW));
        // a server set to nothing, a channel in it to everything: the channel
        let mixed = json!({ "server": { "S1": "none" }, "channel": { "C1": "all" } });
        assert!(wants_push(Some(&mixed), None, &server(MentionKind::Direct), NOW));
        let server_none = json!({ "server": { "S1": "none" } });
        assert!(!wants_push(Some(&server_none), None, &server(MentionKind::Direct), NOW));
    }

    #[test]
    fn suppressed_everyone_and_roles() {
        let suppress = json!({ "suppress_everyone": { "S1": true } });
        assert!(!wants_push(Some(&suppress), None, &server(MentionKind::Everyone), NOW));
        // a mention by name always counts
        assert!(wants_push(Some(&suppress), None, &server(MentionKind::Direct), NOW));
        // the channel's own choice wins over the server's
        let channel_on = json!({
            "suppress_everyone": { "S1": true, "C1": false }
        });
        assert!(wants_push(Some(&channel_on), None, &server(MentionKind::Everyone), NOW));
        let roles = json!({ "suppress_roles": { "C1": true } });
        assert!(!wants_push(Some(&roles), None, &server(MentionKind::Role), NOW));
    }

    #[test]
    fn busy_sends_nothing_focus_only_mentions() {
        assert!(!wants_push(None, Some(&Presence::Busy), &dm(true), NOW));
        assert!(!wants_push(None, Some(&Presence::Focus), &dm(false), NOW));
        assert!(wants_push(None, Some(&Presence::Focus), &dm(true), NOW));
        assert!(wants_push(None, Some(&Presence::Online), &dm(false), NOW));
    }
}
