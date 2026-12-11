use iso8601_timestamp::Timestamp;

auto_derived!(
    /// # Passkey challenge
    ///
    /// What `navigator.credentials` needs: a one-time challenge (base64url,
    /// five minutes) and the relying party id (the app's host)
    pub struct PasskeyChallenge {
        pub challenge: String,
        pub rp_id: String,
        /// For a new passkey: the account's id (user handle, base64url of
        /// the id), the name to show, and the passkeys it already has, so the
        /// same device is not added twice
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
        pub user: Option<PasskeyUser>,
        #[cfg_attr(feature = "serde", serde(default, skip_serializing_if = "Vec::is_empty"))]
        pub exclude: Vec<String>,
    }

    /// # Passkey user
    pub struct PasskeyUser {
        pub id: String,
        pub name: String,
    }

    /// # New passkey
    ///
    /// The answer of `navigator.credentials.create`, base64url
    pub struct DataPasskeyRegister {
        /// Name to give it ("Phone", "Laptop")
        pub name: String,
        pub client_data_json: String,
        /// `response.getAuthenticatorData()`
        pub authenticator_data: String,
    }

    /// # Passkey sign-in
    ///
    /// The answer of `navigator.credentials.get`, base64url
    pub struct PasskeyAssertion {
        /// Credential id (`rawId`)
        pub id: String,
        pub client_data_json: String,
        pub authenticator_data: String,
        pub signature: String,
    }

    /// # Passkey
    pub struct PasskeyInfo {
        pub id: String,
        pub name: String,
        pub created_at: Timestamp,
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
        pub last_used_at: Option<Timestamp>,
    }

    /// # Rename passkey
    pub struct DataPasskeyRename {
        pub name: String,
    }
);
