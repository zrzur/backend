use std::time::{Duration, SystemTime};

use crate::{AbstractMFATickets, MFATicket, MongoDb};
use bson::{to_document, Document};
use iso8601_timestamp::Timestamp;
use mongodb::options::UpdateOptions;
use revolt_result::Result;
use ulid::Ulid;

const COL: &str = "mfa_tickets";

#[async_trait]
impl AbstractMFATickets for MongoDb {
    /// Find ticket by token
    ///
    /// Ticket is only valid for 5 minute
    async fn fetch_ticket_by_token(&self, token: &str) -> Result<MFATicket> {
        // only the hash of a token is stored (see MFATicket::token_hash)
        let ticket: MFATicket =
            query!(self, find_one, COL, doc! { "token_hash": crate::hash_token(token) })?
            .ok_or_else(|| create_error!(InvalidToken))?;

        if let Ok(ulid) = Ulid::from_string(&ticket.id) {
            if Timestamp::from(ulid.datetime() + Duration::from_mins(5)) > Timestamp::now_utc() {
                Ok(ticket)
            } else {
                Err(create_error!(InvalidToken))
            }
        } else {
            Err(create_error!(InvalidToken))
        }
    }

    /// Save ticket
    async fn save_ticket(&self, ticket: &MFATicket) -> Result<()> {
        self.col::<MFATicket>(COL)
            .update_one(
                doc! {
                    "_id": &ticket.id
                },
                doc! {
                    "$set": to_document(ticket).map_err(|_| create_database_error!("to_document", COL))?,
                },
            )
            .with_options(UpdateOptions::builder().upsert(true).build())
            .await
            .map_err(|_| create_database_error!("upsert_one", COL))
            .map(|_| ())
    }

    /// Take one try of the ticket in one step
    async fn take_ticket_attempt(&self, id: &str) -> Result<u8> {
        let ticket = self
            .col::<MFATicket>(COL)
            .find_one_and_update(doc! { "_id": id }, doc! { "$inc": { "attempts": 1_i32 } })
            .return_document(mongodb::options::ReturnDocument::After)
            .await
            .map_err(|_| create_database_error!("find_one_and_update", COL))?
            .ok_or_else(|| create_error!(InvalidToken))?;
        Ok(ticket.attempts)
    }

    /// Delete ticket
    async fn delete_ticket(&self, id: &str) -> Result<()> {
        query!(self, delete_one_by_id, COL, id).and_then(|resp| {
            if resp.deleted_count == 0 {
                Err(create_error!(InvalidToken))
            } else {
                Ok(())
            }
        })
    }

    /// Delete all expired tickets
    async fn delete_expired_tickets(&self) -> Result<usize> {
        let threshhold =
            Ulid::from_datetime(SystemTime::now() - Duration::from_mins(5)).to_string();

        self.col::<Document>(COL)
            .delete_many(doc! {
                "_id": { "$lt": threshhold }
            })
            .await
            .map_err(|_| create_database_error!("delete_many", COL))
            .map(|result| result.deleted_count as usize)
    }
}
