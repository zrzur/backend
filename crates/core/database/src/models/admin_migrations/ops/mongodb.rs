use crate::MongoDb;

use super::AbstractMigrations;

mod init;
mod scripts;

#[async_trait]
impl AbstractMigrations for MongoDb {
    #[cfg(test)]
    /// Drop the database
    async fn drop_database(&self) {
        self.db().drop().await.ok();
    }

    /// Migrate the database
    async fn migrate_database(&self) -> Result<(), ()> {
        info!("Migrating the database.");

        let list = self
            .list_database_names()
            .await
            .expect("Failed to fetch database names.");

        if !list.iter().any(|x| x == &self.1) {
            init::create_database(self).await;
        } else if self.is_new_without_setup().await {
            // On a fresh install the other services start at the same time and
            // may write first, which makes the database exist before this
            // setup ran. With no migration record and no accounts there is
            // nothing to migrate: set it up as new.
            info!("The database exists but was never set up (no migration record, no accounts): setting it up.");
            init::create_database(self).await;
        } else {
            scripts::migrate_database(self).await;
        }

        Ok(())
    }
}

impl MongoDb {
    /// No migration record and no accounts: a database another service made
    /// by writing to it before the first setup, never one holding people's data
    async fn is_new_without_setup(&self) -> bool {
        use crate::mongodb::bson::{doc, Document};

        let has_record = self
            .col::<Document>("migrations")
            .find_one(doc! {})
            .await
            .expect("Failed to fetch migration data.")
            .is_some();
        if has_record {
            return false;
        }
        let accounts = self
            .col::<Document>("accounts")
            .count_documents(doc! {})
            .await
            .expect("Failed to count accounts.");
        accounts == 0
    }
}
