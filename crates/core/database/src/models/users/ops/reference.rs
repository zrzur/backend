use revolt_result::Result;

use crate::{FieldsUser, PartialUser, RelationshipStatus, User};
use crate::{ReferenceDb, Relationship};

use super::AbstractUsers;

#[async_trait]
impl AbstractUsers for ReferenceDb {
    /// Insert a new user into the database
    async fn insert_user(&self, user: &User) -> Result<()> {
        let mut users = self.users.lock().await;
        if users.contains_key(&user.id) {
            Err(create_database_error!("insert", "user"))
        } else {
            users.insert(user.id.to_string(), user.clone());
            Ok(())
        }
    }

    /// Fetch a user from the database
    async fn fetch_user(&self, id: &str) -> Result<User> {
        let users = self.users.lock().await;
        users
            .get(id)
            .cloned()
            .ok_or_else(|| create_error!(NotFound))
    }

    /// Fetch a user from the database by their username
    async fn fetch_user_by_username(&self, username: &str, discriminator: &str) -> Result<User> {
        let users = self.users.lock().await;
        let lowercase = username.to_lowercase();
        users
            .values()
            .find(|user| {
                user.username.to_lowercase() == lowercase && user.discriminator == discriminator
            })
            .cloned()
            .ok_or_else(|| create_error!(NotFound))
    }

    /// Fetch multiple users by their ids
    async fn fetch_users_without_badge(
        &self,
        after: Option<&str>,
        before: &str,
        bit: u32,
        limit: usize,
    ) -> Result<Vec<User>> {
        let mut found: Vec<User> = self
            .users
            .lock()
            .await
            .values()
            .filter(|user| {
                user.id.as_str() < before
                    && after.is_none_or(|after| user.id.as_str() > after)
                    && user.bot.is_none()
                    && user.badges.unwrap_or_default() as u32 & bit == 0
            })
            .cloned()
            .collect();
        found.sort_by(|a, b| a.id.cmp(&b.id));
        found.truncate(limit);
        Ok(found)
    }

