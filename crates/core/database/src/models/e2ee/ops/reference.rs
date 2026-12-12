use revolt_result::Result;

use crate::ReferenceDb;
use crate::{E2eeArchiveEntry, E2eeBundle, E2eeCommit, E2eeDevice, E2eeGroup, E2eeKeyPackage, E2eeWelcome};

use super::AbstractE2ee;

#[async_trait]
impl AbstractE2ee for ReferenceDb {
    async fn fetch_e2ee_bundle(&self, user_id: &str) -> Result<Option<E2eeBundle>> {
        Ok(self.e2ee_bundles.lock().await.get(user_id).cloned())
    }

    async fn save_e2ee_bundle(&self, bundle: &E2eeBundle) -> Result<()> {
        self.e2ee_bundles.lock().await.insert(bundle.id.clone(), bundle.clone());
        Ok(())
    }

    async fn fetch_e2ee_device(&self, id: &str) -> Result<Option<E2eeDevice>> {
        Ok(self.e2ee_devices.lock().await.get(id).cloned())
    }

    async fn fetch_e2ee_devices_of(&self, user_id: &str) -> Result<Vec<E2eeDevice>> {
        let mut devices: Vec<_> = self
            .e2ee_devices
            .lock()
            .await
            .values()
            .filter(|device| device.user == user_id)
            .cloned()
            .collect();
        devices.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(devices)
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
        let mut devices = self.e2ee_devices.lock().await;
        match devices.get_mut(id) {
            None if if_version == 0 => {
                devices.insert(
                    id.to_string(),
                    E2eeDevice {
                        id: id.to_string(),
                        user: user_id.to_string(),
                        session: (id != session_id).then(|| session_id.to_string()),
                        state: Some(state.to_string()),
                        version: 1,
                        created_at: now,
                    },
                );
                Ok(Some(1))
            }
            Some(device) if device.user == user_id && device.version == if_version => {
                device.state = Some(state.to_string());
                device.version += 1;
                Ok(Some(device.version))
            }
            _ => Ok(None),
        }
    }

    async fn delete_e2ee_device(&self, id: &str) -> Result<()> {
        self.e2ee_devices.lock().await.remove(id);
        self.e2ee_key_packages.lock().await.retain(|_, package| package.device != id);
        self.e2ee_welcomes.lock().await.retain(|_, welcome| welcome.device != id);
        Ok(())
    }

    async fn delete_e2ee_bundle(&self, user_id: &str) -> Result<()> {
        self.e2ee_bundles.lock().await.remove(user_id);
        Ok(())
    }

    async fn insert_e2ee_key_packages(&self, packages: &[E2eeKeyPackage]) -> Result<()> {
        let mut store = self.e2ee_key_packages.lock().await;
        for package in packages {
            store.insert(package.id.clone(), package.clone());
        }
        Ok(())
    }

    async fn count_e2ee_key_packages(&self, device: &str) -> Result<usize> {
        Ok(self
            .e2ee_key_packages
            .lock()
            .await
            .values()
            .filter(|package| package.device == device && !package.last_resort)
            .count())
    }

    async fn claim_e2ee_key_package(&self, device: &str) -> Result<Option<E2eeKeyPackage>> {
        let mut store = self.e2ee_key_packages.lock().await;
        let oldest = store
            .values()
            .filter(|package| package.device == device && !package.last_resort)
            .min_by(|a, b| (a.created_at, &a.id).cmp(&(b.created_at, &b.id)))
            .map(|package| package.id.clone());
        if let Some(id) = oldest {
            return Ok(store.remove(&id));
        }
        // none left: the last-resort one, which stays
        Ok(store
            .values()
            .find(|package| package.device == device && package.last_resort)
            .cloned())
    }

    async fn save_e2ee_last_resort(&self, package: &E2eeKeyPackage) -> Result<()> {
        let mut store = self.e2ee_key_packages.lock().await;
        store.retain(|_, kept| !(kept.device == package.device && kept.last_resort));
        let mut package = package.clone();
        package.last_resort = true;
        store.insert(package.id.clone(), package);
        Ok(())
    }

    async fn has_e2ee_last_resort(&self, device: &str) -> Result<bool> {
        Ok(self
            .e2ee_key_packages
            .lock()
            .await
            .values()
            .any(|package| package.device == device && package.last_resort))
    }

    async fn fetch_e2ee_epoch(&self, channel: &str) -> Result<u64> {
        Ok(self.e2ee_groups.lock().await.get(channel).map(|group| group.epoch).unwrap_or(0))
    }

