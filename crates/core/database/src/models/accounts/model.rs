use iso8601_timestamp::{Duration, Timestamp};

use nanoid::nanoid;
use revolt_config::config;
use revolt_result::Result;

use crate::{
    events::client::EventV1,
    util::{
        email::normalise_email,
        mail::{account::mail_for, send_required},
        password::hash_password,
    },
    Database, MFATicket, Session,
};
use crate::util::mfa_limit::claim_totp_code;
use revolt_models::v0;

/// How many days an account stays recoverable between confirming its deletion
/// and the day everything is erased.
///
/// The one place this number lives: the schedule below, the deletion e-mail,
/// the API response the app shows and the privacy policy all read it from here
/// (the owner decided 14 days, Q6, 2026-11-03).
pub const ACCOUNT_DELETION_GRACE_DAYS: i64 = 14;

/// How long the old address can undo an e-mail change ("This wasn't me")
pub const EMAIL_REVERT_HOURS: i64 = 48;

/// What a used one-time link token is replaced with: never the hash of any
/// token, so the link cannot be followed again
pub const TAKEN_TOKEN: &str = "taken";

/// The one-time link tokens an account can hold
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AccountToken {
    /// `password_reset.token`
    PasswordReset,
    /// `verification.token` (a new account, or a move to a new address)
    Verification,
    /// `email_revert.token` ("This wasn't me")
    EmailRevert,
}

impl AccountToken {
    /// The stored field that holds the token
    pub fn field(self) -> &'static str {
        match self {
            AccountToken::PasswordReset => "password_reset",
            AccountToken::Verification => "verification",
            AccountToken::EmailRevert => "email_revert",
        }
    }
}

/// A fingerprint of the two-factor setup (TOTP secret and recovery codes),
/// so "This wasn't me" can tell the owner's own setup from one added after
/// the address changed, without storing a second copy of the secret
pub fn mfa_fingerprint(mfa: &MultiFactorAuthentication) -> String {
    let totp = match &mfa.totp_token {
        Totp::Enabled { secret } => format!("on:{secret}"),
        _ => "off".to_string(),
    };
    crate::hash_one_time_secret(&format!(
        "mfa\u{1f}{totp}\u{1f}{}",
        mfa.recovery_codes.join(",")
    ))
}

/// Where people write to cancel a deletion or ask for their data by hand.
/// One value: the deletion
/// e-mail, the export README and the API response the app shows read it.
pub const ACCOUNT_CONTACT_EMAIL: &str = "privacy@zrzur.com";

/// An account younger than this, with nothing in it, may be removed at once
/// when its first age statement is under the minimum
pub const NEW_ACCOUNT_HOURS: i64 = 24;

/// Version of the Terms of Service a new account accepts: the `version` of
/// the terms page on zrzur.com (`website/src/policies`, the date of the text).
/// Change it together with the terms (T-6).
pub const TERMS_VERSION: &str = "2026-12-06";

/// One-time secrets that are e-mailed or shown to the person (the tokens in
/// verification, password reset and deletion links, and recovery codes) are
/// stored only in this form: `sha256:` followed by the SHA-256 (hex) of the
/// secret. A lookup hashes what the client sent, so a stored value is never
/// a working secret. The prefix tells a hash from a plain value written
/// before hashing (migration 103 hashes those), so nothing is hashed twice.
pub const HASHED_SECRET_PREFIX: &str = "sha256:";

/// The stored form of a one-time secret (see [HASHED_SECRET_PREFIX])
pub fn hash_one_time_secret(secret: &str) -> String {
    format!("{HASHED_SECRET_PREFIX}{}", crate::hash_token(secret))
}

auto_derived_partial!(
    /// Account model
    pub struct Account {
        /// Unique Id
        #[serde(rename = "_id")]
        pub id: String,

        /// User's email
        pub email: String,

        /// Normalised email
        ///
        /// (see https://github.com/insertish/authifier/#how-does-authifier-work)
        pub email_normalised: String,

        /// Argon2 hashed password
        pub password: String,

        /// Whether the account is disabled
        #[serde(default)]
        pub disabled: bool,

        /// Email verification status
        pub verification: EmailVerification,

        /// Password reset information
        pub password_reset: Option<PasswordReset>,

        /// Account deletion information
        pub deletion: Option<DeletionInfo>,

        /// Account lockout
        pub lockout: Option<Lockout>,

        /// Multi-factor authentication information
        pub mfa: MultiFactorAuthentication,

        /// Declared age (year and month of birth only)
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub age: Option<AccountAge>,

        /// Which Terms of Service the person accepted, and when (T-6).
        /// Accounts from before this was recorded have none.
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub terms: Option<TermsAcceptance>,

        /// Set on an account made from an invite link until its e-mail is
        /// confirmed. Written as null when cleared (a save only sets fields,
        /// it never removes one).
        #[serde(default)]
        pub provisional: Option<ProvisionalAccount>,

        /// After an e-mail change: the old address can undo it for
        /// [EMAIL_REVERT_HOURS]. Written as null when cleared.
        #[serde(default)]
        pub email_revert: Option<EmailRevert>,

        /// Passkeys that sign in to this account (at most
        /// [crate::util::passkey::PASSKEY_LIMIT]). Always written, so
        /// removing the last one clears it.
        #[serde(default)]
        pub passkeys: Vec<Passkey>,
    },
    "PartialAccount"
);

auto_derived!(
    /// An account that entered a server from an invite link before
    /// confirming its e-mail
    pub struct ProvisionalAccount {
        /// When the account was made
        pub since: Timestamp,
        /// The password is a random one nobody knows: confirming the e-mail
        /// asks for a real one
        #[serde(default)]
        pub password_unset: bool,
    }
);

auto_derived!(
    /// The Terms of Service version a person accepted
    pub struct TermsAcceptance {
        /// Version of the terms ([TERMS_VERSION] at the time)
        pub version: String,
        /// When they accepted it
        pub accepted_at: Timestamp,
    }
);

impl TermsAcceptance {
    /// The current terms, accepted now
    pub fn current() -> TermsAcceptance {
        TermsAcceptance {
            version: TERMS_VERSION.to_string(),
            accepted_at: Timestamp::now_utc(),
        }
    }
}

