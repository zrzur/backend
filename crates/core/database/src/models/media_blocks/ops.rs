use revolt_result::Result;

use crate::{MediaBlock, MediaBlockHit};

#[cfg(feature = "mongodb")]
mod mongodb;
mod reference;

#[async_trait]
pub trait AbstractMediaBlocks: Sync + Send {
    /// Add a block
    async fn insert_media_block(&self, block: &MediaBlock) -> Result<()>;

    /// The block on these exact bytes, if any (index `{sha256}`)
    async fn fetch_media_block_by_sha256(&self, sha256: &str) -> Result<Option<MediaBlock>>;

    /// Every block with a perceptual hash: `(id, perceptual)`, for the
    /// in-memory comparison in autumn
    async fn fetch_media_block_fingerprints(&self) -> Result<Vec<(String, String)>>;

    /// The blocks taken on one case (index `{case_id}`)
    async fn fetch_media_blocks_of_case(&self, case_id: &str) -> Result<Vec<MediaBlock>>;

    /// Remove a block (an action reversed)
    async fn delete_media_block(&self, id: &str) -> Result<()>;

    /// Count a refused upload on a block and keep who tried
    async fn record_media_block_hit(&self, hit: &MediaBlockHit) -> Result<()>;

    /// The refused uploads of one person, newest first
    async fn fetch_media_block_hits_of_user(&self, user_id: &str, limit: i64) -> Result<Vec<MediaBlockHit>>;

    /// Keep a picture's perceptual hash by the SHA-256 of its bytes (made
    /// at upload while media safety is on), for a block taken later
    async fn set_file_fingerprint(&self, sha256: &str, perceptual: &str) -> Result<()>;

    /// A picture's perceptual hash, if one was made at upload
    async fn fetch_file_fingerprint(&self, sha256: &str) -> Result<Option<String>>;

    /// Forget a fingerprint (its stored file is gone)
    async fn delete_file_fingerprint(&self, sha256: &str) -> Result<()>;
}
