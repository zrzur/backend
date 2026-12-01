//! The buttons of the desk bot's rooms: what each press stands for.
//!
//! A press is `zd:act:<action>:<id>`, maybe from a form. Only the actions
//! listed here exist. Each stands for one desk command, found by its key
//! (`group.name`, unique across the desk): the id is the only value taken
//! from the button (it fills one named option), the form gives only the
//! fields the action lists, and some options are fixed by the action
//! itself. A `same` field fills several options with one value: a notice
//! written once is shown as written in every language. Every value is then
//! checked against the command's own option: its kind, its choices, its
//! length and bounds. Anything else is refused. What runs is the desk
//! command, with every check of `/run`: the presser's grant and session,
//! the command's permission, and for a changing command its confirmation
//! card first.
//!
//! The bot learns this table from `GET /staff/desk/room/actions` and builds
//! each form from the command's own options, so the two never drift apart.

use revolt_models::v0::{CommandOptionType, InteractionDataOption, InteractionOptionValue};
use serde::Serialize;

use super::registry::{self, DeskCommand};

/// The most fields a form can have (the platform's modal limit)
pub const FORM_FIELDS: usize = 5;

/// One kind of press
#[derive(Debug, Clone, Copy, Serialize)]
pub struct RoomAction {
    pub action: &'static str,
    /// The desk command's group (none for a top-level one)
    pub group: Option<&'static str>,
    pub name: &'static str,
    /// The option the id of the button fills (none: the id must be `-`)
    pub id: Option<&'static str>,
    /// Options the action fixes
    pub fixed: &'static [(&'static str, &'static str)],
    /// Options the form may fill
    pub form: &'static [&'static str],
    /// Of those, the ones the form must fill (beyond the command's own)
    pub need: &'static [&'static str],
    /// A form field that fills several options with the same value
    pub same: &'static [(&'static str, &'static [&'static str])],
}

impl RoomAction {
    /// The desk command's key (`group.name`, or `name`)
    pub fn key(&self) -> String {
        match self.group {
            Some(group) => format!("{group}.{}", self.name),
            None => self.name.to_string(),
        }
    }

    /// The desk command it stands for
    pub fn entry(&self) -> Option<&'static DeskCommand> {
        registry::find_key(&self.key())
    }
}

const fn act(
    action: &'static str,
    group: Option<&'static str>,
    name: &'static str,
    id: Option<&'static str>,
) -> RoomAction {
    RoomAction {
        action,
        group,
        name,
        id,
        fixed: &[],
        form: &[],
        need: &[],
        same: &[],
    }
}

const TITLES: &[&str] = &["title_en", "title_ar", "title_de"];
const TEXTS: &[&str] = &["text_en", "text_ar", "text_de"];
const NOTICE: &[(&str, &[&str])] = &[("title", TITLES), ("text", TEXTS)];

