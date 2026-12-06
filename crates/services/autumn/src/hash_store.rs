//! Storing the bytes of a file hash, and reusing them.
//!
//! A file hash is stored once: one object in S3 under the original SHA-256 of
//! the upload, and one record that holds the nonce the object was encrypted
//! with. Two writes that must agree (the object and the nonce), made by
//! uploads that may overlap. Nothing here lets two uploads of the same bytes
//! write them at the same time, and nothing hands out bytes that were kept as
//! evidence of a report.
use std::{
    collections::HashMap,
    future::Future,
    sync::{Arc, LazyLock, Mutex, Weak},
    time::Duration,
};

use revolt_database::{Database, FileHash};
use revolt_result::{create_error, Result};
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard};

/// How long an upload waits for one that another autumn has not finished
/// before it stores the bytes itself (the other may have stopped half way)
pub const IN_FLIGHT_WAIT: Duration = Duration::from_secs(15);
/// How often a waiting upload looks again
const IN_FLIGHT_POLL: Duration = Duration::from_millis(250);

static LOCKS: LazyLock<Mutex<HashMap<String, Weak<AsyncMutex<()>>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Take the turn to store this hash. Uploads of the same bytes in this process
/// go one after the other; a lock nobody holds or waits for is forgotten.
pub async fn hash_turn(id: &str) -> OwnedMutexGuard<()> {
    let lock = {
        let mut locks = LOCKS.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        locks.retain(|_, lock| lock.strong_count() > 0);
        match locks.get(id).and_then(Weak::upgrade) {
            Some(lock) => lock,
            None => {
                let lock = Arc::new(AsyncMutex::new(()));
                locks.insert(id.to_owned(), Arc::downgrade(&lock));
                lock
            }
        }
    };
    lock.lock_owned().await
}

/// Make a new file record of the stored hash for an upload of the same bytes.
/// `false` when the bytes are not stored (yet) and must be uploaded.
pub async fn reuse(
    db: &Database,
    original_hash: &str,
    id: &str,
    tag: &str,
    filename: &str,
    uploader: &str,
) -> Result<bool> {
    reuse_with(db, original_hash, id, tag, filename, uploader, async {}).await
}

/// [`reuse`], with something that runs between the lookup of the hash and the
/// new record (tests put a deletion there)
pub async fn reuse_with<P: Future<Output = ()>>(
    db: &Database,
    original_hash: &str,
    id: &str,
    tag: &str,
    filename: &str,
    uploader: &str,
    between: P,
) -> Result<bool> {
    let Ok(stored) = db.fetch_attachment_hash(original_hash).await else {
        return Ok(false);
    };
    // bytes kept as evidence of a report are never handed out again
    if db.is_file_hash_reported(&stored.id).await? {
        return Err(create_error!(FileTypeNotAllowed));
    }
    if stored.iv.is_empty() {
        return Ok(false);
    }
    between.await;
    db.insert_attachment(&stored.clone().into_file(
        id.to_owned(),
        tag.to_owned(),
        filename.to_owned(),
        uploader.to_owned(),
    ))
    .await?;
    // the hash may have been cleaned up (its last file was deleted) just
    // before the record was made: then the record would point at nothing, so
    // it goes again and the bytes are stored anew
    if db.fetch_attachment_hash(&stored.id).await.is_err() {
        let _ = db.delete_attachment(id).await;
        return Ok(false);
    }
    Ok(true)
}

