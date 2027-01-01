use revolt_result::Result;

use crate::ReferenceDb;
use crate::{FieldsRole, FieldsServer, PartialRole, PartialServer, Role, Server};

use super::AbstractServers;

#[async_trait]
impl AbstractServers for ReferenceDb {
    /// Insert a new server into database
    async fn insert_server(&self, server: &Server) -> Result<()> {
        let mut servers = self.servers.lock().await;
        if servers.contains_key(&server.id) {
            Err(create_database_error!("insert", "server"))
        } else {
            servers.insert(server.id.to_string(), server.clone());
            Ok(())
        }
    }

    /// Fetch a server by its id
    async fn fetch_server(&self, id: &str) -> Result<Server> {
        let servers = self.servers.lock().await;
        servers
            .get(id)
            .cloned()
            .ok_or_else(|| create_error!(NotFound))
    }

    /// Fetch a servers by their ids
    async fn fetch_servers<'a>(&self, ids: &'a [String]) -> Result<Vec<Server>> {
        let servers = self.servers.lock().await;
        ids.iter()
            .map(|id| {
                servers
                    .get(id)
                    .cloned()
                    .ok_or_else(|| create_error!(NotFound))
            })
            .collect()
    }

    async fn fetch_servers_with_vanity(&self) -> Result<Vec<Server>> {
        let servers = self.servers.lock().await;
        Ok(servers
            .values()
            .filter(|server| server.vanity_invite.is_some())
            .cloned()
            .collect())
    }

    async fn fetch_server_ids_with_perks(&self) -> Result<Vec<String>> {
        let servers = self.servers.lock().await;
        Ok(servers
            .values()
            .filter(|server| !server.perks.is_empty())
            .map(|server| server.id.clone())
            .collect())
    }

    async fn fetch_owned_servers(&self, user_id: &str) -> Result<Vec<Server>> {
        let servers = self.servers.lock().await;

        Ok(servers
            .values()
            .filter(|server| server.owner == user_id)
            .cloned()
            .collect())
    }

    /// Fetch servers listed on Discover, newest first, optionally filtered by name
    async fn fetch_discoverable_servers(
        &self,
        query: Option<&str>,
        limit: i64,
        offset: u64,
    ) -> Result<Vec<Server>> {
        let servers = self.servers.lock().await;

        let mut matching: Vec<Server> = servers
            .values()
            // as the MongoDB query: listed and open (completeness, K34, is
            // checked where Discover is shown)
            .filter(|server| {
                server.discoverable
                    && server.access.unwrap_or_default() == revolt_models::v0::ServerAccess::Open
            })
            .filter(|server| {
                query.is_none_or(|q| crate::util::arabic_fold::text_matches(&server.name, q))
            })
            .cloned()
            .collect();

        matching.sort_by(|a, b| b.id.cmp(&a.id));
        Ok(matching
            .into_iter()
            .skip(offset as usize)
            .take(limit.max(0) as usize)
            .collect())
    }

    /// Update a server with new information
    async fn update_server(
        &self,
        id: &str,
        partial: &PartialServer,
        remove: Vec<FieldsServer>,
    ) -> Result<()> {
        let mut servers = self.servers.lock().await;
        if let Some(server) = servers.get_mut(id) {
            for field in remove {
                #[allow(clippy::disallowed_methods)]
                server.remove_field(&field);
            }

            server.apply_options(partial.clone());
            Ok(())
        } else {
            Err(create_error!(NotFound))
        }
    }

    /// Delete a server by its id
    async fn delete_server(&self, id: &str) -> Result<()> {
        let Some(server) = self.servers.lock().await.remove(id) else {
            return Err(create_error!(NotFound));
        };
        // what the MongoDB driver removes with the server: its members and
        // bans, its channels and the invites to it
        self.server_members.lock().await.retain(|key, _| key.server != id);
        self.server_bans.lock().await.retain(|key, _| key.server != id);
        self.channel_invites.lock().await.retain(|_, invite| {
            !matches!(invite, crate::Invite::Server { server, .. } if server == id)
        });
        self.channel_follows
            .lock()
            .await
            .retain(|_, follow| follow.origin_server != id && follow.server != id);
        self.channel_webhooks
            .lock()
            .await
            .retain(|_, webhook| !server.channels.contains(&webhook.channel_id));
        let mut channels = self.channels.lock().await;
        for channel in &server.channels {
            channels.remove(channel);
        }
        Ok(())
    }

    /// Insert a new role into server object
    async fn insert_role(&self, server_id: &str, role: &Role) -> Result<()> {
        let mut servers = self.servers.lock().await;
        if let Some(server) = servers.get_mut(server_id) {
            server.roles.insert(role.id.clone(), role.clone());
            Ok(())
        } else {
            Err(create_error!(NotFound))
        }
    }

    /// Update an existing role on a server
    async fn update_role(
        &self,
        server_id: &str,
        role_id: &str,
        partial: &PartialRole,
        remove: Vec<FieldsRole>,
    ) -> Result<()> {
        let mut servers = self.servers.lock().await;
        if let Some(server) = servers.get_mut(server_id) {
            if let Some(role) = server.roles.get_mut(role_id) {
                for field in remove {
                    #[allow(clippy::disallowed_methods)]
                    role.remove_field(&field);
                }

                role.apply_options(partial.clone());
                Ok(())
            } else {
                Err(create_error!(NotFound))
            }
        } else {
            Err(create_error!(NotFound))
        }
    }

    /// Delete a role from a server
    ///
    /// Also updates channels and members.
    async fn delete_role(&self, server_id: &str, role_id: &str) -> Result<()> {
        let mut servers = self.servers.lock().await;
        if let Some(server) = servers.get_mut(server_id) {
            if server.roles.remove(role_id).is_some() {
                Ok(())
            } else {
                Err(create_error!(NotFound))
            }
        } else {
            Err(create_error!(NotFound))
        }
    }
}
