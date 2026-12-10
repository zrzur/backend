use revolt_result::Result;

use crate::{MediaBlock, MediaBlockHit, ReferenceDb};

use super::AbstractMediaBlocks;

#[async_trait]
impl AbstractMediaBlocks for ReferenceDb {
    async fn insert_media_block(&self, block: &MediaBlock) -> Result<()> {
        self.media_blocks.lock().await.insert(block.id.clone(), block.clone());
        Ok(())
    }

    async fn fetch_media_block_by_sha256(&self, sha256: &str) -> Result<Option<MediaBlock>> {
        Ok(self
            .media_blocks
            .lock()
            .await
            .values()
            .find(|block| block.sha256 == sha256)
            .cloned())
    }

    async fn fetch_media_block_fingerprints(&self) -> Result<Vec<(String, String)>> {
        Ok(self
            .media_blocks
            .lock()
            .await
            .values()
            .filter_map(|block| Some((block.id.clone(), block.perceptual.clone()?)))
            .collect())
    }

    async fn fetch_media_blocks_of_case(&self, case_id: &str) -> Result<Vec<MediaBlock>> {
        Ok(self
            .media_blocks
            .lock()
            .await
            .values()
            .filter(|block| block.case_id.as_deref() == Some(case_id))
            .cloned()
            .collect())
    }

    async fn delete_media_block(&self, id: &str) -> Result<()> {
        self.media_blocks.lock().await.remove(id);
        Ok(())
    }

    async fn record_media_block_hit(&self, hit: &MediaBlockHit) -> Result<()> {
        if let Some(block) = self.media_blocks.lock().await.get_mut(&hit.block_id) {
            block.hits += 1;
            block.last_hit_at = Some(hit.at);
        }
        self.media_block_hits.lock().await.insert(hit.id.clone(), hit.clone());
        Ok(())
    }

    async fn fetch_media_block_hits_of_user(&self, user_id: &str, limit: i64) -> Result<Vec<MediaBlockHit>> {
        let mut hits: Vec<MediaBlockHit> = self
            .media_block_hits
            .lock()
            .await
            .values()
            .filter(|hit| hit.uploader_id == user_id)
            .cloned()
            .collect();
        hits.sort_by(|a, b| b.at.cmp(&a.at));
        hits.truncate(limit.max(0) as usize);
        Ok(hits)
    }

    async fn set_file_fingerprint(&self, sha256: &str, perceptual: &str) -> Result<()> {
        self.file_fingerprints
            .lock()
            .await
            .insert(sha256.to_string(), perceptual.to_string());
        Ok(())
    }

    async fn fetch_file_fingerprint(&self, sha256: &str) -> Result<Option<String>> {
        Ok(self.file_fingerprints.lock().await.get(sha256).cloned())
    }

    async fn delete_file_fingerprint(&self, sha256: &str) -> Result<()> {
        self.file_fingerprints.lock().await.remove(sha256);
        Ok(())
    }
}
