use bson::Document;
use futures::StreamExt;
use mongodb::options::{FindOneOptions, FindOptions, UpdateOptions};
use revolt_result::Result;

use crate::MongoDb;
use crate::{E2eeArchiveEntry, E2eeBundle, E2eeCommit, E2eeDevice, E2eeGroup, E2eeKeyPackage, E2eeWelcome};

use super::AbstractE2ee;

static BUNDLES: &str = "e2ee_bundles";
static DEVICES: &str = "e2ee_devices";
static KEY_PACKAGES: &str = "e2ee_key_packages";
static GROUPS: &str = "e2ee_groups";
static COMMITS: &str = "e2ee_commits";
static WELCOMES: &str = "e2ee_welcomes";
static ARCHIVE: &str = "e2ee_archive";

fn duplicate(error: &mongodb::error::Error) -> bool {
    error.to_string().contains("E11000")
}

impl MongoDb {
    async fn e2ee_find<T>(&self, collection: &'static str, filter: Document, sort: Document, limit: Option<i64>) -> Result<Vec<T>>
    where
        T: serde::de::DeserializeOwned + Send + Sync + Unpin,
    {
        let mut cursor = self
            .col::<T>(collection)
            .find(filter)
            .with_options(FindOptions::builder().sort(sort).limit(limit).build())
            .await
            .map_err(|_| create_database_error!("find", collection))?;
        let mut found = vec![];
        while let Some(item) = cursor.next().await {
            found.push(item.map_err(|_| create_database_error!("find", collection))?);
        }
        Ok(found)
    }
}

#[async_trait]
impl AbstractE2ee for MongoDb {
    async fn fetch_e2ee_bundle(&self, user_id: &str) -> Result<Option<E2eeBundle>> {
        self.col::<E2eeBundle>(BUNDLES)
            .find_one(doc! { "_id": user_id })
            .await
            .map_err(|_| create_database_error!("find_one", BUNDLES))
    }

    async fn save_e2ee_bundle(&self, bundle: &E2eeBundle) -> Result<()> {
        self.col::<E2eeBundle>(BUNDLES)
            .replace_one(doc! { "_id": &bundle.id }, bundle)
            .upsert(true)
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("replace_one", BUNDLES))
    }

    async fn fetch_e2ee_device(&self, id: &str) -> Result<Option<E2eeDevice>> {
        self.col::<E2eeDevice>(DEVICES)
            .find_one(doc! { "_id": id })
            .await
            .map_err(|_| create_database_error!("find_one", DEVICES))
    }

    async fn fetch_e2ee_devices_of(&self, user_id: &str) -> Result<Vec<E2eeDevice>> {
        self.e2ee_find(DEVICES, doc! { "user": user_id }, doc! { "_id": 1_i32 }, None).await
    }

    async fn save_e2ee_device_state(
        &self,
        id: &str,
        session_id: &str,
        user_id: &str,
        state: &str,
        if_version: u64,
        now: i64,
    ) -> Result<Option<u64>> {
        if if_version == 0 {
            let device = E2eeDevice {
                id: id.to_string(),
                user: user_id.to_string(),
                session: (id != session_id).then(|| session_id.to_string()),
                state: Some(state.to_string()),
                version: 1,
                created_at: now,
            };
            return match self.col::<E2eeDevice>(DEVICES).insert_one(&device).await {
                Ok(_) => Ok(Some(1)),
                Err(error) if duplicate(&error) => Ok(None),
                Err(_) => Err(create_database_error!("insert_one", DEVICES)),
            };
        }
        let result = self
            .col::<E2eeDevice>(DEVICES)
            .update_one(
                doc! { "_id": id, "user": user_id, "version": if_version as i64 },
                doc! { "$set": { "state": state }, "$inc": { "version": 1_i64 } },
            )
            .await
            .map_err(|_| create_database_error!("update_one", DEVICES))?;
        Ok((result.matched_count == 1).then_some(if_version + 1))
    }

