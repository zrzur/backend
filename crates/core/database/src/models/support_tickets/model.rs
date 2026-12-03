auto_derived!(
    /// Where a support ticket is
    #[derive(Copy)]
    pub enum SupportTicketStatus {
        /// Waiting for the support team
        Open,
        /// The team answered; waiting for the person
        Answered,
        /// Done; the person can reopen it within a week
        Closed,
    }

    /// How urgent a ticket is, set by the support team
    #[derive(Copy, Default)]
    pub enum SupportTicketPriority {
        Low,
        #[default]
        Normal,
        High,
        Urgent,
    }

    /// One step in a ticket's history: who took it, changed its priority or
    /// category, closed or reopened it
    pub struct SupportTicketEvent {
        /// `assigned`, `unassigned`, `priority`, `category`, `closed` or
        /// `reopened`
        pub kind: String,
        /// Who did it (a staff member's id)
        pub by: String,
        /// The new assignee id, priority or category
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub value: Option<String>,
        /// Milliseconds since the epoch
        pub at: i64,
    }

    /// One message in a ticket
    pub struct SupportTicketMessage {
        pub id: String,
        pub author_id: String,
        /// Written by the support team
        pub staff: bool,
        /// Staff-only note, never shown to the person
        #[serde(default)]
        pub internal: bool,
        pub body: String,
        /// Milliseconds since the epoch
        pub created_at: i64,
        /// Files sent with the message (from the support team), at most
        /// [`SUPPORT_ATTACHMENTS_MAX`]
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        pub attachments: Vec<SupportAttachment>,
    }

    /// A file sent with a ticket message: an Autumn upload (tag
    /// `attachments`) claimed for the ticket
    pub struct SupportAttachment {
        pub id: String,
        pub tag: String,
        pub filename: String,
        pub content_type: String,
        pub size: i64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub width: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub height: Option<i64>,
    }

    /// A question or problem someone sent to the support team
    /// (`support_tickets`)
    pub struct SupportTicket {
        #[serde(rename = "_id")]
        pub id: String,
        pub user_id: String,
        /// `account`, `billing`, `safety`, `bug`, `feature` or `other`
        pub category: String,
        pub subject: String,
        pub status: SupportTicketStatus,
        /// Staff member looking after it
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub assigned_to: Option<String>,
        /// What it is about, e.g. an order or server id
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub related: Option<String>,
        pub messages: Vec<SupportTicketMessage>,
        pub created_at: i64,
        /// Changes with every message or status change (used for
        /// optimistic locking)
        pub updated_at: i64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub closed_at: Option<i64>,
        /// Set by the support team; `Normal` for tickets from before
        #[serde(default)]
        pub priority: SupportTicketPriority,
        /// The ticket's history, oldest first ([SUPPORT_EVENTS_MAX] at most)
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        pub events: Vec<SupportTicketEvent>,
    }

    /// A saved answer the support team can paste into a reply
    /// (`support_replies`)
    pub struct SupportReply {
        #[serde(rename = "_id")]
        pub id: String,
        pub title: String,
        pub body: String,
        /// The staff member who wrote it
        pub created_by: String,
        /// Milliseconds since the epoch
        pub updated_at: i64,
    }
);

impl SupportTicketPriority {
    /// The name the API and the database use
    pub fn name(self) -> &'static str {
        match self {
            SupportTicketPriority::Low => "Low",
            SupportTicketPriority::Normal => "Normal",
            SupportTicketPriority::High => "High",
            SupportTicketPriority::Urgent => "Urgent",
        }
    }

    /// The priority with this name, if any
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "Low" => Some(SupportTicketPriority::Low),
            "Normal" => Some(SupportTicketPriority::Normal),
            "High" => Some(SupportTicketPriority::High),
            "Urgent" => Some(SupportTicketPriority::Urgent),
            _ => None,
        }
    }
}

