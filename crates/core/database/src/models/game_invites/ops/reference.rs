use revolt_result::Result;

use crate::ReferenceDb;
use crate::{GameInvite, GameInviteKind};

use super::AbstractGameInvites;

#[async_trait]
impl AbstractGameInvites for ReferenceDb {
    async fn insert_game_invite(&self, invite: &GameInvite, now_ms: i64) -> Result<()> {
        let mut invites = self.game_invites.lock().await;
        invites.retain(|_, kept| kept.expires_at > now_ms);
        if invites.contains_key(&invite.id) {
            return Err(create_database_error!("insert", "game_invites"));
        }
        invites.insert(invite.id.clone(), invite.clone());
        Ok(())
    }

    async fn fetch_game_invite(&self, id: &str, now_ms: i64) -> Result<GameInvite> {
        self.game_invites
            .lock()
            .await
            .get(id)
            .filter(|invite| invite.expires_at > now_ms)
            .cloned()
            .ok_or_else(|| create_error!(NotFound))
    }

    async fn fetch_join_requests_by(
        &self,
        requester: &str,
        now_ms: i64,
    ) -> Result<Vec<GameInvite>> {
        Ok(self
            .game_invites
            .lock()
            .await
            .values()
            .filter(|invite| {
                matches!(invite.kind, GameInviteKind::Request)
                    && invite.requester.as_deref() == Some(requester)
                    && invite.expires_at > now_ms
            })
            .cloned()
            .collect())
    }

    async fn delete_game_invite(&self, id: &str) -> Result<()> {
        self.game_invites.lock().await.remove(id);
        Ok(())
    }
}