auto_derived!(
    /// Declared age
    ///
    /// Only the year and month of birth are kept, never the day.
    pub struct AccountAge {
        /// Year and month of birth, `YYYY-MM`
        pub birth_month: String,
        /// When the current value was declared
        pub declared_at: Timestamp,
        /// How the age was confirmed
        pub source: v0::AgeSource,
        /// Whether the one allowed upward correction was used
        #[serde(default)]
        pub raised: bool,
        /// Age group changes, without the dates of birth involved
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        pub changes: Vec<AgeChange>,
    }

    /// A change of age group
    pub struct AgeChange {
        /// When the change was made
        pub at: Timestamp,
        /// Age group before the change
        pub from: v0::AgeBand,
        /// Age group after the change
        pub to: v0::AgeBand,
    }
);

auto_derived!(
    /// Email verification status
    #[serde(tag = "status")]
    pub enum EmailVerification {
        /// Account is verified
        Verified,
        /// Pending email verification (`token`: the link's token, hashed
        /// with [hash_one_time_secret])
        Pending { token: String, expiry: Timestamp },
        /// Moving to a new email
        Moving {
            new_email: String,
            token: String,
            expiry: Timestamp,
        },
    }

    /// "This wasn't me" for an e-mail change: the address before it, and the
    /// link's token hashed with [hash_one_time_secret]
    pub struct EmailRevert {
        pub old_email: String,
        pub token: String,
        pub expiry: Timestamp,
        /// [mfa_fingerprint] when the change was confirmed: a revert keeps
        /// two-factor sign-in only if it is still that setup
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub mfa_before: Option<String>,
        /// Ids of the passkeys the account had when the change was confirmed:
        /// a revert keeps these and removes any added since
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub passkeys_before: Option<Vec<String>>,
    }

    /// A passkey: its credential id and public key (never a secret)
    pub struct Passkey {
        /// Credential id, base64url
        pub id: String,
        /// Uncompressed P-256 public key, base64url
        pub public_key: String,
        /// Signature counter the device last sent
        pub counter: u32,
        /// The name the person gave it
        pub name: String,
        pub created_at: Timestamp,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub last_used_at: Option<Timestamp>,
    }

    /// Password reset information
    pub struct PasswordReset {
        /// Token required to change password, hashed with
        /// [hash_one_time_secret]
        pub token: String,
        /// Time at which this token expires
        pub expiry: Timestamp,
    }

    /// Account deletion information
    #[serde(tag = "status")]
    pub enum DeletionInfo {
        /// The user must confirm deletion by email (`token` hashed with
        /// [hash_one_time_secret])
        WaitingForVerification { token: String, expiry: Timestamp },
        /// The account is scheduled for deletion
        Scheduled {
            after: Timestamp,
            /// The staff member who asked for it (none: the person themselves)
            #[serde(default, skip_serializing_if = "Option::is_none")]
            requested_by: Option<String>,
            /// The account was disabled already before (a staff request that
            /// is cancelled leaves it disabled)
            #[serde(default, skip_serializing_if = "std::ops::Not::not")]
            disabled_before: bool,
        },
        /// This account was deleted
        Deleted,
    }

    /// Lockout information
    pub struct Lockout {
        /// Attempt counter
        pub attempts: i32,
        /// Time at which this lockout expires
        pub expiry: Option<Timestamp>,
        /// Time of the last failed attempt; attempts older than an hour are forgotten
        #[serde(default)]
        pub last_attempt: Option<Timestamp>,
    }

    /// MFA configuration
    #[derive(Default)]
    pub struct MultiFactorAuthentication {
        /// Allow password-less email OTP login
        /// (1-Factor)
        // #[serde(skip_serializing_if = "is_false", default)]
        // pub enable_email_otp: bool,

        /// Allow trusted handover
        /// (1-Factor)
        // #[serde(skip_serializing_if = "is_false", default)]
        // pub enable_trusted_handover: bool,

        /// Allow email MFA
        /// (2-Factor)
        // #[serde(skip_serializing_if = "is_false", default)]
        // pub enable_email_mfa: bool,

        /// TOTP MFA token, enabled if present
        /// (2-Factor)
        #[serde(skip_serializing_if = "Totp::is_empty", default)]
        pub totp_token: Totp,

        /// Security Key MFA token, enabled if present
        /// (2-Factor)
        // #[serde(skip_serializing_if = "Option::is_none")]
        // pub security_key_token: Option<String>,

        /// Recovery codes, each stored only as its hash
        /// ([hash_one_time_secret]): the codes are shown once, when made
        #[serde(skip_serializing_if = "Vec::is_empty", default)]
        pub recovery_codes: Vec<String>,
    }

    /// MFA method
    #[derive(Hash)]
    pub enum MFAMethod {
        Password,
        Recovery,
        Totp,
    }

    #[derive(Default)]
    #[serde(tag = "status")]
    pub enum Totp {
        /// Disabled
        #[default]
        Disabled,
        /// Waiting for user activation
        Pending { secret: String },
        /// Required on account
        Enabled { secret: String },
    }
);

impl MultiFactorAuthentication {
    // Check whether MFA is in-use
    pub fn is_active(&self) -> bool {
        matches!(self.totp_token, Totp::Enabled { .. })
    }

    // Check whether there are still usable recovery codes
    pub fn has_recovery(&self) -> bool {
        !self.recovery_codes.is_empty()
    }

    // Get available MFA methods
    pub fn get_methods(&self) -> Vec<MFAMethod> {
        if let Totp::Enabled { .. } = self.totp_token {
            let mut methods = vec![MFAMethod::Totp];

            if self.has_recovery() {
                methods.push(MFAMethod::Recovery);
            }

            methods
        } else {
            vec![MFAMethod::Password]
        }
    }

