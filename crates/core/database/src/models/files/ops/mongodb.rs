use bson::to_bson;
use bson::to_document;
use bson::Document;
use revolt_config::report_internal_error;
use revolt_result::Result;

use crate::File;
use crate::FileUsedFor;
use crate::FileUsedForType;
use crate::MongoDb;

use super::AbstractAttachments;

static COL: &str = "attachments";

#[async_trait]
impl AbstractAttachments for MongoDb {
    /// Insert attachment into database.
    async fn insert_attachment(&self, attachment: &File) -> Result<()> {
        query!(self, insert_one, COL, &attachment).map(|_| ())
    }

    /// Fetch an attachment by its id.
    async fn fetch_attachment(&self, tag: &str, file_id: &str) -> Result<File> {
        query!(
            self,
            find_one,
            COL,
            doc! {
                "_id": file_id,
                "tag": tag
            }
        )?
        .ok_or_else(|| create_error!(NotFound))
    }

    /// Fetch all deleted attachments.
    async fn fetch_deleted_attachments(&self) -> Result<Vec<File>> {
        query!(
            self,
            find,
            COL,
            doc! {
                "deleted": true,
                "reported": {
                    "$ne": true
                }
            }
        )
    }

    /// Deleted files kept as evidence that may still be at the CDN.
    async fn fetch_reported_files_to_purge(&self) -> Result<Vec<File>> {
        query!(
            self,
            find,
            COL,
            doc! {
                "deleted": true,
                "reported": true,
                "purged": { "$ne": true }
            }
        )
    }

    /// Note that these files left the CDN.
    async fn mark_attachments_as_purged(&self, ids: &[String]) -> Result<()> {
        self.col::<Document>(COL)
            .update_many(
                doc! { "_id": { "$in": ids } },
                doc! { "$set": { "purged": true } },
            )
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("update_many", COL))
    }

    /// Fetch all dangling attachments.
    async fn fetch_dangling_files(&self) -> Result<Vec<File>> {
        query!(
            self,
            find,
            COL,
            doc! {
                "used_for.type": {
                    "$exists": 0
                },
                "deleted": {
                    "$ne": true
                }
            }
        )
    }

    /// Every file claimed by a community item that is not deleted yet.
    async fn fetch_community_item_files(&self, item_id: &str) -> Result<Vec<File>> {
        query!(
            self,
            find,
            COL,
            doc! {
                "used_for.type": "CommunityItem",
                "used_for.id": item_id,
                "deleted": {
                    "$ne": true
                }
            }
        )
    }

    /// Every record of a forwarded file (served by the `hash` index)
    async fn fetch_file_family(&self, hash: &str, root: &str) -> Result<Vec<File>> {
        query!(
            self,
            find,
            COL,
            doc! {
                "hash": hash,
                "$or": [ { "_id": root }, { "forwarded_from": root } ]
            }
        )
    }

    /// Whether any record of this hash was reported
    async fn is_file_hash_reported(&self, hash: &str) -> Result<bool> {
        self.col::<Document>(COL)
            .find_one(doc! {
                "hash": hash,
                "reported": true
            })
            .await
            .map(|found| found.is_some())
            .map_err(|_| create_database_error!("find_one", COL))
    }

    /// Count references to a given hash.
    async fn count_file_hash_references(&self, hash: &str) -> Result<usize> {
        query!(
            self,
            count_documents,
            COL,
            doc! {
                "hash": hash
            }
        )
        .map(|count| count as usize)
    }

    /// Find an attachment by its details and mark it as used by a given parent.
    async fn find_and_use_attachment(
        &self,
        id: &str,
        tag: &str,
        used_for: FileUsedFor,
        uploader_id: String,
    ) -> Result<File> {
        // one step: two messages sent at once can't both claim the file
        self.col::<File>(COL)
            .find_one_and_update(
                doc! {
                    "_id": id,
                    "tag": tag,
                    "used_for": {
                        "$exists": false
                    },
                    // only by who uploaded it (null: no uploader is stored)
                    "uploader_id": {
                        "$in": [&uploader_id, null]
                    }
                },
                doc! {
                    "$set": {
                        "used_for": report_internal_error!(to_document(&used_for))?,
                        "uploader_id": &uploader_id
                    }
                },
            )
            .await
            .map_err(|_| create_database_error!("find_one_and_update", COL))?
            .ok_or_else(|| create_error!(NotFound))
    }

    /// Mark an attachment as having been reported.
    async fn mark_attachment_as_reported(&self, id: &str) -> Result<()> {
        self.col::<Document>(COL)
            .update_one(
                doc! {
                    "_id": id
                },
                doc! {
                    "$set": {
                        "reported": true
                    }
                },
            )
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("update_one", COL))
    }

    /// Mark an attachment as having been deleted.
    async fn mark_attachment_as_deleted(&self, id: &str) -> Result<()> {
        self.col::<Document>(COL)
            .update_one(
                doc! {
                    "_id": id
                },
                doc! {
                    "$set": {
                        "deleted": true
                    }
                },
            )
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("update_one", COL))
    }

    /// Mark multiple attachments as having been deleted.
    async fn mark_attachments_as_deleted(&self, ids: &[String]) -> Result<()> {
        self.col::<Document>(COL)
            .update_many(
                doc! {
                    "_id": {
                        "$in": ids
                    }
                },
                doc! {
                    "$set": {
                        "deleted": true
                    }
                },
            )
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("update_many", COL))
    }

    async fn mark_files_used_by_as_deleted(
        &self,
        object_type: FileUsedForType,
        ids: &[String],
    ) -> Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        self.col::<Document>(COL)
            .update_many(
                doc! {
                    "used_for.type": report_internal_error!(to_bson(&object_type))?,
                    "used_for.id": { "$in": ids }
                },
                doc! { "$set": { "deleted": true } },
            )
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("update_many", COL))
    }

    async fn release_attachments(&self, ids: &[String], parent: &str) -> Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        // only files this parent took: another's claim is never undone
        self.col::<Document>(COL)
            .update_many(
                doc! {
                    "_id": { "$in": ids },
                    "used_for.id": parent
                },
                doc! { "$unset": { "used_for": 1_i32 } },
            )
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("update_many", COL))
    }

    /// Delete the attachment entry.
    async fn delete_attachment(&self, id: &str) -> Result<()> {
        query!(self, delete_one_by_id, COL, id).map(|_| ())
    }
}

impl MongoDb {
    pub async fn delete_many_attachments(&self, projection: Document) -> Result<()> {
        self.col::<Document>(COL)
            .update_many(
                projection,
                doc! {
                    "$set": {
                        "deleted": true
                    }
                },
            )
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("update_many", COL))
    }
}
