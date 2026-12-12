//! End-to-end encryption delivery service (proposal 0023). Every byte
//! field is base64 (standard, padded) of data the server cannot read.

#[cfg(feature = "validator")]
use validator::Validate;

auto_derived!(
    /// One wrap of an account's bundle key
    #[cfg_attr(feature = "validator", derive(Validate))]
    pub struct E2eeWrap {
        /// `passkey` or `recovery`
        #[cfg_attr(feature = "validator", validate(length(min = 1, max = 16)))]
        pub kind: String,
        /// The passkey's credential id (base64url), for `passkey`
        #[serde(skip_serializing_if = "Option::is_none", default)]
        #[cfg_attr(feature = "validator", validate(length(min = 1, max = 1024)))]
        pub credential_id: Option<String>,
        /// The wrapped bundle key
        #[cfg_attr(feature = "validator", validate(length(min = 1, max = 512)))]
        pub data: String,
    }

    /// The wraps of an account's bundle key
    #[cfg_attr(feature = "validator", derive(Validate))]
    pub struct E2eeBundleWraps {
        /// At most 20 (checked by the route): one per passkey and one for the recovery words
        #[cfg_attr(feature = "validator", validate)]
        pub wraps: Vec<E2eeWrap>,
    }

    /// Save this device's locked state
    pub struct DataE2eeState {
        /// The locked MLS state
        pub state: String,
        /// The version this save builds on (0 the first time)
        pub if_version: u64,
        /// The first save only: the id this device chose (`D` and 26
        /// characters of Crockford base32). Without one the session id is
        /// the device id (older apps)
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub device: Option<String>,
    }

    /// This device's locked state
    pub struct E2eeState {
        #[serde(skip_serializing_if = "Option::is_none")]
        pub state: Option<String>,
        /// 0 when nothing was saved yet
        pub version: u64,
        /// This session's device id, once it is a device
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub device: Option<String>,
    }

    /// KeyPackages of this device to keep on the server
    pub struct DataE2eeKeyPackages {
        #[serde(default)]
        pub key_packages: Vec<String>,
        /// A last-resort KeyPackage, replacing the device's one before
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub last_resort: Option<String>,
    }

    /// How many KeyPackages of this device wait on the server
    pub struct E2eeKeyPackageCount {
        /// Waiting KeyPackages (the last-resort one not counted)
        pub count: usize,
        /// Whether the device has a last-resort KeyPackage on the server
        #[serde(default)]
        pub last_resort: bool,
    }

    /// Ask for KeyPackages of every device of these people
    #[cfg_attr(feature = "validator", derive(Validate))]
    pub struct DataE2eeClaim {
        #[cfg_attr(feature = "validator", validate(length(min = 1, max = 10)))]
        pub users: Vec<String>,
        /// Devices the caller already has in the chat: none of theirs is claimed
        #[serde(default)]
        #[cfg_attr(feature = "validator", validate(length(max = 500)))]
        pub have: Vec<String>,
        /// Only list the devices; claim nothing (to see whether everyone in
        /// a chat can take part before using anyone's KeyPackages)
        #[serde(default)]
        pub dry_run: bool,
    }

    /// A device of a person
    pub struct E2eeDeviceRef {
        pub user: String,
        pub device: String,
    }

    /// One claimed KeyPackage
    pub struct E2eeClaimedKeyPackage {
        pub user: String,
        pub device: String,
        pub data: String,
    }

    /// Claimed KeyPackages; a device with none left is missing
    pub struct E2eeClaimed {
        pub key_packages: Vec<E2eeClaimedKeyPackage>,
        /// Every device these people have now (the caller's own session
        /// included): a member of the chat that is not here was signed out
        #[serde(default)]
        pub devices: Vec<E2eeDeviceRef>,
    }

    /// A Welcome for one new device
    pub struct DataE2eeWelcome {
        pub device: String,
        pub data: String,
    }

    /// Move a chat's group from `epoch` to the next
    pub struct DataE2eeCommit {
        pub epoch: u64,
        pub commit: String,
        #[serde(default)]
        pub welcomes: Vec<DataE2eeWelcome>,
        /// The group's signed GroupInfo after this commit: lets a new
        /// session of someone in the chat join by itself
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub group_info: Option<String>,
    }

    /// A chat group's epoch and its latest GroupInfo
    pub struct E2eeGroupInfo {
        pub epoch: u64,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub group_info: Option<String>,
    }

    /// A commit of a chat's group
    pub struct E2eeCommit {
        /// The epoch it moved the group from
        pub epoch: u64,
        pub device: String,
        pub data: String,
    }

    /// A chat's group: its epoch and the commits since the asked epoch
    pub struct E2eeGroupCommits {
        pub epoch: u64,
        pub commits: Vec<E2eeCommit>,
    }

    /// A Welcome into a chat for this device
    pub struct E2eeWelcomeOut {
        /// Acknowledge it with `DELETE /e2ee/welcomes/{id}` once joined
        pub id: String,
        pub channel: String,
        pub data: String,
    }

    /// One message of the account's history archive, locked
    pub struct E2eeArchiveEntry {
        pub message: String,
        pub data: String,
    }

    /// Messages to keep in the account's history archive
    #[cfg_attr(feature = "validator", derive(Validate))]
    pub struct DataE2eeArchive {
        #[cfg_attr(feature = "validator", validate(length(min = 1, max = 100)))]
        pub entries: Vec<E2eeArchiveEntry>,
    }

    /// Ask for messages of the account's history archive
    #[cfg_attr(feature = "validator", derive(Validate))]
    pub struct DataE2eeArchiveFetch {
        #[cfg_attr(feature = "validator", validate(length(min = 1, max = 100)))]
        pub messages: Vec<String>,
    }

    /// Messages of the history archive (those that exist)
    pub struct E2eeArchive {
        pub entries: Vec<E2eeArchiveEntry>,
    }

    /// Options for fetching commits
    #[cfg_attr(feature = "rocket", derive(rocket::FromForm))]
    pub struct OptionsE2eeCommits {
        /// The epoch this device is at
        pub from: Option<u64>,
    }
);