    async fn fetch_users<'a>(&self, ids: &'a [String]) -> Result<Vec<User>> {
        let users = self.users.lock().await;
        ids.iter()
            .map(|id| {
                users
                    .get(id)
                    .cloned()
                    .ok_or_else(|| create_error!(NotFound))
            })
            .collect()
    }

    /// Fetch the users wearing a server's tag
    async fn fetch_users_wearing_server_tag(&self, server: &str) -> Result<Vec<User>> {
        Ok(self
            .users
            .lock()
            .await
            .values()
            .filter(|user| user.server_tag.as_ref().is_some_and(|tag| tag.server == server))
            .cloned()
            .collect())
    }

    /// Fetch all discriminators in use for a username
    async fn fetch_discriminators_in_use(&self, username: &str) -> Result<Vec<String>> {
        let users = self.users.lock().await;
        let lowercase = username.to_lowercase();
        Ok(users
            .values()
            .filter(|user| user.username.to_lowercase() == lowercase)
            .map(|user| &user.discriminator)
            .cloned()
            .collect())
    }

    /// The people (not bots) who hold a username in any capitals
    async fn fetch_people_with_username(&self, username: &str) -> Result<Vec<(String, String)>> {
        let users = self.users.lock().await;
        let lowercase = username.to_lowercase();
        Ok(users
            .values()
            .filter(|user| user.bot.is_none() && user.username.to_lowercase() == lowercase)
            .map(|user| (user.id.clone(), user.discriminator.clone()))
            .collect())
    }

    /// Fetch ids of users that both users are friends with
    async fn fetch_mutual_user_ids(&self, user_a: &str, user_b: &str) -> Result<Vec<String>> {
        let is_friend = |user: &User, other: &str| {
            user.relations.as_ref().is_some_and(|relations| {
                relations
                    .iter()
                    .any(|r| r.id == other && r.status == RelationshipStatus::Friend)
            })
        };
        let users = self.users.lock().await;
        Ok(users
            .values()
            .filter(|user| is_friend(user, user_a) && is_friend(user, user_b))
            .map(|user| user.id.clone())
            .collect())
    }

    /// Fetch ids of channels that both users are in
    async fn fetch_mutual_channel_ids(&self, user_a: &str, user_b: &str) -> Result<Vec<String>> {
        let channels = self.channels.lock().await;
        Ok(channels
            .values()
            .filter_map(|channel| match channel {
                crate::Channel::Group { id, recipients, .. }
                | crate::Channel::DirectMessage { id, recipients, .. }
                    if recipients.iter().any(|r| r == user_a)
                        && recipients.iter().any(|r| r == user_b) =>
                {
                    Some(id.clone())
                }
                _ => None,
            })
            .collect())
    }

    /// Fetch ids of servers that both users share
    async fn fetch_mutual_server_ids(&self, user_a: &str, user_b: &str) -> Result<Vec<String>> {
        let members = self.server_members.lock().await;
        let servers_of = |user: &str| -> std::collections::HashSet<String> {
            members
                .keys()
                .filter(|key| key.user == user)
                .map(|key| key.server.clone())
                .collect()
        };
        let a = servers_of(user_a);
        Ok(servers_of(user_b).into_iter().filter(|s| a.contains(s)).collect())
    }

    /// Update a user by their id given some data
    async fn update_user(
        &self,
        id: &str,
        partial: &PartialUser,
        remove: Vec<FieldsUser>,
    ) -> Result<()> {
        let mut users = self.users.lock().await;
        if let Some(user) = users.get_mut(id) {
            for field in remove {
                #[allow(clippy::disallowed_methods)]
                user.remove_field(&field);
            }

            user.apply_options(partial.clone());
            Ok(())
        } else {
            Err(create_error!(NotFound))
        }
    }

    /// Clear status texts whose expiry has passed
    async fn fetch_expired_status_ids(
        &self,
        now: iso8601_timestamp::Timestamp,
        limit: i64,
    ) -> Result<Vec<String>> {
        let users = self.users.lock().await;
        Ok(users
            .values()
            .filter(|user| {
                user.status
                    .as_ref()
                    .is_some_and(|status| status.expires_at.is_some_and(|at| at <= now))
            })
            .map(|user| user.id.clone())
            .take(limit.max(0) as usize)
            .collect())
    }

    async fn clear_expired_status(
        &self,
        id: &str,
        now: iso8601_timestamp::Timestamp,
    ) -> Result<bool> {
        let mut users = self.users.lock().await;
        let Some(status) = users.get_mut(id).and_then(|user| user.status.as_mut()) else {
            return Ok(false);
        };
        if !status.expires_at.is_some_and(|at| at <= now) {
            return Ok(false);
        }
        status.text = None;
        status.emoji = None;
        status.expires_at = None;
        Ok(true)
    }

    /// Set relationship with another user
    ///
    /// This should use pull_relationship if relationship is None or User.
    async fn set_relationship(
        &self,
        user_id: &str,
        target_id: &str,
        relationship: &RelationshipStatus,
    ) -> Result<()> {
        if let RelationshipStatus::User | RelationshipStatus::None = &relationship {
            self.pull_relationship(user_id, target_id).await
        } else {
            let mut users = self.users.lock().await;
            let user = users
                .get_mut(user_id)
                .ok_or_else(|| create_error!(NotFound))?;

            let relation = Relationship {
                id: target_id.to_string(),
                status: relationship.clone(),
                spam: false,
            };

            if let Some(relations) = &mut user.relations {
                relations.retain(|relation| relation.id != target_id);
                relations.push(relation);
            } else {
                user.relations = Some(vec![relation]);
            }

            Ok(())
        }
    }

    /// Remove relationship with another user
    async fn pull_relationship(&self, user_id: &str, target_id: &str) -> Result<()> {
        let mut users = self.users.lock().await;
        let user = users
            .get_mut(user_id)
            .ok_or_else(|| create_error!(NotFound))?;

        if let Some(relations) = &mut user.relations {
            relations.retain(|relation| relation.id != target_id);
        }

        Ok(())
    }

    async fn mark_friend_request_spam(&self, user_id: &str, target_id: &str) -> Result<()> {
        let mut users = self.users.lock().await;
        let user = users
            .get_mut(user_id)
            .ok_or_else(|| create_error!(NotFound))?;
        if let Some(relation) = user.relations.iter_mut().flatten().find(|relation| {
            relation.id == target_id && relation.status == RelationshipStatus::Incoming
        }) {
            relation.spam = true;
        }
        Ok(())
    }

    async fn add_ignored_user(&self, user_id: &str, target_id: &str) -> Result<()> {
        let mut users = self.users.lock().await;
        let user = users
            .get_mut(user_id)
            .ok_or_else(|| create_error!(NotFound))?;
        let ignored = user.ignored.get_or_insert_with(Vec::new);
        if !ignored.iter().any(|id| id == target_id) {
            ignored.push(target_id.to_string());
        }
        Ok(())
    }

    async fn remove_ignored_user(&self, user_id: &str, target_id: &str) -> Result<()> {
        let mut users = self.users.lock().await;
        let user = users
            .get_mut(user_id)
            .ok_or_else(|| create_error!(NotFound))?;
        if let Some(ignored) = &mut user.ignored {
            ignored.retain(|id| id != target_id);
        }
        Ok(())
    }

    async fn fetch_ignorers_of(&self, target_id: &str, among: &[String]) -> Result<Vec<String>> {
        let users = self.users.lock().await;
        Ok(among
            .iter()
            .filter(|id| {
                users.get(id.as_str()).is_some_and(|user| {
                    user.ignored
                        .as_ref()
                        .is_some_and(|ignored| ignored.iter().any(|i| i == target_id))
                })
            })
            .cloned()
            .collect())
    }

    /// Delete a user by their id
    async fn delete_user(&self, id: &str) -> Result<()> {
        let mut users = self.users.lock().await;
        if users.remove(id).is_some() {
            Ok(())
        } else {
            Err(create_error!(NotFound))
        }
    }

    /// Removes all relationships with the user from the list of users
    async fn clear_user_relationships(
        &self,
        target_id: &str,
        user_ids: Vec<String>,
    ) -> Result<()> {
        let mut users = self.users.lock().await;

        for user_id in user_ids {
            if let Some(user) = users.get_mut(&user_id) {
                if let Some(relations) = &mut user.relations {
                    relations.retain(|relation| relation.id != target_id);
                }
            }
        }

        Ok(())
    }
}
