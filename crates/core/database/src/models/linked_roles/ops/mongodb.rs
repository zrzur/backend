use futures::StreamExt;
use mongodb::options::ReplaceOptions;
use revolt_result::Result;

use crate::{LinkedRole, LinkedRoleClaim, MongoDb};

use super::AbstractLinkedRoles;

static ROLES: &str = "linked_roles";
static CLAIMS: &str = "linked_role_claims";

impl MongoDb {
    async fn find_linked<T>(&self, col: &'static str, filter: mongodb::bson::Document) -> Result<Vec<T>>
    where
        T: serde::de::DeserializeOwned + Send + Sync + Unpin,
    {
        let mut cursor = self
            .col::<T>(col)
            .find(filter)
            .await
            .map_err(|_| create_database_error!("find", col))?;
        let mut found = vec![];
        while let Some(item) = cursor.next().await {
            found.push(item.map_err(|_| create_database_error!("find", col))?);
        }
        Ok(found)
    }
}

#[async_trait]
impl AbstractLinkedRoles for MongoDb {
    async fn save_linked_role(&self, role: &LinkedRole) -> Result<()> {
        self.col::<LinkedRole>(ROLES)
            .replace_one(doc! { "_id": &role.id }, role)
            .with_options(ReplaceOptions::builder().upsert(true).build())
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("replace_one", ROLES))
    }

    async fn delete_linked_role(&self, server_id: &str, role_id: &str) -> Result<()> {
        self.col::<LinkedRole>(ROLES)
            .delete_one(doc! { "_id": LinkedRole::key(server_id, role_id) })
            .await
            .map_err(|_| create_database_error!("delete_one", ROLES))?;
        self.col::<LinkedRoleClaim>(CLAIMS)
            .delete_many(doc! { "server_id": server_id, "role_id": role_id })
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("delete_many", CLAIMS))
    }

    async fn fetch_linked_roles(&self, server_id: &str) -> Result<Vec<LinkedRole>> {
        self.find_linked(ROLES, doc! { "server_id": server_id }).await
    }

    async fn save_linked_role_claim(&self, claim: &LinkedRoleClaim) -> Result<()> {
        self.col::<LinkedRoleClaim>(CLAIMS)
            .replace_one(doc! { "_id": &claim.id }, claim)
            .with_options(ReplaceOptions::builder().upsert(true).build())
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("replace_one", CLAIMS))
    }

    async fn delete_linked_role_claim(&self, server_id: &str, role_id: &str, user_id: &str) -> Result<()> {
        self.col::<LinkedRoleClaim>(CLAIMS)
            .delete_one(doc! { "_id": LinkedRoleClaim::key(server_id, role_id, user_id) })
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("delete_one", CLAIMS))
    }

    async fn fetch_linked_role_claims(&self, user_id: &str, service: &str) -> Result<Vec<LinkedRoleClaim>> {
        self.find_linked(CLAIMS, doc! { "user_id": user_id, "service": service }).await
    }
}
