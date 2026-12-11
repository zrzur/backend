use revolt_result::Result;

use crate::UserNote;

#[cfg(feature = "mongodb")]
mod mongodb;
mod reference;

#[async_trait]
pub trait AbstractUserNotes: Sync + Send {
    /// Write a note, replacing the writer's earlier note about that person
    async fn set_user_note(&self, note: &UserNote) -> Result<()>;

    /// Returns whether there was a note to remove
    async fn delete_user_note(&self, user_id: &str, target_id: &str) -> Result<bool>;

    /// The writer's note about one person, if any
    async fn fetch_user_note(&self, user_id: &str, target_id: &str) -> Result<Option<UserNote>>;

    /// Every note of a writer, most recently changed first
    async fn fetch_user_notes(&self, user_id: &str) -> Result<Vec<UserNote>>;

    async fn count_user_notes(&self, user_id: &str) -> Result<usize>;

    /// Remove the notes a person wrote and the notes about them (account
    /// deletion)
    async fn delete_user_notes_of(&self, user_id: &str) -> Result<()>;
}
