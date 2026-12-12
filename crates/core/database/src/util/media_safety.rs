//! Media safety (proposal 0026): files Trust & Safety removed can't be
//! uploaded again.
//!
//! Off unless `[features.media_safety] enabled`. While on, autumn keeps a
//! perceptual fingerprint of every picture uploaded (by the SHA-256 of its
//! bytes), and when a message is removed on a case, its files are blocked by
//! SHA-256 and fingerprint. An upload of the same bytes, or of a picture
//! whose fingerprint is within `perceptual_max_distance` bits of a blocked
//! one, is refused with `MediaBlocked`; the refusal is recorded for Trust &
//! Safety. Reversing the action lifts the blocks of its case.
//!
//! Nothing here reads a file's bytes: autumn hands over the hashes it made.
use std::{
    sync::{LazyLock, RwLock},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use revolt_result::{create_error, Result};
use ulid::Ulid;

use crate::{
    perceptual_distance, perceptual_from_hex, perceptual_to_hex, Database, File, MediaBlock,
    MediaBlockHit, MediaBlockSource,
};

/// How long autumn keeps its copy of the blocked fingerprints before reading
/// them again (blocks taken by the API reach every autumn within this time)
const FINGERPRINTS_FRESH_FOR: Duration = Duration::from_secs(30);

struct Fingerprints {
    read_at: Option<Instant>,
    entries: Vec<(String, u64)>,
}

static FINGERPRINTS: LazyLock<RwLock<Fingerprints>> = LazyLock::new(|| {
    RwLock::new(Fingerprints {
        read_at: None,
        entries: vec![],
    })
});

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or_default()
}

/// Media safety is switched on
pub async fn enabled() -> bool {
    revolt_config::config().await.features.media_safety.enabled
}

/// Forget the copy of the fingerprints, so the next check reads them again
pub fn forget_fingerprints() {
    let mut cache = FINGERPRINTS.write().unwrap_or_else(|p| p.into_inner());
    cache.read_at = None;
}

async fn blocked_fingerprints(db: &Database) -> Result<Vec<(String, u64)>> {
    {
        let cache = FINGERPRINTS.read().unwrap_or_else(|p| p.into_inner());
        if cache
            .read_at
            .is_some_and(|at| at.elapsed() < FINGERPRINTS_FRESH_FOR)
        {
            return Ok(cache.entries.clone());
        }
    }
    let entries: Vec<(String, u64)> = db
        .fetch_media_block_fingerprints()
        .await?
        .into_iter()
        .filter_map(|(id, hex)| Some((id, perceptual_from_hex(&hex)?)))
        .collect();
    let mut cache = FINGERPRINTS.write().unwrap_or_else(|p| p.into_inner());
    cache.read_at = Some(Instant::now());
    cache.entries = entries.clone();
    Ok(entries)
}

/// The block closest to this fingerprint, within `max` bits
pub fn closest(entries: &[(String, u64)], fingerprint: u64, max: u32) -> Option<&str> {
    entries
        .iter()
        .map(|(id, other)| (id, perceptual_distance(*other, fingerprint)))
        .filter(|(_, distance)| *distance <= max)
        .min_by_key(|(_, distance)| *distance)
        .map(|(id, _)| id.as_str())
}

/// At upload: refuse a blocked file, and keep the fingerprint of a picture
/// for a block taken later. `sha256` is the hash of the bytes as uploaded
/// (the file hash id); `fingerprint` the picture's difference hash, if it is
/// one. Does nothing while media safety is off.
pub async fn check_upload(
    db: &Database,
    sha256: &str,
    fingerprint: Option<u64>,
    uploader_id: &str,
) -> Result<()> {
    let config = revolt_config::config().await.features.media_safety.clone();
    if !config.enabled {
        return Ok(());
    }

    let mut matched = db
        .fetch_media_block_by_sha256(sha256)
        .await?
        .map(|block| (block.id, "exact"));
    if matched.is_none() {
        if let Some(fingerprint) = fingerprint {
            let entries = blocked_fingerprints(db).await?;
            matched = closest(&entries, fingerprint, config.perceptual_max_distance.min(64))
                .map(|id| (id.to_string(), "similar"));
        }
    }

    if let Some((block_id, how)) = matched {
        tracing::warn!("upload by {uploader_id} refused: media block {block_id} ({how})");
        db.record_media_block_hit(&MediaBlockHit {
            id: Ulid::new().to_string(),
            block_id,
            uploader_id: uploader_id.to_string(),
            matched: how.to_string(),
            at: now_ms(),
        })
        .await?;
        return Err(create_error!(MediaBlocked));
    }

    if let Some(fingerprint) = fingerprint {
        db.set_file_fingerprint(sha256, &perceptual_to_hex(fingerprint))
            .await?;
    }
    Ok(())
}

/// Block the files of a message removed on a case. Files without a hash
/// (legacy uploads) can't be blocked. Does nothing while media safety is
/// off. Blocking the same bytes twice keeps the first block.
pub async fn block_removed_files(
    db: &Database,
    files: &[File],
    case_id: &str,
    category: &str,
    actor_id: &str,
) -> Result<usize> {
    if !enabled().await {
        return Ok(0);
    }
    let mut added = 0;
    for file in files {
        let Some(sha256) = file.hash.as_deref() else {
            continue;
        };
        if db.fetch_media_block_by_sha256(sha256).await?.is_some() {
            continue;
        }
        db.insert_media_block(&MediaBlock {
            id: Ulid::new().to_string(),
            sha256: sha256.to_string(),
            perceptual: db.fetch_file_fingerprint(sha256).await?,
            source: MediaBlockSource::Removed,
            category: category.to_string(),
            case_id: Some(case_id.to_string()),
            actor_id: actor_id.to_string(),
            created_at: now_ms(),
            hits: 0,
            last_hit_at: None,
        })
        .await?;
        added += 1;
    }
    if added > 0 {
        forget_fingerprints();
    }
    Ok(added)
}

/// Lift the blocks taken on one case (its action reversed)
pub async fn unblock_case(db: &Database, case_id: &str) -> Result<()> {
    for block in db.fetch_media_blocks_of_case(case_id).await? {
        db.delete_media_block(&block.id).await?;
    }
    forget_fingerprints();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::closest;

    #[test]
    fn the_nearest_block_within_the_distance_wins() {
        let entries = vec![("far".to_string(), 0u64), ("near".to_string(), 0b111)];
        assert_eq!(closest(&entries, 0b110, 2), Some("near"));
        assert_eq!(closest(&entries, u64::MAX, 6), None);
        assert_eq!(closest(&entries, 0, 0), Some("far"));
    }
}