impl SupportTicket {
    /// Add a step to the history, keeping the newest [SUPPORT_EVENTS_MAX]
    pub fn push_event(&mut self, kind: &str, by: &str, value: Option<String>, at: i64) {
        self.events.push(SupportTicketEvent {
            kind: kind.to_string(),
            by: by.to_string(),
            value,
            at,
        });
        if self.events.len() > SUPPORT_EVENTS_MAX {
            let extra = self.events.len() - SUPPORT_EVENTS_MAX;
            self.events.drain(..extra);
        }
    }
}

pub const SUPPORT_CATEGORIES: [&str; 6] = ["account", "billing", "safety", "bug", "feature", "other"];
/// Most open tickets one person may have
pub const SUPPORT_OPEN_MAX: usize = 3;
/// Most messages in one ticket
pub const SUPPORT_MESSAGES_MAX: usize = 100;
/// Files on one ticket message
pub const SUPPORT_ATTACHMENTS_MAX: usize = 5;

impl SupportAttachment {
    /// The ticket's copy of what an upload is
    pub fn from_file(file: &crate::File) -> SupportAttachment {
        let (width, height) = match &file.metadata {
            crate::Metadata::Image { width, height, .. } | crate::Metadata::Video { width, height } => {
                (Some(*width as i64), Some(*height as i64))
            }
            _ => (None, None),
        };
        SupportAttachment {
            id: file.id.clone(),
            tag: file.tag.clone(),
            filename: file.filename.clone(),
            content_type: file.content_type.clone(),
            size: file.size as i64,
            width,
            height,
        }
    }
}
pub const SUPPORT_SUBJECT_MAX: usize = 120;
pub const SUPPORT_BODY_MAX: usize = 4000;
/// Most history steps kept on one ticket
pub const SUPPORT_EVENTS_MAX: usize = 200;
/// Most saved replies
pub const SUPPORT_REPLIES_MAX: usize = 100;
pub const SUPPORT_REPLY_TITLE_MAX: usize = 80;
/// A closed ticket can be reopened for this long
pub const SUPPORT_REOPEN_MS: i64 = 7 * 24 * 60 * 60 * 1000;
/// A closed ticket is deleted this long after it was closed: 12 months, the
/// period the privacy policy gives for support tickets (PR-14)
pub const SUPPORT_KEEP_CLOSED_MS: i64 = 365 * 24 * 60 * 60 * 1000;

#[cfg(test)]
mod tests {
    use lapin::{options::ExchangeDeclareOptions, types::FieldTable, ExchangeKind};

    use super::*;

    fn ticket(id: &str, status: SupportTicketStatus, closed_at: Option<i64>) -> SupportTicket {
        SupportTicket {
            id: id.to_string(),
            user_id: "user".to_string(),
            category: "other".to_string(),
            subject: "Help".to_string(),
            status,
            assigned_to: None,
            related: None,
            messages: vec![],
            created_at: 0,
            updated_at: closed_at.unwrap_or_default(),
            closed_at,
            priority: SupportTicketPriority::Normal,
            events: vec![],
        }
    }

    /// Closed tickets go 12 months after closing; open, answered and newer
    /// closed tickets stay, and a second run deletes nothing more
    #[tokio::test]
    async fn closed_tickets_go_after_twelve_months() {
        database_test!(|db| async move {
            let now = 400 * 24 * 60 * 60 * 1000_i64;
            let cutoff = now - SUPPORT_KEEP_CLOSED_MS;
            let tickets = [
                ticket("old-closed", SupportTicketStatus::Closed, Some(cutoff - 1)),
                ticket("new-closed", SupportTicketStatus::Closed, Some(cutoff + 1)),
                ticket("old-open", SupportTicketStatus::Open, None),
                ticket("old-answered", SupportTicketStatus::Answered, None),
            ];
            for t in &tickets {
                db.insert_support_ticket(t).await.unwrap();
            }

            assert_eq!(db.delete_support_tickets_closed_before(cutoff).await.unwrap(), 1);
            assert!(db.fetch_support_ticket("old-closed").await.is_err());
            for id in ["new-closed", "old-open", "old-answered"] {
                assert!(db.fetch_support_ticket(id).await.is_ok(), "{id}");
            }
            assert_eq!(db.delete_support_tickets_closed_before(cutoff).await.unwrap(), 0);
        });
    }
}
