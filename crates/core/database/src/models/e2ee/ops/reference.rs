use revolt_result::Result;

use crate::ReferenceDb;
use crate::{E2eeBundle, E2eeCommit, E2eeDevice, E2eeGroup, E2eeKeyPackage, E2eeWelcome};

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

    async fn delete_e2ee_devices_of(&self, user_id: &str, except: Option<&str>) -> Result<()> {
        let ids: Vec<String> = self
            .e2ee_devices
            .lock()
            .await
            .values()
            .filter(|device| device.user == user_id && Some(device.id.as_str()) != except)
            .map(|device| device.id.clone())
            .collect();
        for id in ids {
            self.delete_e2ee_device(&id).await?;
        }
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
            .filter(|package| package.device == device)
            .count())
    }

    async fn claim_e2ee_key_package(&self, device: &str) -> Result<Option<E2eeKeyPackage>> {
        let mut store = self.e2ee_key_packages.lock().await;
        let oldest = store
            .values()
            .filter(|package| package.device == device)
            .min_by(|a, b| (a.created_at, &a.id).cmp(&(b.created_at, &b.id)))
            .map(|package| package.id.clone());
        Ok(oldest.and_then(|id| store.remove(&id)))
    }

    async fn fetch_e2ee_epoch(&self, channel: &str) -> Result<u64> {
        Ok(self.e2ee_groups.lock().await.get(channel).map(|group| group.epoch).unwrap_or(0))
    }

    async fn accept_e2ee_commit(&self, commit: &E2eeCommit) -> Result<bool> {
        let mut groups = self.e2ee_groups.lock().await;
        let current = groups.get(&commit.channel).map(|group| group.epoch).unwrap_or(0);
        if current != commit.epoch {
            return Ok(false);
        }
        groups.insert(
            commit.channel.clone(),
            E2eeGroup { id: commit.channel.clone(), epoch: commit.epoch + 1 },
        );
        self.e2ee_commits.lock().await.insert(commit.id.clone(), commit.clone());
        Ok(true)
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

    async fn take_e2ee_welcomes(&self, device: &str) -> Result<Vec<E2eeWelcome>> {
        let mut store = self.e2ee_welcomes.lock().await;
        let ids: Vec<String> = store
            .values()
            .filter(|welcome| welcome.device == device)
            .map(|welcome| welcome.id.clone())
            .collect();
        let mut taken: Vec<_> = ids.iter().filter_map(|id| store.remove(id)).collect();
        taken.sort_by(|a, b| (a.created_at, &a.id).cmp(&(b.created_at, &b.id)));
        Ok(taken)
    }
}
