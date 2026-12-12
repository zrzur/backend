//! The end-to-end encryption delivery service (proposal 0023).
//!
//! The server keeps and relays only locked bytes: the bundle-key wraps, the
//! locked MLS state of every device (a signed-in session), single-use
//! KeyPackages, the commits that move a chat's MLS group forward (one per
//! epoch) and the Welcomes that let a device in. It never holds a key and
//! cannot read a message. Byte fields are base64 (standard, padded).

auto_derived!(
    /// The bundle key of an account, wrapped once per passkey and once by
    /// the recovery words
    pub struct E2eeBundle {
        /// User id
        #[serde(rename = "_id")]
        pub id: String,
        pub wraps: Vec<E2eeWrap>,
        /// Unix milliseconds
        pub updated_at: i64,
    }

    /// One wrap of the bundle key
    pub struct E2eeWrap {
        /// `passkey` or `recovery`
        pub kind: String,
        /// The passkey's credential id (base64url), for `passkey`
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub credential_id: Option<String>,
        pub data: String,
    }

    /// A device: one signed-in session taking part in encrypted chats
    pub struct E2eeDevice {
        /// Device id: a random id the device chose (`D` and 26 characters),
        /// or the session id for devices made before those
        #[serde(rename = "_id")]
        pub id: String,
        pub user: String,
        /// The session that is this device; none when `id` is the session id
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub session: Option<String>,
        /// The device's MLS state, locked under the bundle key
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub state: Option<String>,
        /// Goes up by one with every save; a save naming an older version
        /// is refused, so two tabs never overwrite each other
        pub version: u64,
        pub created_at: i64,
    }

    /// A KeyPackage: lets someone add this device to a chat, used once
    pub struct E2eeKeyPackage {
        #[serde(rename = "_id")]
        pub id: String,
        pub device: String,
        pub user: String,
        pub data: String,
        pub created_at: i64,
        /// The device's last-resort KeyPackage: handed out only when no
        /// other is left, and never deleted by a claim (MLS allows it to be
        /// used more than once)
        #[serde(default)]
        pub last_resort: bool,
    }

    /// The MLS epoch of a chat's group
    pub struct E2eeGroup {
        /// Channel id
        #[serde(rename = "_id")]
        pub id: String,
        pub epoch: u64,
        /// The latest signed GroupInfo (with the tree), from the last commit
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub group_info: Option<String>,
    }

    /// A commit that moved a chat's group from `epoch` to `epoch + 1`
    pub struct E2eeCommit {
        #[serde(rename = "_id")]
        pub id: String,
        pub channel: String,
        pub epoch: u64,
        pub device: String,
        pub data: String,
        pub created_at: i64,
    }

    /// One message in a person's history archive: locked under a key only
    /// their unlocked sessions hold, so a new session can read old messages
    pub struct E2eeArchiveEntry {
        /// `<user>:<message>`
        #[serde(rename = "_id")]
        pub id: String,
        pub user: String,
        pub channel: String,
        pub message: String,
        pub data: String,
        pub created_at: i64,
    }

    /// A Welcome waiting for the device it lets into a chat
    pub struct E2eeWelcome {
        #[serde(rename = "_id")]
        pub id: String,
        pub device: String,
        pub channel: String,
        pub data: String,
        pub created_at: i64,
    }
);

/// KeyPackages a device may keep waiting on the server
pub const E2EE_MAX_KEY_PACKAGES: usize = 100;
/// Largest locked state of one device, in bytes once decoded. Its base64
/// (960 KiB) stays under the API's 1 MiB limit for a JSON body
pub const E2EE_MAX_STATE_BYTES: usize = 720 * 1024;
/// Largest KeyPackage, commit or Welcome, in bytes once decoded
pub const E2EE_MAX_BLOB_BYTES: usize = 192 * 1024;
/// Welcomes one commit may carry
pub const E2EE_MAX_WELCOMES: usize = 100;
/// Commits one catch-up answer holds
pub const E2EE_MAX_COMMITS_FETCH: usize = 100;
/// Wraps of one bundle key: one per passkey and one for the recovery words
pub const E2EE_MAX_WRAPS: usize = 20;
/// Largest locked archive entry, in bytes once decoded
pub const E2EE_MAX_ARCHIVE_BYTES: usize = 96 * 1024;
/// How long commits are kept for catching up: 30 days
pub const E2EE_COMMIT_RETENTION_MILLIS: i64 = 30 * 24 * 60 * 60 * 1000;

impl E2eeDevice {
    /// The session that is this device
    pub fn session_id(&self) -> &str {
        self.session.as_deref().unwrap_or(&self.id)
    }
}

/// Whether `id` is a device id a device may choose: `D` and 26 characters
/// of Crockford base32 (never a session id, which has 26)
pub fn valid_e2ee_device_id(id: &str) -> bool {
    id.len() == 27
        && id.starts_with('D')
        && id[1..]
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'A'..=b'H' | b'J' | b'K' | b'M' | b'N' | b'P'..=b'T' | b'V'..=b'Z'))
}
