use revolt_result::Result;

use crate::{LinkedRole, LinkedRoleClaim};

#[cfg(feature = "mongodb")]
mod mongodb;
mod reference;

#[async_trait]
pub trait AbstractLinkedRoles: Sync + Send {
    async fn save_linked_role(&self, role: &LinkedRole) -> Result<()>;

    /// Remove a linked role and every claim on it
    async fn delete_linked_role(&self, server_id: &str, role_id: &str) -> Result<()>;

    async fn fetch_linked_roles(&self, server_id: &str) -> Result<Vec<LinkedRole>>;

    async fn save_linked_role_claim(&self, claim: &LinkedRoleClaim) -> Result<()>;

    async fn delete_linked_role_claim(&self, server_id: &str, role_id: &str, user_id: &str) -> Result<()>;

    /// The roles a person took through one service, on every server
    async fn fetch_linked_role_claims(&self, user_id: &str, service: &str) -> Result<Vec<LinkedRoleClaim>>;
}
