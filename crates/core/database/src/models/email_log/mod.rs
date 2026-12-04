//! A record of every e-mail the server sends (`email_log`), for the
//! owners' e-mail page in the admin console: which kind, to a masked
//! address, the subject, and whether the mail server took it. Never the
//! body or a link: those carry one-time tokens. Kept for 90 days.

mod ops;

pub use ops::*;

use revolt_result::Result;
use ulid::Ulid;

use crate::Database;

auto_derived!(
    /// One e-mail the server tried to send
    pub struct EmailLogEntry {
        #[serde(rename = "_id")]
        pub id: String,
        /// `verify`, `reset`, `reset_existing`, `deletion`, `suspension`,
        /// `account_change`, `notice` or `statement`, or the key of a newer
        /// email (`util::mail::log_kind`)
        pub kind: String,
        /// The account it was for, when there is one
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub user_id: Option<String>,
        /// The first two characters of the address, then `***@domain`
        pub address_masked: String,
        pub subject: String,
        /// The mail server took it
        pub ok: bool,
        /// The error type only, when it failed
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub error: Option<String>,
        /// Milliseconds since the epoch
        pub at: i64,
    }
);

/// Entries are deleted this long after they were written: 90 days
pub const EMAIL_LOG_KEEP_MS: i64 = 90 * 24 * 60 * 60 * 1000;

/// The e-mail kinds, as `EmailLogEntry::kind` names them
pub const EMAIL_KINDS: [&str; 8] = [
    "verify",
    "reset",
    "reset_existing",
    "deletion",
    "suspension",
    "account_change",
    "notice",
    "statement",
];

/// `ab***@example.com`: the first two characters of the local part, then
/// the domain. Something that is no address gives `***`.
pub fn mask_email(address: &str) -> String {
    match address.trim().rsplit_once('@') {
        Some((local, domain)) if !domain.is_empty() => {
            let start: String = local.chars().take(2).collect();
            format!("{start}***@{domain}")
        }
        _ => "***".to_string(),
    }
}

/// The error's type name alone (its payload may hold personal data)
fn error_type(error: &revolt_result::Error) -> String {
    format!("{:?}", error.error_type)
        .chars()
        .take_while(|c| c.is_alphanumeric() || *c == '_')
        .take(100)
        .collect()
}

/// Write down one e-mail the server tried to send. Best effort: a failed
/// write is logged and never stops the mail.
pub async fn record_email(
    db: &Database,
    kind: &str,
    user_id: Option<&str>,
    address: &str,
    subject: &str,
    result: &Result<()>,
) {
    let entry = EmailLogEntry {
        id: Ulid::new().to_string(),
        kind: kind.to_string(),
        user_id: user_id.map(str::to_string),
        address_masked: mask_email(address),
        subject: subject.chars().take(200).collect(),
        ok: result.is_ok(),
        error: result.as_ref().err().map(error_type),
        at: now_ms(),
    };
    if let Err(error) = db.insert_email_log(&entry).await {
        log::warn!("e-mail log not written: {error:?}");
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use lapin::{options::ExchangeDeclareOptions, types::FieldTable, ExchangeKind};

    use super::*;

    #[test]
    fn addresses_are_masked() {
        assert_eq!(mask_email("someone@example.com"), "so***@example.com");
        assert_eq!(mask_email("a@b.de"), "a***@b.de");
        assert_eq!(mask_email("not an address"), "***");
        assert_eq!(mask_email("x@"), "***");
    }

    /// Entries are listed newest first, by kind, and old ones go
    #[tokio::test]
    async fn the_log_lists_counts_and_forgets() {
        database_test!(|db| async move {
            let entry = |id: &str, kind: &str, ok: bool, at: i64| EmailLogEntry {
                id: id.to_string(),
                kind: kind.to_string(),
                user_id: None,
                address_masked: "so***@example.com".to_string(),
                subject: "s".to_string(),
                ok,
                error: (!ok).then(|| "EmailFailed".to_string()),
                at,
            };
            for e in [
                entry("A", "verify", true, 10),
                entry("B", "reset", false, 20),
                entry("C", "verify", true, 30),
            ] {
                db.insert_email_log(&e).await.unwrap();
            }
            let all = db.fetch_email_log(None, None, 10).await.unwrap();
            assert_eq!(all.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(), ["C", "B", "A"]);
            let verify = db.fetch_email_log(Some("verify"), Some(30), 10).await.unwrap();
            assert_eq!(verify.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(), ["A"]);
            assert_eq!(db.count_email_log(15, true).await.unwrap(), 1);
            assert_eq!(db.count_email_log(0, false).await.unwrap(), 1);
            assert_eq!(db.fetch_last_email_failure().await.unwrap().map(|e| e.id), Some("B".to_string()));
            assert_eq!(db.delete_email_log_before(25).await.unwrap(), 2);
            assert_eq!(db.fetch_email_log(None, None, 10).await.unwrap().len(), 1);
        });
    }
}
