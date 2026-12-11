use futures::StreamExt;
use revolt_result::Result;

use crate::{MediaBlock, MediaBlockHit, MongoDb};

use super::AbstractMediaBlocks;

static COL: &str = "media_blocks";
static HITS: &str = "media_block_hits";
static FINGERPRINTS: &str = "file_fingerprints";

impl MongoDb {
    async fn find_media_blocks(&self, filter: mongodb::bson::Document) -> Result<Vec<MediaBlock>> {
        let mut cursor = self
            .col::<MediaBlock>(COL)
            .find(filter)
            .await
            .map_err(|_| create_database_error!("find", COL))?;
        let mut blocks = vec![];
        while let Some(block) = cursor.next().await {
            blocks.push(block.map_err(|_| create_database_error!("find", COL))?);
        }
        Ok(blocks)
    }
}

#[async_trait]
impl AbstractMediaBlocks for MongoDb {
    async fn insert_media_block(&self, block: &MediaBlock) -> Result<()> {
        query!(self, insert_one, COL, &block).map(|_| ())
    }

    async fn fetch_media_block_by_sha256(&self, sha256: &str) -> Result<Option<MediaBlock>> {
        self.col::<MediaBlock>(COL)
            .find_one(doc! { "sha256": sha256 })
            .await
            .map_err(|_| create_database_error!("find_one", COL))
    }

    async fn fetch_media_block_fingerprints(&self) -> Result<Vec<(String, String)>> {
        let mut cursor = self
            .col::<mongodb::bson::Document>(COL)
            .find(doc! { "perceptual": { "$exists": true } })
            .projection(doc! { "_id": 1_i32, "perceptual": 1_i32 })
            .await
            .map_err(|_| create_database_error!("find", COL))?;
        let mut out = vec![];
        while let Some(row) = cursor.next().await {
            let row = row.map_err(|_| create_database_error!("find", COL))?;
            if let (Ok(id), Ok(perceptual)) = (row.get_str("_id"), row.get_str("perceptual")) {
                out.push((id.to_string(), perceptual.to_string()));
            }
        }
        Ok(out)
    }

    async fn fetch_media_blocks_of_case(&self, case_id: &str) -> Result<Vec<MediaBlock>> {
        self.find_media_blocks(doc! { "case_id": case_id }).await
    }

    async fn delete_media_block(&self, id: &str) -> Result<()> {
        self.col::<MediaBlock>(COL)
            .delete_one(doc! { "_id": id })
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("delete_one", COL))
    }

    async fn record_media_block_hit(&self, hit: &MediaBlockHit) -> Result<()> {
        self.col::<MediaBlock>(COL)
            .update_one(
                doc! { "_id": &hit.block_id },
                doc! { "$inc": { "hits": 1_i32 }, "$set": { "last_hit_at": hit.at } },
            )
            .await
            .map_err(|_| create_database_error!("update_one", COL))?;
        query!(self, insert_one, HITS, &hit).map(|_| ())
    }

    async fn fetch_media_block_hits_of_user(&self, user_id: &str, limit: i64) -> Result<Vec<MediaBlockHit>> {
        let mut cursor = self
            .col::<MediaBlockHit>(HITS)
            .find(doc! { "uploader_id": user_id })
            .sort(doc! { "at": -1_i32 })
            .limit(limit)
            .await
            .map_err(|_| create_database_error!("find", HITS))?;
        let mut hits = vec![];
        while let Some(hit) = cursor.next().await {
            hits.push(hit.map_err(|_| create_database_error!("find", HITS))?);
        }
        Ok(hits)
    }

    async fn set_file_fingerprint(&self, sha256: &str, perceptual: &str) -> Result<()> {
        self.col::<mongodb::bson::Document>(FINGERPRINTS)
            .update_one(
                doc! { "_id": sha256 },
                doc! { "$set": { "perceptual": perceptual } },
            )
            .upsert(true)
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("update_one", FINGERPRINTS))
    }

    async fn fetch_file_fingerprint(&self, sha256: &str) -> Result<Option<String>> {
        Ok(self
            .col::<mongodb::bson::Document>(FINGERPRINTS)
            .find_one(doc! { "_id": sha256 })
            .await
            .map_err(|_| create_database_error!("find_one", FINGERPRINTS))?
            .and_then(|row| row.get_str("perceptual").ok().map(str::to_string)))
    }

    async fn delete_file_fingerprint(&self, sha256: &str) -> Result<()> {
        self.col::<mongodb::bson::Document>(FINGERPRINTS)
            .delete_one(doc! { "_id": sha256 })
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("delete_one", FINGERPRINTS))
    }
}