    async fn delete_e2ee_device(&self, id: &str) -> Result<()> {
        self.col::<E2eeDevice>(DEVICES)
            .delete_one(doc! { "_id": id })
            .await
            .map_err(|_| create_database_error!("delete_one", DEVICES))?;
        self.col::<E2eeKeyPackage>(KEY_PACKAGES)
            .delete_many(doc! { "device": id })
            .await
            .map_err(|_| create_database_error!("delete_many", KEY_PACKAGES))?;
        self.col::<E2eeWelcome>(WELCOMES)
            .delete_many(doc! { "device": id })
            .await
            .map_err(|_| create_database_error!("delete_many", WELCOMES))?;
        Ok(())
    }

    async fn delete_e2ee_bundle(&self, user_id: &str) -> Result<()> {
        self.col::<E2eeBundle>(BUNDLES)
            .delete_one(doc! { "_id": user_id })
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("delete_one", BUNDLES))
    }

    async fn insert_e2ee_key_packages(&self, packages: &[E2eeKeyPackage]) -> Result<()> {
        if packages.is_empty() {
            return Ok(());
        }
        self.col::<E2eeKeyPackage>(KEY_PACKAGES)
            .insert_many(packages)
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("insert_many", KEY_PACKAGES))
    }

    async fn count_e2ee_key_packages(&self, device: &str) -> Result<usize> {
        self.col::<E2eeKeyPackage>(KEY_PACKAGES)
            .count_documents(doc! { "device": device, "last_resort": { "$ne": true } })
            .await
            .map(|count| count as usize)
            .map_err(|_| create_database_error!("count_documents", KEY_PACKAGES))
    }

    async fn claim_e2ee_key_package(&self, device: &str) -> Result<Option<E2eeKeyPackage>> {
        let taken = self
            .col::<E2eeKeyPackage>(KEY_PACKAGES)
            .find_one_and_delete(doc! { "device": device, "last_resort": { "$ne": true } })
            .sort(doc! { "created_at": 1_i32, "_id": 1_i32 })
            .await
            .map_err(|_| create_database_error!("find_one_and_delete", KEY_PACKAGES))?;
        if taken.is_some() {
            return Ok(taken);
        }
        // none left: the last-resort one, which stays
        self.col::<E2eeKeyPackage>(KEY_PACKAGES)
            .find_one(doc! { "device": device, "last_resort": true })
            .await
            .map_err(|_| create_database_error!("find_one", KEY_PACKAGES))
    }

    async fn save_e2ee_last_resort(&self, package: &E2eeKeyPackage) -> Result<()> {
        self.col::<E2eeKeyPackage>(KEY_PACKAGES)
            .delete_many(doc! { "device": &package.device, "last_resort": true })
            .await
            .map_err(|_| create_database_error!("delete_many", KEY_PACKAGES))?;
        let mut package = package.clone();
        package.last_resort = true;
        self.col::<E2eeKeyPackage>(KEY_PACKAGES)
            .insert_one(&package)
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("insert_one", KEY_PACKAGES))
    }

    async fn has_e2ee_last_resort(&self, device: &str) -> Result<bool> {
        self.col::<E2eeKeyPackage>(KEY_PACKAGES)
            .count_documents(doc! { "device": device, "last_resort": true })
            .await
            .map(|count| count > 0)
            .map_err(|_| create_database_error!("count_documents", KEY_PACKAGES))
    }

    async fn fetch_e2ee_epoch(&self, channel: &str) -> Result<u64> {
        self.col::<E2eeGroup>(GROUPS)
            .find_one(doc! { "_id": channel })
            .with_options(FindOneOptions::default())
            .await
            .map(|group| group.map(|group| group.epoch).unwrap_or(0))
            .map_err(|_| create_database_error!("find_one", GROUPS))
    }

    async fn fetch_e2ee_group(&self, channel: &str) -> Result<Option<E2eeGroup>> {
        self.col::<E2eeGroup>(GROUPS)
            .find_one(doc! { "_id": channel })
            .await
            .map_err(|_| create_database_error!("find_one", GROUPS))
    }

    async fn accept_e2ee_commit(&self, commit: &E2eeCommit, group_info: Option<&str>) -> Result<bool> {
        // the unique index on (channel, epoch) is where two commits for one
        // epoch meet: exactly one insert wins
        if self.fetch_e2ee_epoch(&commit.channel).await? != commit.epoch {
            return Ok(false);
        }
        match self.col::<E2eeCommit>(COMMITS).insert_one(commit).await {
            Ok(_) => {}
            Err(error) if duplicate(&error) => return Ok(false),
            Err(_) => return Err(create_database_error!("insert_one", COMMITS)),
        }
        let mut update = doc! { "$max": { "epoch": (commit.epoch + 1) as i64 } };
        if let Some(info) = group_info {
            update.insert("$set", doc! { "group_info": info });
        }
        self.col::<E2eeGroup>(GROUPS)
            .update_one(doc! { "_id": &commit.channel }, update)
            .with_options(UpdateOptions::builder().upsert(true).build())
            .await
            .map_err(|_| create_database_error!("update_one", GROUPS))?;
        Ok(true)
    }

    async fn prune_e2ee_commits(&self, before: i64) -> Result<u64> {
        self.col::<E2eeCommit>(COMMITS)
            .delete_many(doc! { "created_at": { "$lt": before } })
            .await
            .map(|result| result.deleted_count)
            .map_err(|_| create_database_error!("delete_many", COMMITS))
    }

    async fn delete_e2ee_channel(&self, channel: &str) -> Result<()> {
        self.col::<E2eeGroup>(GROUPS)
            .delete_one(doc! { "_id": channel })
            .await
            .map_err(|_| create_database_error!("delete_one", GROUPS))?;
        for collection in [COMMITS, WELCOMES, ARCHIVE] {
            self.col::<Document>(collection)
                .delete_many(doc! { "channel": channel })
                .await
                .map_err(|_| create_database_error!("delete_many", collection))?;
        }
        Ok(())
    }

    async fn fetch_e2ee_commits_after(&self, channel: &str, epoch: u64, limit: usize) -> Result<Vec<E2eeCommit>> {
        self.e2ee_find(
            COMMITS,
            doc! { "channel": channel, "epoch": { "$gte": epoch as i64 } },
            doc! { "epoch": 1_i32 },
            Some(limit as i64),
        )
        .await
    }

    async fn insert_e2ee_welcomes(&self, welcomes: &[E2eeWelcome]) -> Result<()> {
        if welcomes.is_empty() {
            return Ok(());
        }
        self.col::<E2eeWelcome>(WELCOMES)
            .insert_many(welcomes)
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("insert_many", WELCOMES))
    }

    async fn fetch_e2ee_welcomes(&self, device: &str) -> Result<Vec<E2eeWelcome>> {
        self.e2ee_find(WELCOMES, doc! { "device": device }, doc! { "created_at": 1_i32, "_id": 1_i32 }, Some(100))
            .await
    }

    async fn delete_e2ee_welcome(&self, device: &str, id: &str) -> Result<bool> {
        self.col::<E2eeWelcome>(WELCOMES)
            .delete_one(doc! { "_id": id, "device": device })
            .await
            .map(|result| result.deleted_count == 1)
            .map_err(|_| create_database_error!("delete_one", WELCOMES))
    }

    async fn save_e2ee_archive(&self, entries: &[E2eeArchiveEntry]) -> Result<()> {
        for entry in entries {
            self.col::<E2eeArchiveEntry>(ARCHIVE)
                .replace_one(doc! { "_id": &entry.id }, entry)
                .upsert(true)
                .await
                .map_err(|_| create_database_error!("replace_one", ARCHIVE))?;
        }
        Ok(())
    }

    async fn fetch_e2ee_archive(&self, user_id: &str, messages: &[String]) -> Result<Vec<E2eeArchiveEntry>> {
        let ids: Vec<String> = messages.iter().map(|message| format!("{user_id}:{message}")).collect();
        self.e2ee_find(ARCHIVE, doc! { "_id": { "$in": ids }, "user": user_id }, doc! { "_id": 1_i32 }, None)
            .await
    }

    async fn delete_e2ee_archive_of(&self, user_id: &str) -> Result<()> {
        self.col::<E2eeArchiveEntry>(ARCHIVE)
            .delete_many(doc! { "user": user_id })
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("delete_many", ARCHIVE))
    }

    async fn delete_e2ee_archive_of_messages(&self, messages: &[String]) -> Result<()> {
        if messages.is_empty() {
            return Ok(());
        }
        self.col::<E2eeArchiveEntry>(ARCHIVE)
            .delete_many(doc! { "message": { "$in": messages } })
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("delete_many", ARCHIVE))
    }
}
