use iso8601_timestamp::Timestamp;
use revolt_models::v0::{
    Tournament, TournamentLogEntry, TournamentMatch, TournamentParticipant,
    TournamentParticipantStatus, TournamentRegion, TournamentStatus, TournamentVote,
};
use revolt_result::Result;

#[cfg(feature = "mongodb")]
mod mongodb;
mod reference;

/// Filter of Discover's list
#[derive(Debug, Clone, Default)]
pub struct PublicTournamentQuery {
    /// Game name, compared without case
    pub game: Option<String>,
    pub region: Option<TournamentRegion>,
    pub statuses: Vec<TournamentStatus>,
    /// Continue after this tournament (soonest start first, then id)
    pub after: Option<(Timestamp, String)>,
    pub limit: i64,
}

#[async_trait]
pub trait AbstractTournaments: Sync + Send {
    async fn insert_tournament(&self, tournament: &Tournament) -> Result<()>;

    async fn fetch_tournament(&self, id: &str) -> Result<Tournament>;

    /// Tournaments by id, in one read (missing ones are left out)
    async fn fetch_tournaments_by_ids(&self, ids: &[String]) -> Result<Vec<Tournament>>;

    /// Write a tournament if nobody wrote it since `previous` (its
    /// `updated_at` when it was read). Returns false when somebody did.
    async fn update_tournament(&self, tournament: &Tournament, previous: Timestamp)
        -> Result<bool>;

    /// A server's tournaments, newest first; with `status`, only those;
    /// with `before`, only those created before that id
    async fn fetch_tournaments_of_server(
        &self,
        server: &str,
        status: Option<TournamentStatus>,
        before: Option<&str>,
        limit: i64,
    ) -> Result<Vec<Tournament>>;

    /// How many of a server's tournaments are not over (drafts included)
    async fn count_open_tournaments(&self, server: &str) -> Result<usize>;

    /// Tournaments in these statuses whose `starts_at` is before `until`
    /// (crond's work list), soonest first
    async fn fetch_tournaments_in(
        &self,
        statuses: &[TournamentStatus],
        until: Timestamp,
    ) -> Result<Vec<Tournament>>;

    /// Finished or cancelled tournaments that still have a commentary room
    /// and ended at or before `before`
    async fn fetch_tournaments_with_commentary_over(
        &self,
        before: Timestamp,
    ) -> Result<Vec<Tournament>>;

    /// Finished tournaments that repeat weekly and have no next edition yet
    async fn fetch_tournaments_to_repeat(
        &self,
        after: Option<&str>,
        limit: i64,
    ) -> Result<Vec<Tournament>>;

    /// Tournaments whose commentary room is on air
    async fn fetch_tournaments_on_air(&self) -> Result<Vec<Tournament>>;

    /// Finished or cancelled tournaments, not archived, that ended at or
    /// before `before`, by id after `after`
    async fn fetch_tournaments_to_archive(
        &self,
        before: Timestamp,
        after: Option<&str>,
        limit: i64,
    ) -> Result<Vec<Tournament>>;

    /// Remove a tournament's matches, log and MVP votes (archiving)
    async fn delete_tournament_history(&self, id: &str) -> Result<()>;

    /// Add seconds on air to a server's day (`YYYY-MM-DD`, UTC)
    async fn add_commentary_seconds(&self, server: &str, day: &str, seconds: u64) -> Result<()>;

    /// Seconds a server's commentary rooms were on air on a day
    async fn fetch_commentary_seconds(&self, server: &str, day: &str) -> Result<u64>;

    /// The tournament whose commentary room this channel is
    async fn fetch_tournament_by_commentary_channel(
        &self,
        channel: &str,
    ) -> Result<Option<Tournament>>;

    /// Drafts whose registration opens at or before `now`
    async fn fetch_drafts_to_open(&self, now: Timestamp) -> Result<Vec<Tournament>>;

    /// Public tournaments for Discover, soonest start first
    async fn fetch_public_tournaments(
        &self,
        query: &PublicTournamentQuery,
    ) -> Result<Vec<Tournament>>;

    /// Public tournaments in these statuses; with `between`, only those
    /// starting in that time
    async fn count_public_tournaments(
        &self,
        statuses: &[TournamentStatus],
        between: Option<(Timestamp, Timestamp)>,
    ) -> Result<usize>;

    /// Public tournaments that take registrations now: in Registration or
    /// CheckIn, before `registration_closes_at`
    async fn count_open_registration(&self, now: Timestamp) -> Result<usize>;

    /// Ids of the tournaments with a match being played now
    async fn fetch_tournament_ids_in_play(&self) -> Result<Vec<String>>;

    /// Public running tournaments with a match being played now (LIVE on
    /// Discover means a match in play, not only the Running status)
    async fn count_public_tournaments_in_play(&self) -> Result<usize>;

    /// Remove a tournament with its entries, matches, log and MVP votes
    async fn delete_tournament(&self, id: &str) -> Result<()>;

