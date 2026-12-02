//! Admin actions from the app (Trust & Safety, designs review, beta, bug
//! review) run on an ordinary sign-in plus a platform permission. A stolen
//! session alone must not be enough: whoever holds such a permission needs
//! two-factor authentication (an authenticator app) switched on.

use revolt_database::{Database, PlatformPermission, PlatformPermissions, Totp, User};
use revolt_result::{create_error, Result};

/// `Err(MfaRequired)` when the caller holds any of `area` (the permissions
/// the route acts with) but has no authenticator app switched on. Someone
/// holding none of them passes here: the route's own check refuses them
/// with `MissingPlatformPermission`, as before.
pub async fn require_admin_mfa(
    db: &Database,
    user: &User,
    perms: &PlatformPermissions,
    area: &[PlatformPermission],
) -> Result<()> {
    if !area.iter().any(|permission| perms.has(*permission)) {
        return Ok(());
    }
    require_mfa(db, user).await
}

/// `Err(MfaRequired)` unless the caller's account has an authenticator app
/// switched on (for a route whose right does not come from a permission)
pub async fn require_mfa(db: &Database, user: &User) -> Result<()> {
    let account = db.fetch_account(&user.id).await?;
    if matches!(account.mfa.totp_token, Totp::Enabled { .. }) {
        Ok(())
    } else {
        Err(create_error!(MfaRequired))
    }
}
