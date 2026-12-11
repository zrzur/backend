use revolt_result::Result;

use crate::{LinkedRole, LinkedRoleClaim, ReferenceDb};

use super::AbstractLinkedRoles;

#[async_trait]
impl AbstractLinkedRoles for ReferenceDb {
    async fn save_linked_role(&self, role: &LinkedRole) -> Result<()> {
        self.linked_roles.lock().await.insert(role.id.clone(), role.clone());
        Ok(())
    }

    async fn delete_linked_role(&self, server_id: &str, role_id: &str) -> Result<()> {
        self.linked_roles
            .lock()
            .await
            .remove(&LinkedRole::key(server_id, role_id));
        self.linked_role_claims
            .lock()
            .await
            .retain(|_, claim| !(claim.server_id == server_id && claim.role_id == role_id));
        Ok(())
    }

    async fn fetch_linked_roles(&self, server_id: &str) -> Result<Vec<LinkedRole>> {
        let mut list: Vec<_> = self
            .linked_roles
            .lock()
            .await
            .values()
            .filter(|role| role.server_id == server_id)
            .cloned()
            .collect();
        list.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(list)
    }

    async fn save_linked_role_claim(&self, claim: &LinkedRoleClaim) -> Result<()> {
        self.linked_role_claims
            .lock()
            .await
            .insert(claim.id.clone(), claim.clone());
        Ok(())
    }

    async fn delete_linked_role_claim(&self, server_id: &str, role_id: &str, user_id: &str) -> Result<()> {
        self.linked_role_claims
            .lock()
            .await
            .remove(&LinkedRoleClaim::key(server_id, role_id, user_id));
        Ok(())
    }

    async fn fetch_linked_role_claims(&self, user_id: &str, service: &str) -> Result<Vec<LinkedRoleClaim>> {
        Ok(self
            .linked_role_claims
            .lock()
            .await
            .values()
            .filter(|claim| claim.user_id == user_id && claim.service == service)
            .cloned()
            .collect())
    }
}
