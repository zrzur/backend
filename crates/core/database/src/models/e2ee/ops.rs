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

    /// Every device of a person
    async fn fetch_e2ee_devices_of(&self, user_id: &str) -> Result<Vec<E2eeDevice>>;

    /// Save a device's locked state if `if_version` is its current version
    /// (0: the device does not exist yet). Returns the new version, or
    /// `None` when someone saved first
    async fn save_e2ee_device_state(
        &self,
        id: &str,
        user_id: &str,
        state: &str,
        if_version: u64,
        now: i64,
    ) -> Result<Option<u64>>;

    /// Remove a device with its waiting KeyPackages and Welcomes
    async fn delete_e2ee_device(&self, id: &str) -> Result<()>;

    /// Remove every device of a person (but `except`) with their waiting
    /// KeyPackages and Welcomes
    async fn delete_e2ee_devices_of(&self, user_id: &str, except: Option<&str>) -> Result<()>;

    /// Remove an account's bundle (the wraps of its bundle key)
    async fn delete_e2ee_bundle(&self, user_id: &str) -> Result<()>;

    async fn insert_e2ee_key_packages(&self, packages: &[E2eeKeyPackage]) -> Result<()>;

    async fn count_e2ee_key_packages(&self, device: &str) -> Result<usize>;

    /// Take (and delete) one KeyPackage of a device, oldest first
    async fn claim_e2ee_key_package(&self, device: &str) -> Result<Option<E2eeKeyPackage>>;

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
