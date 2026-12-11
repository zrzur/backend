//! The Owners' data browser: which collections it reads, which fields a
//! list may filter on (indexed ones only), and the path helpers both
//! database drivers use. Documents travel as JSON; the route removes
//! secrets before anything leaves the server.

use serde_json::{Map, Value};

/// One collection the data browser may open
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StaffDataCollection {
    /// The collection's name in the database
    pub name: &'static str,
    /// Dotted paths a list may filter on with an exact match: indexed
    /// fields only, so a filter never scans the collection
    pub filters: &'static [&'static str],
    /// Keys removed from every document of this collection, at any depth,
    /// on top of [`STAFF_DATA_REDACTED`]
    pub redacted: &'static [&'static str],
}

/// Keys removed from every document, at any depth. A key that starts with
/// `totp` or `recovery` is removed too ([`staff_data_key_redacted`]).
pub const STAFF_DATA_REDACTED: &[&str] = &[
    "password",
    "token",
    "token_hash",
    "secret",
    "mfa",
    "password_reset",
    "subscription",
    "auth",
    "p256dh",
];

/// The allow-list of the data browser, in the order the panel shows it
pub const STAFF_DATA_COLLECTIONS: &[StaffDataCollection] = &[
    StaffDataCollection {
        name: "users",
        filters: &["username"],
        redacted: &[],
    },
    StaffDataCollection {
        name: "accounts",
        filters: &["email_normalised"],
        // the e-mail address is personal data; the verification and
        // deletion links' tokens are secrets
        redacted: &["email", "email_normalised", "verification", "deletion", "lockout", "email_revert", "passkeys"],
    },
    StaffDataCollection {
        name: "sessions",
        filters: &["user_id"],
        redacted: &[],
    },
    StaffDataCollection {
        name: "servers",
        filters: &["owner"],
        redacted: &[],
    },
    StaffDataCollection {
        name: "channels",
        filters: &["server"],
        redacted: &[],
    },
    StaffDataCollection {
        name: "server_members",
        filters: &["_id.server", "_id.user"],
        redacted: &[],
    },
    StaffDataCollection {
        name: "messages",
        filters: &["channel", "author"],
        redacted: &[],
    },
    StaffDataCollection {
        name: "bots",
        filters: &["owner"],
        redacted: &[],
    },
    StaffDataCollection {
        name: "channel_invites",
        filters: &["server", "creator"],
        redacted: &[],
    },
    StaffDataCollection {
        name: "emojis",
        filters: &["parent.id"],
        redacted: &[],
    },
    StaffDataCollection {
        name: "channel_webhooks",
        filters: &["channel_id"],
        redacted: &[],
    },
    StaffDataCollection {
        name: "safety_reports",
        filters: &["author_id"],
        redacted: &[],
    },
    StaffDataCollection {
        name: "support_tickets",
        filters: &["user_id"],
        redacted: &[],
    },
    StaffDataCollection {
        name: "attachments",
        filters: &["uploader_id", "message_id"],
        redacted: &[],
    },
];

pub fn staff_data_collection(name: &str) -> Option<&'static StaffDataCollection> {
    STAFF_DATA_COLLECTIONS.iter().find(|c| c.name == name)
}

/// Whether `key` (one path segment) is removed from documents of
/// `collection`
pub fn staff_data_key_redacted(collection: &StaffDataCollection, key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    STAFF_DATA_REDACTED.contains(&lower.as_str())
        || collection.redacted.contains(&key)
        || lower.starts_with("totp")
        || lower.starts_with("recovery")
}

/// What a redacted value is replaced with
pub const STAFF_DATA_HIDDEN: &str = "•••";

