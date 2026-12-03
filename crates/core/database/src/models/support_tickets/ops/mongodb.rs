use bson::{Bson, Document};
use futures::StreamExt;
use mongodb::options::FindOptions;
use revolt_result::Result;

use crate::{MongoDb, SupportReply, SupportTicket, SupportTicketPriority, SupportTicketStatus};

use super::{AbstractSupportTicket, SupportTicketCounts, SupportTicketQuery};

static COL: &str = "support_tickets";
static REPLIES: &str = "support_replies";

fn status_name(status: SupportTicketStatus) -> &'static str {
    match status {
        SupportTicketStatus::Open => "Open",
        SupportTicketStatus::Answered => "Answered",
        SupportTicketStatus::Closed => "Closed",
    }
}

#[async_trait]
impl AbstractSupportTicket for MongoDb {
    async fn insert_support_ticket(&self, ticket: &SupportTicket) -> Result<()> {
        query!(self, insert_one, COL, &ticket).map(|_| ())
    }

    async fn fetch_support_ticket(&self, id: &str) -> Result<SupportTicket> {
        query!(self, find_one_by_id, COL, id)?.ok_or_else(|| create_error!(NotFound))
    }

    async fn update_support_ticket(&self, ticket: &SupportTicket, updated_at: i64) -> Result<bool> {
        // two people answering at once: only the first counts
        self.col::<SupportTicket>(COL)
            .replace_one(doc! { "_id": &ticket.id, "updated_at": updated_at }, ticket)
            .await
            .map(|r| r.matched_count == 1)
            .map_err(|_| create_database_error!("replace_one", COL))
    }

    async fn delete_support_tickets_closed_before(&self, before: i64) -> Result<u64> {
        self.col::<SupportTicket>(COL)
            .delete_many(doc! {
                "status": status_name(SupportTicketStatus::Closed),
                "closed_at": { "$lt": before },
            })
            .await
            .map(|r| r.deleted_count)
            .map_err(|_| create_database_error!("delete_many", COL))
    }

    async fn fetch_support_tickets(&self, query: SupportTicketQuery<'_>) -> Result<Vec<SupportTicket>> {
        let mut filter = doc! {};
        if let Some(status) = query.status {
            filter.insert("status", status_name(status));
        }
        if let Some(assigned) = query.assigned_to {
            filter.insert("assigned_to", assigned);
        } else if query.unassigned {
            filter.insert("assigned_to", doc! { "$exists": false });
        }
        if let Some(user) = query.user_id {
            filter.insert("user_id", user);
        }
        if let Some(category) = query.category {
            filter.insert("category", category);
        }
        if let Some(before) = query.before {
            filter.insert("updated_at", doc! { "$lt": before });
        }
        if let Some(priority) = query.priority {
            let name = priority.name();
            if priority == SupportTicketPriority::Normal {
                // tickets from before priorities have none: they are Normal
                filter.insert("priority", doc! { "$in": [name, null] });
            } else {
                filter.insert("priority", name);
            }
        }
        if let Some(search) = query.search {
            filter.insert(
                "$or",
                vec![
                    doc! { "_id": search },
                    doc! { "user_id": search },
                    doc! { "subject": { "$regex": regex::escape(search), "$options": "i" } },
                ],
            );
        }
        self.find_with_options(
            COL,
            filter,
            FindOptions::builder()
                .sort(doc! { "updated_at": -1 })
                .limit(query.limit as i64)
                .build(),
        )
        .await
        .map_err(|_| create_database_error!("find", COL))
    }

    async fn count_support_tickets(&self, me: &str) -> Result<SupportTicketCounts> {
        let col = self.col::<Document>(COL);
        let count = |filter: Document| {
            let col = col.clone();
            async move {
                col.count_documents(filter)
                    .await
                    .map_err(|_| create_database_error!("count_documents", COL))
            }
        };
        let closed = status_name(SupportTicketStatus::Closed);
        let open = count(doc! { "status": status_name(SupportTicketStatus::Open) }).await?;
        let answered = count(doc! { "status": status_name(SupportTicketStatus::Answered) }).await?;
        let closed_count = count(doc! { "status": closed }).await?;
        let mine = count(doc! { "assigned_to": me, "status": { "$ne": closed } }).await?;
        let unassigned = count(doc! {
            "assigned_to": { "$exists": false },
            "status": { "$ne": closed },
        })
        .await?;
        // open tickets whose last message people can see is from the person
        let mut cursor = col
            .aggregate(vec![
                doc! { "$match": { "status": status_name(SupportTicketStatus::Open) } },
                doc! { "$project": { "last": { "$arrayElemAt": [
                    { "$filter": {
                        "input": "$messages",
                        "as": "m",
                        "cond": { "$ne": ["$$m.internal", true] },
                    } },
                    -1_i32,
                ] } } },
                doc! { "$match": { "last.staff": false } },
                doc! { "$count": "n" },
            ])
            .await
            .map_err(|_| create_database_error!("aggregate", COL))?;
        let mut waiting = 0;
        if let Some(row) = cursor.next().await {
            let row = row.map_err(|_| create_database_error!("aggregate", COL))?;
            waiting = match row.get("n") {
                Some(Bson::Int32(n)) => *n as u64,
                Some(Bson::Int64(n)) => *n as u64,
                _ => 0,
            };
        }
        Ok(SupportTicketCounts {
            waiting,
            mine,
            unassigned,
            open,
            answered,
            closed: closed_count,
        })
    }

    async fn fetch_support_replies(&self) -> Result<Vec<SupportReply>> {
        self.find_with_options(
            REPLIES,
            doc! {},
            FindOptions::builder().sort(doc! { "title": 1_i32 }).build(),
        )
        .await
        .map_err(|_| create_database_error!("find", REPLIES))
    }

    async fn fetch_support_reply(&self, id: &str) -> Result<SupportReply> {
        query!(self, find_one_by_id, REPLIES, id)?.ok_or_else(|| create_error!(NotFound))
    }

    async fn save_support_reply(&self, reply: &SupportReply) -> Result<()> {
        self.col::<SupportReply>(REPLIES)
            .replace_one(doc! { "_id": &reply.id }, reply)
            .upsert(true)
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("replace_one", REPLIES))
    }

    async fn delete_support_reply(&self, id: &str) -> Result<()> {
        self.col::<SupportReply>(REPLIES)
            .delete_one(doc! { "_id": id })
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("delete_one", REPLIES))
    }
}
