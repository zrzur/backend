//! Pages, ids and the reading gate of the admin panel's lists: every list
//! is a page on a unique key (`{ items, next }`, 50 by default, 100 at most),
//! every id in a path or cursor is a ULID checked before any query, and
//! reading what people wrote needs `platform.messages.read` (or the Owner
//! role), a reason, and leaves a record.

use revolt_database::{
    AuditOutcome, Database, StaffPermission, is_ulid, record_platform_audit, STAFF_PAGE_MAX,
};
use revolt_result::{Result, create_error};
use serde::Serialize;

use super::{StaffContext, reason};

/// One page of a list; `next` is the cursor of the following page (`None`
/// on the last one)
#[derive(Serialize)]
pub struct Page<T> {
    pub items: Vec<T>,
    pub next: Option<String>,
}

/// The page size asked for: 50 by default, 1 to 100
pub(crate) fn page_limit(limit: Option<usize>) -> usize {
    limit.unwrap_or(50).clamp(1, STAFF_PAGE_MAX)
}

/// A page from `limit + 1` rows read: the extra row only says there is more
pub(crate) fn page_of<T>(mut rows: Vec<T>, limit: usize, key: impl Fn(&T) -> String) -> (Vec<T>, Option<String>) {
    let more = rows.len() > limit;
    rows.truncate(limit);
    let next = if more { rows.last().map(key) } else { None };
    (rows, next)
}

fn not_an_id(field: &str) -> revolt_result::Error {
    create_error!(FailedValidation {
        error: format!("{field} is not an id")
    })
}

/// An id from the path: a 26-character ULID, refused before any query
pub(crate) fn valid_id<'a>(field: &str, id: &'a str) -> Result<&'a str> {
    if is_ulid(id) { Ok(id) } else { Err(not_an_id(field)) }
}

/// A cursor that is an id: absent, empty (no cursor) or a ULID
pub(crate) fn id_cursor<'a>(field: &str, cursor: Option<&'a str>) -> Result<Option<&'a str>> {
    match cursor.filter(|c| !c.is_empty()) {
        None => Ok(None),
        Some(id) if is_ulid(id) => Ok(Some(id)),
        Some(_) => Err(not_an_id(field)),
    }
}

/// Milliseconds since the epoch of a ULID
pub(crate) fn ulid_ms(id: &str) -> Option<i64> {
    ulid::Ulid::from_string(id).ok().map(|u| u.timestamp_ms() as i64)
}

/// Milliseconds since the epoch of a timestamp
pub(crate) fn ms(timestamp: revolt_database::iso8601_timestamp::Timestamp) -> i64 {
    timestamp
        .duration_since(revolt_database::iso8601_timestamp::Timestamp::UNIX_EPOCH)
        .whole_milliseconds() as i64
}

/// Shortest reason for reading what people wrote (the panel asks for 5 too)
pub(crate) const READING_REASON_MIN: usize = 5;

/// The reading gate: `platform.messages.read` or the Owner role, then a
/// reason (5 to 300 characters), then the record `staff.messages.read`
/// (Success, before anything is read: no record, no reading). Returns
/// whether the reader is an Owner, the only one who sees direct messages
/// and groups.
pub(crate) async fn open_reading(
    db: &Database,
    staff: &StaffContext,
    why: Option<&str>,
    target_kind: &str,
    target_id: &str,
    summary: String,
) -> Result<bool> {
    let owner = staff.is_owner().await;
    if !owner {
        // records the refusal
        staff.require(db, StaffPermission::MessagesRead).await?;
    }
    let why = reason(why.unwrap_or_default())?;
    if why.chars().count() < READING_REASON_MIN {
        return Err(revolt_result::failed_validation(vec![
            revolt_result::ValidationProblem::length("reason", READING_REASON_MIN, 300),
        ]));
    }
    let mut record = staff.record("staff.messages.read", Some(StaffPermission::MessagesRead));
    record.target_kind = Some(target_kind.to_string());
    record.target_id = Some(target_id.to_string());
    record.reason = Some(why);
    record.summary = Some(summary.chars().take(300).collect());
    record_platform_audit(db, record, AuditOutcome::Success).await?;
    Ok(owner)
}

/// The refusal (recorded) of a reading of direct messages or groups by
/// someone who is not an Owner
pub(crate) async fn refuse_private(db: &Database, staff: &StaffContext, target: &str) -> revolt_result::Error {
    let mut record = staff.record("staff.access.denied", Some(StaffPermission::MessagesRead));
    record.summary = Some(format!("{}: direct messages and groups are for owners only", staff.path));
    record.target_id = Some(target.to_string());
    if let Err(error) = record_platform_audit(db, record, AuditOutcome::Denied).await {
        return error;
    }
    create_error!(MissingPlatformPermission {
        permission: super::guard::OWNER_ONLY.to_string()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_say_when_there_is_more() {
        let (rows, next) = page_of(vec![1, 2, 3], 2, |n| n.to_string());
        assert_eq!(rows, vec![1, 2]);
        assert_eq!(next.as_deref(), Some("2"));
        let (rows, next) = page_of(vec![1, 2], 2, |n| n.to_string());
        assert_eq!(rows, vec![1, 2]);
        assert_eq!(next, None);
        assert_eq!(page_limit(None), 50);
        assert_eq!(page_limit(Some(0)), 1);
        assert_eq!(page_limit(Some(1000)), 100);
    }

    #[test]
    fn ids_are_checked() {
        assert!(valid_id("id", "01ARZ3NDEKTSV4RRFFQ69G5FAV").is_ok());
        assert!(valid_id("id", "nope").is_err());
        assert_eq!(id_cursor("after", Some("")).unwrap(), None);
        assert!(id_cursor("after", Some("x")).is_err());
    }
}