    /// Generate new recovery codes. Only their hashes are kept; the codes
    /// are returned to be shown to the person this once.
    pub fn generate_recovery_codes(&mut self) -> Vec<String> {
        static ALPHABET: [char; 32] = [
            '1', '2', '3', '4', '5', '6', '7', '8', '9', '0', 'a', 'b', 'c', 'd', 'e', 'f', 'g',
            'h', 'j', 'k', 'm', 'n', 'p', 'q', 'r', 's', 't', 'v', 'w', 'x', 'y', 'z',
        ];

        let mut codes = vec![];
        for _ in 1..=10 {
            codes.push(format!(
                "{}-{}",
                nanoid!(5, &ALPHABET),
                nanoid!(5, &ALPHABET)
            ));
        }

        self.recovery_codes = codes.iter().map(|code| hash_one_time_secret(code)).collect();
        codes
    }

    // Generate new TOTP secret
    pub fn generate_new_totp_secret(&mut self) -> Result<String> {
        if let Totp::Enabled { .. } = self.totp_token {
            return Err(create_error!(OperationFailed));
        }

        let secret: [u8; 10] = rand::random();
        let secret = base32::encode(base32::Alphabet::RFC4648 { padding: false }, &secret);

        self.totp_token = Totp::Pending {
            secret: secret.clone(),
        };

        Ok(secret)
    }

    /// Enable TOTP using a given MFA response
    pub fn enable_totp(&mut self, response: v0::MFAResponse) -> Result<()> {
        if let v0::MFAResponse::Totp { totp_code } = response {
            if self.totp_token.accepts_code(&totp_code) {
                let mut totp = Totp::Disabled;
                std::mem::swap(&mut totp, &mut self.totp_token);

                if let Totp::Pending { secret } = totp {
                    self.totp_token = Totp::Enabled { secret };

                    Ok(())
                } else {
                    Err(create_error!(OperationFailed))
                }
            } else {
                Err(create_error!(InvalidToken))
            }
        } else {
            Err(create_error!(InvalidToken))
        }
    }
}

/// A time code as the person typed or pasted it, without white space:
/// authenticator apps show `123 456`, and a paste can bring a space or a
/// line break. Any other character stays and makes the code wrong.
pub fn normalise_totp_code(code: &str) -> String {
    code.chars().filter(|c| !c.is_whitespace()).collect()
}

impl Totp {
    /// Whether TOTP information is empty
    pub fn is_empty(&self) -> bool {
        matches!(self, Totp::Disabled)
    }

    /// Whether TOTP is disabled
    pub fn is_disabled(&self) -> bool {
        !matches!(self, Totp::Enabled { .. })
    }

    /// Whether a code matches the current 30-second step or the one before
    /// or after it (RFC 6238: allow for clock drift and typing at the
    /// boundary). Compared without stopping at the first difference.
    pub fn accepts_code(&self, code: &str) -> bool {
        let (Totp::Enabled { secret } | Totp::Pending { secret }) = self else {
            return false;
        };
        let Some(key) = base32::decode(base32::Alphabet::RFC4648 { padding: false }, secret)
        else {
            return false;
        };
        let seconds: u64 = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let step = totp_lite::DEFAULT_STEP;
        let mut matched = false;
        for at in [seconds.saturating_sub(step), seconds, seconds + step] {
            let expected = totp_lite::totp_custom::<totp_lite::Sha1>(step, 6, &key, at);
            if expected.len() == code.len() {
                let difference = expected
                    .bytes()
                    .zip(code.bytes())
                    .fold(0u8, |acc, (a, b)| acc | (a ^ b));
                matched |= difference == 0;
            }
        }
        matched
    }

    // Generate a TOTP code from secret
    pub fn generate_code(&self) -> Result<String> {
        if let Totp::Enabled { secret } | Totp::Pending { secret } = &self {
            let seconds: u64 = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_secs();

            Ok(totp_lite::totp_custom::<totp_lite::Sha1>(
                totp_lite::DEFAULT_STEP,
                6,
                &base32::decode(base32::Alphabet::RFC4648 { padding: false }, secret)
                    .expect("valid base32 secret"),
                seconds,
            ))
        } else {
            Err(create_error!(OperationFailed))
        }
    }
}

impl Lockout {
    /// Failed attempts older than this are forgotten
    pub const FORGET_AFTER_HOURS: i64 = 1;

    /// Whether the lock is running at `now`
    pub fn is_locked_at(&self, now: Timestamp) -> bool {
        self.expiry.is_some_and(|expiry| expiry > now)
    }

    /// The lockout after one more failed attempt at `now`. A lock that is
    /// still running is never extended (anyone could keep a known account
    /// locked for ever), and attempts older than an hour are forgotten.
    pub fn after_failure(previous: Option<&Lockout>, now: Timestamp) -> Lockout {
        let forget_before = now + Duration::hours(-Self::FORGET_AFTER_HOURS);
        let (mut attempts, mut expiry) = match previous {
            Some(previous) if previous.is_locked_at(now) => return previous.clone(),
            Some(previous) => {
                let last = previous.last_attempt.or(previous.expiry);
                if last.is_some_and(|last| last < forget_before) {
                    (0, None)
                } else {
                    (previous.attempts, previous.expiry)
                }
            }
            None => (0, None),
        };
        attempts += 1;
        expiry = match attempts {
            ..=2 => expiry.filter(|expiry| *expiry > now),
            3 => Some(now + Duration::minutes(1)),
            4 => Some(now + Duration::minutes(5)),
            _ => Some(now + Duration::hours(1)),
        };
        Lockout {
            attempts,
            expiry,
            last_attempt: Some(now),
        }
    }
}

impl Account {
    /// Save model
    pub async fn save(&self, db: &Database) -> Result<()> {
        db.save_account(self).await
    }

    /// Save what the person changed themselves (password, address, age,
    /// two-step sign-in) on an account read at the start of their request.
    /// Unlike [`Account::save`] it does not write back `disabled` or the
    /// deletion schedule, which a ban or the system may have changed while
    /// the request ran, and it does not bring back an erased account.
    pub async fn save_own_changes(&self, db: &Database) -> Result<()> {
        db.save_account_own_changes(self).await
    }

    /// Create a new account
    pub async fn new(
        db: &Database,
        email: String,
        plaintext_password: String,
        verify_email: bool,
    ) -> Result<Account> {
        Account::new_with_age(db, email, plaintext_password, verify_email, None).await
    }