/// Replace every redacted key's value, at any depth (in arrays too)
pub fn staff_data_redact(collection: &StaffDataCollection, value: &mut Value) {
    match value {
        Value::Object(map) => {
            for (key, inner) in map.iter_mut() {
                if staff_data_key_redacted(collection, key) {
                    *inner = Value::String(STAFF_DATA_HIDDEN.to_string());
                } else {
                    staff_data_redact(collection, inner);
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                staff_data_redact(collection, item);
            }
        }
        _ => {}
    }
}

/// The id of a document as the data browser writes it: the `_id` string,
/// or `<server>:<user>` for a member (`_id: { server, user }`)
pub fn staff_data_doc_id(doc: &Value) -> Option<String> {
    match doc.get("_id")? {
        Value::String(id) => Some(id.clone()),
        Value::Object(key) => Some(format!(
            "{}:{}",
            key.get("server")?.as_str()?,
            key.get("user")?.as_str()?
        )),
        _ => None,
    }
}

/// The value at a dotted path
pub fn staff_data_get_path<'a>(doc: &'a Value, path: &str) -> Option<&'a Value> {
    let mut current = doc;
    for segment in path.split('.') {
        current = current.as_object()?.get(segment)?;
    }
    Some(current)
}

/// Set the value at a dotted path, making objects on the way. Refused
/// (`false`) when a step on the way is a value that is no object.
pub fn staff_data_set_path(doc: &mut Value, path: &str, value: Value) -> bool {
    let segments: Vec<&str> = path.split('.').collect();
    let mut current = doc;
    for segment in &segments[..segments.len() - 1] {
        let Some(map) = current.as_object_mut() else {
            return false;
        };
        current = map
            .entry(segment.to_string())
            .or_insert_with(|| Value::Object(Map::new()));
    }
    match current.as_object_mut() {
        Some(map) => {
            map.insert(segments[segments.len() - 1].to_string(), value);
            true
        }
        None => false,
    }
}

/// Remove the value at a dotted path (nothing happens when it is missing)
pub fn staff_data_unset_path(doc: &mut Value, path: &str) {
    let segments: Vec<&str> = path.split('.').collect();
    let mut current = doc;
    for segment in &segments[..segments.len() - 1] {
        match current.as_object_mut().and_then(|m| m.get_mut(*segment)) {
            Some(next) => current = next,
            None => return,
        }
    }
    if let Some(map) = current.as_object_mut() {
        map.remove(segments[segments.len() - 1]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn secrets_are_removed_at_any_depth() {
        let accounts = staff_data_collection("accounts").unwrap();
        let mut doc = json!({
            "_id": "a",
            "password": "hash",
            "email": "someone@example.com",
            "mfa": { "totp_token": { "secret": "x" } },
            "list": [{ "token": "t", "keep": 1 }],
            "totpLater": 1,
            "recovery_codes": ["a"],
            "disabled": false
        });
        staff_data_redact(accounts, &mut doc);
        assert_eq!(doc["password"], STAFF_DATA_HIDDEN);
        assert_eq!(doc["email"], STAFF_DATA_HIDDEN);
        assert_eq!(doc["mfa"], STAFF_DATA_HIDDEN);
        assert_eq!(doc["list"][0]["token"], STAFF_DATA_HIDDEN);
        assert_eq!(doc["list"][0]["keep"], 1);
        assert_eq!(doc["totpLater"], STAFF_DATA_HIDDEN);
        assert_eq!(doc["recovery_codes"], STAFF_DATA_HIDDEN);
        assert_eq!(doc["disabled"], false);
    }

    #[test]
    fn paths() {
        let mut doc = json!({ "_id": { "server": "s", "user": "u" }, "a": { "b": 1 } });
        assert_eq!(staff_data_doc_id(&doc).as_deref(), Some("s:u"));
        assert_eq!(staff_data_get_path(&doc, "a.b"), Some(&json!(1)));
        assert!(staff_data_set_path(&mut doc, "a.c.d", json!("x")));
        assert_eq!(doc["a"]["c"]["d"], "x");
        assert!(!staff_data_set_path(&mut doc, "a.b.c", json!(2)));
        staff_data_unset_path(&mut doc, "a.b");
        assert!(doc["a"].get("b").is_none());
        staff_data_unset_path(&mut doc, "missing.path");
    }
}
