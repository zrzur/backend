//! Private notes a person keeps about other people.
//!
//! A note is seen only by the person who wrote it, never by the person it is
//! about, and it is the same on every device they sign in on. One note per
//! writer and person; an empty note is no note (it is removed).

use revolt_models::v0;

auto_derived!(
    /// A private note about someone (`user_notes`)
    pub struct UserNote {
        /// `{user_id}:{target_id}`: one note per writer and person
        #[serde(rename = "_id")]
        pub id: String,
        /// Who wrote it (and the only one who reads it)
        pub user_id: String,
        /// Whom it is about
        pub target_id: String,
        pub note: String,
        /// Milliseconds since the epoch
        pub updated_at: i64,
    }
);

/// Longest note, in characters (as on Discord)
pub const USER_NOTE_MAX_LENGTH: usize = 256;

/// Most notes one person may keep
pub const USER_NOTE_MAX_COUNT: usize = 5_000;

impl UserNote {
    pub fn key(user_id: &str, target_id: &str) -> String {
        format!("{user_id}:{target_id}")
    }

    pub fn new(user_id: &str, target_id: &str, note: String, now: i64) -> Self {
        Self {
            id: Self::key(user_id, target_id),
            user_id: user_id.to_string(),
            target_id: target_id.to_string(),
            note,
            updated_at: now,
        }
    }

    pub fn into_model(self) -> v0::UserNote {
        v0::UserNote {
            user: self.target_id,
            note: self.note,
            updated_at: self.updated_at,
        }
    }
}

/// A note as it is kept: line ends made plain and the ends trimmed. `None`
/// when it is too long.
pub fn clean_user_note(note: &str) -> Option<String> {
    let note = note.replace("\r\n", "\n").trim().to_string();
    (note.chars().count() <= USER_NOTE_MAX_LENGTH).then_some(note)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_trims_and_limits() {
        assert_eq!(clean_user_note("  hi \r\nthere  ").unwrap(), "hi \nthere");
        assert_eq!(clean_user_note("   ").unwrap(), "");
        let longest = "ب".repeat(USER_NOTE_MAX_LENGTH);
        assert_eq!(clean_user_note(&longest).unwrap(), longest);
        assert!(clean_user_note(&format!("{longest}x")).is_none());
    }

    #[test]
    fn key_is_writer_then_person() {
        let note = UserNote::new("A", "B", "n".into(), 5);
        assert_eq!(note.id, "A:B");
        let model = note.into_model();
        assert_eq!(model.user, "B");
        assert_eq!(model.updated_at, 5);
    }
}