    /// Create a new account with a declared age
    ///
    /// The age is only stored on a newly created account, never on an
    /// existing account that shares the email address.
    pub async fn new_with_age(
        db: &Database,
        email: String,
        plaintext_password: String,
        verify_email: bool,
        age: Option<AccountAge>,
    ) -> Result<Account> {
        Account::new_with_age_and_terms(db, email, plaintext_password, verify_email, age, None).await
    }

    /// Create a new account with a declared age and the terms its owner
    /// accepted at sign-up
    ///
    /// Like the age, the terms are only stored on a newly created account,
    /// never on an existing account that shares the email address.
    pub async fn new_with_age_and_terms(
        db: &Database,
        email: String,
        plaintext_password: String,
        verify_email: bool,
        age: Option<AccountAge>,
        terms: Option<TermsAcceptance>,
    ) -> Result<Account> {
        // Get a normalised representation of the user's email
        let email_normalised = normalise_email(email.clone());

        // Try to find an existing account
        if let Some(mut account) = db
            .fetch_account_by_normalised_email(&email_normalised)
            .await?
        {
            // Answer like a new sign-up, so the form does not tell whether
            // the address has an account: the password is hashed all the
            // same (the time it takes) and a mail that cannot go out is not
            // an error here (review 2026-12-06, lower 10)
            let _ = hash_password(plaintext_password).await;

            // Resend account verification or send password reset
            let sent = if let EmailVerification::Pending { .. } = &account.verification {
                account.start_email_verification(db).await
            } else {
                account.start_password_reset(db, true).await
            };
            if let Err(error) = sent {
                log::warn!("sign-up for an existing account: mail not sent: {error:?}");
            }

            Ok(account)
        } else {
            // Hash the user's password
            let password = hash_password(plaintext_password).await?;

            // Create a new account
            let mut account = Account {
                id: ulid::Ulid::new().to_string(),

                email,
                email_normalised,
                password,

                disabled: false,
                verification: EmailVerification::Verified,
                password_reset: None,
                deletion: None,
                lockout: None,

                mfa: Default::default(),
                age,
                terms,
                provisional: None,
                email_revert: None,
                passkeys: vec![],
            };

            // Send email verification
            if verify_email {
                account.start_email_verification_inner(db, true).await?;
            } else {
                account.save(db).await?;
            }

            // Create and push event
            EventV1::CreateAccount {
                account: account.clone(),
            }
            .global()
            .await;

            Ok(account)
        }
    }

    /// When this account is removed unless its e-mail is confirmed
    pub async fn confirm_by(&self) -> Option<Timestamp> {
        let hours = config().await.features.join_confirm_hours as i64;
        self.provisional
            .as_ref()
            .and_then(|provisional| provisional.since.checked_add(Duration::hours(hours)))
    }

    /// Refuse what an account may not do before its e-mail is confirmed
    /// (direct messages, another server, invites, bots, uploads). Only
    /// accounts made from an invite link are ever in that state; bots and
    /// everyone else pass.
    pub async fn assert_confirmed(db: &Database, user_id: &str) -> Result<()> {
        match db.fetch_account(user_id).await {
            Ok(account) if account.provisional.is_some() => {
                Err(create_error!(UnverifiedAccount))
            }
            _ => Ok(()),
        }
    }

    /// Remove every account made from an invite link more than `hours` ago
    /// whose e-mail is still not confirmed (crond). One that did nothing is
    /// erased entirely; one that wrote messages or made anything is deleted
    /// like any account (its messages and files go with it)
    /// and the address is gone from the record. Returns how many were due.
    pub async fn remove_unconfirmed(db: &Database, hours: i64) -> Result<usize> {
        let Some(before) = Timestamp::now_utc().checked_sub(Duration::hours(hours)) else {
            return Ok(0);
        };

        let accounts = db.fetch_provisional_accounts_before(before).await?;
        let count = accounts.len();

        for mut account in accounts {
            // an error counts as "has content", so nothing is erased by mistake
            if !db.user_has_content(&account.id).await.unwrap_or(true) {
                if let Err(error) = account.erase_completely(db).await {
                    log::warn!("Could not erase an unconfirmed account: {error:?}");
                }
                continue;
            }

            if let Ok(mut user) = db.fetch_user(&account.id).await {
                if let Err(error) = user.delete(db).await {
                    log::warn!("Could not delete the user of an unconfirmed account: {error:?}");
                    continue;
                }
            }
            account.provisional = None;
            if let Err(error) = account.mark_deleted(db).await {
                log::warn!("Could not delete an unconfirmed account: {error:?}");
            }
        }

        Ok(count)
    }

    /// Create a new session
    pub async fn create_session(&self, db: &Database, name: String) -> Result<Session> {
        let config = config().await;

        let now = Timestamp::now_utc();
        let token = nanoid!(64);
        let session = Session {
            id: ulid::Ulid::new().to_string(),
            token_hash: crate::models::hash_secret(&token),
            token,

            user_id: self.id.clone(),
            name,

            last_seen: now,
            idle_grace_until: Some(now),

            origin: Some(config.environment),
            subscription: None,
        };

        // Save to database
        db.insert_session(&session).await?;

        // Create and push event
        EventV1::CreateSession {
            session: session.clone(),
        }
        .global()
        .await;

        // A failure here must not cost the person their sign-in: the next
        // sign-in closes what this one could not
        if let Err(error) = self
            .close_sessions_over_limit(db, &session.id, config.api.sessions.limit)
            .await
        {
            log::warn!("Could not apply the session limit: {error:?}");
        }

        Ok(session)
    }

    /// Bring this account back to `limit` sessions, closing the least
    /// recently used and never `keep`.
    ///
    /// This runs after the new session is saved and takes no lock. Of sign-ins
    /// at the same moment, the one that reads last has seen them all, so when
    /// the last of them returns the account is at the limit; until then it is
    /// over by at most the number of sign-ins in flight. Those that read
    /// earlier close the same oldest sessions, which is harmless. Bots and
    /// OAuth have their own tokens and never come here.
    async fn close_sessions_over_limit(
        &self,
        db: &Database,
        keep: &str,
        limit: usize,
    ) -> Result<()> {
        let sessions = db.fetch_sessions(&self.id).await?;

        for session in Session::over_limit(sessions, keep, limit) {
            // another sign-in may have closed it a moment ago
            if let Err(error) = session.delete(db).await {
                log::warn!("Could not close a session over the limit: {error:?}");
            }
        }

        Ok(())
    }