/// Make the bytes of `file_hash` stored, once, whoever else uploads them at
/// the same time. `put` writes the object and gives back the nonce it was
/// encrypted with; the nonce is saved right after, while this upload still has
/// the turn, so the record always describes the object that is there.
///
/// Returns the hash as stored: another upload's, if it was there first.
pub async fn store_once<P, F>(
    db: &Database,
    file_hash: FileHash,
    in_flight_wait: Duration,
    put: P,
) -> Result<FileHash>
where
    P: FnOnce(String, String) -> F,
    F: Future<Output = Result<String>>,
{
    let _turn = hash_turn(&file_hash.id).await;

    let mut waited = Duration::ZERO;
    let mut attempts = 0;
    let (bucket, path) = loop {
        attempts += 1;
        match db.fetch_attachment_hash(&file_hash.id).await {
            Ok(stored) if stored.id == file_hash.id => {
                if db.is_file_hash_reported(&stored.id).await? {
                    return Err(create_error!(FileTypeNotAllowed));
                }
                if !stored.iv.is_empty() {
                    return Ok(stored);
                }
                // not uploaded yet: by another autumn, or never finished.
                // Give it time; then the bytes are stored here, into the
                // bucket and path the record names.
                if waited < in_flight_wait {
                    let step = IN_FLIGHT_POLL.min(in_flight_wait - waited);
                    tokio::time::sleep(step).await;
                    waited += step;
                    continue;
                }
                break (stored.bucket_id, stored.path);
            }
            _ => {
                if db.insert_attachment_hash(&file_hash).await.is_ok() {
                    break (file_hash.bucket_id.clone(), file_hash.path.clone());
                }
                // somebody else saved it between the lookup and the insert:
                // look again (a few times, a broken database is not waited for)
                if attempts >= 5 {
                    return Err(create_error!(InternalError));
                }
            }
        }
    };

    let nonce = put(bucket, path).await?;
    db.set_attachment_hash_nonce(&file_hash.id, &nonce).await?;
    Ok(FileHash {
        iv: nonce,
        ..file_hash
    })
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use revolt_database::iso8601_timestamp::Timestamp;
    use revolt_database::{DatabaseInfo, File, Metadata};
    use revolt_result::ErrorType;

    use super::*;

    fn hash(id: &str) -> FileHash {
        FileHash {
            id: id.to_owned(),
            processed_hash: format!("{id}-processed"),
            created_at: Timestamp::now_utc(),
            bucket_id: "bucket".to_owned(),
            path: id.to_owned(),
            iv: String::new(),
            metadata: Metadata::File,
            content_type: "application/octet-stream".to_owned(),
            size: 10,
        }
    }

    /// The object store, in memory: a path holds the nonce the bytes were
    /// encrypted with, which is all a later read needs to match
    #[derive(Default)]
    struct Objects {
        stored: Mutex<HashMap<String, String>>,
        nonces: AtomicUsize,
    }

    impl Objects {
        fn nonce(&self) -> String {
            format!("nonce-{}", self.nonces.fetch_add(1, Ordering::SeqCst))
        }
        fn put(&self, path: &str, nonce: &str) {
            self.stored.lock().unwrap().insert(path.to_owned(), nonce.to_owned());
        }
        fn read(&self, path: &str) -> Option<String> {
            self.stored.lock().unwrap().get(path).cloned()
        }
    }

    /// What `store_upload` did before: the record is inserted if it is not
    /// there, and the object and the nonce are written whatever the record
    /// says, as two separate writes
    async fn old_way(db: &Database, objects: &Objects, file_hash: FileHash, gap: Duration) {
        let exists = db.fetch_attachment_hash(&file_hash.id).await.is_ok();
        if !exists {
            db.insert_attachment_hash(&file_hash).await.unwrap();
        }
        let nonce = objects.nonce();
        tokio::time::sleep(Duration::from_millis(10)).await;
        objects.put(&file_hash.path, &nonce);
        tokio::time::sleep(gap).await;
        db.set_attachment_hash_nonce(&file_hash.id, &nonce).await.unwrap();
    }

    /// The old way, two uploads of the same bytes one after the other with a
    /// gap between the object and the nonce: the record holds a nonce the
    /// object was not encrypted with
    #[tokio::test]
    async fn old_way_leaves_the_nonce_out_of_step() {
        let db = DatabaseInfo::Reference.connect().await.unwrap();
        let objects = Objects::default();
        let (first, second) = tokio::join!(
            old_way(&db, &objects, hash("same"), Duration::from_millis(150)),
            async {
                tokio::time::sleep(Duration::from_millis(40)).await;
                old_way(&db, &objects, hash("same"), Duration::ZERO).await
            }
        );
        let _ = (first, second);
        let record = db.fetch_attachment_hash("same").await.unwrap();
        assert_ne!(Some(record.iv), objects.read("same"), "the race this module closes");
    }

    /// The same two uploads through `store_once`: the second finds the first
    /// stored, and the record describes the object
    #[tokio::test]
    async fn overlapping_uploads_leave_the_nonce_in_step() {
        let db = DatabaseInfo::Reference.connect().await.unwrap();
        let objects = Arc::new(Objects::default());
        let upload = |objects: Arc<Objects>, delay: u64| {
            let db = db.clone();
            async move {
                tokio::time::sleep(Duration::from_millis(delay)).await;
                store_once(&db, hash("same"), Duration::from_millis(50), |_bucket, path| async move {
                    let nonce = objects.nonce();
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    objects.put(&path, &nonce);
                    Ok(nonce)
                })
                .await
                .unwrap()
            }
        };
        let (a, b) = tokio::join!(upload(objects.clone(), 0), upload(objects.clone(), 40));
        let record = db.fetch_attachment_hash("same").await.unwrap();
        assert_eq!(Some(record.iv.clone()), objects.read("same"));
        // one object was written, and both uploads got the stored hash
        assert_eq!(objects.nonces.load(Ordering::SeqCst), 1);
        assert_eq!(a.iv, record.iv);
        assert_eq!(b.iv, record.iv);
    }

    /// An upload another autumn started and never finished is stored here
    /// after the wait, into the bucket and path of the record
    #[tokio::test]
    async fn an_abandoned_upload_is_taken_over() {
        let db = DatabaseInfo::Reference.connect().await.unwrap();
        let mut left = hash("abandoned");
        left.bucket_id = "other-bucket".to_owned();
        db.insert_attachment_hash(&left).await.unwrap();

        let stored = store_once(&db, hash("abandoned"), Duration::from_millis(300), |bucket, path| async move {
            assert_eq!((bucket.as_str(), path.as_str()), ("other-bucket", "abandoned"));
            Ok("taken-over".to_owned())
        })
        .await
        .unwrap();
        assert_eq!(stored.iv, "taken-over");
        assert_eq!(db.fetch_attachment_hash("abandoned").await.unwrap().iv, "taken-over");
    }

    /// An upload that another one finishes while this one waits uses it
    #[tokio::test]
    async fn a_finished_upload_is_used_after_the_wait() {
        let db = DatabaseInfo::Reference.connect().await.unwrap();
        db.insert_attachment_hash(&hash("slow")).await.unwrap();
        let finisher = {
            let db = db.clone();
            async move {
                tokio::time::sleep(Duration::from_millis(300)).await;
                db.set_attachment_hash_nonce("slow", "theirs").await.unwrap();
            }
        };
        let (stored, _) = tokio::join!(
            store_once(&db, hash("slow"), Duration::from_secs(10), |_, _| async {
                panic!("must not store over an upload that finished")
            }),
            finisher
        );
        assert_eq!(stored.unwrap().iv, "theirs");
    }

    /// Bytes kept as evidence of a report are not reused by a later upload
    #[tokio::test]
    async fn reported_bytes_are_not_reused() {
        let db = DatabaseInfo::Reference.connect().await.unwrap();
        let mut kept = hash("evidence");
        kept.iv = "iv".to_owned();
        db.insert_attachment_hash(&kept).await.unwrap();
        let file = kept.into_file("A".into(), "attachments".into(), "a.bin".into(), "u1".into());
        db.insert_attachment(&file).await.unwrap();
        File::mark_reported_with_copies(&db, "attachments", "A").await.unwrap();
        let removed = db.fetch_attachment("attachments", "A").await.unwrap();
        File::remove_with_copies(&db, &[removed]).await.unwrap();

        // an upload of the same bytes finds the hash, and is refused
        let refused = reuse(&db, "evidence", "B", "attachments", "b.bin", "u2").await.unwrap_err();
        assert!(matches!(refused.error_type, ErrorType::FileTypeNotAllowed));
        let refused = store_once(&db, hash("evidence"), Duration::ZERO, |_, _| async {
            panic!("must not overwrite the evidence")
        })
        .await
        .unwrap_err();
        assert!(matches!(refused.error_type, ErrorType::FileTypeNotAllowed));
        assert_eq!(db.count_file_hash_references("evidence").await.unwrap(), 1);

        // a hash nobody reported is reused as before
        let mut plain = hash("plain");
        plain.iv = "iv".to_owned();
        db.insert_attachment_hash(&plain).await.unwrap();
        assert!(reuse(&db, "plain", "C", "attachments", "c.bin", "u2").await.unwrap());
        assert!(db.fetch_attachment("attachments", "C").await.is_ok());
        assert!(!reuse(&db, "unknown", "D", "attachments", "d.bin", "u2").await.unwrap());
    }

    /// The upload path reuses a hash by its original hash, as store_upload
    /// does, and is refused for bytes kept as evidence
    #[tokio::test]
    async fn an_upload_is_refused_the_bytes_kept_as_evidence() {
        let db = DatabaseInfo::Reference.connect().await.unwrap();
        let mut kept = hash("evidence2");
        kept.iv = "iv".to_owned();
        db.insert_attachment_hash(&kept).await.unwrap();
        let file = kept.into_file("A".into(), "attachments".into(), "a.bin".into(), "u1".into());
        db.insert_attachment(&file).await.unwrap();
        File::mark_reported_with_copies(&db, "attachments", "A").await.unwrap();
        let removed = db.fetch_attachment("attachments", "A").await.unwrap();
        File::remove_with_copies(&db, &[removed]).await.unwrap();

        let refused = reuse(&db, "evidence2", "B", "attachments", "b.bin", "u2").await;
        assert!(
            matches!(refused, Err(ref e) if matches!(e.error_type, ErrorType::FileTypeNotAllowed)),
            "got {refused:?}"
        );
        assert!(db.fetch_attachment("attachments", "B").await.is_err());
    }

    /// The hash goes away (crond deleted the last file of it) between the
    /// lookup and the new record: no record is left pointing at nothing
    #[tokio::test]
    async fn a_hash_deleted_during_the_reuse_leaves_no_dangling_record() {
        let db = DatabaseInfo::Reference.connect().await.unwrap();
        let mut gone = hash("gone");
        gone.iv = "iv".to_owned();
        db.insert_attachment_hash(&gone).await.unwrap();
        let old = gone.into_file("A".into(), "attachments".into(), "a.bin".into(), "u1".into());
        db.insert_attachment(&old).await.unwrap();
        db.mark_attachment_as_deleted("A").await.unwrap();

        let reused = reuse_with(&db, "gone", "B", "attachments", "b.bin", "u2", async {
            // what crond does for a deleted file nothing else uses
            assert_eq!(db.count_file_hash_references("gone").await.unwrap(), 1);
            db.delete_attachment_hash("gone").await.unwrap();
            db.delete_attachment("A").await.unwrap();
        })
        .await
        .unwrap();

        assert!(!reused, "the bytes are gone: the upload must store them again");
        assert!(db.fetch_attachment("attachments", "B").await.is_err());
    }
}
