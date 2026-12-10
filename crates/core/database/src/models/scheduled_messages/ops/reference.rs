use revolt_result::Result;

use crate::ReferenceDb;
use crate::{ScheduledMessage, ScheduledMessageState};

use super::AbstractScheduledMessages;

fn sorted(mut list: Vec<ScheduledMessage>) -> Vec<ScheduledMessage> {
    list.sort_by(|a, b| (a.send_at, &a.id).cmp(&(b.send_at, &b.id)));
    list
}

#[async_trait]
impl AbstractScheduledMessages for ReferenceDb {
    async fn insert_scheduled_message(&self, message: &ScheduledMessage) -> Result<()> {
        self.scheduled_messages
            .lock()
            .await
            .insert(message.id.clone(), message.clone());
        Ok(())
    }

    async fn fetch_scheduled_message(&self, author: &str, id: &str) -> Result<ScheduledMessage> {
        self.scheduled_messages
            .lock()
            .await
            .get(id)
            .filter(|message| message.author == author)
            .cloned()
            .ok_or_else(|| create_error!(NotFound))
    }

    async fn fetch_scheduled_messages(&self, author: &str) -> Result<Vec<ScheduledMessage>> {
        Ok(sorted(
            self.scheduled_messages
                .lock()
                .await
                .values()
                .filter(|message| message.author == author)
                .cloned()
                .collect(),
        ))
    }

    async fn count_waiting_scheduled_messages(&self, author: &str) -> Result<usize> {
        Ok(self
            .scheduled_messages
            .lock()
            .await
            .values()
            .filter(|message| {
                message.author == author && message.state != ScheduledMessageState::Failed
            })
            .count())
    }

    async fn edit_scheduled_message(
        &self,
        author: &str,
        id: &str,
        content: Option<String>,
        send_at: Option<i64>,
        silent: Option<bool>,
    ) -> Result<bool> {
        let mut all = self.scheduled_messages.lock().await;
        let Some(message) = all.get_mut(id).filter(|message| {
            message.author == author && message.state != ScheduledMessageState::Sending
        }) else {
            return Ok(false);
        };
        if let Some(content) = content {
            message.content = content;
        }
        if let Some(send_at) = send_at {
            message.send_at = send_at;
        }
        if let Some(silent) = silent {
            message.silent = silent;
        }
        message.state = ScheduledMessageState::Pending;
        message.error = None;
        message.claimed_at = None;
        Ok(true)
    }

    async fn delete_scheduled_message(&self, author: &str, id: &str) -> Result<bool> {
        let mut all = self.scheduled_messages.lock().await;
        let removable = all.get(id).is_some_and(|message| {
            message.author == author && message.state != ScheduledMessageState::Sending
        });
        if removable {
            all.remove(id);
        }
        Ok(removable)
    }

    async fn delete_scheduled_messages_of(&self, author: &str) -> Result<()> {
        self.scheduled_messages
            .lock()
            .await
            .retain(|_, message| message.author != author);
        Ok(())
    }

    async fn fetch_due_scheduled_messages(
        &self,
        now: i64,
        limit: i64,
    ) -> Result<Vec<ScheduledMessage>> {
        let mut due = sorted(
            self.scheduled_messages
                .lock()
                .await
                .values()
                .filter(|message| {
                    message.state == ScheduledMessageState::Pending && message.send_at <= now
                })
                .cloned()
                .collect(),
        );
        due.truncate(limit.max(0) as usize);
        Ok(due)
    }

    async fn claim_scheduled_message(
        &self,
        id: &str,
        now: i64,
    ) -> Result<Option<ScheduledMessage>> {
        let mut all = self.scheduled_messages.lock().await;
        Ok(all
            .get_mut(id)
            .filter(|message| message.state == ScheduledMessageState::Pending)
            .map(|message| {
                message.state = ScheduledMessageState::Sending;
                message.claimed_at = Some(now);
                message.clone()
            }))
    }

    async fn finish_scheduled_message(&self, id: &str) -> Result<()> {
        let mut all = self.scheduled_messages.lock().await;
        if all
            .get(id)
            .is_some_and(|message| message.state == ScheduledMessageState::Sending)
        {
            all.remove(id);
        }
        Ok(())
    }

    async fn fail_scheduled_message(&self, id: &str, error: &str) -> Result<()> {
        if let Some(message) = self
            .scheduled_messages
            .lock()
            .await
            .get_mut(id)
            .filter(|message| message.state == ScheduledMessageState::Sending)
        {
            message.state = ScheduledMessageState::Failed;
            message.error = Some(error.to_string());
            message.claimed_at = None;
        }
        Ok(())
    }

    async fn fail_stuck_scheduled_messages(&self, before: i64) -> Result<u64> {
        let mut count = 0;
        for message in self.scheduled_messages.lock().await.values_mut() {
            if message.state == ScheduledMessageState::Sending
                && message.claimed_at.is_some_and(|at| at < before)
            {
                message.state = ScheduledMessageState::Failed;
                message.error = Some("Unknown".to_string());
                message.claimed_at = None;
                count += 1;
            }
        }
        Ok(count)
    }
}