    /// Send account verification email
    pub async fn start_email_verification(&mut self, db: &Database) -> Result<()> {
        self.start_email_verification_inner(db, false).await
    }

    /// `create`: the account is not stored yet, so it is stored whole
    /// (otherwise only the fields this changes are saved)
    async fn start_email_verification_inner(&mut self, db: &Database, create: bool) -> Result<()> {
        let config = config().await;

        if !config.api.smtp.host.is_empty() {
            let token = nanoid!(32);
            let mail = mail_for(db, &self.id, "verify")
                .await
                .var("email", self.email.clone())
                .button_url(format!("{}/login/verify/{}", config.hosts.app, token))
                .token(&token);
            send_required(self.email.clone(), mail).await?;

            self.verification = EmailVerification::Pending {
                token: hash_one_time_secret(&token),
                expiry: Timestamp::now_utc()
                    .checked_add(Duration::seconds(
                        config.api.smtp.expiry.expire_verification,
                    ))
                    .unwrap(),
            };
        } else {
            self.verification = EmailVerification::Verified;
        }

        if create {
            self.save(db).await
        } else {
            self.save_own_changes(db).await
        }
    }

    /// Send account verification to new email
    pub async fn start_email_move(&mut self, db: &Database, new_email: String) -> Result<()> {
        // This method should and will never be called on an unverified account,
        // but just validate this just in case.
        if let EmailVerification::Pending { .. } = self.verification {
            return Err(create_error!(UnverifiedAccount));
        }

        let config = config().await;

        if !config.api.smtp.host.is_empty() {
            let token = nanoid!(32);
            let mail = mail_for(db, &self.id, "email-change")
                .await
                .var("email", new_email.clone())
                .var("hours", EMAIL_REVERT_HOURS.to_string())
                .button_url(format!("{}/login/verify/{}", config.hosts.app, token))
                .token(&token);
            send_required(new_email.clone(), mail).await?;

            self.verification = EmailVerification::Moving {
                new_email,
                token: hash_one_time_secret(&token),
                expiry: Timestamp::now_utc()
                    .checked_add(Duration::seconds(
                        config.api.smtp.expiry.expire_verification,
                    ))
                    .unwrap(),
            };
        } else {
            self.email_normalised = normalise_email(new_email.clone());
            self.email = new_email;
        }

        self.save_own_changes(db).await
    }

    /// After an e-mail change was confirmed: the token of a link for the old
    /// address that undoes it. While an earlier change can still be undone,
    /// that one is kept and there is no new link (`None`): whoever changes
    /// the address again must not replace the owner's link.
    pub fn offer_email_revert(&mut self, old_email: &str) -> Option<String> {
        let now = Timestamp::now_utc();
        if self
            .email_revert
            .as_ref()
            .is_some_and(|revert| revert.expiry > now)
        {
            return None;
        }
        let token = nanoid!(32);
        self.email_revert = Some(EmailRevert {
            old_email: old_email.to_string(),
            token: hash_one_time_secret(&token),
            expiry: now
                .checked_add(Duration::hours(EMAIL_REVERT_HOURS))
                .unwrap(),
            mfa_before: Some(mfa_fingerprint(&self.mfa)),
            passkeys_before: Some(self.passkeys.iter().map(|p| p.id.clone()).collect()),
        });
        Some(token)
    }

    /// "This wasn't me": the old address takes the account back. Its
    /// address is restored, every session ends, the password stops working
    /// and a password reset goes to the restored address. Two-factor sign-in
    /// and passkeys the account had before the change stay (the old mailbox
    /// alone must never be enough to take an account that had them); what
    /// was added after the change is removed (whoever changed it may have set
    /// their own). Refused when the link is wrong or old, already used, or
    /// another account uses that address by now.
    pub async fn revert_email(&mut self, db: &Database, token: &str) -> Result<()> {
        let Some(revert) = self.email_revert.clone() else {
            return Err(create_error!(InvalidToken));
        };
        if revert.expiry <= Timestamp::now_utc() || revert.token != hash_one_time_secret(token) {
            return Err(create_error!(InvalidToken));
        }
        let normalised = normalise_email(revert.old_email.clone());
        if let Some(other) = db.fetch_account_by_normalised_email(&normalised).await? {
            if other.id != self.id {
                return Err(create_error!(InvalidOperation));
            }
        }
        // one use, even for two requests at once
        if !db
            .take_account_token(&self.id, AccountToken::EmailRevert, &revert.token)
            .await?
        {
            return Err(create_error!(InvalidToken));
        }

        self.email = revert.old_email;
        self.email_normalised = normalised;
        self.verification = EmailVerification::Verified;
        self.email_revert = None;
        // keep the owner's own two-factor setup; drop one set up since (a
        // link from before this check has no record: drop it, as before)
        if revert.mfa_before.as_deref() != Some(mfa_fingerprint(&self.mfa).as_str()) {
            self.mfa = Default::default();
        }
        match &revert.passkeys_before {
            Some(before) => self.passkeys.retain(|passkey| before.contains(&passkey.id)),
            None => self.passkeys.clear(),
        }
        // whoever changed the address knew the password: it stops working,
        // only the reset link sent below sets a new one
        self.password = hash_password(nanoid!(64)).await?;
        self.password_reset = None;
        self.lockout = None;
        self.save(db).await?;
        self.delete_all_sessions(db, None).await?;

        // without mail there was no link to follow; the reset is best effort
        // the plain reset mail ("reset-existing" is about a sign-up attempt)
        if let Err(err) = self.start_password_reset(db, false).await {
            log::warn!("email revert of {}: no reset mail: {err:?}", self.id);
        }
        Ok(())
    }

