//! The Owners' data browser: raw documents of an allow-list of collections
//! (`STAFF_DATA_COLLECTIONS`), read page by page along the id, with
//! secrets replaced by `•••` at any depth before anything leaves the
//! server. An Owner may change single paths of one document (a fresh
//! step-up, a reason, at most 20 paths, never `_id` or a secret); the
//! record keeps the paths' values before and after, and nothing is written
//! that the server could no longer read.
//!
//! A change here goes straight to the database: no event reaches clients
//! and caches keep the old value until they expire.

use revolt_database::{
    AuditOutcome, Database, STAFF_DATA_COLLECTIONS, StaffDataCollection, record_platform_audit,
    staff_data_collection, staff_data_doc_id, staff_data_get_path, staff_data_key_redacted,
    staff_data_redact, staff_data_set_path, staff_data_unset_path,
};
use revolt_result::{Result, create_error};
use rocket::{State, serde::json::Json};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::form::{may, Form};
use super::audited::audited;
use super::{StaffContext, reason};

/// Most paths one change may touch
pub const DATA_EDIT_PATHS_MAX: usize = 20;
/// Longest dotted path
const DATA_PATH_MAX: usize = 200;
/// Longest value text kept in the record, per value
const DATA_RECORD_VALUE_MAX: usize = 40;

fn invalid(error: impl Into<String>) -> revolt_result::Error {
    create_error!(FailedValidation {
        error: error.into()
    })
}

fn collection(name: &str) -> Result<&'static StaffDataCollection> {
    staff_data_collection(name).ok_or_else(|| create_error!(NotFound))
}

#[derive(Serialize)]
pub struct DataCollectionRow {
    pub name: &'static str,
    pub estimated_count: u64,
    /// Paths a list may filter on (`field`)
    pub filters: Vec<&'static str>,
}

/// # The collections the data browser opens (Owner only)
#[get("/data/collections")]
pub async fn collections(
    db: &State<Database>,
    staff: StaffContext,
) -> Result<Json<Vec<DataCollectionRow>>> {
    staff.require_owner(db).await?;
    let mut out = Vec::with_capacity(STAFF_DATA_COLLECTIONS.len());
    for c in STAFF_DATA_COLLECTIONS {
        out.push(DataCollectionRow {
            name: c.name,
            estimated_count: db.staff_data_count(c.name).await.unwrap_or(0),
            filters: c.filters.to_vec(),
        });
    }
    Ok(Json(out))
}

fn redacted(c: &StaffDataCollection, mut doc: Value) -> Value {
    staff_data_redact(c, &mut doc);
    doc
}

async fn record_read(db: &Database, staff: &StaffContext, c: &StaffDataCollection, id: Option<&str>) -> Result<()> {
    let mut record = staff.record("staff.data.read", None);
    record.target_kind = Some(c.name.to_string());
    record.target_id = id.map(str::to_string);
    record_platform_audit(db, record, AuditOutcome::Success).await?;
    Ok(())
}

/// # One page of a collection (Owner only)
///
/// Ordered by id; `after` is the last id seen (`<server>:<user>` for
/// members). `field` and `value` filter by an exact match on an indexed
/// field of the collection's list.
#[get("/data/<name>?<after>&<limit>&<field>&<value>")]
pub async fn list(
    db: &State<Database>,
    staff: StaffContext,
    name: &str,
    after: Option<&str>,
    limit: Option<usize>,
    field: Option<&str>,
    value: Option<&str>,
) -> Result<Json<Vec<Value>>> {
    staff.require_owner(db).await?;
    let c = collection(name)?;
    let filter = match (field.filter(|f| !f.is_empty()), value) {
        (None, _) => None,
        (Some(field), Some(value)) => {
            if !c.filters.contains(&field) {
                return Err(invalid(format!("{} can be filtered by {} only", c.name, c.filters.join(", "))));
            }
            if value.is_empty() || value.chars().count() > 128 {
                return Err(invalid("the value is 1 to 128 characters"));
            }
            Some((field, value))
        }
        (Some(_), None) => return Err(invalid("a filter needs a value")),
    };
    let after = after.filter(|a| !a.is_empty() && a.len() <= 128);
    let limit = limit.unwrap_or(50).clamp(1, 100);
    record_read(db, &staff, c, None).await?;
    let docs = db.staff_data_list(c.name, after, filter, limit).await?;
    Ok(Json(docs.into_iter().map(|d| redacted(c, d)).collect()))
}