pub const ROOM_ACTIONS: &[RoomAction] = &[
    // bot verification
    RoomAction { fixed: &[("decision", "approve")], form: &["note"], ..act("verify-approve", Some("verification"), "decide", Some("request")) },
    RoomAction { fixed: &[("decision", "deny")], form: &["note"], need: &["note"], ..act("verify-deny", Some("verification"), "decide", Some("request")) },
    RoomAction { fixed: &[("decision", "changes")], form: &["note"], need: &["note"], ..act("verify-changes", Some("verification"), "decide", Some("request")) },
    RoomAction { form: &["reason"], need: &["reason"], ..act("bot-unverify", Some("bot"), "unverify", Some("bot")) },
    // designs
    RoomAction { fixed: &[("action", "approve")], form: &["reason"], ..act("design-approve", Some("design"), "review", Some("design")) },
    RoomAction { fixed: &[("action", "reject")], form: &["reason"], need: &["reason"], ..act("design-reject", Some("design"), "review", Some("design")) },
    RoomAction { fixed: &[("action", "suspend")], form: &["reason"], need: &["reason"], ..act("design-suspend", Some("design"), "review", Some("design")) },
    // Discover
    RoomAction { fixed: &[("kind", "server"), ("decision", "Approve")], form: &["reason"], ..act("discover-approve-server", Some("discover"), "decide", Some("id")) },
    RoomAction { fixed: &[("kind", "server"), ("decision", "Deny")], form: &["reason"], need: &["reason"], ..act("discover-deny-server", Some("discover"), "decide", Some("id")) },
    RoomAction { fixed: &[("kind", "bot"), ("decision", "Approve")], form: &["reason"], ..act("discover-approve-bot", Some("discover"), "decide", Some("id")) },
    RoomAction { fixed: &[("kind", "bot"), ("decision", "Deny")], form: &["reason"], need: &["reason"], ..act("discover-deny-bot", Some("discover"), "decide", Some("id")) },
    RoomAction { form: &["kind", "note"], ..act("discover-approve-waiting", Some("discover"), "approve_waiting", None) },
    // the review queues, and the other review decisions
    act("queue-verifications", Some("queue"), "verifications", None),
    act("queue-designs", Some("queue"), "designs", None),
    act("queue-discover", Some("queue"), "discover", None),
    act("queue-plugins", Some("queue"), "plugins", None),
    RoomAction { form: &["query"], ..act("queue-creators", Some("queue"), "creators", None) },
    RoomAction { form: &["action", "reason", "verify_publisher", "acknowledge_high_risk"], ..act("plugin-review", Some("plugin"), "review", Some("id")) },
    RoomAction { form: &["action", "reason"], ..act("creator-change", Some("creator"), "change", Some("user")) },
    RoomAction { form: &["action", "reason"], ..act("official-propose", Some("official"), "propose", Some("user")) },
    RoomAction { form: &["action", "reason"], ..act("official-direct", Some("official"), "direct", Some("user")) },
    act("official-confirm", Some("official"), "confirm", Some("request")),
    RoomAction { form: &["reason"], ..act("official-refuse", Some("official"), "refuse", Some("request")) },
    // support tickets
    act("ticket-view", Some("ticket"), "view", Some("ticket")),
    RoomAction { form: &["status"], ..act("ticket-list", Some("ticket"), "list", None) },
    RoomAction { fixed: &[("close", "false")], form: &["text"], need: &["text"], ..act("ticket-reply", Some("ticket"), "reply", Some("ticket")) },
    RoomAction { fixed: &[("close", "true")], form: &["text"], need: &["text"], ..act("ticket-reply-close", Some("ticket"), "reply", Some("ticket")) },
    RoomAction { form: &["text"], need: &["text"], ..act("ticket-note", Some("ticket"), "note", Some("ticket")) },
    RoomAction { form: &["user"], ..act("ticket-assign", Some("ticket"), "assign", Some("ticket")) },
    act("ticket-close", Some("ticket"), "close", Some("ticket")),
    act("ticket-reopen", Some("ticket"), "reopen", Some("ticket")),
    // notices: written once, shown as written in every language
    RoomAction { form: &["tone", "link", "days"], same: NOTICE, need: &["title", "text"], ..act("notice-send", Some("notice"), "send", Some("user")) },
    RoomAction { form: &["tone", "link", "days"], same: NOTICE, need: &["title", "text"], ..act("notice-everyone", Some("notice"), "everyone", None) },
    RoomAction { form: &["notice", "reason"], ..act("notice-withdraw", Some("notice"), "withdraw", None) },
    act("notices-list", Some("notices"), "list", Some("user")),
    // profile changes and account recovery, asked of the person
    RoomAction { form: &["reason", "display_name", "pronouns", "status_text", "bio"], ..act("change-request", Some("change-request"), "create", Some("user")) },
    RoomAction { form: &["reason", "clear"], need: &["clear"], ..act("change-request-clear", Some("change-request"), "create", Some("user")) },
    RoomAction { form: &["request"], ..act("change-request-cancel", Some("change-request"), "cancel", None) },
    RoomAction { form: &["kind", "reason", "new_email"], ..act("security-request", None, "security-request", Some("user")) },
    // reports
    act("case-view", Some("case"), "view", Some("case")),
    RoomAction { form: &["status"], ..act("case-list", Some("case"), "list", None) },
    RoomAction { fixed: &[("status", "UnderReview")], ..act("case-review", Some("case"), "status", Some("case")) },
    RoomAction { fixed: &[("status", "Escalated")], form: &["note"], ..act("case-escalate", Some("case"), "status", Some("case")) },
    RoomAction { fixed: &[("status", "NoViolation")], form: &["public_note", "note"], ..act("case-dismiss", Some("case"), "status", Some("case")) },
    RoomAction { form: &["kind", "reason", "days", "note"], ..act("case-act", Some("case"), "action", Some("case")) },
    RoomAction { form: &["text"], ..act("case-note", Some("case"), "note", Some("case")) },
    RoomAction { form: &["user"], ..act("case-assign", Some("case"), "assign", Some("case")) },
    RoomAction { form: &["priority"], ..act("case-priority", Some("case"), "priority", Some("case")) },
    RoomAction { fixed: &[("on", "true")], ..act("case-hold", Some("case"), "hold", Some("case")) },
    RoomAction { fixed: &[("on", "false")], ..act("case-unhold", Some("case"), "hold", Some("case")) },
    RoomAction { form: &["action", "reason"], ..act("action-revoke", Some("action"), "revoke", None) },
    // appeals
    RoomAction { form: &["status"], ..act("appeal-list", Some("appeal"), "list", None) },
    RoomAction { fixed: &[("decision", "overturn")], form: &["note"], ..act("appeal-overturn", Some("appeal"), "decide", Some("appeal")) },
    RoomAction { fixed: &[("decision", "uphold")], form: &["note"], ..act("appeal-uphold", Some("appeal"), "decide", Some("appeal")) },
    // the site's blocked words
    act("words-list", Some("words"), "list", None),
    RoomAction { form: &["pattern", "category", "reason", "allow", "note"], ..act("words-add", Some("words"), "add", None) },
    RoomAction { form: &["word", "reason"], ..act("words-remove", Some("words"), "remove", None) },
    RoomAction { form: &["text"], ..act("words-check", Some("words"), "check", None) },
    // bugs and feedback
    RoomAction { form: &["security"], ..act("bug-list", Some("bug"), "list", None) },
    act("bug-view", Some("bug"), "view", Some("bug")),
    RoomAction { fixed: &[("action", "confirm")], form: &["note", "severity"], ..act("bug-confirm", Some("bug"), "review", Some("bug")) },
    RoomAction { fixed: &[("action", "need_info")], form: &["note"], need: &["note"], ..act("bug-need-info", Some("bug"), "review", Some("bug")) },
    RoomAction { fixed: &[("action", "fix")], form: &["note"], ..act("bug-fixed", Some("bug"), "review", Some("bug")) },
    RoomAction { fixed: &[("action", "not_a_bug")], form: &["note"], ..act("bug-not", Some("bug"), "review", Some("bug")) },
    RoomAction { fixed: &[("action", "duplicate")], form: &["duplicate_of", "note"], need: &["duplicate_of"], ..act("bug-duplicate", Some("bug"), "review", Some("bug")) },
    RoomAction { fixed: &[("action", "reopen")], form: &["note"], ..act("bug-reopen", Some("bug"), "review", Some("bug")) },
    // people
    RoomAction { form: &["query"], need: &["query"], ..act("user-find", Some("user"), "find", None) },
    act("user-view", Some("user"), "view", Some("user")),
    act("user-badges", Some("user"), "badges", Some("user")),
    act("user-history", Some("user"), "history", Some("user")),
    act("user-owned", Some("user"), "owned", Some("user")),
    RoomAction { form: &["badge"], need: &["badge"], ..act("badge-holders", Some("badge"), "holders", None) },
    RoomAction { form: &["username", "discriminator", "display_name", "reason"], need: &["reason"], ..act("user-rename", Some("user"), "rename", Some("user")) },
    RoomAction { form: &["category", "reason", "note"], ..act("user-warn", Some("user"), "warn", Some("user")) },
    RoomAction { form: &["category", "days", "reason", "note"], ..act("user-suspend", Some("user"), "suspend", Some("user")) },
    RoomAction { form: &["category", "reason", "note"], ..act("user-ban", Some("user"), "ban", Some("user")) },
    RoomAction { form: &["other", "note"], need: &["other"], ..act("user-link", Some("user"), "link", Some("user")) },
    RoomAction { form: &["reason"], ..act("user-unban", Some("user"), "unban", Some("user")) },
    RoomAction { form: &["reason"], ..act("user-unsuspend", Some("user"), "unsuspend", Some("user")) },
    RoomAction { form: &["reason"], ..act("user-sessions", Some("user"), "sessions-end", Some("user")) },
    RoomAction { form: &["badge", "reason", "days"], ..act("badge-give", Some("badge"), "give", Some("user")) },
    RoomAction { form: &["badge", "reason"], ..act("badge-remove", Some("badge"), "remove", Some("user")) },
    // the owners' own grant of a program badge: one proposes, the other confirms
    RoomAction { form: &["badge", "reason", "days"], ..act("badge-propose-grant", Some("badge"), "propose_grant", Some("user")) },
    // the leadership gives one at once
    RoomAction { form: &["badge", "reason", "days"], ..act("badge-give-direct", Some("badge"), "give_direct", Some("user")) },
    act("badge-confirm-grant", Some("badge"), "confirm_grant", Some("request")),
    RoomAction { form: &["reason"], ..act("badge-refuse-grant", Some("badge"), "refuse_grant", Some("request")) },
    act("badge-grants-pending", Some("badge"), "grants_pending", None),
    RoomAction { form: &["confirm_name", "reason"], ..act("user-delete-owned", Some("user"), "delete-owned", Some("user")) },
    RoomAction { form: &["confirm_name", "category", "reason"], ..act("user-delete-request", Some("user"), "delete-request", Some("user")) },
    RoomAction { form: &["reason"], ..act("user-delete-cancel", Some("user"), "delete-cancel", Some("user")) },
    act("deletion-list", Some("deletion"), "list", None),
    // servers
    RoomAction { form: &["query"], need: &["query"], ..act("server-find", Some("server"), "find", None) },
    act("server-view", Some("server"), "view", Some("server")),
    act("server-automod", Some("server"), "automod", Some("server")),
    RoomAction { form: &["action", "reason"], ..act("server-mark", Some("server"), "mark", Some("server")) },
    RoomAction { form: &["user", "reason"], ..act("server-transfer", Some("server"), "transfer", Some("server")) },
    RoomAction { form: &["confirm_name", "reason"], ..act("server-delete", Some("server"), "delete", Some("server")) },
    // bots
    RoomAction { form: &["query"], need: &["query"], ..act("bot-find", Some("bot"), "find", None) },
    act("bot-view", Some("bot"), "view", Some("bot")),
    RoomAction { form: &["category", "reason", "note"], ..act("bot-disable", Some("bot"), "disable", Some("bot")) },
    RoomAction { form: &["confirm_name", "reason"], ..act("bot-delete", Some("bot"), "delete", Some("bot")) },
    // billing
    act("billing-summary", Some("billing"), "summary", None),
    RoomAction { form: &["order", "amount", "revoke", "reason"], ..act("billing-refund", Some("billing"), "refund", None) },
    RoomAction { form: &["order"], ..act("billing-deliver", Some("billing"), "deliver", None) },
    act("billing-reconcile", Some("billing"), "reconcile", None),
    RoomAction { form: &["days", "reason"], ..act("billing-grant", Some("billing"), "grant", Some("user")) },
    RoomAction { form: &["event"], ..act("webhook-retry", Some("webhook"), "retry", None) },
    // the site's settings
    RoomAction { form: &["feature", "state"], ..act("beta-feature", Some("beta"), "feature", None) },
    RoomAction { form: &["action", "features", "note"], ..act("beta-member", Some("beta"), "member", Some("user")) },
    RoomAction { form: &["message_en", "message_ar", "message_de", "url", "days"], ..act("policy-publish", Some("policy"), "publish", None) },
    RoomAction { form: &["policy", "reason"], ..act("policy-withdraw", Some("policy"), "withdraw", None) },
    // the staff and the volunteers
    act("staff-list", Some("staff"), "list", None),
    RoomAction { form: &["roles", "reason"], ..act("staff-roles", Some("staff"), "roles", Some("user")) },
    RoomAction { form: &["reason"], ..act("staff-disable", Some("staff"), "disable", Some("user")) },
    RoomAction { form: &["reason"], ..act("staff-sessions", Some("staff"), "sessions-end", Some("user")) },
    RoomAction { form: &["reason"], ..act("security-lock", Some("security"), "lock", Some("user")) },
    RoomAction { form: &["role", "status"], ..act("team-list", Some("team"), "list", None) },
    act("team-view", Some("team"), "view", Some("member")),
    act("team-identity", Some("team"), "identity", Some("member")),
    act("team-confirm", Some("team"), "confirm", Some("member")),
    RoomAction { form: &["on"], ..act("team-counting", Some("team"), "counting", Some("member")) },
    RoomAction { form: &["days"], ..act("team-away", Some("team"), "away", Some("member")) },
    RoomAction { form: &["text"], ..act("team-note", Some("team"), "note", Some("member")) },
    RoomAction { form: &["reason"], ..act("team-remove", Some("team"), "remove", Some("member")) },
    // the audit log and the system
    RoomAction { form: &["actor", "target"], ..act("audit-search", Some("audit"), "search", None) },
    act("audit-verify", Some("audit"), "verify", None),
    act("security-summary", Some("security"), "summary", None),
    act("system-health", Some("system"), "health", None),
    act("system-metrics", Some("system"), "metrics", None),
    // the platform
    act("stats", None, "stats", None),
];