    async fn fetch_e2ee_group(&self, channel: &str) -> Result<Option<E2eeGroup>> {
        Ok(self.e2ee_groups.lock().await.get(channel).cloned())
    }

    async fn accept_e2ee_commit(&self, commit: &E2eeCommit, group_info: Option<&str>) -> Result<bool> {
        let mut groups = self.e2ee_groups.lock().await;
        let current = groups.get(&commit.channel).cloned();
        if current.as_ref().map(|group| group.epoch).unwrap_or(0) != commit.epoch {
            return Ok(false);
        }
        groups.insert(
            commit.channel.clone(),
            E2eeGroup {
                id: commit.channel.clone(),
                epoch: commit.epoch + 1,
                group_info: group_info
                    .map(str::to_string)
                    .or_else(|| current.and_then(|group| group.group_info)),
            },
        );
        self.e2ee_commits.lock().await.insert(commit.id.clone(), commit.clone());
        Ok(true)
    }

    async fn prune_e2ee_commits(&self, before: i64) -> Result<u64> {
        let mut commits = self.e2ee_commits.lock().await;
        let count = commits.len();
        commits.retain(|_, commit| commit.created_at >= before);
        Ok((count - commits.len()) as u64)
    }

    async fn delete_e2ee_channel(&self, channel: &str) -> Result<()> {
        self.e2ee_groups.lock().await.remove(channel);
        self.e2ee_commits.lock().await.retain(|_, commit| commit.channel != channel);
        self.e2ee_welcomes.lock().await.retain(|_, welcome| welcome.channel != channel);
        self.e2ee_archive.lock().await.retain(|_, entry| entry.channel != channel);
        Ok(())
    }

    async fn fetch_e2ee_commits_after(&self, channel: &str, epoch: u64, limit: usize) -> Result<Vec<E2eeCommit>> {
        let mut commits: Vec<_> = self
            .e2ee_commits
            .lock()
            .await
            .values()
            .filter(|commit| commit.channel == channel && commit.epoch >= epoch)
            .cloned()
            .collect();
        commits.sort_by_key(|commit| commit.epoch);
        commits.truncate(limit);
        Ok(commits)
    }

    async fn insert_e2ee_welcomes(&self, welcomes: &[E2eeWelcome]) -> Result<()> {
        let mut store = self.e2ee_welcomes.lock().await;
        for welcome in welcomes {
            store.insert(welcome.id.clone(), welcome.clone());
        }
        Ok(())
    }

    async fn fetch_e2ee_welcomes(&self, device: &str) -> Result<Vec<E2eeWelcome>> {
        let mut found: Vec<E2eeWelcome> = self
            .e2ee_welcomes
            .lock()
            .await
            .values()
            .filter(|welcome| welcome.device == device)
            .cloned()
            .collect();
        found.sort_by(|a, b| (a.created_at, &a.id).cmp(&(b.created_at, &b.id)));
        found.truncate(100);
        Ok(found)
    }

    async fn delete_e2ee_welcome(&self, device: &str, id: &str) -> Result<bool> {
        let mut store = self.e2ee_welcomes.lock().await;
        if store.get(id).is_some_and(|welcome| welcome.device == device) {
            store.remove(id);
            return Ok(true);
        }
        Ok(false)
    }

    async fn save_e2ee_archive(&self, entries: &[E2eeArchiveEntry]) -> Result<()> {
        let mut store = self.e2ee_archive.lock().await;
        for entry in entries {
            store.insert(entry.id.clone(), entry.clone());
        }
        Ok(())
    }

    async fn fetch_e2ee_archive(&self, user_id: &str, messages: &[String]) -> Result<Vec<E2eeArchiveEntry>> {
        let store = self.e2ee_archive.lock().await;
        Ok(messages
            .iter()
            .filter_map(|message| store.get(&format!("{user_id}:{message}")))
            .filter(|entry| entry.user == user_id)
            .cloned()
            .collect())
    }

    async fn delete_e2ee_archive_of(&self, user_id: &str) -> Result<()> {
        self.e2ee_archive.lock().await.retain(|_, entry| entry.user != user_id);
        Ok(())
    }

    async fn delete_e2ee_archive_of_messages(&self, messages: &[String]) -> Result<()> {
        self.e2ee_archive.lock().await.retain(|_, entry| !messages.contains(&entry.message));
        Ok(())
    }
}
