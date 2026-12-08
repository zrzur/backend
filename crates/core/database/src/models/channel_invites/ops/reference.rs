use iso8601_timestamp::Timestamp;
use revolt_result::Result;

use crate::Invite;
use crate::ReferenceDb;

use super::AbstractChannelInvites;

/// Not expired and not used up: like MongoDB, nothing else can be fetched
fn is_usable(invite: &Invite, now: Timestamp) -> bool {
    let (expires, uses, max_uses) = match invite {
        Invite::Server { expires, uses, max_uses, .. }
        | Invite::Group { expires, uses, max_uses, .. } => (expires, uses, max_uses),
    };
    !matches!(expires, Some(expires) if *expires <= now)
        && !matches!(max_uses, Some(max_uses) if uses >= max_uses)
}

#[async_trait]
impl AbstractChannelInvites for ReferenceDb {
    /// Insert a new invite into the database
    async fn insert_invite(&self, invite: &Invite) -> Result<()> {
        let mut invites = self.channel_invites.lock().await;
        if invites.contains_key(invite.code()) {
            Err(create_database_error!("insert", "invite"))
        } else {
            invites.insert(invite.code().to_string(), invite.clone());
            Ok(())
        }
    }

    /// Fetch an invite by the code
    async fn fetch_invite(&self, code: &str) -> Result<Invite> {
        let invites = self.channel_invites.lock().await;
        invites
            .get(code)
            .filter(|invite| is_usable(invite, Timestamp::now_utc()))
            .cloned()
            .ok_or_else(|| create_error!(NotFound))
    }

    /// Fetch all invites for a server
    async fn fetch_invites_for_server(&self, server_id: &str) -> Result<Vec<Invite>> {
        let invites = self.channel_invites.lock().await;
        let now = Timestamp::now_utc();
        Ok(invites
            .values()
            .filter(|invite| match invite {
                Invite::Server { server, .. } => server == server_id,
                _ => false,
            })
            .filter(|invite| is_usable(invite, now))
            .cloned()
            .collect())
    }

    async fn replace_server_invite(&self, invite: &Invite) -> Result<bool> {
        let Invite::Server { code, server, .. } = invite else {
            return Ok(false);
        };
        let mut invites = self.channel_invites.lock().await;
        match invites.get(code) {
            Some(Invite::Server { server: held, .. }) if held == server => {
                invites.insert(code.clone(), invite.clone());
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    async fn delete_server_invite(&self, code: &str, server_id: &str) -> Result<()> {
        let mut invites = self.channel_invites.lock().await;
        if matches!(invites.get(code), Some(Invite::Server { server, .. }) if server == server_id) {
            invites.remove(code);
        }
        Ok(())
    }

    /// Delete an invite by its code
    async fn delete_invite(&self, code: &str) -> Result<()> {
        let mut invites = self.channel_invites.lock().await;
        if invites.remove(code).is_some() {
            Ok(())
        } else {
            Err(create_error!(NotFound))
        }
    }

    /// Atomically consume one use of an invite, returning the invite's state
    /// *after* the increment — or `None` if it had no uses remaining (or didn't exist).
    async fn consume_invite_use(&self, code: &str) -> Result<Option<Invite>> {
        let mut invites = self.channel_invites.lock().await;

        let Some(invite) = invites.get_mut(code) else {
            return Ok(None);
        };

        let (uses, max_uses) = match invite {
            Invite::Server { uses, max_uses, .. } | Invite::Group { uses, max_uses, .. } => {
                (uses, max_uses)
            }
        };

        if let Some(max_uses) = max_uses {
            if *uses >= *max_uses {
                return Ok(None);
            }
        }

        *uses += 1;
        Ok(Some(invite.clone()))
    }

    async fn release_invite_use(&self, code: &str) -> Result<()> {
        if let Some(Invite::Server { uses, .. } | Invite::Group { uses, .. }) =
            self.channel_invites.lock().await.get_mut(code)
        {
            *uses = uses.saturating_sub(1);
        }
        Ok(())
    }

    async fn delete_expired_invites(&self) -> Result<u64> {
        let mut invites = self.channel_invites.lock().await;
        let now = Timestamp::now_utc();

        let expired_codes: Vec<String> = invites
            .iter()
            .filter(|(_, invite)| !is_usable(invite, now))
            .map(|(code, _)| code.clone())
            .collect();

        let count = expired_codes.len() as u64;

        for code in expired_codes {
            invites.remove(&code);
        }

        Ok(count)
    }
}