    /// Send password reset email
    pub async fn start_password_reset(
        &mut self,
        db: &Database,
        existing_account: bool,
    ) -> Result<()> {
        let config = config().await;

        if !config.api.smtp.host.is_empty() {
            let key = if existing_account { "reset-existing" } else { "reset" };

            let token = nanoid!(32);
            let mail = mail_for(db, &self.id, key)
                .await
                .button_url(format!("{}/login/reset/{}", config.hosts.app, token))
                .token(&token);
            send_required(self.email.clone(), mail).await?;

            self.password_reset = Some(PasswordReset {
                token: hash_one_time_secret(&token),
                expiry: Timestamp::now_utc()
                    .checked_add(Duration::seconds(
                        config.api.smtp.expiry.expire_password_reset,
                    ))
                    .unwrap(),
            });
        } else {
            return Err(create_error!(OperationFailed));
        }

        self.save_own_changes(db).await
    }

    /// Begin account deletion process by sending confirmation email
    ///
    /// If email verification is not on, the account will be marked for deletion instantly
    pub async fn start_account_deletion(&mut self, db: &Database) -> Result<()> {
        let config = config().await;

        if !config.api.smtp.host.is_empty() {
            let token = nanoid!(32);
            let mail = mail_for(db, &self.id, "deletion-confirm")
                .await
                .var("contact", ACCOUNT_CONTACT_EMAIL)
                // the web app routes it under /login (mount.tsx: loginRoutes); the old
                // template's {app}/delete/ led nowhere
                .button_url(format!("{}/login/delete/{}", config.hosts.app, token))
                .token(&token);
            send_required(self.email.clone(), mail).await?;

            self.deletion = Some(DeletionInfo::WaitingForVerification {
                token: hash_one_time_secret(&token),
                expiry: Timestamp::now_utc()
                    .checked_add(Duration::seconds(
                        config.api.smtp.expiry.expire_account_deletion,
                    ))
                    .unwrap(),
            });

            self.save(db).await
        } else {
            self.schedule_deletion(db).await
        }
    }

