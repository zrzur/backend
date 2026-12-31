//! Reads and lookups of the admin panel that must stay fast at any size:
//! every list is a page on a unique key served by an index, every search is
//! an exact id or a prefix on a case-blind index, every count is an indexed
//! `countDocuments`. Nothing here skips, scans or reads a whole collection.

use std::collections::HashMap;

use revolt_result::Result;

use crate::{Bot, File, Invite, Member, Message, Server, ServerBan, User};

#[cfg(feature = "mongodb")]
mod mongodb;
mod reference;

/// Most of anything a page of the admin panel holds
pub const STAFF_PAGE_MAX: usize = 100;

/// A waiting count stops here: the panel shows "9999+"
pub const STAFF_WAITING_CAP: u64 = 10_000;

/// What waits for someone on the team, for the panel's menu
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize)]
pub struct StaffWaiting {
    /// Open support tickets whose last visible message is from the person
    pub tickets: u64,
    /// Trust & Safety cases someone still has to work on
    pub cases: u64,
    /// Appeals not decided yet
    pub appeals: u64,
    /// Bot verification requests not decided yet
    pub verifications: u64,
    /// Discover requests not decided yet
    pub discover: u64,
    /// Community designs waiting for review
    pub designs: u64,
    /// Badge program applications sent or in review
    pub applications: u64,
    /// Applications to join the team, open or in interview
    pub team_applications: u64,
}

/// The upper end of a prefix range on an index with a collation: the prefix
/// and U+FFFF, which sorts after every other character there (`None` for an
/// empty prefix). Not the next character of the last one: after `z` comes
/// `{` and after `9` comes `:`, and both sort before letters and digits, so
/// such a search found nothing.
pub fn staff_prefix_upper(prefix: &str) -> Option<String> {
    (!prefix.is_empty()).then(|| format!("{prefix}\u{ffff}"))
}

/// A 26-character ULID in Crockford base 32 (any capitals)
pub fn is_ulid(id: &str) -> bool {
    id.len() == 26 && ulid::Ulid::from_string(id).is_ok()
}

#[async_trait]
pub trait AbstractStaffAdmin: Sync + Send {
    /// Users whose username starts with `prefix` and users whose display
    /// name does (both case-blind, by their indexes), at most `limit`
    async fn staff_users_by_prefix(&self, prefix: &str, limit: usize) -> Result<Vec<User>>;
    /// Servers whose name starts with `prefix` (case-blind, by its index)
    async fn staff_servers_by_prefix(&self, prefix: &str, limit: usize) -> Result<Vec<Server>>;
    /// The sign-in address of each of these accounts that has one, in one
    /// query: `(user id, email)`
    async fn staff_account_emails(&self, ids: &[String]) -> Result<Vec<(String, String)>>;

    /// Servers `owner` owns, by id, after the id `after`
    async fn staff_owned_servers_page(
        &self,
        owner: &str,
        after: Option<&str>,
        limit: usize,
    ) -> Result<Vec<Server>>;
    /// How many servers `owner` owns
    async fn staff_count_owned_servers(&self, owner: &str) -> Result<u64>;
    /// Memberships of `user`, by server id, after the server id `after`
    async fn staff_memberships_page(
        &self,
        user: &str,
        after: Option<&str>,
        limit: usize,
    ) -> Result<Vec<Member>>;
    /// Bots `owner` owns, by id, after the id `after`
    async fn staff_bots_page(&self, owner: &str, after: Option<&str>, limit: usize) -> Result<Vec<Bot>>;
    /// How many bots `owner` owns
    async fn staff_count_bots(&self, owner: &str) -> Result<u64>;
    /// These bots, in one query (missing ones are left out)
    async fn staff_fetch_bots(&self, ids: &[String]) -> Result<Vec<Bot>>;
    /// How many servers each of these users is in, in one query
    async fn staff_server_counts(&self, users: &[String]) -> Result<HashMap<String, u64>>;

    /// Messages by `author`, newest first, with `after < _id < before`,
    /// optionally in one channel only
    async fn staff_messages_by_author(
        &self,
        author: &str,
        channel: Option<&str>,
        before: Option<&str>,
        after: Option<&str>,
        limit: usize,
    ) -> Result<Vec<Message>>;
    /// Messages of a channel, newest first, with `after < _id < before`
    async fn staff_messages_in_channel(
        &self,
        channel: &str,
        before: Option<&str>,
        after: Option<&str>,
        limit: usize,
    ) -> Result<Vec<Message>>;
    /// Files `uploader` uploaded, newest first, before the id `before`
    async fn staff_files_by_uploader(
        &self,
        uploader: &str,
        before: Option<&str>,
        limit: usize,
    ) -> Result<Vec<File>>;
    /// One file by id, whatever its tag
    async fn staff_fetch_file(&self, id: &str) -> Result<File>;

    /// Bans of a server, by user id, after the user id `after`
    async fn staff_bans_page(
        &self,
        server: &str,
        after: Option<&str>,
        limit: usize,
    ) -> Result<Vec<ServerBan>>;
    /// Invites of a server, by code, after the code `after`
    async fn staff_invites_page(
        &self,
        server: &str,
        after: Option<&str>,
        limit: usize,
    ) -> Result<Vec<Invite>>;

    /// What waits for the team, each count capped at `cap`
    async fn staff_waiting(&self, cap: u64) -> Result<StaffWaiting>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefix_ranges_and_ids() {
        assert_eq!(staff_prefix_upper("abc").as_deref(), Some("abc\u{ffff}"));
        assert_eq!(staff_prefix_upper("زر").as_deref(), Some("زر\u{ffff}"));
        assert_eq!(staff_prefix_upper(""), None);
        assert!(is_ulid("01ARZ3NDEKTSV4RRFFQ69G5FAV"));
        assert!(is_ulid("01arz3ndektsv4rrffq69g5fav"));
        assert!(!is_ulid("not-an-id"));
        assert!(!is_ulid("01ARZ3NDEKTSV4RRFFQ69G"));
        assert!(!is_ulid("01ARZ3NDEKTSV4RRFFQ69G5F@@"));
        assert!(!is_ulid("{\"$gt\":\"\"}xxxxxxxxxxxxxxx"));
    }
}
