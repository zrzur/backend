use iso8601_timestamp::Timestamp;
use revolt_result::Result;

use crate::{Account, AccountToken, DataExport, ExportSource};

#[cfg(feature = "mongodb")]
mod mongodb;
mod reference;

#[async_trait]
pub trait AbstractAccounts: Sync + Send {
    /// Find account by id
    async fn fetch_account(&self, id: &str) -> Result<Account>;

    /// Of these account ids, the ones whose e-mail is confirmed (verified,
    /// or verified and moving to a new address)
    async fn fetch_verified_account_ids(&self, ids: &[String]) -> Result<std::collections::HashSet<String>>;

    /// Find account by normalised email
    async fn fetch_account_by_normalised_email(
        &self,
        normalised_email: &str,
    ) -> Result<Option<Account>>;

    /// The account a passkey belongs to (credential id, base64url)
    async fn fetch_account_by_passkey(&self, credential_id: &str) -> Result<Option<Account>>;

    /// Find account with active pending email verification
    async fn fetch_account_with_email_verification(&self, token: &str) -> Result<Account>;

    /// Find account with active password reset
    async fn fetch_account_with_password_reset(&self, token: &str) -> Result<Account>;

    /// Find account with active deletion token
    async fn fetch_account_with_deletion_token(&self, token: &str) -> Result<Account>;

    /// Find accounts which are due to be deleted
    async fn fetch_accounts_due_for_deletion(&self) -> Result<Vec<Account>>;

    /// Accounts whose deletion is scheduled (due or not), at most `limit`
    async fn fetch_accounts_scheduled_for_deletion(&self, limit: i64) -> Result<Vec<Account>>;

    /// Accounts made from an invite link before `before` whose e-mail is
    /// still not confirmed
    async fn fetch_provisional_accounts_before(&self, before: Timestamp) -> Result<Vec<Account>>;

    // Save account
    async fn save_account(&self, account: &Account) -> Result<()>;

    /// Save what the person changes themselves (password, address, age,
    /// two-step sign-in) from an account read earlier, leaving `disabled`
    /// and `deletion` as they are stored now (staff and the system set
    /// those, possibly after the account was read), and never making an
    /// account that is gone again
    async fn save_account_own_changes(&self, account: &Account) -> Result<()>;

    async fn bump_lockout_count(&self, id: &str) -> Result<Account>;

    /// Remove one recovery code (`code_hash`, exactly as stored) from the
    /// account if it is still there: whether this call removed it, so two
    /// requests at once can never both use the same code
    async fn take_recovery_code(&self, id: &str, code_hash: &str) -> Result<bool>;

    /// Use up a one-time link token (password reset, e-mail verification or
    /// "this wasn't me") if it is still the stored one (`token_hash`, exactly
    /// as stored): whether this call took it, so two requests at once can
    /// never both use the same link
    async fn take_account_token(
        &self,
        id: &str,
        kind: AccountToken,
        token_hash: &str,
    ) -> Result<bool>;

    /// Whether the person owns a server or a bot or has sent a message
    /// (stops at the first hit)
    async fn user_has_content(&self, user_id: &str) -> Result<bool>;

    /// Remove the account document itself
    async fn remove_account(&self, id: &str) -> Result<()>;

    /// Unset what a plain save leaves behind (age, MFA secrets and recovery
    /// codes, reset token) and blank the password hash
    async fn scrub_account(&self, id: &str) -> Result<()>;

    /// Unset what only the deleted person's own record held: language,
    /// privacy settings, Feather state and badges on the user document
    async fn scrub_user_fields(&self, user_id: &str) -> Result<()>;

    /// The data export request of a person
    async fn fetch_data_export(&self, user_id: &str) -> Result<Option<DataExport>>;

    /// Requests waiting for crond
    async fn fetch_pending_data_exports(&self) -> Result<Vec<DataExport>>;

    /// Exports whose link has run out
    async fn fetch_expired_data_exports(&self) -> Result<Vec<DataExport>>;

    /// Save (insert or replace) a data export request
    async fn save_data_export(&self, export: &DataExport) -> Result<()>;

    /// Store the ZIP in pieces, returning how many
    async fn save_data_export_bytes(&self, user_id: &str, bytes: &[u8]) -> Result<i32>;

    /// Read the ZIP back
    async fn fetch_data_export_bytes(&self, user_id: &str) -> Result<Vec<u8>>;

    /// Remove the request and its file
    async fn remove_data_exports_for_user(&self, user_id: &str) -> Result<()>;

    /// Records that belong to a person, for their data export
    async fn export_documents(
        &self,
        user_id: &str,
        source: ExportSource,
    ) -> Result<Vec<serde_json::Value>>;
}