    /// Does the work of checking a password against a hash nobody knows
    /// the password of, so an unknown e-mail takes as long as a wrong password
    pub fn spend_password_check_time(plaintext_password: &str) {
        static DUMMY_HASH: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
            let salt: [u8; 16] = rand::random();
            let secret: [u8; 32] = rand::random();
            argon2::hash_encoded(&secret, &salt, &argon2::Config::default()).unwrap_or_default()
        });
        let _ = argon2::verify_encoded(&DUMMY_HASH, plaintext_password.as_bytes());
    }

    /// Verify a user's password is correct. A malformed hash counts as a
    /// wrong password (no user enumeration).
    pub async fn verify_password(&self, plaintext_password: &str) -> Result<()> {
        let sealer = crate::util::sealed::sealer().await?;
        if crate::util::password::verify_password_with(&sealer, &self.password, plaintext_password) {
            Ok(())
        } else {
            Err(create_error!(InvalidCredentials))
        }
    }

    /// The password again, asked of somebody who is signed in. Wrong ones are
    /// counted per account (five in fifteen minutes, then a pause), so a
    /// session in the wrong hands is no way to find the password out. Counted
    /// apart from the two-factor answers: a right password must not clear those.
    pub async fn confirm_password(&self, plaintext_password: &str) -> Result<()> {
        use crate::util::mfa_limit::{clear_mfa_failures, reserve_mfa_attempt};
        let counted = format!("password:{}", self.id);
        if !reserve_mfa_attempt(&counted).await {
            return Err(create_error!(LockedOut));
        }
        self.verify_password(plaintext_password).await?;
        clear_mfa_failures(&counted).await;
        Ok(())
    }

    /// After a right password: a hash from before the pepper is made again
    /// with it (0024). Saved by the caller's next save, or here.
    pub async fn upgrade_password_hash(&mut self, db: &Database, plaintext_password: &str) -> Result<()> {
        if crate::util::password::needs_rehash(&self.password) {
            self.password = hash_password(plaintext_password.to_string()).await?;
            db.save_account_own_changes(self).await?;
        }
        Ok(())
    }

    /// Validate an MFA response
    pub async fn consume_mfa_response(
        &mut self,
        db: &Database,
        response: v0::MFAResponse,
        ticket: Option<&mut MFATicket>,
    ) -> Result<()> {
        let allowed_methods = self.mfa.get_methods();

        match response {
            v0::MFAResponse::Password { password } => {
                if allowed_methods.contains(&MFAMethod::Password) {
                    self.verify_password(&password).await
                } else {
                    Err(create_error!(DisallowedMFAMethod))
                }
            }
            v0::MFAResponse::Totp { totp_code } => {
                // the digits count, not the spaces around or between them
                let totp_code = normalise_totp_code(&totp_code);
                if allowed_methods.contains(&MFAMethod::Totp) {
                    if let Totp::Enabled { .. } = &self.mfa.totp_token {
                        if let Some(ticket) = ticket.as_ref().filter(|ticket| ticket.attempts >= 3) {
                            db.delete_ticket(&ticket.id).await.ok();
                            return Err(create_error!(InvalidToken));
                        }

                        // A try is taken in the database before the code is
                        // looked at, so requests at once (which all read the
                        // ticket with no tries used) share its three tries
                        let mut tries = 0;
                        if let Some(ticket) = ticket.as_ref() {
                            tries = db.take_ticket_attempt(&ticket.id).await?;
                            if tries > 3 {
                                db.delete_ticket(&ticket.id).await.ok();
                                return Err(create_error!(InvalidToken));
                            }
                        }

                        // The code of the moment the ticket was made, or one
                        // the secret accepts now; either works once for the
                        // account, across tickets and sign-ins
                        let known = match ticket.as_ref() {
                            Some(ticket) => ticket.issued_with_totp_code(&totp_code).await,
                            None => false,
                        };
                        if (known || self.mfa.totp_token.accepts_code(&totp_code))
                            && claim_totp_code(&self.id, &totp_code).await
                        {
                            if let Some(ticket) = ticket {
                                db.delete_ticket(&ticket.id).await?;
                            }
                            Ok(())
                        } else {
                            if let Some(ticket) = ticket {
                                ticket.attempts = tries;
                                if tries >= 3 {
                                    db.delete_ticket(&ticket.id).await.ok();
                                }
                            }
                            Err(create_error!(InvalidToken))
                        }
                    } else {
                        unreachable!()
                    }
                } else {
                    Err(create_error!(DisallowedMFAMethod))
                }
            }
            v0::MFAResponse::Recovery { recovery_code } => {
                if allowed_methods.contains(&MFAMethod::Recovery) {
                    // only hashes are stored: a code still in plain text
                    // (before migration 103) never matches
                    let wanted = hash_one_time_secret(&recovery_code.trim().to_lowercase());
                    if let Some(index) = self
                        .mfa
                        .recovery_codes
                        .iter()
                        .position(|stored| crate::same_token_hash(stored, &wanted))
                    {
                        // a sign-in ticket answered with a code is used
                        // up, as with an authenticator code (a second
                        // request with it finds it gone, and its code is
                        // kept)
                        if let Some(ticket) = ticket {
                            db.delete_ticket(&ticket.id).await?;
                        }
                        // taken out in one step in the database: of two
                        // requests at once with the same code, one wins
                        let stored = self.mfa.recovery_codes[index].clone();
                        let taken = db.take_recovery_code(&self.id, &stored).await?;
                        self.mfa.recovery_codes.retain(|code| code != &stored);
                        if taken {
                            Ok(())
                        } else {
                            Err(create_error!(InvalidToken))
                        }
                    } else {
                        Err(create_error!(InvalidToken))
                    }
                } else {
                    Err(create_error!(DisallowedMFAMethod))
                }
            }
        }
    }

    /// Delete all sessions for an account, and revoke the tokens apps got
    /// through "Sign in with Zrzur" (OAuth): every caller is a security
    /// event (a new or reset password, "sign out everywhere", a closed,
    /// suspended or deleted account), after which an app must ask again
    /// (review 2026-12-06, M4). The apps stay authorised; their next token
    /// needs the person again.
    pub async fn delete_all_sessions(
        &self,
        db: &Database,
        exclude_session_id: Option<String>,
    ) -> Result<()> {
        db.delete_all_sessions(&self.id, exclude_session_id.clone())
            .await?;
        // their end-to-end encryption devices go with them (proposal 0023)
        db.delete_e2ee_devices_of(&self.id, exclude_session_id.as_deref())
            .await?;
        db.revoke_all_oauth_tokens(&self.id).await?;

        // Create and push event
        EventV1::DeleteAllSessions {
            user_id: self.id.clone(),
            exclude_session_id,
        }
        .p(self.id.clone())
        .await;

        Ok(())
    }

    /// Disable an account
    pub async fn disable(&mut self, db: &Database) -> Result<()> {
        self.disabled = true;
        self.delete_all_sessions(db, None).await?;
        self.save(db).await?;
        // a call needs no session once it runs: it ends too, and those of
        // their bots
        #[cfg(feature = "voice")]
        Box::pin(crate::voice::end_calls_of_account(db, &self.id)).await;
        Ok(())
    }

    /// Schedule an account for deletion
    pub async fn schedule_deletion(&mut self, db: &Database) -> Result<()> {
        self.schedule_deletion_for(db, None).await
    }

    /// Schedule an account for deletion, asked for by `requested_by` (a
    /// staff member) or the person themselves (`None`); remembers whether
    /// the account was disabled already, so a cancelled staff request
    /// restores exactly that
    pub async fn schedule_deletion_for(
        &mut self,
        db: &Database,
        requested_by: Option<String>,
    ) -> Result<()> {
        self.deletion = Some(DeletionInfo::Scheduled {
            after: Timestamp::now_utc()
                .checked_add(Duration::days(ACCOUNT_DELETION_GRACE_DAYS))
                .unwrap(),
            requested_by,
            disabled_before: self.disabled,
        });

        self.disable(db).await
    }

    /// Removes all information from the account and marks it as fully deleted
    ///
    /// Besides the email, this clears everything that identifies the person or
    /// lets someone sign in: the password hash, MFA secrets and recovery codes,
    /// the declared age (birth month and the age-change log), pending tokens,
    /// sessions (which carry the push subscriptions) and any data export. Their
    /// designs and the files of those go too.
    pub async fn mark_deleted(&mut self, db: &Database) -> Result<()> {
        // Clean up first and mark the account Deleted last: if a step fails,
        // the account stays Scheduled and crond tries again the next hour
        // Sessions hold the push subscriptions, so this removes those too
        self.delete_all_sessions(db, None).await?;
        // staff sign-ins (console and desk) of this person
        db.delete_staff_sessions_for_user(&self.id).await?;
        db.remove_data_exports_for_user(&self.id).await?;
        crate::erase_community_items_of(db, &self.id).await?;
        // linked accounts (Steam) and their copies
        db.delete_linked_accounts(&self.id).await?;
        db.delete_discord_member_roles_of(&self.id).await?;
        // the servers they moved over from Discord: the record, not the server
        db.delete_discord_moves_of(&self.id).await?;
        // their private saved list and their reminders
        db.delete_saved_messages_of(&self.id).await?;
        db.delete_reminders_of(&self.id).await?;
        db.delete_scheduled_messages_of(&self.id).await?;
        // their private notes about others, and others' notes about them
        db.delete_user_notes_of(&self.id).await?;
        // what they allowed activities of bots, and their places as testers
        db.forget_room_app_person(&self.id).await?;
        // badge program applications, their evidence and reviews (legal BV-09)
        crate::erase_applications_of(db, &self.id).await?;
        // clips and episodes they saved or whose voice is in them
        crate::erase_voice_captures_of(db, &self.id).await?;

        self.email = format!("Deleted User {}", &self.id);
        self.email_normalised = format!("Deleted User {}", &self.id);
        self.password = String::new();
        self.mfa = Default::default();
        self.age = None;
        self.password_reset = None;
        self.lockout = None;
        self.verification = EmailVerification::Verified;
        self.disabled = true;
        self.deletion = Some(DeletionInfo::Deleted);

        self.save(db).await?;
        // `save` does not unset fields that are now empty (age, MFA, ...)
        db.scrub_account(&self.id).await?;

        Ok(())
    }

    /// Whether this is a genuinely new account: created less than a day ago,
    /// owns no servers or bots, has sent no messages. Only such an account may
    /// be removed at once when its first age statement is under the minimum.
    pub async fn is_new_and_empty(&self, db: &Database) -> bool {
        let created = ulid::Ulid::from_string(&self.id)
            .map(|u| u.timestamp_ms() as i64)
            .unwrap_or(0);
        let now = Timestamp::now_utc()
            .duration_since(Timestamp::UNIX_EPOCH)
            .whole_milliseconds() as i64;
        if now - created > NEW_ACCOUNT_HOURS * 3_600_000 {
            return false;
        }
        // anything at all (a server, a bot, a message) means it is not empty;
        // an error counts as "not empty" so nothing is removed by mistake
        !db.user_has_content(&self.id).await.unwrap_or(true)
    }

    /// Remove everything created for a person who turned out to be under the
    /// minimum age: the account (email, password hash, MFA, tokens), the user,
    /// its settings, sessions, push subscriptions and any data export. Only
    /// for a new, empty account (see `is_new_and_empty`).
    ///
    /// The account document goes first, so no session works any more; the
    /// rest is best effort and logged. `save_account` creates a missing
    /// account, so a request from the same person that saves the account at
    /// the very same moment could bring it back; the document is removed
    /// again at the end to make that window small. Nothing is kept on the
    /// server. Designs go first and a failure stops here: without the account
    /// document nothing would try again.
    pub async fn erase_completely(&mut self, db: &Database) -> Result<()> {
        crate::erase_community_items_of(db, &self.id).await?;
        db.delete_linked_accounts(&self.id).await?;
        db.delete_saved_messages_of(&self.id).await?;
        db.delete_reminders_of(&self.id).await?;
        db.delete_scheduled_messages_of(&self.id).await?;
        db.delete_user_notes_of(&self.id).await?;
        // what they allowed activities of bots, and their places as testers
        db.forget_room_app_person(&self.id).await?;
        crate::erase_voice_captures_of(db, &self.id).await?;
        db.remove_account(&self.id).await?;
        if let Err(error) = db.delete_staff_sessions_for_user(&self.id).await {
            log::warn!("Account erase: could not remove the staff sessions: {error:?}");
        }

        if let Err(error) = self.delete_all_sessions(db, None).await {
            log::warn!("Account erase: could not remove the sessions: {error:?}");
        }
        if let Ok(mut user) = db.fetch_user(&self.id).await {
            if let Err(error) = user.delete(db).await {
                log::warn!("Account erase: could not remove the user: {error:?}");
            }
            if let Err(error) = db.delete_user(&self.id).await {
                log::warn!("Account erase: could not remove the user: {error:?}");
            }
        }
        if let Err(error) = db.delete_user_settings(&self.id).await {
            log::warn!("Account erase: could not remove the settings: {error:?}");
        }
        db.remove_data_exports_for_user(&self.id).await.ok();
        // again, in case a request in flight saved it in the meantime
        db.remove_account(&self.id).await
    }
}

