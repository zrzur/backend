use std::collections::hash_map::Entry;

use super::{AbstractChannels, ForumPostQuery};
use crate::util::ChunkedDatabaseGenerator;
use crate::ReferenceDb;
use crate::{Channel, FieldsChannel, Invite, PartialChannel, ThreadInformation};
use revolt_permissions::OverrideField;
use revolt_result::Result;

#[async_trait]
impl AbstractChannels for ReferenceDb {
    /// Insert a new channel in the database
    async fn insert_channel(&self, channel: &Channel) -> Result<()> {
        let mut channels = self.channels.lock().await;
        if let Entry::Vacant(entry) = channels.entry(channel.id().to_string()) {
            entry.insert(channel.clone());
            Ok(())
        } else {
            Err(create_database_error!("insert", "channel"))
        }
    }

    /// Fetch a channel from the database
    async fn fetch_channel(&self, channel_id: &str) -> Result<Channel> {
        let channels = self.channels.lock().await;
        channels
            .get(channel_id)
            .cloned()
            .ok_or_else(|| create_error!(NotFound))
    }

    /// Fetch all channels from the database
    async fn fetch_channels<'a>(&self, ids: &'a [String]) -> Result<Vec<Channel>> {
        let channels = self.channels.lock().await;
        ids.iter()
            .map(|id| {
                channels
                    .get(id)
                    .cloned()
                    .ok_or_else(|| create_error!(NotFound))
            })
            .collect()
    }

    async fn fetch_channels_with_member_override<'a>(
        &self,
        ids: &'a [String],
        user_id: &str,
    ) -> Result<Vec<Channel>> {
        let channels = self.channels.lock().await;
        Ok(ids
            .iter()
            .filter_map(|id| channels.get(id))
            .filter(|channel| {
                matches!(channel, Channel::TextChannel { member_permissions, .. }
                    if member_permissions.contains_key(user_id))
            })
            .cloned()
            .collect())
    }

    /// Threads of a channel, newest first
    async fn fetch_threads(
        &self,
        parent: &str,
        archived: bool,
        before: Option<&str>,
        limit: i64,
        viewer: Option<&str>,
    ) -> Result<Vec<Channel>> {
        let channels = self.channels.lock().await;
        let mut threads: Vec<Channel> = channels
            .values()
            .filter(|channel| match channel {
                Channel::TextChannel {
                    id,
                    parent: Some(of),
                    thread,
                    ..
                } => {
                    of == parent
                        && thread.as_ref().is_some_and(|t| t.archived) == archived
                        && before.is_none_or(|before| id.as_str() < before)
                        && viewer.is_none_or(|viewer| !channel.private_thread_excludes(viewer))
                }
                _ => false,
            })
            .cloned()
            .collect();
        threads.sort_by(|a, b| b.id().cmp(a.id()));
        threads.truncate(limit.max(0) as usize);
        Ok(threads)
    }

    async fn fetch_forum_posts(&self, query: &ForumPostQuery<'_>) -> Result<Vec<Channel>> {
        let place = |channel: &Channel| match channel {
            Channel::TextChannel { last_message_id, .. } if query.by_activity => last_message_id.clone(),
            other => Some(other.id().to_string()),
        };
        let title = query.title.map(str::to_lowercase);
        let channels = self.channels.lock().await;
        let mut posts: Vec<Channel> = channels
            .values()
            .filter(|channel| match channel {
                Channel::TextChannel { parent: Some(of), thread: Some(thread), name, .. } => {
                    of == query.forum
                        && thread.archived == query.archived
                        && thread.pinned == query.pinned
                        && query.before.is_none_or(|before| place(channel).is_some_and(|at| at.as_str() < before))
                        && (query.tags.is_empty() || thread.tags.iter().any(|tag| query.tags.contains(&tag.as_str())))
                        && title.as_ref().is_none_or(|title| name.to_lowercase().contains(title))
                }
                _ => false,
            })
            .cloned()
            .collect();
        posts.sort_by_key(|post| std::cmp::Reverse(place(post)));
        posts.truncate(query.limit.max(0) as usize);
        Ok(posts)
    }

    /// Active threads of these channels, newest first
    async fn fetch_active_threads(
        &self,
        parents: &[String],
        limit: i64,
        viewer: &str,
        moderated: &[String],
    ) -> Result<Vec<Channel>> {
        let channels = self.channels.lock().await;
        let mut threads: Vec<Channel> = channels
            .values()
            .filter(|channel| match channel {
                Channel::TextChannel {
                    parent: Some(of),
                    thread,
                    ..
                } => {
                    parents.contains(of)
                        && !thread.as_ref().is_some_and(|t| t.archived)
                        && (moderated.contains(of) || !channel.private_thread_excludes(viewer))
                }
                _ => false,
            })
            .cloned()
            .collect();
        threads.sort_by(|a, b| b.id().cmp(a.id()));
        threads.truncate(limit.max(0) as usize);
        Ok(threads)
    }

    async fn fetch_private_threads_of_member(
        &self,
        server_id: &str,
        user_id: &str,
    ) -> Result<Vec<Channel>> {
        let channels = self.channels.lock().await;
        Ok(channels
            .values()
            .filter(|channel| {
                channel.is_private_thread()
                    && matches!(channel, Channel::TextChannel { server, member_permissions, .. }
                        if server == server_id && member_permissions.contains_key(user_id))
            })
            .cloned()
            .collect())
    }

    async fn count_thread_message(
        &self,
        channel_id: &str,
        archive_at: i64,
    ) -> Result<Option<ThreadInformation>> {
        let mut channels = self.channels.lock().await;
        let Some(Channel::TextChannel {
            thread: Some(thread),
            ..
        }) = channels.get_mut(channel_id)
        else {
            return Ok(None);
        };
        let before = thread.clone();
        thread.message_count += 1;
        thread.archived = false;
        thread.archive_at = Some(archive_at);
        Ok(Some(before))
    }

    async fn fetch_threads_to_archive(&self, now: i64, limit: i64) -> Result<Vec<Channel>> {
        let channels = self.channels.lock().await;
        let mut due: Vec<(i64, Channel)> = channels
            .values()
            .filter_map(|channel| match channel {
                Channel::TextChannel {
                    thread: Some(thread),
                    ..
                } => thread
                    .archive_at
                    .filter(|at| *at <= now)
                    .map(|at| (at, channel.clone())),
                _ => None,
            })
            .collect();
        due.sort_by_key(|(at, _)| *at);
        due.truncate(limit.max(0) as usize);
        Ok(due.into_iter().map(|(_, channel)| channel).collect())
    }

    async fn archive_quiet_thread(&self, channel_id: &str, now: i64) -> Result<Option<Channel>> {
        let mut channels = self.channels.lock().await;
        let Some(channel) = channels.get_mut(channel_id) else {
            return Ok(None);
        };
        match channel {
            Channel::TextChannel {
                thread: Some(thread),
                ..
            } if thread.archive_at.is_some_and(|at| at <= now) => {
                thread.archived = true;
                thread.archive_at = None;
            }
            _ => return Ok(None),
        }
        Ok(Some(channel.clone()))
    }

    /// Fetch all direct messages for a user
    async fn find_direct_messages(&self, user_id: &str) -> Result<Vec<Channel>> {
        let channels = self.channels.lock().await;
        Ok(channels
            .values()
            .filter(|channel| channel.contains_user(user_id))
            .cloned()
            .collect())
    }

    // Fetch all group dms for a user
    async fn find_group_message_channels(
        &self,
        user_id: &str,
    ) -> Result<ChunkedDatabaseGenerator<Channel>> {
        let channels = self.channels.lock().await;
        let groups = channels
            .values()
            .filter(|channel| match channel {
                Channel::Group { recipients, .. } => {
                    recipients.iter().any(|recipient| recipient == user_id)
                }
                _ => false,
            })
            .cloned()
            .collect();

        Ok(ChunkedDatabaseGenerator::new_reference(groups))
    }

    // Fetch saved messages channel
    async fn find_saved_messages_channel(&self, user_id: &str) -> Result<Channel> {
        let channels = self.channels.lock().await;
        channels
            .get(user_id)
            .cloned()
            .ok_or_else(|| create_database_error!("fetch", "channel"))
    }

    // Fetch direct message channel (DM or Saved Messages)
    async fn find_direct_message_channel(&self, user_a: &str, user_b: &str) -> Result<Channel> {
        // same as MongoDB: saved messages for oneself, otherwise only a
        // direct message (never a group both users are in)
        let channels = self.channels.lock().await;
        for (_, data) in channels.iter() {
            let matches = match data {
                Channel::SavedMessages { user, .. } => user_a == user_b && user == user_a,
                Channel::DirectMessage { .. } => {
                    user_a != user_b && data.contains_user(user_a) && data.contains_user(user_b)
                }
                _ => false,
            };
            if matches {
                return Ok(data.to_owned());
            }
        }
        Err(create_error!(NotFound))
    }
    /// Insert a user to a group
    async fn add_user_to_group(&self, channel_id: &str, user_id: &str) -> Result<()> {
        let mut channels = self.channels.lock().await;

        if let Some(Channel::Group { recipients, .. }) = channels.get_mut(channel_id) {
            recipients.push(String::from(user_id));
            Ok(())
        } else {
            Err(create_error!(InvalidOperation))
        }
    }
    async fn set_bot_started(&self, channel_id: &str, user_id: &str, started: bool) -> Result<()> {
        let mut channels = self.channels.lock().await;
        if let Some(Channel::DirectMessage {
            started_by,
            stopped_by,
            ..
        }) = channels.get_mut(channel_id)
        {
            started_by.retain(|id| id != user_id);
            stopped_by.retain(|id| id != user_id);
            if started {
                started_by.push(user_id.to_string());
            } else {
                stopped_by.push(user_id.to_string());
            }
        }
        Ok(())
    }

    /// Insert channel role permissions
    async fn set_channel_role_permission(
        &self,
        channel_id: &str,
        role_id: &str,
        permissions: OverrideField,
    ) -> Result<()> {
        let mut channels = self.channels.lock().await;

        if let Some(mut channel) = channels.get_mut(channel_id) {
            match &mut channel {
                Channel::TextChannel {
                    role_permissions, ..
                } => {
                    // as MongoDB's $set: add the role, or replace its entry
                    role_permissions.insert(String::from(role_id), permissions);
                    Ok(())
                }
                _ => Err(create_error!(NotFound)),
            }
        } else {
            Err(create_error!(NotFound))
        }
    }

    async fn set_channel_member_permission(
        &self,
        channel_id: &str,
        user_id: &str,
        permissions: Option<OverrideField>,
    ) -> Result<Channel> {
        let mut channels = self.channels.lock().await;
        let channel = channels
            .get_mut(channel_id)
            .ok_or_else(|| create_error!(NotFound))?;
        if let Channel::TextChannel {
            member_permissions, ..
        } = channel
        {
            match permissions {
                Some(permissions) => {
                    member_permissions.insert(user_id.to_string(), permissions);
                }
                None => {
                    member_permissions.remove(user_id);
                }
            }
        }
        Ok(channel.clone())
    }

    // Update channel
    async fn update_channel(
        &self,
        id: &str,
        channel: &PartialChannel,
        remove: Vec<FieldsChannel>,
    ) -> Result<()> {
        let mut channels = self.channels.lock().await;
        if let Some(channel_data) = channels.get_mut(id) {
            channel_data.apply_options(channel.to_owned());
            channel_data.remove_fields(remove);
            Ok(())
        } else {
            Err(create_error!(NotFound))
        }
    }

    // Remove a user from a group
    async fn remove_user_from_group(&self, channel: &str, user: &str) -> Result<()> {
        let mut channels = self.channels.lock().await;
        if let Some(Channel::Group { recipients, .. }) = channels.get_mut(channel) {
            if let Some(index) = recipients.iter().position(|recipient| recipient == user) {
                recipients.remove(index);
                return Ok(());
            } else {
                return Err(create_error!(NotFound));
            }
        }
        Err(create_error!(NotFound))
    }

    // Remove a user from all specified groups
    async fn remove_user_from_groups(&self, channel_ids: Vec<String>, user_id: &str) -> Result<()> {
        let mut channels = self.channels.lock().await;

        for channel_id in channel_ids {
            if let Some(Channel::Group { recipients, .. }) = channels.get_mut(&channel_id) {
                recipients.retain(|recipient| recipient != user_id);
            }
        }

        Ok(())
    }

    // Delete a channel
    async fn delete_unattached_channels(&self, channel_ids: &[String]) -> Result<()> {
        let mut channels = self.channels.lock().await;
        for id in channel_ids {
            channels.remove(id);
        }
        Ok(())
    }

    async fn delete_channel(&self, channel: &Channel) -> Result<()> {
        let mut channels = self.channels.lock().await;
        if channels.remove(channel.id()).is_some() {
            // Like MongoDB: the channel's invites go with it
            self.channel_invites.lock().await.retain(|_, invite| match invite {
                Invite::Server { channel: id, .. } | Invite::Group { channel: id, .. } => {
                    id != channel.id()
                }
            });

            // ...who follows it and what it follows
            self.channel_follows.lock().await.retain(|_, follow| {
                follow.origin != channel.id() && follow.channel != channel.id()
            });

            // ...and its webhooks
            self.channel_webhooks
                .lock()
                .await
                .retain(|_, webhook| webhook.channel_id != channel.id());

            // Remove from the server's channel list and its categories
            if let Channel::TextChannel { server, .. } = channel {
                if let Some(server) = self.servers.lock().await.get_mut(server) {
                    server.channels.retain(|id| id != channel.id());
                    if let Some(categories) = &mut server.categories {
                        for category in categories {
                            category.channels.retain(|id| id != channel.id());
                        }
                    }
                    if server.rules_channel.as_deref() == Some(channel.id()) {
                        server.rules_channel = None;
                    }
                }
            }

            Ok(())
        } else {
            Err(create_error!(NotFound))
        }
    }

    async fn fetch_last_message(&self, channel_id: &str) -> Result<Option<String>> {
        let messages = self.messages.lock().await;
        let mut channel_messages: Vec<&crate::Message> = messages
            .iter()
            .filter(|(_, msg)| msg.channel == channel_id)
            .map(|(_, msg)| msg)
            .collect();

        channel_messages.sort_unstable_by_key(|msg| &msg.id);
        Ok(channel_messages.last().map(|msg| msg.id.clone()).or(None))
    }

    async fn update_last_messsage_id(
        &self,
        channel_id: &str,
        message_id: Option<&str>,
    ) -> Result<()> {
        let mut channels = self.channels.lock().await;
        let channel = channels
            .get_mut(channel_id)
            .ok_or_else(|| create_error!(NotFound))?;

        match channel {
            Channel::DirectMessage {
                last_message_id, ..
            }
            | Channel::Group {
                last_message_id, ..
            }
            | Channel::TextChannel {
                last_message_id, ..
            } => *last_message_id = message_id.map(|id| id.to_string()),
            _ => (),
        };
        Ok(())
    }
}
