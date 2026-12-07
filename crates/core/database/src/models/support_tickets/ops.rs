use revolt_result::Result;

use crate::{SupportReply, SupportTicket, SupportTicketPriority, SupportTicketStatus};

#[cfg(feature = "mongodb")]
mod mongodb;
mod reference;

/// Filter for the support queue
#[derive(Default)]
pub struct SupportTicketQuery<'a> {
    pub status: Option<SupportTicketStatus>,
    pub assigned_to: Option<&'a str>,
    /// Only tickets nobody looks after
    pub unassigned: bool,
    pub user_id: Option<&'a str>,
    pub category: Option<&'a str>,
    /// Updated before this (paging)
    pub before: Option<i64>,
    /// With `before`: the id of the last ticket seen, so tickets updated in
    /// the same millisecond are neither repeated nor skipped
    pub before_id: Option<&'a str>,
    pub priority: Option<SupportTicketPriority>,
    /// A ticket id or a user id (exact), or part of the subject (any
    /// capitals)
    pub search: Option<&'a str>,
    pub limit: usize,
}

/// How many tickets are in each part of the support queue
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct SupportTicketCounts {
    /// Open, and the last message people can see is from the person
    pub waiting: u64,
    /// Looked after by the asking staff member and not closed
    pub mine: u64,
    /// Not closed and nobody looks after it
    pub unassigned: u64,
    pub open: u64,
    pub answered: u64,
    pub closed: u64,
}

/// Does a ticket match the search text of [SupportTicketQuery]? The same
/// rule as the database query: the id or user id exactly, or the subject
/// starting with the text in any capitals.
pub fn support_ticket_matches(ticket: &SupportTicket, search: &str) -> bool {
    ticket.id == search
        || ticket.user_id == search
        || ticket.subject.to_lowercase().starts_with(&search.to_lowercase())
}

/// Is the ticket waiting for the support team: open, and the last message
/// people can see came from the person
pub fn support_ticket_waiting(ticket: &SupportTicket) -> bool {
    ticket.status == SupportTicketStatus::Open
        && ticket
            .messages
            .iter()
            .rfind(|m| !m.internal)
            .is_some_and(|m| !m.staff)
}

#[async_trait]
pub trait AbstractSupportTicket: Sync + Send {
    async fn insert_support_ticket(&self, ticket: &SupportTicket) -> Result<()>;

    async fn fetch_support_ticket(&self, id: &str) -> Result<SupportTicket>;

    /// Replace a ticket if nobody changed it since `updated_at`; false
    /// otherwise
    async fn update_support_ticket(&self, ticket: &SupportTicket, updated_at: i64) -> Result<bool>;

    /// Delete closed tickets closed before `before` (milliseconds since the
    /// epoch); returns how many went
    async fn delete_support_tickets_closed_before(&self, before: i64) -> Result<u64>;

    /// Most recently updated first
    async fn fetch_support_tickets(&self, query: SupportTicketQuery<'_>) -> Result<Vec<SupportTicket>>;

    /// The size of each part of the queue; `me` is the asking staff member
    async fn count_support_tickets(&self, me: &str) -> Result<SupportTicketCounts>;

    /// Every saved reply, sorted by title
    async fn fetch_support_replies(&self) -> Result<Vec<SupportReply>>;

    async fn fetch_support_reply(&self, id: &str) -> Result<SupportReply>;

    /// Insert or replace a saved reply
    async fn save_support_reply(&self, reply: &SupportReply) -> Result<()>;

    async fn delete_support_reply(&self, id: &str) -> Result<()>;
}
