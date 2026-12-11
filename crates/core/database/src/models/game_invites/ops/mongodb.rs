use revolt_result::Result;

use crate::{GameInvite, MongoDb};

use super::AbstractGameInvites;

static COL: &str = "game_invites";

#[async_trait]
impl AbstractGameInvites for MongoDb {
    /// Uses the `expires_at` index for the clean-up
    async fn insert_game_invite(&self, invite: &GameInvite, now_ms: i64) -> Result<()> {
        // what expired is deleted here, so a join secret outlives its
        // invite by at most the time until the next invite or request
        let _ = self
            .col::<GameInvite>(COL)
            .delete_many(doc! { "expires_at": { "$lte": now_ms } })
            .await;
        query!(self, insert_one, COL, &invite).map(|_| ())
    }

    async fn fetch_game_invite(&self, id: &str, now_ms: i64) -> Result<GameInvite> {
        self.col::<GameInvite>(COL)
            .find_one(doc! { "_id": id, "expires_at": { "$gt": now_ms } })
            .await
            .map_err(|_| create_database_error!("find_one", COL))?
            .ok_or_else(|| create_error!(NotFound))
    }

    /// Uses the `requester` index
    async fn fetch_join_requests_by(
        &self,
        requester: &str,
        now_ms: i64,
    ) -> Result<Vec<GameInvite>> {
        self.find(
            COL,
            doc! {
                "kind": "Request",
                "requester": requester,
                "expires_at": { "$gt": now_ms },
            },
        )
        .await
        .map_err(|_| create_database_error!("find", COL))
    }

    async fn delete_game_invite(&self, id: &str) -> Result<()> {
        query!(self, delete_one_by_id, COL, id).map(|_| ())
    }
}
