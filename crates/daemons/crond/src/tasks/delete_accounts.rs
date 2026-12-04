use std::time::Duration;

use revolt_database::{util::mail, Account, Database};
use revolt_result::{ErrorType, Result};
use tokio::time::sleep;

pub async fn task(db: Database, _: revolt_database::AMQP) -> Result<()> {
    loop {
        let accounts = db.fetch_accounts_due_for_deletion().await?;
        let due = accounts.len();
        let mut count = 0;

        // One account failing must not hold the others back: it stays
        // Scheduled and is tried again next hour
        for account in accounts {
            let id = account.id.clone();
            match delete_account(&db, account).await {
                Ok(()) => count += 1,
                Err(error) => {
                    log::error!("Failed to delete account {id}: {error:?}");
                    revolt_config::capture_error(&error);
                }
            }
        }

        log::info!("Deleted {count} of {due} accounts.");

        sleep(Duration::from_hours(1)).await
    }
}

/// Delete the user of an account, then mark the account itself deleted
/// and tell the person
async fn delete_account(db: &Database, mut account: Account) -> Result<()> {
    // the address and language go with the erasing: read them first
    let email = account.email.clone();
    let mut locale = None;

    match db.fetch_user(&account.id).await {
        Ok(mut user) => {
            locale = user.locale.clone();
            user.delete(db).await?
        }
        // an account whose user never was (or is already gone) is still
        // finished off
        Err(error) if matches!(error.error_type, ErrorType::NotFound) => {
            log::warn!("Account {} has no user; marking it deleted", account.id);
        }
        Err(error) => return Err(error),
    }

    account.mark_deleted(db).await?;

    mail::account::deletion_done(email, locale).await;
    Ok(())
}
