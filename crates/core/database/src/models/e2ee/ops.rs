use revolt_result::Result;

use crate::{E2eeArchiveEntry, E2eeBundle, E2eeCommit, E2eeDevice, E2eeGroup, E2eeKeyPackage, E2eeWelcome};

#[cfg(feature = "mongodb")]
mod mongodb;
mod reference;

#[async_trait]
pub trait AbstractE2ee: Sync + Send {
    async fn fetch_e2ee_bundle(&self, user_id: &str) -> Result<Option<E2eeBundle>>;

    /// Write the wraps of an account's bundle key, replacing any before
    async fn save_e2ee_bundle(&self, bundle: &E2eeBundle) -> Result<()>;

    async fn fetch_e2ee_device(&self, id: &str) -> Result<Option<E2eeDevice>>;

    /// The device that is this session of this person, if it is one
    async fn fetch_e2ee_device_of_session(&self, user_id: &str, session_id: &str) -> Result<Option<E2eeDevice>> {
        Ok(self
            .fetch_e2ee_devices_of(user_id)
            .await?
            .into_iter()
            .find(|device| device.session_id() == session_id))
    }

    /// Every device of a person
    async fn fetch_e2ee_devices_of(&self, user_id: &str) -> Result<Vec<E2eeDevice>>;

    /// Save a device's locked state if `if_version` is its current version
    /// (0: the device does not exist yet, and is made as session
    /// `session_id`). Returns the new version, or `None` when someone saved
    /// first or the id is taken
    async fn save_e2ee_device_state(
        &self,
        id: &str,
        session_id: &str,
        user_id: &str,
        state: &str,
        if_version: u64,
        now: i64,
    ) -> Result<Option<u64>>;

    /// Remove a device with its waiting KeyPackages and Welcomes
    async fn delete_e2ee_device(&self, id: &str) -> Result<()>;

    /// Remove every device of a person (but the one that is session
    /// `except_session`) with their waiting KeyPackages and Welcomes
    async fn delete_e2ee_devices_of(&self, user_id: &str, except_session: Option<&str>) -> Result<()> {
        for device in self.fetch_e2ee_devices_of(user_id).await? {
            if Some(device.session_id()) != except_session {
                self.delete_e2ee_device(&device.id).await?;
            }
        }
        Ok(())
    }

    /// Remove an account's bundle (the wraps of its bundle key)
    async fn delete_e2ee_bundle(&self, user_id: &str) -> Result<()>;

    async fn insert_e2ee_key_packages(&self, packages: &[E2eeKeyPackage]) -> Result<()>;

    /// KeyPackages of a device waiting to be claimed (the last-resort one
    /// not counted)
    async fn count_e2ee_key_packages(&self, device: &str) -> Result<usize>;

    /// Take (and delete) one KeyPackage of a device, oldest first; when
    /// none is left, its last-resort KeyPackage (kept)
    async fn claim_e2ee_key_package(&self, device: &str) -> Result<Option<E2eeKeyPackage>>;

    /// Keep `package` as its device's last-resort KeyPackage, replacing
    /// the one before
    async fn save_e2ee_last_resort(&self, package: &E2eeKeyPackage) -> Result<()>;

    /// Whether a device has a last-resort KeyPackage on the server
    async fn has_e2ee_last_resort(&self, device: &str) -> Result<bool>;

    /// The current epoch of a chat's group (0: no group yet)
    async fn fetch_e2ee_epoch(&self, channel: &str) -> Result<u64>;

    /// A chat's group, if it has one
    async fn fetch_e2ee_group(&self, channel: &str) -> Result<Option<E2eeGroup>>;

    /// Store a commit if the group is still at `commit.epoch`, moving it to
    /// the next epoch (and keeping `group_info`, if given, as the latest).
    /// Returns whether it was accepted: of two commits for the same epoch
    /// exactly one is
    async fn accept_e2ee_commit(&self, commit: &E2eeCommit, group_info: Option<&str>) -> Result<bool>;

    /// Delete commits made before `before` (unix milliseconds); returns how many
    async fn prune_e2ee_commits(&self, before: i64) -> Result<u64>;

    /// Remove everything of a chat's group: epoch, commits, Welcomes and
    /// archive entries (the chat was deleted)
    async fn delete_e2ee_channel(&self, channel: &str) -> Result<()>;

    /// Commits of a chat that start at `epoch` or later, oldest first:
    /// what a device at `epoch` needs to catch up
    async fn fetch_e2ee_commits_after(&self, channel: &str, epoch: u64, limit: usize) -> Result<Vec<E2eeCommit>>;

    async fn insert_e2ee_welcomes(&self, welcomes: &[E2eeWelcome]) -> Result<()>;

    /// The Welcomes waiting for a device, oldest first
    async fn fetch_e2ee_welcomes(&self, device: &str) -> Result<Vec<E2eeWelcome>>;

    /// Delete one Welcome of a device (acknowledged); whether it was there
    async fn delete_e2ee_welcome(&self, device: &str, id: &str) -> Result<bool>;

    /// Keep archive entries (replacing an entry of the same person and message)
    async fn save_e2ee_archive(&self, entries: &[E2eeArchiveEntry]) -> Result<()>;

    /// A person's archive entries for these messages (those that exist)
    async fn fetch_e2ee_archive(&self, user_id: &str, messages: &[String]) -> Result<Vec<E2eeArchiveEntry>>;

    /// Remove a person's whole archive
    async fn delete_e2ee_archive_of(&self, user_id: &str) -> Result<()>;

    /// Remove every archive entry of these messages (they were deleted)
    async fn delete_e2ee_archive_of_messages(&self, messages: &[String]) -> Result<()>;
}
