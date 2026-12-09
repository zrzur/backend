use bson::Document;
use futures::StreamExt;
use mongodb::options::FindOptions;
use revolt_models::v0::{VoiceCapture, VoiceCaptureKind};
use revolt_result::Result;

use crate::MongoDb;

use super::AbstractVoiceCaptures;

static COL: &str = "voice_captures";

/// Most records the count of one month reads
const MOST_PER_MONTH: i64 = 2_000;

fn kind_name(kind: VoiceCaptureKind) -> &'static str {
    match kind {
        VoiceCaptureKind::Clip => "Clip",
        VoiceCaptureKind::Episode => "Episode",
    }
}

#[async_trait]
impl AbstractVoiceCaptures for MongoDb {
    async fn insert_voice_capture(&self, capture: &VoiceCapture) -> Result<()> {
        query!(self, insert_one, COL, &capture).map(|_| ())
    }

    async fn fetch_voice_capture(&self, id: &str) -> Result<VoiceCapture> {
        query!(self, find_one_by_id, COL, id)?.ok_or_else(|| create_error!(NotFound))
    }

    async fn fetch_voice_captures_in_channel(
        &self,
        channel_id: &str,
        limit: usize,
    ) -> Result<Vec<VoiceCapture>> {
        self.find_with_options(
            COL,
            doc! { "channel": channel_id, "removed": { "$ne": true } },
            FindOptions::builder()
                .sort(doc! { "_id": -1_i32 })
                .limit(limit as i64)
                .build(),
        )
        .await
        .map_err(|_| create_database_error!("find", COL))
    }

    async fn fetch_voice_captures_since(
        &self,
        kind: VoiceCaptureKind,
        author_id: Option<&str>,
        server_id: Option<&str>,
        since_id: &str,
    ) -> Result<Vec<VoiceCapture>> {
        let mut filter = doc! { "kind": kind_name(kind), "_id": { "$gte": since_id } };
        if let Some(author) = author_id {
            filter.insert("author", author);
        }
        if let Some(server) = server_id {
            filter.insert("server", server);
        }
        self.find_with_options(
            COL,
            filter,
            FindOptions::builder().limit(MOST_PER_MONTH).build(),
        )
        .await
        .map_err(|_| create_database_error!("find", COL))
    }

    async fn sum_voice_episode_seconds_since(
        &self,
        server_id: &str,
        since_id: &str,
    ) -> Result<u64> {
        // summed by the database: a month may hold more records than any
        // list we would want to read
        let mut cursor = self
            .col::<Document>(COL)
            .aggregate(vec![
                doc! { "$match": {
                    "kind": kind_name(VoiceCaptureKind::Episode),
                    "server": server_id,
                    "_id": { "$gte": since_id },
                } },
                doc! { "$group": { "_id": null, "seconds": { "$sum": { "$toLong": "$duration" } } } },
            ])
            .await
            .map_err(|_| create_database_error!("aggregate", COL))?;
        match cursor.next().await {
            Some(Ok(group)) => Ok(group
                .get_i64("seconds")
                .or_else(|_| group.get_i32("seconds").map(i64::from))
                .unwrap_or_default()
                .max(0) as u64),
            Some(Err(_)) => Err(create_database_error!("aggregate", COL)),
            None => Ok(0),
        }
    }

    async fn fetch_voice_episodes_before(
        &self,
        before_id: &str,
        limit: usize,
    ) -> Result<Vec<VoiceCapture>> {
        self.find_with_options(
            COL,
            doc! {
                "kind": "Episode",
                "removed": { "$ne": true },
                "_id": { "$lt": before_id }
            },
            FindOptions::builder()
                .sort(doc! { "_id": 1_i32 })
                .limit(limit as i64)
                .build(),
        )
        .await
        .map_err(|_| create_database_error!("find", COL))
    }

    async fn remove_voice_capture(&self, id: &str) -> Result<()> {
        self.col::<VoiceCapture>(COL)
            .update_one(
                doc! { "_id": id },
                doc! {
                    "$set": { "removed": true, "included": [], "file": "", "message": "" },
                    "$unset": { "title": 1_i32 }
                },
            )
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("update_one", COL))
    }

    async fn fetch_voice_captures_with_person(
        &self,
        user_id: &str,
        limit: usize,
    ) -> Result<Vec<VoiceCapture>> {
        self.find_with_options(
            COL,
            doc! {
                "removed": { "$ne": true },
                "$or": [ { "author": user_id }, { "included": user_id } ]
            },
            FindOptions::builder()
                .sort(doc! { "_id": 1_i32 })
                .limit(limit as i64)
                .build(),
        )
        .await
        .map_err(|_| create_database_error!("find", COL))
    }

    async fn forget_voice_capture_author(&self, user_id: &str) -> Result<()> {
        self.col::<VoiceCapture>(COL)
            .update_many(doc! { "author": user_id }, doc! { "$set": { "author": "" } })
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("update_many", COL))
    }
}
