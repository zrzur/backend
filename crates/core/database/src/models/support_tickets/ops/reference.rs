use revolt_result::Result;

use crate::{ReferenceDb, SupportReply, SupportTicket, SupportTicketStatus};

use super::{
    support_ticket_matches, support_ticket_waiting, AbstractSupportTicket, SupportTicketCounts,
    SupportTicketQuery,
};

#[async_trait]
impl AbstractSupportTicket for ReferenceDb {
    async fn insert_support_ticket(&self, ticket: &SupportTicket) -> Result<()> {
        self.support_tickets
            .lock()
            .await
            .insert(ticket.id.clone(), ticket.clone());
        Ok(())
    }

    async fn fetch_support_ticket(&self, id: &str) -> Result<SupportTicket> {
        self.support_tickets
            .lock()
            .await
            .get(id)
            .cloned()
            .ok_or_else(|| create_error!(NotFound))
    }

    async fn update_support_ticket(&self, ticket: &SupportTicket, updated_at: i64) -> Result<bool> {
        let mut store = self.support_tickets.lock().await;
        match store.get(&ticket.id) {
            Some(current) if current.updated_at == updated_at => {
                store.insert(ticket.id.clone(), ticket.clone());
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    async fn delete_support_tickets_closed_before(&self, before: i64) -> Result<u64> {
        let mut store = self.support_tickets.lock().await;
        let count = store.len();
        store.retain(|_, t| {
            !(t.status == SupportTicketStatus::Closed && t.closed_at.is_some_and(|c| c < before))
        });
        Ok((count - store.len()) as u64)
    }

    async fn fetch_support_tickets(&self, query: SupportTicketQuery<'_>) -> Result<Vec<SupportTicket>> {
        let mut list: Vec<_> = self
            .support_tickets
            .lock()
            .await
            .values()
            .filter(|t| query.status.is_none_or(|s| t.status == s))
            .filter(|t| query.assigned_to.is_none_or(|a| t.assigned_to.as_deref() == Some(a)))
            .filter(|t| !query.unassigned || t.assigned_to.is_none())
            .filter(|t| query.user_id.is_none_or(|u| t.user_id == u))
            .filter(|t| query.category.is_none_or(|c| t.category == c))
            .filter(|t| {
                query.before.is_none_or(|b| {
                    t.updated_at < b
                        || (t.updated_at == b && query.before_id.is_some_and(|id| t.id.as_str() < id))
                })
            })
            .filter(|t| query.priority.is_none_or(|p| t.priority == p))
            .filter(|t| query.search.is_none_or(|s| support_ticket_matches(t, s)))
            .cloned()
            .collect();
        list.sort_by(|a, b| b.updated_at.cmp(&a.updated_at).then_with(|| b.id.cmp(&a.id)));
        list.truncate(query.limit);
        Ok(list)
    }

    async fn count_support_tickets(&self, me: &str) -> Result<SupportTicketCounts> {
        let store = self.support_tickets.lock().await;
        let mut counts = SupportTicketCounts::default();
        for t in store.values() {
            let closed = t.status == SupportTicketStatus::Closed;
            match t.status {
                SupportTicketStatus::Open => counts.open += 1,
                SupportTicketStatus::Answered => counts.answered += 1,
                SupportTicketStatus::Closed => counts.closed += 1,
            }
            if support_ticket_waiting(t) {
                counts.waiting += 1;
            }
            if !closed && t.assigned_to.as_deref() == Some(me) {
                counts.mine += 1;
            }
            if !closed && t.assigned_to.is_none() {
                counts.unassigned += 1;
            }
        }
        Ok(counts)
    }

    async fn fetch_support_replies(&self) -> Result<Vec<SupportReply>> {
        let mut list: Vec<SupportReply> = self.support_replies.lock().await.values().cloned().collect();
        list.sort_by(|a, b| a.title.cmp(&b.title));
        Ok(list)
    }

    async fn fetch_support_reply(&self, id: &str) -> Result<SupportReply> {
        self.support_replies
            .lock()
            .await
            .get(id)
            .cloned()
            .ok_or_else(|| create_error!(NotFound))
    }

    async fn save_support_reply(&self, reply: &SupportReply) -> Result<()> {
        self.support_replies
            .lock()
            .await
            .insert(reply.id.clone(), reply.clone());
        Ok(())
    }

    async fn delete_support_reply(&self, id: &str) -> Result<()> {
        self.support_replies.lock().await.remove(id);
        Ok(())
    }
}
