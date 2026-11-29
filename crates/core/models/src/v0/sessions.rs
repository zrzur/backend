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
        /// `Banned` or `Suspended` (a closed account without either: `Disabled`)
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