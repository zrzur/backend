use iso8601_timestamp::Timestamp;

use crate::v0::{MFAMethod, MFAResponse};

auto_derived!(
    pub struct Session {
        /// Unique Id
        #[serde(rename = "_id")]
        pub id: String,

        /// User Id
        pub user_id: String,

        /// Session token
        pub token: String,

        /// Display name
        pub name: String,

        /// When the session was last used, to within about an hour
        pub last_seen: Timestamp,

        /// Where the session is originating from
        #[serde(skip_serializing_if = "Option::is_none")]
        pub origin: Option<String>,

        /// Web Push subscription
        #[serde(skip_serializing_if = "Option::is_none")]
        pub subscription: Option<WebPushSubscription>,
    }

    /// Web Push subscription
    pub struct WebPushSubscription {
        pub endpoint: String,
        pub p256dh: String,
        pub auth: String,
    }

    /// # Edit Data
    pub struct DataEditSession {
        /// Session friendly name
        pub friendly_name: String,
    }

    /// # Media Proxy Ticket
    pub struct ProxyTicket {
        /// Value for `t` on the media proxy
        pub ticket: String,
        /// Unix time in seconds when it stops working
        pub expires_at: i64,
    }

    /// # Handoff Started
    ///
    /// A companion app (Zrzur Voice) asking to be signed in by a session the
    /// person already has. Open `code` where they are signed in; keep
    /// `secret` to yourself and claim with it.
    pub struct SessionHandoff {
        /// Public: goes in the link the person opens
        pub code: String,
        /// Known only to the app that asked; needed to claim the session
        pub secret: String,
        /// Seconds until the handoff stops working
        pub expires_in: u64,
        /// For a QR handoff: the number to show beside the code; the person
        /// picks it on their phone
        #[cfg_attr(feature = "serde", serde(default, skip_serializing_if = "Option::is_none"))]
        pub number: Option<u8>,
    }

    /// # Start Handoff
    pub struct DataSessionHandoff {
        /// Name of the session to make, shown on the Allow page
        /// (e.g. `Zrzur Voice on MacBook`)
        /// (1 to 64 characters, no direction or invisible characters).
        /// For a QR handoff only the platform: `windows`, `macos` or
        /// `linux`; the server names the session itself.
        pub name: String,
        /// A QR handoff: the Zrzur app on a computer, signed in by scanning
        /// its code with a phone. Allowed from any network, with the number
        /// it shows; a wrong number ends it.
        #[cfg_attr(feature = "serde", serde(default))]
        pub qr: bool,
    }

    /// # Handoff Request
    pub struct SessionHandoffInfo {
        /// Name of the session the app asks for
        pub name: String,
        /// Whether the app asked from the network this request comes from;
        /// only then can a plain handoff be allowed
        pub same_network: bool,
        /// For a QR handoff: three numbers, one of them shown on the
        /// computer; allow with the one the person picks
        #[cfg_attr(feature = "serde", serde(default, skip_serializing_if = "Option::is_none"))]
        pub choices: Option<Vec<u8>>,
        /// For a QR handoff: the computer's platform (`windows`, `macos`,
        /// `linux`); show your own words for it, not `name`
        #[cfg_attr(feature = "serde", serde(default, skip_serializing_if = "Option::is_none"))]
        pub platform: Option<String>,
    }

    /// # Allow Handoff
    #[derive(Default)]
    pub struct DataAllowSessionHandoff {
        /// For a QR handoff: the number the person picked
        #[cfg_attr(feature = "serde", serde(default))]
        pub number: Option<u8>,
    }

    /// # Claim Handoff
    pub struct DataClaimSessionHandoff {
        /// The secret from starting the handoff
        pub secret: String,
    }

    /// # Handoff Claim
    #[serde(tag = "result")]
    pub enum ResponseSessionHandoff {
        /// Not allowed yet: ask again in a few seconds
        Waiting,
        /// Allowed: the app's own new session
        Success(Session),
    }

    pub struct SessionInfo {
        #[serde(rename = "_id")]
        pub id: String,
        pub name: String,
        /// When the session was last used, to within about an hour
        pub last_seen: Timestamp,
    }

    /// # Login Data
    #[serde(untagged)]
    pub enum DataLogin {
        Email {
            /// Email
            email: String,
            /// Password
            password: String,
            /// Friendly name used for the session
            friendly_name: Option<String>,
            /// Captcha token. Asked for only after many wrong passwords for
            /// this address, and only when the server has a captcha set up
            /// (the answer is then `CaptchaFailed`).
            #[cfg_attr(feature = "serde", serde(default, skip_serializing_if = "Option::is_none"))]
            captcha: Option<String>,
            /// "Keep my account": cancel the account's own scheduled deletion
            /// and sign in (the answer was `Disabled` with a restriction of
            /// kind `DeletionScheduled`)
            #[cfg_attr(feature = "serde", serde(default, skip_serializing_if = "crate::if_false"))]
            keep_account: bool,
        },
        MFA {
            /// Unvalidated or authorised MFA ticket
            ///
            /// Used to resolve the correct account
            mfa_ticket: String,
            /// Valid MFA response
            ///
            /// This will take precedence over the `password` field where applicable
            mfa_response: Option<MFAResponse>,
            /// Friendly name used for the session
            friendly_name: Option<String>,
            /// "Keep my account", as for `Email`
            #[cfg_attr(feature = "serde", serde(default, skip_serializing_if = "crate::if_false"))]
            keep_account: bool,
        },
        /// Sign in with a passkey: the answer to a challenge from
        /// `POST /auth/passkey/challenge`. A passkey that checks the person
        /// (PIN, fingerprint) is both steps: no second step follows.
        Passkey {
            passkey: crate::v0::PasskeyAssertion,
            /// Friendly name used for the session
            friendly_name: Option<String>,
            /// "Keep my account", as for `Email`
            #[cfg_attr(feature = "serde", serde(default, skip_serializing_if = "crate::if_false"))]
            keep_account: bool,
        },
    }

    #[serde(tag = "result")]
    pub enum ResponseLogin {
        Success(Session),
        MFA {
            ticket: String,
            allowed_methods: Vec<MFAMethod>,
        },
        Disabled {
            user_id: String,
            /// Why the account is closed, for its owner only (they gave the
            /// password): shown in the app instead of a bare refusal
            #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
            restriction: Option<AccountRestriction>,
        },
    }

    /// The restriction on an account, as its owner sees it at sign-in
    pub struct AccountRestriction {
        /// `Banned` or `Suspended` (a closed account without either: `Disabled`);
        /// `DeletionScheduled` for an account its owner asked to delete, which
        /// signs in again with `keep_account` until `until`
        pub kind: String,
        /// When a suspension ends (ISO 8601)
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub until: Option<String>,
        /// The reason the person was given
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub reason: Option<String>,
        /// The reference to quote to support (ZR-…)
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub reference: Option<String>,
        /// The decision can still be appealed
        pub appealable: bool,
    }

);