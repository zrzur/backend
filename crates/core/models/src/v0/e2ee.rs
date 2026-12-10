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
    }

    /// This device's locked state
    pub struct E2eeState {
        #[serde(skip_serializing_if = "Option::is_none")]
        pub state: Option<String>,
        /// 0 when nothing was saved yet
        pub version: u64,
    }

    /// KeyPackages of this device to keep on the server
    pub struct DataE2eeKeyPackages {
        pub key_packages: Vec<String>,
    }

    /// How many KeyPackages of this device wait on the server
    pub struct E2eeKeyPackageCount {
        pub count: usize,
    }

    /// Ask for KeyPackages of every device of these people
    #[cfg_attr(feature = "validator", derive(Validate))]
    pub struct DataE2eeClaim {
        #[cfg_attr(feature = "validator", validate(length(min = 1, max = 10)))]
        pub users: Vec<String>,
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
        pub channel: String,
        pub data: String,
    }

    /// Options for fetching commits
    #[cfg_attr(feature = "rocket", derive(rocket::FromForm))]
    pub struct OptionsE2eeCommits {
        /// The epoch this device is at
        pub from: Option<u64>,
    }
);
