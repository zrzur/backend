use revolt_result::Result;

use crate::MFATicket;

#[cfg(feature = "mongodb")]
mod mongodb;
mod reference;

#[async_trait]
pub trait AbstractMFATickets: Sync + Send {
    /// Find ticket by token
    async fn fetch_ticket_by_token(&self, token: &str) -> Result<MFATicket>;

    /// Save ticket
    async fn save_ticket(&self, ticket: &MFATicket) -> Result<()>;

    /// Take one try of the ticket in one step in the database and give the
    /// number of tries used including this one, so requests at once can
    /// never share a try. A ticket that is gone is an invalid token.
    async fn take_ticket_attempt(&self, id: &str) -> Result<u8>;

    /// Delete ticket
    async fn delete_ticket(&self, id: &str) -> Result<()>;

    /// Delete all expired tickets
    async fn delete_expired_tickets(&self) -> Result<usize>;
}
