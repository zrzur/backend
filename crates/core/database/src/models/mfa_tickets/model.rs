use iso8601_timestamp::{Duration, Timestamp};
use std::ops::Deref;

use nanoid::nanoid;
use revolt_result::Result;

use crate::{normalise_totp_code, Database, MultiFactorAuthentication};

auto_derived_partial!(
    /// Multi-factor auth ticket
    pub struct MFATicket {
        /// Unique Id
        #[serde(rename = "_id")]
        pub id: String,

        /// Account Id
        pub account_id: String,

        /// Unique token, in memory only: the client gets it once, when the
        /// ticket is made, and it is never stored
        #[serde(skip)]
        pub token: String,

        /// SHA-256 of the token: the only form kept in the database (tickets
        /// are looked up by it)
        #[serde(default)]
        pub token_hash: String,

        /// Whether this ticket has been validated
        /// (can be used for account actions)
        pub validated: bool,

        /// Whether this ticket is authorised
        /// (can be used to log a user in)
        pub authorised: bool,

        /// SHA-256 of the TOTP code at time of ticket creation (see
        /// [MFATicket::set_issued_totp_code]); never the code itself
        pub last_totp_code: Option<String>,

        #[serde(default)]
        pub attempts: u8,
    },
    "PartialMFATicket"
);

/// Ticket which is guaranteed to be valid for use
///
/// If used in a Rocket guard, it will be consumed on match
#[derive(Debug, Serialize, Deserialize)]
pub struct ValidatedTicket(pub MFATicket);

/// Ticket which is guaranteed to not be valid for use
#[derive(Debug, Serialize, Deserialize)]
pub struct UnvalidatedTicket(pub MFATicket);

impl MFATicket {
    /// Create a new MFA ticket
    pub fn new(account_id: String, validated: bool) -> MFATicket {
        let token = nanoid!(64);
        MFATicket {
            id: ulid::Ulid::new().to_string(),
            account_id,
            token_hash: crate::hash_token(&token),
            token,
            validated,
            authorised: false,
            last_totp_code: None,
            attempts: 0,
        }
    }

    /// Populate an MFA ticket with valid MFA codes
    pub async fn populate(&mut self, mfa: &MultiFactorAuthentication) {
        self.set_issued_totp_code(mfa.totp_token.generate_code().ok().as_deref()).await;
    }

    /// Remember the TOTP code of the moment the ticket is made, as a keyed
    /// digest (0024): a plain hash of six digits is reversed in a moment.
    /// Without the server's keys nothing is remembered (the code the secret
    /// accepts still works).
    pub async fn set_issued_totp_code(&mut self, code: Option<&str>) {
        let Ok(sealer) = crate::util::sealed::sealer().await else {
            self.last_totp_code = None;
            return;
        };
        self.last_totp_code = code.map(|code| Self::totp_code_hash(&sealer, &self.account_id, code));
    }

    /// Whether `code` (normalised) is the TOTP code the ticket was made with
    pub async fn issued_with_totp_code(&self, code: &str) -> bool {
        let Some(stored) = self.last_totp_code.as_deref() else {
            return false;
        };
        let Ok(sealer) = crate::util::sealed::sealer().await else {
            return false;
        };
        crate::same_token_hash(stored, &Self::totp_code_hash(&sealer, &self.account_id, code))
    }

    fn totp_code_hash(sealer: &crate::util::sealed::Sealer, account_id: &str, code: &str) -> String {
        use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
        let digest = sealer.pepper(
            "mfa ticket totp",
            format!("{account_id}:{}", normalise_totp_code(code)).as_bytes(),
        );
        format!("zrp1.{}", URL_SAFE_NO_PAD.encode(digest.as_slice()))
    }

    /// Save model
    pub async fn save(&self, db: &Database) -> Result<()> {
        db.save_ticket(self).await
    }

    /// Check if this MFA ticket has expired
    pub fn is_expired(&self) -> bool {
        let now = Timestamp::now_utc();

        let datetime: Timestamp = ulid::Ulid::from_string(&self.id)
            .expect("Valid `ulid`")
            .datetime()
            .into();

        now > (datetime.checked_add(Duration::minutes(5)).unwrap())
    }

    /// Claim and remove this MFA ticket
    pub async fn claim(&self, db: &Database) -> Result<()> {
        if self.is_expired() {
            return Err(create_error!(InvalidToken));
        }

        db.delete_ticket(&self.id).await
    }
}

impl Deref for ValidatedTicket {
    type Target = MFATicket;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl Deref for UnvalidatedTicket {
    type Target = MFATicket;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}