    async fn insert_tournament_participant(
        &self,
        participant: &TournamentParticipant,
    ) -> Result<()>;

    async fn fetch_tournament_participant(&self, id: &str) -> Result<TournamentParticipant>;

    /// Write an entry read at `participant.revision`: stored with the
    /// revision one up; `TournamentConflict { busy }` when somebody wrote it
    /// meanwhile (use `save_participant`, which keeps the copy in step)
    async fn update_tournament_participant(
        &self,
        participant: &TournamentParticipant,
    ) -> Result<()>;

    async fn delete_tournament_participant(&self, id: &str) -> Result<()>;

    /// Entries of a tournament by id; with `statuses`, only those
    async fn fetch_tournament_participants(
        &self,
        tournament: &str,
        statuses: &[TournamentParticipantStatus],
        after: Option<&str>,
        limit: i64,
    ) -> Result<Vec<TournamentParticipant>>;

    /// How many entries of a tournament are in these statuses
    async fn count_tournament_participants(
        &self,
        tournament: &str,
        statuses: &[TournamentParticipantStatus],
    ) -> Result<usize>;

    /// The entry a person is a member of, or invited to
    async fn fetch_tournament_entry_of(
        &self,
        tournament: &str,
        user: &str,
        invited_too: bool,
    ) -> Result<Option<TournamentParticipant>>;

    /// Entries a person is a member of, newest first, after `after`
    async fn fetch_tournament_entries_of_user(
        &self,
        user: &str,
        after: Option<&str>,
        limit: i64,
    ) -> Result<Vec<TournamentParticipant>>;

    /// Write the matches of a tournament (new ones)
    async fn insert_tournament_matches(&self, matches: &[TournamentMatch]) -> Result<()>;

    async fn fetch_tournament_match(&self, id: &str) -> Result<TournamentMatch>;

    /// Write a match if nobody wrote it since `previous`. Returns false
    /// when somebody did.
    async fn update_tournament_match(
        &self,
        m: &TournamentMatch,
        previous: Timestamp,
    ) -> Result<bool>;

    /// Every match of a tournament, in bracket order
    async fn fetch_tournament_matches(&self, tournament: &str) -> Result<Vec<TournamentMatch>>;

    /// Ready matches that became ready at or before `before` (no-shows)
    async fn fetch_ready_tournament_matches(
        &self,
        before: Timestamp,
        after: Option<&str>,
        limit: i64,
    ) -> Result<Vec<TournamentMatch>>;

    /// Running matches last changed at or before `before`: played, but no
    /// result came (a referee decides)
    async fn fetch_stale_running_tournament_matches(
        &self,
        before: Timestamp,
        after: Option<&str>,
        limit: i64,
    ) -> Result<Vec<TournamentMatch>>;

    /// Matches not decided whose agreed time is at or before `before` and
    /// whose sides were not reminded yet
    async fn fetch_scheduled_tournament_matches(
        &self,
        before: Timestamp,
        after: Option<&str>,
        limit: i64,
    ) -> Result<Vec<TournamentMatch>>;

    /// Remove every match of a tournament (a draw that did not finish)
    async fn delete_tournament_matches(&self, tournament: &str) -> Result<()>;

    /// Add a category to a server, in one write
    async fn add_server_category(&self, server: &str, category: &crate::Category) -> Result<()>;

    /// Add a channel to a server and to one of its categories, in one write
    async fn add_server_channel(&self, server: &str, channel: &str, category: &str) -> Result<()>;

    /// A deleted account's MVP votes keep counting, without their voter
    /// (a new id, no voter)
    async fn anonymise_tournament_votes_of(&self, user: &str) -> Result<()>;

    /// How many entries a person is in, invited to or a substitute of
    async fn count_tournament_places_of(&self, tournament: &str, user: &str) -> Result<usize>;

    /// Decided matches that still have a room and were decided at or
    /// before `before`
    async fn fetch_tournament_matches_with_rooms(
        &self,
        before: Timestamp,
    ) -> Result<Vec<TournamentMatch>>;

    /// Finished tournaments whose MVP vote is still open and that ended at
    /// or before `before`
    async fn fetch_tournaments_mvp_due(&self, before: Timestamp) -> Result<Vec<Tournament>>;

    /// A vote (a second one of the same person: `TournamentConflict`
    /// `already_voted`)
    async fn insert_tournament_vote(&self, vote: &TournamentVote) -> Result<()>;

    async fn fetch_tournament_votes(&self, tournament: &str) -> Result<Vec<TournamentVote>>;

    async fn insert_tournament_log(&self, entry: &TournamentLogEntry) -> Result<()>;

    /// The log of a tournament, newest first
    async fn fetch_tournament_log(
        &self,
        tournament: &str,
        before: Option<&str>,
        limit: i64,
    ) -> Result<Vec<TournamentLogEntry>>;
}
