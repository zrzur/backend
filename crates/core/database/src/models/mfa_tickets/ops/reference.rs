use std::time::{Duration, SystemTime};

use crate::{AbstractMFATickets, MFATicket, ReferenceDb};
use iso8601_timestamp::Timestamp;
use revolt_result::Result;
use ulid::Ulid;

#[async_trait]
impl AbstractMFATickets for ReferenceDb {
    /// Find ticket by token
    async fn fetch_ticket_by_token(&self, token: &str) -> Result<MFATicket> {
        let tickets = self.tickets.lock().await;
        let token_hash = crate::hash_token(token);
        let ticket = tickets
            .values()
            .find(|ticket| ticket.token_hash == token_hash)
            .ok_or_else(|| create_error!(InvalidToken))?;

        if let Ok(ulid) = Ulid::from_string(&ticket.id) {
            if Timestamp::from(ulid.datetime() + Duration::from_mins(5)) > Timestamp::now_utc() {
                Ok(ticket.clone())
            } else {
                Err(create_error!(InvalidToken))
            }
        } else {
            Err(create_error!(InvalidToken))
        }
    }

    /// Save ticket
    async fn save_ticket(&self, ticket: &MFATicket) -> Result<()> {
        let mut tickets = self.tickets.lock().await;
        tickets.insert(ticket.id.to_string(), ticket.clone());
        Ok(())
    }

    /// Take one try of the ticket
    async fn take_ticket_attempt(&self, id: &str) -> Result<u8> {
        let mut tickets = self.tickets.lock().await;
        let ticket = tickets.get_mut(id).ok_or_else(|| create_error!(InvalidToken))?;
        ticket.attempts = ticket.attempts.saturating_add(1);
        Ok(ticket.attempts)
    }

    /// Delete ticket
    async fn delete_ticket(&self, id: &str) -> Result<()> {
        let mut tickets = self.tickets.lock().await;
        if tickets.remove(id).is_some() {
            Ok(())
        } else {
            Err(create_error!(InvalidToken))
        }
    }

    /// Delete all expired tickets
    async fn delete_expired_tickets(&self) -> Result<usize> {
        let threshhold =
            Ulid::from_datetime(SystemTime::now() - Duration::from_mins(5)).to_string();
        let mut tickets = self.tickets.lock().await;

        let before = tickets.len();
        tickets.retain(|_, ticket| ticket.id >= threshhold);

        Ok(before - tickets.len())
    }
}