/// The form field that gives the id of an action for one thing, when the
/// button doesn't (`zd:act:<action>:-`)
pub const TARGET_FIELD: &str = "target";

/// A plain id: letters and digits only
fn plain_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.chars().all(|c| c.is_ascii_alphanumeric())
}

/// One value as the command's option takes it, or `None` when it doesn't fit
fn value_for(entry: &DeskCommand, name: &str, given: &str) -> Option<InteractionDataOption> {
    let option = entry.options.iter().find(|o| o.name == name)?;
    if !option.choices.is_empty() && !option.choices.iter().any(|c| c.value == given) {
        return None;
    }
    if option.max_length.is_some_and(|max| given.chars().count() > max as usize) {
        return None;
    }
    let value = match option.kind {
        // people are found by id or name#tag later, as with a typed command
        CommandOptionType::String | CommandOptionType::User => InteractionOptionValue::String(given.to_string()),
        CommandOptionType::Integer => {
            let n: i64 = given.parse().ok()?;
            if option.min_value.is_some_and(|min| (n as f64) < min)
                || option.max_value.is_some_and(|max| (n as f64) > max)
            {
                return None;
            }
            InteractionOptionValue::Integer(n)
        }
        CommandOptionType::Boolean => InteractionOptionValue::Boolean(match given {
            "true" => true,
            "false" => false,
            _ => return None,
        }),
        _ => return None,
    };
    // a person stays a `String` here: `resolve_people` finds them and
    // makes the option a `User`, as for a typed command
    let kind = match &option.kind {
        CommandOptionType::User => CommandOptionType::String,
        other => other.clone(),
    };
    Some(InteractionDataOption {
        name: name.to_string(),
        kind,
        value: Some(value),
        options: None,
    })
}