/// # One document (Owner only)
#[get("/data/<name>/<id>")]
pub async fn document(
    db: &State<Database>,
    staff: StaffContext,
    name: &str,
    id: &str,
) -> Result<Json<Value>> {
    staff.require_owner(db).await?;
    let c = collection(name)?;
    let doc = db
        .staff_data_get(c.name, id)
        .await?
        .ok_or_else(|| create_error!(NotFound))?;
    record_read(db, &staff, c, Some(id)).await?;
    Ok(Json(redacted(c, doc)))
}

#[derive(Deserialize)]
pub struct DataEditDocument {
    pub reason: String,
    #[serde(default)]
    pub set: Map<String, Value>,
    #[serde(default)]
    pub unset: Vec<String>,
}

/// A path an Owner may change: dotted, not `_id`, no secret on the way,
/// no operator
fn check_path(c: &StaffDataCollection, path: &str) -> Result<()> {
    if path.is_empty() || path.len() > DATA_PATH_MAX {
        return Err(invalid("a path is 1 to 200 characters"));
    }
    for (i, segment) in path.split('.').enumerate() {
        if segment.is_empty() || segment.starts_with('$') || segment.contains('\0') {
            return Err(invalid(format!("{path} is no path")));
        }
        if i == 0 && segment == "_id" {
            return Err(invalid("the id can't be changed"));
        }
        if staff_data_key_redacted(c, segment) {
            return Err(invalid(format!("{path} is a secret and can't be changed here")));
        }
    }
    Ok(())
}

/// A new value must not carry a secret's key either
fn holds_secret(c: &StaffDataCollection, value: &Value) -> bool {
    match value {
        Value::Object(map) => map
            .iter()
            .any(|(k, v)| staff_data_key_redacted(c, k) || k.starts_with('$') || holds_secret(c, v)),
        Value::Array(items) => items.iter().any(|v| holds_secret(c, v)),
        _ => false,
    }
}

fn short(value: Option<&Value>) -> String {
    let text = match value {
        None => "-".to_string(),
        Some(v) => v.to_string(),
    };
    if text.chars().count() > DATA_RECORD_VALUE_MAX {
        format!("{}…", text.chars().take(DATA_RECORD_VALUE_MAX).collect::<String>())
    } else {
        text
    }
}

/// # Change paths of one document (Owner only)
///
/// `set` maps dotted paths to new values, `unset` removes paths. Returns
/// the new document.
#[post("/data/<name>/<id>/edit", data = "<data>")]
pub async fn edit(
    db: &State<Database>,
    staff: StaffContext,
    name: &str,
    id: &str,
    data: Form<DataEditDocument, may::Own>,
) -> Result<Json<Value>> {
    staff.require_owner_step_up(db).await?;
    let c = collection(name)?;
    let data = data.into_inner();
    let why = reason(&data.reason)?;
    let count = data.set.len() + data.unset.len();
    if count == 0 || count > DATA_EDIT_PATHS_MAX {
        return Err(invalid("change 1 to 20 paths"));
    }
    let mut paths: Vec<&str> = data.set.keys().map(String::as_str).collect();
    paths.extend(data.unset.iter().map(String::as_str));
    for path in &paths {
        check_path(c, path)?;
    }
    // one path once, and never a path inside another one of the change
    for (i, a) in paths.iter().enumerate() {
        for b in paths.iter().skip(i + 1) {
            if a == b || b.starts_with(&format!("{a}.")) || a.starts_with(&format!("{b}.")) {
                return Err(invalid(format!("{a} and {b} overlap")));
            }
        }
    }
    if data.set.values().any(|v| holds_secret(c, v)) {
        return Err(invalid("a new value can't hold a secret"));
    }

    let before = db
        .staff_data_get(c.name, id)
        .await?
        .ok_or_else(|| create_error!(NotFound))?;
    // the record: each path's value before and after, secrets never
    let mut after = before.clone();
    for (path, value) in &data.set {
        if !staff_data_set_path(&mut after, path, value.clone()) {
            return Err(invalid(format!("{path} is inside a value that is no object")));
        }
    }
    for path in &data.unset {
        staff_data_unset_path(&mut after, path);
    }
    let (before_shown, after_shown) = (redacted(c, before), redacted(c, after));
    let summary: Vec<String> = paths
        .iter()
        .map(|path| {
            format!(
                "{path}: {} -> {}",
                short(staff_data_get_path(&before_shown, path)),
                short(staff_data_get_path(&after_shown, path))
            )
        })
        .collect();
    let mut record = staff.record("staff.data.edit", None);
    record.target_kind = Some(c.name.to_string());
    record.target_id = staff_data_doc_id(&before_shown).or_else(|| Some(id.to_string()));
    record.reason = Some(why);
    record.summary = Some(summary.join("; "));
    let updated = audited(db, record, db.staff_data_update(c.name, id, data.set, data.unset)).await?;
    Ok(Json(redacted(c, updated)))
}