#[cfg(test)]
mod totp_tests {
    use super::Totp;

    const SECRET: &str = "JBSWY3DPEHPK3PXPJBSWY3DPEHPK3PXP";

    fn code_at(seconds: u64) -> String {
        let key = base32::decode(base32::Alphabet::RFC4648 { padding: false }, SECRET).unwrap();
        totp_lite::totp_custom::<totp_lite::Sha1>(totp_lite::DEFAULT_STEP, 6, &key, seconds)
    }

    fn now() -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs()
    }

    #[test]
    fn a_code_from_the_step_before_or_after_is_accepted() {
        let totp = Totp::Enabled {
            secret: SECRET.to_string(),
        };
        // a phone a little behind or ahead, or a code typed at the boundary
        assert!(totp.accepts_code(&code_at(now())));
        assert!(totp.accepts_code(&code_at(now() - 30)));
        assert!(totp.accepts_code(&code_at(now() + 30)));
        // older codes stay refused
        assert!(!totp.accepts_code(&code_at(now() - 90)));
        assert!(!totp.accepts_code("000000x"));
        assert!(!Totp::Disabled.accepts_code(&code_at(now())));
    }

    #[test]
    fn spaces_and_line_breaks_are_not_part_of_a_code() {
        assert_eq!(super::normalise_totp_code("123 456"), "123456");
        assert_eq!(super::normalise_totp_code(" 123456\n"), "123456");
        assert_eq!(super::normalise_totp_code("12\t34 56\r\n"), "123456");
        assert_eq!(super::normalise_totp_code("123456"), "123456");
        // only white space goes: other characters still make it a wrong code
        assert_eq!(super::normalise_totp_code("123-456"), "123-456");
        let totp = Totp::Enabled {
            secret: SECRET.to_string(),
        };
        let code = code_at(now());
        let spaced = format!("{} {}", &code[..3], &code[3..]);
        assert!(totp.accepts_code(&super::normalise_totp_code(&spaced)));
    }
}

#[cfg(test)]
mod lockout_tests {
    use super::Lockout;
    use iso8601_timestamp::{Duration, Timestamp};

    #[test]
    fn a_running_lock_is_not_extended() {
        let now = Timestamp::now_utc();
        let running = Lockout {
            attempts: 5,
            expiry: Some(now + Duration::minutes(10)),
            last_attempt: Some(now),
        };
        let later = now + Duration::minutes(1);
        let after = Lockout::after_failure(Some(&running), later);
        assert_eq!(after.attempts, 5);
        assert_eq!(after.expiry, running.expiry);
    }

    #[test]
    fn old_attempts_are_forgotten() {
        let now = Timestamp::now_utc();
        let old = Lockout {
            attempts: 9,
            expiry: Some(now + Duration::hours(-3)),
            last_attempt: Some(now + Duration::hours(-3)),
        };
        let after = Lockout::after_failure(Some(&old), now);
        assert_eq!(after.attempts, 1);
        assert_eq!(after.expiry, None);
    }

    #[test]
    fn the_third_failure_locks_for_a_minute() {
        let now = Timestamp::now_utc();
        let mut lockout = None;
        for _ in 0..3 {
            lockout = Some(Lockout::after_failure(lockout.as_ref(), now));
        }
        let lockout = lockout.unwrap();
        assert_eq!(lockout.attempts, 3);
        assert_eq!(lockout.expiry, Some(now + Duration::minutes(1)));
    }
}