/// The desk command a press stands for, without reading anything else
pub fn room_entry(custom_id: &str) -> Option<&'static DeskCommand> {
    let rest = custom_id.strip_prefix(super::run::ACT_PREFIX)?;
    let (name, _) = rest.split_once(':')?;
    ROOM_ACTIONS.iter().find(|a| a.action == name)?.entry()
}

/// What a press stands for: the desk command and its options. `form`
/// gives a field of the form (empty when absent).
pub fn room_command(
    custom_id: &str,
    form: &dyn Fn(&str) -> String,
) -> Option<(&'static DeskCommand, Vec<InteractionDataOption>)> {
    let rest = custom_id.strip_prefix(super::run::ACT_PREFIX)?;
    let (name, id) = rest.split_once(':')?;
    let action = ROOM_ACTIONS.iter().find(|a| a.action == name)?;
    let entry = action.entry()?;
    let mut options = Vec::new();
    match action.id {
        Some(option) => {
            // `-` on an action for one thing: its id is typed in the same
            // form (field `target`), so one form asks for everything
            let typed = form(TARGET_FIELD);
            let id = if id == "-" { typed.trim() } else { id };
            if !plain_id(id) {
                return None;
            }
            options.push(value_for(entry, option, id)?);
        }
        None if id == "-" => {}
        None => return None,
    }
    for (option, value) in action.fixed {
        options.push(value_for(entry, option, value)?);
    }
    for field in action.form {
        let value = form(field);
        let value = value.trim();
        if value.is_empty() {
            if action.need.contains(field) {
                return None;
            }
            continue;
        }
        options.push(value_for(entry, field, value)?);
    }
    // one value for several options: each checked as its own
    for (field, targets) in action.same {
        let value = form(field);
        let value = value.trim();
        if value.is_empty() {
            if action.need.contains(field) {
                return None;
            }
            continue;
        }
        for option in *targets {
            options.push(value_for(entry, option, value)?);
        }
    }
    // every option the command needs is there
    for option in entry.options.iter().filter(|o| o.required) {
        if !options.iter().any(|o| o.name == option.name) {
            return None;
        }
    }
    Some((entry, options))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn none(_: &str) -> String {
        String::new()
    }

    fn text(options: &[InteractionDataOption], name: &str) -> Option<String> {
        options.iter().find(|o| o.name == name).and_then(|o| match &o.value {
            Some(InteractionOptionValue::String(v)) => Some(v.clone()),
            _ => None,
        })
    }

    #[test]
    fn every_action_stands_for_a_real_desk_command_with_real_options() {
        for action in ROOM_ACTIONS {
            let entry = action
                .entry()
                .unwrap_or_else(|| panic!("{} has no desk command", action.action));
            let named = |name: &str| entry.options.iter().any(|o| o.name == name);
            if let Some(id) = action.id {
                assert!(named(id), "{}: no option {id}", action.action);
            }
            for (option, value) in action.fixed {
                let o = entry.options.iter().find(|o| o.name == *option).unwrap_or_else(|| panic!("{}: no option {option}", action.action));
                if !o.choices.is_empty() {
                    assert!(o.choices.iter().any(|c| c.value == *value), "{}: {option}={value}", action.action);
                }
            }
            let same: Vec<&str> = action.same.iter().map(|(field, _)| *field).collect();
            for field in action.form.iter().chain(action.need) {
                assert!(named(field) || same.contains(field), "{}: no option {field}", action.action);
            }
            for (_, targets) in action.same {
                for option in *targets {
                    assert!(named(option), "{}: no option {option}", action.action);
                }
            }
            // one form holds them all
            assert!(action.form.len() + action.same.len() <= FORM_FIELDS, "{}: too many fields", action.action);
            // and every option the command needs can be given
            for option in entry.options.iter().filter(|o| o.required) {
                let given = action.id == Some(option.name)
                    || action.fixed.iter().any(|(o, _)| *o == option.name)
                    || action.form.contains(&option.name)
                    || action.same.iter().any(|(_, t)| t.contains(&option.name));
                assert!(given, "{}: the form can't give {}", action.action, option.name);
            }
        }
        let mut names: Vec<_> = ROOM_ACTIONS.iter().map(|a| a.action).collect();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), ROOM_ACTIONS.len(), "an action is listed twice");
    }

    #[test]
    fn an_id_typed_in_the_form_when_the_button_has_none() {
        let form = |n: &str| match n {
            "target" => " 01M7ZF9EZ5BP41T4KY6EJR8D06 ".to_string(),
            "badge" => "content_creator".to_string(),
            "reason" => "Known creator".to_string(),
            "code" => "123456".to_string(),
            _ => String::new(),
        };
        let (entry, options) = room_command("zd:act:badge-give-direct:-", &form).unwrap();
        assert_eq!(entry.key(), "badge.give_direct");
        assert_eq!(text(&options, "user").as_deref(), Some("01M7ZF9EZ5BP41T4KY6EJR8D06"));
        assert_eq!(text(&options, "badge").as_deref(), Some("content_creator"));
        // the code is never an option of the command
        assert!(options.iter().all(|o| o.name != "code"));
        // the button's own id wins over a typed one
        let (_, options) = room_command("zd:act:badge-give-direct:01ABCDEF", &form).unwrap();
        assert_eq!(text(&options, "user").as_deref(), Some("01ABCDEF"));
        // no id anywhere, or not a plain one: refused
        assert!(room_command("zd:act:badge-give-direct:-", &none).is_none());
        let odd = |n: &str| if n == "target" { "01AB/../x".to_string() } else { form(n) };
        assert!(room_command("zd:act:badge-give-direct:-", &odd).is_none());
    }

    #[test]
    fn a_press_takes_its_id_from_the_button_and_the_rest_from_the_form() {
        let (entry, options) = room_command("zd:act:verify-approve:01ABCDEF", &none).unwrap();
        assert_eq!(entry.key(), registry::find("desk-review", Some("verification"), "decide").unwrap().key());
        assert_eq!(text(&options, "request").as_deref(), Some("01ABCDEF"));
        assert_eq!(text(&options, "decision").as_deref(), Some("approve"));

        let form = |name: &str| match name {
            "category" => "Spam".to_string(),
            "reason" => "Sending the same link everywhere".to_string(),
            "decision" => "approve".to_string(),
            _ => String::new(),
        };
        let (_, options) = room_command("zd:act:user-ban:01ABCDEF", &form).unwrap();
        assert_eq!(text(&options, "user").as_deref(), Some("01ABCDEF"));
        assert_eq!(text(&options, "category").as_deref(), Some("Spam"));
        // a field the action doesn't list is never read
        assert!(options.iter().all(|o| o.name != "decision"));

        let (_, options) = room_command("zd:act:ticket-reply-close:01ABCDEF", &|n: &str| if n == "text" { "Fixed".into() } else { String::new() }).unwrap();
        assert!(options.iter().any(|o| o.name == "close" && matches!(o.value, Some(InteractionOptionValue::Boolean(true)))));

        let (_, options) = room_command("zd:act:user-find:-", &|n: &str| if n == "query" { "sami".into() } else { String::new() }).unwrap();
        assert_eq!(text(&options, "query").as_deref(), Some("sami"));
    }

    #[test]
    fn a_notice_is_written_once_and_shown_as_written_in_every_language() {
        let form = |name: &str| match name {
            "title" => "About your account".to_string(),
            "text" => "Please read the rules.".to_string(),
            "tone" => "info".to_string(),
            _ => String::new(),
        };
        let (entry, options) = room_command("zd:act:notice-send:01ABCDEF", &form).unwrap();
        assert_eq!(entry.key(), "notice.send");
        for title in TITLES {
            assert_eq!(text(&options, title).as_deref(), Some("About your account"));
        }
        for body in TEXTS {
            assert_eq!(text(&options, body).as_deref(), Some("Please read the rules."));
        }
        // without the text there is no notice
        let no_text = |name: &str| if name == "text" { String::new() } else { form(name) };
        assert!(room_command("zd:act:notice-send:01ABCDEF", &no_text).is_none());
        // too long for one language is too long for all
        let long = |name: &str| if name == "title" { "x".repeat(101) } else { form(name) };
        assert!(room_command("zd:act:notice-send:01ABCDEF", &long).is_none());
    }

    #[test]
    fn a_list_opens_from_a_button_and_a_hold_is_fixed_by_the_button() {
        let (entry, options) = room_command("zd:act:case-list:-", &|n: &str| if n == "status" { "Escalated".into() } else { String::new() }).unwrap();
        assert_eq!(entry.key(), "case.list");
        assert_eq!(text(&options, "status").as_deref(), Some("Escalated"));
        assert!(room_command("zd:act:case-list:-", &none).is_some(), "the status is optional");
        let (_, options) = room_command("zd:act:case-unhold:01ABCDEF", &none).unwrap();
        assert!(options.iter().any(|o| o.name == "on" && matches!(o.value, Some(InteractionOptionValue::Boolean(false)))));
        assert!(room_command("zd:act:billing-reconcile:-", &none).is_some());
        assert!(room_command("zd:act:billing-reconcile:01ABCDEF", &none).is_none(), "no id where none is taken");
    }

    #[test]
    fn what_someone_owns_badge_holders_automod_approving_and_renaming_open_from_a_room() {
        let (entry, options) = room_command("zd:act:user-owned:01ABCDEF", &none).unwrap();
        assert_eq!(entry.key(), "user.owned");
        assert!(!entry.changes);
        assert_eq!(text(&options, "user").as_deref(), Some("01ABCDEF"));
        let (entry, options) = room_command("zd:act:server-automod:01ABCDEF", &none).unwrap();
        assert_eq!(entry.key(), "server.automod");
        assert!(!entry.changes);
        assert_eq!(text(&options, "server").as_deref(), Some("01ABCDEF"));

        // the badge comes from the form; the id is `-`
        assert!(room_command("zd:act:badge-holders:-", &none).is_none());
        let badge = |n: &str| if n == "badge" { "community_helper".to_string() } else { String::new() };
        let (entry, options) = room_command("zd:act:badge-holders:-", &badge).unwrap();
        assert_eq!(entry.key(), "badge.holders");
        assert!(!entry.changes);
        assert_eq!(text(&options, "badge").as_deref(), Some("community_helper"));
        assert!(room_command("zd:act:badge-holders:01ABCDEF", &badge).is_none());

        // every waiting request: a change, its kind and note optional
        let (entry, options) = room_command("zd:act:discover-approve-waiting:-", &none).unwrap();
        assert_eq!(entry.key(), "discover.approve_waiting");
        assert!(entry.changes);
        assert!(options.is_empty());
        let both = |n: &str| if n == "kind" { "both".to_string() } else { String::new() };
        let (_, options) = room_command("zd:act:discover-approve-waiting:-", &both).unwrap();
        assert_eq!(text(&options, "kind").as_deref(), Some("both"));
        let wrong = |n: &str| if n == "kind" { "users".to_string() } else { String::new() };
        assert!(room_command("zd:act:discover-approve-waiting:-", &wrong).is_none());
        assert!(room_command("zd:act:discover-approve-waiting:01ABCDEF", &none).is_none());

        // a rename needs its reason; a tag longer than four is refused
        let rename = |n: &str| match n {
            "username" => "layla".to_string(),
            "reason" => "Asked in a support ticket".to_string(),
            _ => String::new(),
        };
        let (entry, options) = room_command("zd:act:user-rename:01ABCDEF", &rename).unwrap();
        assert_eq!(entry.key(), "user.rename");
        assert!(entry.changes && entry.irreversible);
        assert_eq!(text(&options, "user").as_deref(), Some("01ABCDEF"));
        assert_eq!(text(&options, "username").as_deref(), Some("layla"));
        assert!(options.iter().all(|o| o.name != "display_name"));
        let no_reason = |n: &str| if n == "reason" { String::new() } else { rename(n) };
        assert!(room_command("zd:act:user-rename:01ABCDEF", &no_reason).is_none());
        let long_tag = |n: &str| if n == "discriminator" { "12345".to_string() } else { rename(n) };
        assert!(room_command("zd:act:user-rename:01ABCDEF", &long_tag).is_none());
    }

    #[test]
    fn an_owner_grant_is_proposed_confirmed_and_refused_from_a_room() {
        let form = |name: &str| match name {
            "badge" => "content_creator".to_string(),
            "reason" => "Known creator, approved by the owners".to_string(),
            "days" => "30".to_string(),
            "user" => "01OTHERPERSON".to_string(),
            _ => String::new(),
        };
        let (entry, options) = room_command("zd:act:badge-propose-grant:01ABCDEF", &form).unwrap();
        assert_eq!(entry.key(), "badge.propose_grant");
        assert!(entry.changes && entry.irreversible);
        // the person comes from the button, never from the form
        assert_eq!(text(&options, "user").as_deref(), Some("01ABCDEF"));
        assert_eq!(text(&options, "badge").as_deref(), Some("content_creator"));
        assert!(options.iter().any(|o| o.name == "days" && matches!(o.value, Some(InteractionOptionValue::Integer(30)))));
        // the reason is needed; days are optional and bounded
        let no_reason = |n: &str| if n == "reason" { String::new() } else { form(n) };
        assert!(room_command("zd:act:badge-propose-grant:01ABCDEF", &no_reason).is_none());
        let no_days = |n: &str| if n == "days" { String::new() } else { form(n) };
        assert!(room_command("zd:act:badge-propose-grant:01ABCDEF", &no_days).is_some());
        let long = |n: &str| if n == "days" { "3651".to_string() } else { form(n) };
        assert!(room_command("zd:act:badge-propose-grant:01ABCDEF", &long).is_none());

        let (entry, options) = room_command("zd:act:badge-confirm-grant:01REQUEST", &none).unwrap();
        assert_eq!(entry.key(), "badge.confirm_grant");
        assert!(entry.changes && entry.irreversible);
        assert_eq!(text(&options, "request").as_deref(), Some("01REQUEST"));
        assert!(room_command("zd:act:badge-confirm-grant:-", &none).is_none());

        let refuse = |n: &str| if n == "reason" { "Not this way".to_string() } else { String::new() };
        let (entry, options) = room_command("zd:act:badge-refuse-grant:01REQUEST", &refuse).unwrap();
        assert_eq!(entry.key(), "badge.refuse_grant");
        assert!(entry.changes && entry.irreversible);
        assert_eq!(text(&options, "request").as_deref(), Some("01REQUEST"));
        assert_eq!(text(&options, "reason").as_deref(), Some("Not this way"));
        assert!(room_command("zd:act:badge-refuse-grant:01REQUEST", &none).is_none(), "a refusal needs its reason");

        let (entry, options) = room_command("zd:act:badge-grants-pending:-", &none).unwrap();
        assert_eq!(entry.key(), "badge.grants_pending");
        assert!(!entry.changes);
        assert!(options.is_empty());
        assert!(room_command("zd:act:badge-grants-pending:01REQUEST", &none).is_none());

        // every form fits the platform's modal
        for name in ["badge-propose-grant", "badge-confirm-grant", "badge-refuse-grant", "badge-grants-pending"] {
            let action = ROOM_ACTIONS.iter().find(|a| a.action == name).unwrap();
            assert!(action.form.len() + action.same.len() <= FORM_FIELDS, "{name}");
        }
    }

    #[test]
    fn anything_else_is_refused() {
        // unknown actions, ids that aren't plain, a missing id
        assert!(room_command("zd:act:delete-everything:01ABCDEF", &none).is_none());
        assert!(room_command("zd:act:verify-approve:../x", &none).is_none());
        assert!(room_command("zd:act:verify-approve:", &none).is_none());
        assert!(room_command("zd:act:user-find:01ABCDEF", &none).is_none());
        assert!(room_command("zd:confirm:01ABCDEF", &none).is_none());
        // what the form must give, and the command's own required options
        assert!(room_command("zd:act:verify-deny:01ABCDEF", &none).is_none());
        assert!(room_command("zd:act:user-ban:01ABCDEF", &none).is_none());
        // a value outside the option's choices
        let bad = |name: &str| match name {
            "category" => "NotACategory".to_string(),
            "reason" => "x".to_string(),
            _ => String::new(),
        };
        assert!(room_command("zd:act:user-ban:01ABCDEF", &bad).is_none());
        // a number outside its bounds
        let days = |name: &str| match name {
            "badge" => "partner".to_string(),
            "reason" => "Our partner".to_string(),
            "days" => "999999".to_string(),
            _ => String::new(),
        };
        assert!(room_command("zd:act:badge-give:01ABCDEF", &days).is_none());
    }
}
