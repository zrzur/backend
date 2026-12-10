use revolt_result::Result;

use crate::ReferenceDb;
use crate::UserNote;

use super::AbstractUserNotes;

#[async_trait]
impl AbstractUserNotes for ReferenceDb {
    async fn set_user_note(&self, note: &UserNote) -> Result<()> {
        self.user_notes
            .lock()
            .await
            .insert(note.id.clone(), note.clone());
        Ok(())
    }

    async fn delete_user_note(&self, user_id: &str, target_id: &str) -> Result<bool> {
        Ok(self
            .user_notes
            .lock()
            .await
            .remove(&UserNote::key(user_id, target_id))
            .is_some())
    }

    async fn fetch_user_note(&self, user_id: &str, target_id: &str) -> Result<Option<UserNote>> {
        Ok(self
            .user_notes
            .lock()
            .await
            .get(&UserNote::key(user_id, target_id))
            .cloned())
    }

    async fn fetch_user_notes(&self, user_id: &str) -> Result<Vec<UserNote>> {
        let mut list: Vec<_> = self
            .user_notes
            .lock()
            .await
            .values()
            .filter(|note| note.user_id == user_id)
            .cloned()
            .collect();
        list.sort_by(|a, b| (b.updated_at, &b.id).cmp(&(a.updated_at, &a.id)));
        Ok(list)
    }

    async fn count_user_notes(&self, user_id: &str) -> Result<usize> {
        Ok(self
            .user_notes
            .lock()
            .await
            .values()
            .filter(|note| note.user_id == user_id)
            .count())
    }

    async fn delete_user_notes_of(&self, user_id: &str) -> Result<()> {
        self.user_notes
            .lock()
            .await
            .retain(|_, note| note.user_id != user_id && note.target_id != user_id);
        Ok(())
    }
}
