//! Tournaments: a server runs a game tournament inside Zrzur, from
//! registration and check-in through the bracket and match rooms to a
//! champion. Text only: there is no money anywhere (no entry fees, no
//! bets, a prize is a line of text).

use iso8601_timestamp::Timestamp;

#[cfg(feature = "validator")]
use validator::Validate;

use super::File;

auto_derived!(
    /// A server's tournament settings (Server settings → Tournaments). Off
    /// until someone with Manage Server turns them on; the other fields are
    /// what new tournaments start with.
    #[derive(Default)]
    pub struct ServerTournaments {
        /// Tournaments are on in this server
        #[cfg_attr(feature = "serde", serde(default))]
        pub enabled: bool,
        /// Default announcement channel (a text channel of the server)
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub announce_channel: Option<String>,
        /// Default role for everyone registered
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub participant_role: Option<String>,
        /// Default role for the champion
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub champion_role: Option<String>,
        /// Default referees (members, up to 20)
        #[cfg_attr(feature = "serde", serde(default))]
        pub referees: Vec<String>,
        /// New tournaments are listed on Discover unless the organiser says
        /// otherwise
        #[cfg_attr(feature = "serde", serde(default))]
        pub public_by_default: bool,
    }
);

auto_derived!(
    /// How a tournament is played
    #[derive(Copy, Hash)]
    pub enum TournamentFormat {
        /// Lose once and you are out
        SingleElimination,
        /// Winners and losers bracket, then one grand final
        DoubleElimination,
        /// Everyone plays everyone (league)
        RoundRobin,
        /// Round robin groups, then the best of each group play single
        /// elimination
        GroupsKnockout,
    }

    /// Where a tournament is meant for (a label; nobody is kept out by it).
    /// World regions; the four finer Arab ones came first and stay readable
    /// for what was saved with them, counted inside `Mena`.
    #[derive(Copy, Hash)]
    pub enum TournamentRegion {
        All,
        Europe,
        NorthAmerica,
        SouthAmerica,
        /// The Middle East and North Africa
        Mena,
        Africa,
        Asia,
        Oceania,
        Gulf,
        Levant,
        Egypt,
        Maghreb,
    }

    /// Where a tournament stands
    #[derive(Copy, Hash)]
    pub enum TournamentStatus {
        /// Seen by organisers only; opens at `registration_opens_at`
        Draft,
        /// People register
        Registration,
        /// Registered participants confirm they are there
        CheckIn,
        /// The bracket is played
        Running,
        /// Over, with a champion
        Finished,
        /// Called off
        Cancelled,
    }

    /// A step an organiser takes by hand (`POST .../state`)
    #[derive(Copy, Hash)]
    #[cfg_attr(feature = "serde", serde(rename_all = "lowercase"))]
    pub enum TournamentTransition {
        /// Draft → Registration
        Open,
        /// Registration → CheckIn
        Checkin,
        /// Registration or CheckIn → Running
        Start,
        /// Running → Finished (every match must be decided)
        Finish,
        /// Anything not over → Cancelled
        Cancel,
    }

    /// Where an entry stands
    #[derive(Copy, Hash)]
    pub enum TournamentParticipantStatus {
        /// Waiting for the organiser's approval, or a team that is not
        /// complete yet
        Pending,
        /// Has a place
        Registered,
        /// Waits for a place to free
        Waitlisted,
        /// Has a place and checked in
        CheckedIn,
        /// Out of the running (lost)
        Eliminated,
        /// Removed by a referee or organiser (with a reason)
        Disqualified,
        /// Left the tournament, or missed the check-in
        Withdrawn,
    }

    /// Which part of the bracket a match belongs to
    #[derive(Hash)]
    pub enum TournamentBracket {
        /// Single elimination, the winners bracket of double elimination,
        /// and the knockout stage of groups → knockout
        Winners,
        /// Losers bracket of double elimination
        Losers,
        /// Final of double elimination
        GrandFinal,
        /// A group of groups → knockout (0-based)
        Group { index: u32 },
        /// Round robin
        League,
    }

    /// One of the two sides of a match
    #[derive(Copy, Hash)]
    #[cfg_attr(feature = "serde", serde(rename_all = "lowercase"))]
    pub enum TournamentSlot {
        A,
        B,
    }

    /// Where a match stands
    #[derive(Copy, Hash)]
    pub enum TournamentMatchStatus {
        /// Waiting for its sides
        Pending,
        /// Both sides are known; waiting for them to be ready
        Ready,
        /// Both sides said they are ready
        Running,
        /// The reports differ, or neither side showed up: a referee decides
        Disputed,
        /// Decided
        Done,
    }

    /// How a result was reached
    #[derive(Copy, Hash)]
    pub enum TournamentDecision {
        /// Both sides reported the same score
        Agreed,
        /// A referee or organiser set it
        Referee,
        /// The other side did not show up in time
        NoShow,
        /// There was no opponent
        Bye,
        /// The other side was disqualified or withdrew
        Disqualified,
    }

    /// Kinds of decision in the tournament's log
    #[derive(Copy, Hash)]
    pub enum TournamentLogAction {
        Create,
        Edit,
        Open,
        CheckIn,
        Start,
        Finish,
        Cancel,
        Referees,
        Approve,
        Reject,
        Disqualify,
        Seeds,
        Resolve,
        NoShow,
        Promote,
        Stream,
        Commentary,
        Veto,
        Schedule,
        Clone,
        Mvp,
        Substitute,
    }

    /// Why a commentary room closed
    #[derive(Copy)]
    pub enum TournamentCommentaryClosedReason {
        /// The server's hours on air for the UTC day are used up
        DailyLimit,
        /// The instance had as many rooms on air as it may
        InstanceBusy,
        /// An organiser switched the commentary off
        Organiser,
        /// The tournament finished or was cancelled
        TournamentOver,
    }

    /// The game a tournament is played in
    pub struct TournamentGame {
        /// Name of the game (1 to 48 characters)
        pub name: String,
        /// Icon of the game
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub icon: Option<File>,
    }

    /// A game from the catalogue on a tournament: its name and pictures are
    /// copied when it is picked, so the tournament keeps them whatever the
    /// source does later
    pub struct TournamentGameRef {
        /// `igdb:<id>` or `steam:<app id>`
        pub id: String,
        pub source: super::GameSource,
        pub name: String,
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub cover: Option<String>,
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub icon: Option<String>,
    }

    /// Live commentary: one or two commentators talk in a voice room, the
    /// audience listens and writes in the room's chat
    #[cfg_attr(feature = "validator", derive(Validate))]
    pub struct TournamentCommentary {
        #[cfg_attr(feature = "serde", serde(default))]
        pub enabled: bool,
        /// Commentators (1 to 2 members)
        #[cfg_attr(feature = "validator", validate(length(min = 1, max = 2)))]
        pub commentators: Vec<String>,
        /// The match being commented on
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub r#match: Option<String>,
        /// On air since (set by the server: the first commentator joining, or
        /// opening the room; ignored in requests)
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub on_air_since: Option<Timestamp>,
        /// Closed at this time (see `closed_reason`); reopening clears it
        /// (set by the server)
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub closed_at: Option<Timestamp>,
        /// Why the room closed (with `closed_at`; set by the server)
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub closed_reason: Option<TournamentCommentaryClosedReason>,
        /// When the room closes while on air on a server with a daily limit
        /// (`tournament_commentary_hours`): now + the time the server has
        /// left today, shared by its rooms on air (set by the server)
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub closes_at: Option<Timestamp>,
        /// Time on air counted into the server's day up to here (server only)
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub counted_until: Option<Timestamp>,
        /// The closing notice went out for the current broadcast (server only)
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "crate::if_false", default)
        )]
        pub closing_notified: bool,
    }

    /// Pointing the commentary at a match
    pub struct DataTournamentCommentaryMatch {
        pub r#match: String,
    }

    /// Series length of the matches
    pub struct TournamentBestOf {
        /// Every match: 1, 3, 5 or 7
        pub default: u32,
        /// The final (also the grand final): 1, 3, 5 or 7; absent: `default`
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub r#final: Option<u32>,
    }

    /// Groups of groups → knockout
    pub struct TournamentGroups {
        /// How many groups (2 to 32)
        pub count: u32,
        /// How many of each group go on to the knockout (1 to 4)
        pub advance: u32,
    }

    /// Who may register
    #[derive(Default)]
    pub struct TournamentEligibility {
        /// Only members of the server
        #[cfg_attr(feature = "serde", serde(default))]
        pub members_only: bool,
        /// The account is at least this many days old (0 to 3650)
        #[cfg_attr(feature = "serde", serde(default))]
        pub min_account_age_days: u32,
        /// An organiser approves each entry
        #[cfg_attr(feature = "serde", serde(default))]
        pub approval_required: bool,
    }

    /// A tournament of a server
    pub struct Tournament {
        /// Unique id
        #[cfg_attr(feature = "serde", serde(rename = "_id"))]
        pub id: String,
        /// Server it belongs to
        pub server: String,
        /// Who created it
        pub creator: String,
        /// Name (1 to 64 characters)
        pub name: String,
        /// The game
        pub game: TournamentGame,
        /// The game picked from the catalogue, as it was when picked (the
        /// free-text `game` stays as the fallback)
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub game_ref: Option<TournamentGameRef>,
        /// How it is played
        pub format: TournamentFormat,
        /// People per entry (1 to 10; 1 is solo)
        pub team_size: u32,
        /// Entries with a place (2 to 1024); more wait on the waitlist
        pub max_participants: u32,
        /// Registration opens (a draft opens itself then)
        pub registration_opens_at: Timestamp,
        /// Registration closes
        pub registration_closes_at: Timestamp,
        /// Play starts
        pub starts_at: Timestamp,
        /// Check-in opens this many minutes before the start (0: no
        /// check-in, else 5 to 180)
        pub checkin_minutes: u32,
        /// Series length
        pub best_of: TournamentBestOf,
        /// Groups (format `GroupsKnockout` only)
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub groups: Option<TournamentGroups>,
        /// Rules (up to 4000 characters)
        #[cfg_attr(feature = "serde", serde(default))]
        pub rules: String,
        /// Region
        pub region: TournamentRegion,
        /// Prize, text only (up to 200 characters)
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub prize: Option<String>,
        /// Who may register
        #[cfg_attr(feature = "serde", serde(default))]
        pub eligibility: TournamentEligibility,
        /// Listed on Discover
        #[cfg_attr(feature = "serde", serde(default))]
        pub public: bool,
        /// Text channel where it is announced
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub announce_channel: Option<String>,
        /// Referees: settle disputes, set results, disqualify
        #[cfg_attr(feature = "serde", serde(default))]
        pub referees: Vec<String>,
        /// Role every registered person gets
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub participant_role: Option<String>,
        /// Role the champion's people get
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub champion_role: Option<String>,
        /// Where it stands
        pub status: TournamentStatus,
        /// The winning entry (a participant id)
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub champion: Option<String>,
        /// A side not ready this many minutes after its match was called
        /// loses (5 to 60)
        pub no_show_minutes: u32,
        /// The reminder before the check-in closes went out
        #[cfg_attr(feature = "serde", serde(default))]
        pub checkin_reminded: bool,
        /// Seeds come from the organiser's order (`PUT .../seeds`); else
        /// they are drawn at random when it starts
        #[cfg_attr(feature = "serde", serde(default))]
        pub manual_seeding: bool,
        /// Category of the match rooms and the commentary room ("Tournament")
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub room_category: Option<String>,
        /// Live commentary
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub commentary: Option<TournamentCommentary>,
        /// The commentary voice channel, while it exists
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub commentary_channel: Option<String>,
        /// When it finished or was cancelled
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub ended_at: Option<Timestamp>,
        /// Asked when registering (up to 5: in-game id, rank, platform…)
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Vec::is_empty", default)
        )]
        pub questions: Vec<TournamentQuestion>,
        /// Registering needs "I accept the rules"
        #[cfg_attr(feature = "serde", serde(default))]
        pub rules_acceptance: bool,
        /// Map veto before each match
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub veto: Option<TournamentVeto>,
        /// League and group play: each round lasts this many days from the
        /// start, and its matches are scheduled inside it
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub round_days: Option<u32>,
        /// A new edition is made a week later when this one finishes
        /// (Level 3)
        #[cfg_attr(feature = "serde", serde(default))]
        pub repeat_weekly: bool,
        /// The tournament this one was copied from
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub copied_from: Option<String>,
        /// The edition made after this one (repeat weekly)
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub next_edition: Option<String>,
        /// Most valuable player, as the participants voted (a user)
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub mvp: Option<String>,
        /// The MVP vote is over
        #[cfg_attr(feature = "serde", serde(default))]
        pub mvp_closed: bool,
        /// Its history is pruned (`tournament_history_days`): the matches,
        /// log and votes are gone; the summary, `final_standings`, entries
        /// and trophies stay
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "crate::if_false", default)
        )]
        pub archived: bool,
        /// The league or group tables as they stood when it was archived
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Vec::is_empty", default)
        )]
        pub final_standings: Vec<Vec<TournamentStanding>>,
        pub created_at: Timestamp,
        pub updated_at: Timestamp,
    }

    /// A question asked when registering
    #[cfg_attr(feature = "validator", derive(Validate))]
    pub struct TournamentQuestion {
        /// Id of the question within the tournament
        #[cfg_attr(feature = "validator", validate(length(min = 1, max = 32)))]
        pub id: String,
        /// What is asked
        #[cfg_attr(feature = "validator", validate(length(min = 1, max = 48)))]
        pub label: String,
        /// An answer is needed
        #[cfg_attr(feature = "serde", serde(default))]
        pub required: bool,
    }

    /// An answer to a registration question (up to 100 characters)
    pub struct TournamentAnswer {
        pub question: String,
        pub value: String,
    }

    /// An entry: one person (solo) or a team
    pub struct TournamentParticipant {
        /// Unique id
        #[cfg_attr(feature = "serde", serde(rename = "_id"))]
        pub id: String,
        /// Tournament
        pub tournament: String,
        /// Server of the tournament
        pub server: String,
        /// Team name, or the person's name
        pub name: String,
        /// The Zrzur team (proposal 0008) this entry plays for; its name,
        /// tag and logo were copied from the team when it registered
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub team: Option<String>,
        /// The team's tag (Zrzur team entries)
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub team_tag: Option<String>,
        /// The team's logo (Zrzur team entries)
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub team_logo: Option<File>,
        /// Registers, invites and reports (the person, when solo)
        pub captain: String,
        /// Everyone in the entry, the captain included
        pub members: Vec<String>,
        /// Invited to the team, not answered yet
        #[cfg_attr(feature = "serde", serde(default))]
        pub invited: Vec<String>,
        pub status: TournamentParticipantStatus,
        /// An organiser approved it (tournaments with approval)
        #[cfg_attr(feature = "serde", serde(default))]
        pub approved: bool,
        /// When it joined the waitlist (order of promotion)
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub waitlist_at: Option<Timestamp>,
        /// When it checked in (also on the waitlist)
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub checked_in_at: Option<Timestamp>,
        /// Seed (1 is the strongest)
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub seed: Option<u32>,
        /// Group (groups → knockout, 0-based), once it started
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub group: Option<u32>,
        /// Why it was disqualified
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub dq_reason: Option<String>,
        /// Answers to the registration questions (seen by the captain,
        /// organisers and referees only)
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Vec::is_empty", default)
        )]
        pub answers: Vec<TournamentAnswer>,
        /// When the captain accepted the rules
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub rules_accepted_at: Option<Timestamp>,
        /// Members who accepted the rules, each for themselves (the captain
        /// when registering, every other member when accepting the invite)
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Vec::is_empty", default)
        )]
        pub rules_accepted_by: Vec<String>,
        /// Substitutes (up to 2), swapped in by the captain between matches
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Vec::is_empty", default)
        )]
        pub substitutes: Vec<String>,
        /// People the captain asked to be a substitute; they accept like a
        /// team invitation (eligibility and rules included)
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Vec::is_empty", default)
        )]
        pub invited_substitutes: Vec<String>,
        /// Goes up with every write; a write from an older copy is refused
        #[cfg_attr(feature = "serde", serde(default))]
        pub revision: u32,
        pub created_at: Timestamp,
    }

    /// Where a match's winner or loser goes next
    pub struct TournamentNext {
        /// Match id
        pub r#match: String,
        pub slot: TournamentSlot,
    }

    /// A side's report of a match
    pub struct TournamentReport {
        pub score_a: u32,
        pub score_b: u32,
        /// Screenshots (file ids, tag `attachments`)
        #[cfg_attr(feature = "serde", serde(default))]
        pub evidence: Vec<String>,
        /// Who reported
        pub by: String,
        pub at: Timestamp,
    }

    /// Both sides' reports
    #[derive(Default)]
    pub struct TournamentReports {
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub a: Option<TournamentReport>,
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub b: Option<TournamentReport>,
    }

    /// A decided match
    pub struct TournamentResult {
        pub score_a: u32,
        pub score_b: u32,
        /// Winning participant
        pub winner: String,
        pub decided: TournamentDecision,
    }

    /// A match. A match that is `Done` without a `result` had no sides at
    /// all (two byes met) and is skipped.
    pub struct TournamentMatch {
        /// Unique id
        #[cfg_attr(feature = "serde", serde(rename = "_id"))]
        pub id: String,
        pub tournament: String,
        pub bracket: TournamentBracket,
        /// Round in its bracket (1 is the first)
        pub round: u32,
        /// Place in its round (0-based)
        pub position: u32,
        pub best_of: u32,
        /// Side A (a participant id), once known
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub a: Option<String>,
        /// Side B, once known
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub b: Option<String>,
        /// Where the winner goes
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub next_win: Option<TournamentNext>,
        /// Where the loser goes (double elimination)
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub next_lose: Option<TournamentNext>,
        pub status: TournamentMatchStatus,
        #[cfg_attr(feature = "serde", serde(default))]
        pub reports: TournamentReports,
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub result: Option<TournamentResult>,
        /// When it became ready
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub ready_at: Option<Timestamp>,
        /// Side A said it is ready
        #[cfg_attr(feature = "serde", serde(default))]
        pub ready_a: bool,
        /// Side B said it is ready
        #[cfg_attr(feature = "serde", serde(default))]
        pub ready_b: bool,
        /// The no-show reminder went out
        #[cfg_attr(feature = "serde", serde(default))]
        pub reminded: bool,
        /// When both sides were called (the "match ready" message went
        /// out, in the match room or the announcement channel); the no-show
        /// wait counts from here. None while nobody was called yet (no room
        /// free, no channel to call in): then nobody loses for not coming.
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub called_at: Option<Timestamp>,
        /// Private text channel of the match
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub text_channel: Option<String>,
        /// Private voice channel of the match
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub voice_channel: Option<String>,
        /// Where it is streamed
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub stream_url: Option<String>,
        /// Map veto so far, in order
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Vec::is_empty", default)
        )]
        pub veto: Vec<TournamentVetoStep>,
        /// Agreed time (league and group play); the no-show wait counts
        /// from here
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub scheduled_at: Option<Timestamp>,
        /// A time one captain proposed, waiting for the other
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub proposal: Option<TournamentProposal>,
        /// The sides were reminded of the agreed time
        #[cfg_attr(feature = "serde", serde(default))]
        pub schedule_reminded: bool,
        pub updated_at: Timestamp,
    }

    /// The map (or character) veto of a tournament's matches: the captains
    /// ban in turn, then pick in turn as many as the series has games; the
    /// last map left is the decider
    #[cfg_attr(feature = "validator", derive(Validate))]
    pub struct TournamentVeto {
        /// Maps to choose from (2 to 15, 1 to 32 characters each)
        #[cfg_attr(feature = "validator", validate(length(min = 2, max = 15)))]
        pub maps: Vec<String>,
        /// Bans before the picks (0 to 6), side a first
        #[cfg_attr(feature = "serde", serde(default))]
        pub bans: u32,
    }

    /// What a veto step did
    pub enum TournamentVetoAction {
        Ban,
        Pick,
        /// The one map left, taken by itself
        Decider,
    }

    /// One step of a match's veto
    pub struct TournamentVetoStep {
        /// Who took it (none for the decider)
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub slot: Option<TournamentSlot>,
        pub action: TournamentVetoAction,
        pub map: String,
    }

    /// Copying a tournament ("Run again"): a new draft with the same
    /// settings, its times moved so it starts at `starts_at` (default: a
    /// week after the original, or the first such week still ahead)
    #[derive(Default)]
    pub struct DataTournamentClone {
        #[cfg_attr(feature = "serde", serde(default))]
        pub starts_at: Option<Timestamp>,
    }

    /// A match time one side proposed
    pub struct TournamentProposal {
        pub at: Timestamp,
        pub slot: TournamentSlot,
    }

    /// Proposing (a captain) or setting (organiser, referee) a match time.
    /// The same time from the other captain accepts the proposal.
    pub struct DataTournamentSchedule {
        pub at: Timestamp,
    }

    /// A captain's veto step
    pub struct DataTournamentVeto {
        pub map: String,
    }

    /// A decision in a tournament (its audit log)
    pub struct TournamentLogEntry {
        #[cfg_attr(feature = "serde", serde(rename = "_id"))]
        pub id: String,
        pub tournament: String,
        /// Who decided (empty: Zrzur itself, on schedule)
        pub actor: String,
        pub action: TournamentLogAction,
        /// What it was about (a participant or match id)
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub target: Option<String>,
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub reason: Option<String>,
        pub at: Timestamp,
    }

    /// A row of the standings (round robin, groups)
    pub struct TournamentStanding {
        pub participant: String,
        pub played: u32,
        pub wins: u32,
        pub losses: u32,
        pub score_for: u32,
        pub score_against: u32,
    }

    /// A tournament with what you may do there
    pub struct TournamentView {
        pub tournament: Tournament,
        /// Entries with a place (registered or checked in)
        pub registered: u32,
        /// Entries on the waitlist
        pub waitlisted: u32,
        /// Your own entry
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub entry: Option<TournamentParticipant>,
        /// You organise it (Manage Tournaments)
        pub organiser: bool,
        /// You referee it (named, or an organiser)
        pub referee: bool,
    }

    /// The matches of a tournament
    pub struct TournamentMatches {
        pub matches: Vec<TournamentMatch>,
        /// Standings of the league, or of each group (index = group)
        #[cfg_attr(feature = "serde", serde(default))]
        pub standings: Vec<Vec<TournamentStanding>>,
    }

    /// An entry as the public bracket page shows it: a name, no accounts
    pub struct PublicTournamentEntry {
        #[cfg_attr(feature = "serde", serde(rename = "_id"))]
        pub id: String,
        pub name: String,
        pub status: TournamentParticipantStatus,
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub seed: Option<u32>,
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub group: Option<u32>,
    }

    /// The read-only bracket page (`zrzur.com/t/<id>`, no sign-in): the
    /// tournament, its server, the entries by name, the matches without
    /// reports or rooms, and the standings
    pub struct PublicTournament {
        pub tournament: Tournament,
        pub server_name: String,
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub server_icon: Option<File>,
        /// Entries in play (registered, checked in, and later eliminated,
        /// champion or disqualified); not the waitlist
        pub entries: Vec<PublicTournamentEntry>,
        /// Entries on the waitlist
        #[cfg_attr(feature = "serde", serde(default))]
        pub waitlisted: u32,
        pub matches: Vec<TournamentMatch>,
        #[cfg_attr(feature = "serde", serde(default))]
        pub standings: Vec<Vec<TournamentStanding>>,
    }

    /// A page of Discover tournaments
    pub struct DiscoverTournamentPage {
        /// Featured ones first, then by start
        pub tournaments: Vec<DiscoverTournament>,
        /// Pass as `after` for the next page (absent: the last page). It
        /// follows the start order, not the featured-first order of the page.
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub next: Option<String>,
    }

    /// A tournament on Discover
    pub struct DiscoverTournament {
        pub tournament: Tournament,
        pub server_name: String,
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub server_icon: Option<File>,
        /// Entries with a place
        pub registered: u32,
        /// Featured (the server's level includes it): shown first
        #[cfg_attr(feature = "serde", serde(default))]
        pub featured: bool,
        /// A match of it is being played now (LIVE only then)
        #[cfg_attr(feature = "serde", serde(default))]
        pub in_play: bool,
    }

    /// The Discover summary line
    #[derive(Default)]
    pub struct DiscoverTournamentSummary {
        /// Public tournaments that start today (UTC)
        pub starting_today: u32,
        /// Public tournaments open for registration
        pub open_registration: u32,
        /// Public tournaments with a match being played now
        pub live_now: u32,
    }

    /// One tournament someone took part in
    pub struct TournamentProfileEntry {
        pub tournament: Tournament,
        pub participant: TournamentParticipant,
        /// Their entry won it
        pub champion: bool,
        /// They were voted most valuable player
        #[cfg_attr(feature = "serde", serde(default))]
        pub mvp: bool,
    }

    /// Tournaments of a person
    pub struct TournamentProfile {
        /// Newest first
        pub entries: Vec<TournamentProfileEntry>,
        /// Tournaments won, or where they were voted MVP (also among
        /// `entries` when on this page)
        pub trophies: Vec<TournamentProfileEntry>,
    }

    /// One participant's MVP vote (one per person, never for yourself)
    pub struct TournamentVote {
        /// `<tournament>:<voter>`
        #[cfg_attr(feature = "serde", serde(rename = "_id"))]
        pub id: String,
        pub tournament: String,
        pub voter: String,
        pub candidate: String,
        pub at: Timestamp,
    }

    /// Votes for one person
    pub struct TournamentVoteCount {
        pub user: String,
        pub votes: u32,
    }

    /// Where the MVP vote stands
    pub struct TournamentMvp {
        /// Most votes first
        pub counts: Vec<TournamentVoteCount>,
        /// Your vote
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub mine: Option<String>,
        /// When voting ends
        pub closes_at: Timestamp,
        /// The result once voting ended
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub mvp: Option<String>,
    }

    /// A substitute of a team
    pub struct DataTournamentSubstitute {
        pub user: String,
    }

    /// Swapping a player out for a substitute
    pub struct DataTournamentSwap {
        /// The player who sits out (not the captain)
        pub out: String,
        /// The substitute who plays
        pub r#in: String,
    }

    /// Voting for the most valuable player
    pub struct DataTournamentVote {
        pub user: String,
    }

    /// A new tournament
    #[cfg_attr(feature = "validator", derive(Validate))]
    pub struct DataCreateTournament {
        #[cfg_attr(feature = "validator", validate(length(min = 1, max = 64)))]
        pub name: String,
        #[cfg_attr(feature = "validator", validate(length(min = 1, max = 48)))]
        pub game_name: String,
        /// Id of an uploaded icon (tag `icons`)
        #[cfg_attr(feature = "validator", validate(length(min = 1, max = 128)))]
        #[cfg_attr(feature = "serde", serde(default))]
        pub game_icon: Option<String>,
        /// A game from the catalogue (`GET /games/search`)
        #[cfg_attr(feature = "serde", serde(default))]
        pub game_ref: Option<super::DataGameRef>,
        pub format: TournamentFormat,
        #[cfg_attr(feature = "validator", validate(range(min = 1, max = 10)))]
        #[cfg_attr(feature = "serde", serde(default = "one"))]
        pub team_size: u32,
        #[cfg_attr(feature = "validator", validate(range(min = 2, max = 1024)))]
        pub max_participants: u32,
        pub registration_opens_at: Timestamp,
        pub registration_closes_at: Timestamp,
        pub starts_at: Timestamp,
        #[cfg_attr(feature = "validator", validate(range(min = 0, max = 180)))]
        #[cfg_attr(feature = "serde", serde(default))]
        pub checkin_minutes: u32,
        pub best_of: TournamentBestOf,
        #[cfg_attr(feature = "serde", serde(default))]
        pub groups: Option<TournamentGroups>,
        #[cfg_attr(feature = "validator", validate(length(max = 4000)))]
        #[cfg_attr(feature = "serde", serde(default))]
        pub rules: String,
        #[cfg_attr(feature = "serde", serde(default = "region_all"))]
        pub region: TournamentRegion,
        #[cfg_attr(feature = "validator", validate(length(max = 200)))]
        #[cfg_attr(feature = "serde", serde(default))]
        pub prize: Option<String>,
        #[cfg_attr(feature = "serde", serde(default))]
        pub eligibility: TournamentEligibility,
        /// Listed on Discover (default: the server's `public_by_default`)
        #[cfg_attr(feature = "serde", serde(default))]
        pub public: Option<bool>,
        /// Default: the server's announcement channel
        #[cfg_attr(feature = "validator", validate(length(min = 1, max = 128)))]
        #[cfg_attr(feature = "serde", serde(default))]
        pub announce_channel: Option<String>,
        #[cfg_attr(feature = "validator", validate(length(min = 1, max = 128)))]
        #[cfg_attr(feature = "serde", serde(default))]
        pub participant_role: Option<String>,
        #[cfg_attr(feature = "validator", validate(length(min = 1, max = 128)))]
        #[cfg_attr(feature = "serde", serde(default))]
        pub champion_role: Option<String>,
        #[cfg_attr(feature = "validator", validate(range(min = 5, max = 60)))]
        #[cfg_attr(feature = "serde", serde(default = "ten"))]
        pub no_show_minutes: u32,
        /// Referees (default: the server's default referees)
        #[cfg_attr(feature = "serde", serde(default))]
        pub referees: Option<Vec<String>>,
        /// Live commentary
        #[cfg_attr(feature = "serde", serde(default))]
        pub commentary: Option<TournamentCommentary>,
        /// Registration questions (up to 5)
        #[cfg_attr(feature = "validator", validate(length(max = 5)))]
        #[cfg_attr(feature = "serde", serde(default))]
        pub questions: Vec<TournamentQuestion>,
        /// Registering needs "I accept the rules"
        #[cfg_attr(feature = "serde", serde(default))]
        pub rules_acceptance: bool,
        /// Map veto before each match
        #[cfg_attr(feature = "serde", serde(default))]
        pub veto: Option<TournamentVeto>,
        /// League and group play: days per round (1 to 14)
        #[cfg_attr(feature = "validator", validate(range(min = 1, max = 14)))]
        #[cfg_attr(feature = "serde", serde(default))]
        pub round_days: Option<u32>,
        /// Make the next edition a week later by itself (Level 3)
        #[cfg_attr(feature = "serde", serde(default))]
        pub repeat_weekly: bool,
    }

    /// Fields of a tournament that can be removed
    pub enum FieldsTournament {
        GameIcon,
        GameRef,
        Prize,
        AnnounceChannel,
        ParticipantRole,
        ChampionRole,
        Groups,
        Commentary,
        Veto,
        RoundDays,
    }

    /// Changes to a tournament (times, size and format only before it runs)
    #[cfg_attr(feature = "validator", derive(Validate))]
    #[derive(Default)]
    pub struct DataEditTournament {
        #[cfg_attr(feature = "validator", validate(length(min = 1, max = 64)))]
        pub name: Option<String>,
        #[cfg_attr(feature = "validator", validate(length(min = 1, max = 48)))]
        pub game_name: Option<String>,
        #[cfg_attr(feature = "validator", validate(length(min = 1, max = 128)))]
        pub game_icon: Option<String>,
        /// A game from the catalogue (`GET /games/search`)
        #[cfg_attr(feature = "serde", serde(default))]
        pub game_ref: Option<super::DataGameRef>,
        pub format: Option<TournamentFormat>,
        #[cfg_attr(feature = "validator", validate(range(min = 1, max = 10)))]
        pub team_size: Option<u32>,
        #[cfg_attr(feature = "validator", validate(range(min = 2, max = 1024)))]
        pub max_participants: Option<u32>,
        pub registration_opens_at: Option<Timestamp>,
        pub registration_closes_at: Option<Timestamp>,
        pub starts_at: Option<Timestamp>,
        #[cfg_attr(feature = "validator", validate(range(min = 0, max = 180)))]
        pub checkin_minutes: Option<u32>,
        pub best_of: Option<TournamentBestOf>,
        pub groups: Option<TournamentGroups>,
        #[cfg_attr(feature = "validator", validate(length(max = 4000)))]
        pub rules: Option<String>,
        pub region: Option<TournamentRegion>,
        #[cfg_attr(feature = "validator", validate(length(min = 1, max = 200)))]
        pub prize: Option<String>,
        pub eligibility: Option<TournamentEligibility>,
        pub public: Option<bool>,
        #[cfg_attr(feature = "validator", validate(length(min = 1, max = 128)))]
        pub announce_channel: Option<String>,
        #[cfg_attr(feature = "validator", validate(length(min = 1, max = 128)))]
        pub participant_role: Option<String>,
        #[cfg_attr(feature = "validator", validate(length(min = 1, max = 128)))]
        pub champion_role: Option<String>,
        #[cfg_attr(feature = "validator", validate(range(min = 5, max = 60)))]
        pub no_show_minutes: Option<u32>,
        /// Live commentary (replaces it)
        pub commentary: Option<TournamentCommentary>,
        /// Registration questions (replaces them; before the start)
        #[cfg_attr(feature = "validator", validate(length(max = 5)))]
        pub questions: Option<Vec<TournamentQuestion>>,
        pub rules_acceptance: Option<bool>,
        /// Map veto (replaces it; before the start)
        pub veto: Option<TournamentVeto>,
        #[cfg_attr(feature = "validator", validate(range(min = 1, max = 14)))]
        pub round_days: Option<u32>,
        pub repeat_weekly: Option<bool>,
        /// Fields to remove
        #[cfg_attr(feature = "serde", serde(default))]
        pub remove: Vec<FieldsTournament>,
    }

    /// A step taken by hand
    pub struct DataTournamentState {
        pub to: TournamentTransition,
    }

    /// The referees (replaces the list; up to 20 members)
    pub struct DataTournamentReferees {
        pub referees: Vec<String>,
    }

    /// Registering: alone, as the captain of a new team (`team_name`), or
    /// with a Zrzur team (`team`, `roster`, `subs`)
    #[cfg_attr(feature = "validator", derive(Validate))]
    #[derive(Default)]
    pub struct DataTournamentRegister {
        /// Team name (1 to 32 characters); needed when the team size is
        /// above 1 and no `team` is given
        #[cfg_attr(feature = "validator", validate(length(min = 1, max = 32)))]
        #[cfg_attr(feature = "serde", serde(default))]
        pub team_name: Option<String>,
        /// A Zrzur team (proposal 0008) to register; the caller is its
        /// captain or a co-captain
        #[cfg_attr(feature = "serde", serde(default))]
        pub team: Option<String>,
        /// The players (`team_size` of them, the caller included), all
        /// members of `team`
        #[cfg_attr(feature = "validator", validate(length(max = 20)))]
        #[cfg_attr(feature = "serde", serde(default))]
        pub roster: Vec<String>,
        /// Substitutes (up to 2), members of `team`
        #[cfg_attr(feature = "validator", validate(length(max = 2)))]
        #[cfg_attr(feature = "serde", serde(default))]
        pub subs: Vec<String>,
        /// Answers to the registration questions
        #[cfg_attr(feature = "validator", validate(length(max = 5)))]
        #[cfg_attr(feature = "serde", serde(default))]
        pub answers: Vec<TournamentAnswer>,
        /// "I accept the rules" (needed when the tournament asks for it)
        #[cfg_attr(feature = "serde", serde(default))]
        pub accept_rules: bool,
    }

    /// Accepting a team invitation
    #[derive(Default)]
    pub struct DataTournamentAccept {
        /// "I accept the rules" (needed when the tournament asks for it;
        /// the captain's acceptance covers only the captain)
        #[cfg_attr(feature = "serde", serde(default))]
        pub accept_rules: bool,
    }

    /// Inviting someone to your team
    pub struct DataTournamentInvite {
        pub user: String,
    }

    /// Disqualifying an entry
    #[cfg_attr(feature = "validator", derive(Validate))]
    pub struct DataTournamentDisqualify {
        #[cfg_attr(feature = "validator", validate(length(min = 1, max = 500)))]
        pub reason: String,
    }

    /// Rejecting an entry
    #[cfg_attr(feature = "validator", derive(Validate))]
    #[derive(Default)]
    pub struct DataTournamentReject {
        #[cfg_attr(feature = "validator", validate(length(min = 1, max = 500)))]
        #[cfg_attr(feature = "serde", serde(default))]
        pub reason: Option<String>,
    }

    /// Seeding order (participant ids, strongest first)
    pub struct DataTournamentSeeds {
        pub order: Vec<String>,
    }

    /// A side's report
    #[cfg_attr(feature = "validator", derive(Validate))]
    pub struct DataTournamentReport {
        #[cfg_attr(feature = "validator", validate(range(max = 999)))]
        pub score_a: u32,
        #[cfg_attr(feature = "validator", validate(range(max = 999)))]
        pub score_b: u32,
        /// Uploaded screenshots (file ids, tag `attachments`, up to 4)
        #[cfg_attr(feature = "validator", validate(length(max = 4)))]
        #[cfg_attr(feature = "serde", serde(default))]
        pub evidence: Vec<String>,
    }

    /// A referee's decision
    #[cfg_attr(feature = "validator", derive(Validate))]
    pub struct DataTournamentResolve {
        #[cfg_attr(feature = "validator", validate(range(max = 999)))]
        pub score_a: u32,
        #[cfg_attr(feature = "validator", validate(range(max = 999)))]
        pub score_b: u32,
        /// Winning participant: side A or side B
        pub winner: String,
        #[cfg_attr(feature = "validator", validate(length(min = 1, max = 500)))]
        pub reason: String,
    }

    /// Where a match is streamed (absent or null: no stream)
    #[cfg_attr(feature = "validator", derive(Validate))]
    pub struct DataTournamentStream {
        #[cfg_attr(feature = "validator", validate(length(min = 1, max = 256)))]
        #[cfg_attr(feature = "serde", serde(default))]
        pub url: Option<String>,
    }

    /// Listing a server's tournaments
    #[cfg_attr(feature = "rocket", derive(rocket::FromForm))]
    pub struct OptionsTournamentList {
        /// Only this status (e.g. `Running`)
        pub status: Option<String>,
        /// Tournaments created before this one (id), newest first
        pub before: Option<String>,
        /// Page size (at most the default page)
        pub limit: Option<i64>,
    }

    /// Listing entries
    #[cfg_attr(feature = "rocket", derive(rocket::FromForm))]
    pub struct OptionsTournamentParticipants {
        pub status: Option<String>,
        /// Entries after this one (id)
        pub after: Option<String>,
        /// Page size (at most the default page)
        pub limit: Option<i64>,
    }

    /// Reading the log
    #[cfg_attr(feature = "rocket", derive(rocket::FromForm))]
    pub struct OptionsTournamentLog {
        /// Entries before this one (id), newest first
        pub before: Option<String>,
        /// Page size (at most the default page)
        pub limit: Option<i64>,
    }

    /// Discover's tournament list
    #[cfg_attr(feature = "rocket", derive(rocket::FromForm))]
    pub struct OptionsDiscoverTournaments {
        /// Game name (case-insensitive, exact)
        pub game: Option<String>,
        pub region: Option<String>,
        /// `Registration`, `CheckIn` or `Running` (default: all three)
        pub status: Option<String>,
        /// Tournaments after this one (id), soonest first
        pub after: Option<String>,
        /// Page size (at most the default page)
        pub limit: Option<i64>,
    }

    /// A person's tournaments
    #[cfg_attr(feature = "rocket", derive(rocket::FromForm))]
    pub struct OptionsUserTournaments {
        /// Entries after this one (participant id)
        pub after: Option<String>,
        /// Page size (at most the default page)
        pub limit: Option<i64>,
    }
);

#[cfg(feature = "serde")]
fn one() -> u32 {
    1
}

#[cfg(feature = "serde")]
fn ten() -> u32 {
    10
}

#[cfg(feature = "serde")]
fn region_all() -> TournamentRegion {
    TournamentRegion::All
}

impl TournamentStatus {
    /// Not over yet
    pub fn is_open(self) -> bool {
        !matches!(
            self,
            TournamentStatus::Finished | TournamentStatus::Cancelled
        )
    }

    /// The name as written in JSON
    pub fn parse(text: &str) -> Option<TournamentStatus> {
        Some(match text {
            "Draft" => TournamentStatus::Draft,
            "Registration" => TournamentStatus::Registration,
            "CheckIn" => TournamentStatus::CheckIn,
            "Running" => TournamentStatus::Running,
            "Finished" => TournamentStatus::Finished,
            "Cancelled" => TournamentStatus::Cancelled,
            _ => return None,
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            TournamentStatus::Draft => "Draft",
            TournamentStatus::Registration => "Registration",
            TournamentStatus::CheckIn => "CheckIn",
            TournamentStatus::Running => "Running",
            TournamentStatus::Finished => "Finished",
            TournamentStatus::Cancelled => "Cancelled",
        }
    }
}

impl TournamentParticipantStatus {
    /// Has a place in the tournament
    pub fn has_place(self) -> bool {
        matches!(
            self,
            TournamentParticipantStatus::Registered | TournamentParticipantStatus::CheckedIn
        )
    }

    /// Removed from play (disqualified or withdrawn)
    pub fn is_out(self) -> bool {
        matches!(
            self,
            TournamentParticipantStatus::Disqualified | TournamentParticipantStatus::Withdrawn
        )
    }

    pub fn parse(text: &str) -> Option<TournamentParticipantStatus> {
        Some(match text {
            "Pending" => TournamentParticipantStatus::Pending,
            "Registered" => TournamentParticipantStatus::Registered,
            "Waitlisted" => TournamentParticipantStatus::Waitlisted,
            "CheckedIn" => TournamentParticipantStatus::CheckedIn,
            "Eliminated" => TournamentParticipantStatus::Eliminated,
            "Disqualified" => TournamentParticipantStatus::Disqualified,
            "Withdrawn" => TournamentParticipantStatus::Withdrawn,
            _ => return None,
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            TournamentParticipantStatus::Pending => "Pending",
            TournamentParticipantStatus::Registered => "Registered",
            TournamentParticipantStatus::Waitlisted => "Waitlisted",
            TournamentParticipantStatus::CheckedIn => "CheckedIn",
            TournamentParticipantStatus::Eliminated => "Eliminated",
            TournamentParticipantStatus::Disqualified => "Disqualified",
            TournamentParticipantStatus::Withdrawn => "Withdrawn",
        }
    }
}

impl TournamentRegion {
    pub fn parse(text: &str) -> Option<TournamentRegion> {
        Some(match text {
            "All" => TournamentRegion::All,
            "Europe" => TournamentRegion::Europe,
            "NorthAmerica" => TournamentRegion::NorthAmerica,
            "SouthAmerica" => TournamentRegion::SouthAmerica,
            "Mena" => TournamentRegion::Mena,
            "Africa" => TournamentRegion::Africa,
            "Asia" => TournamentRegion::Asia,
            "Oceania" => TournamentRegion::Oceania,
            "Gulf" => TournamentRegion::Gulf,
            "Levant" => TournamentRegion::Levant,
            "Egypt" => TournamentRegion::Egypt,
            "Maghreb" => TournamentRegion::Maghreb,
            _ => return None,
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            TournamentRegion::All => "All",
            TournamentRegion::Europe => "Europe",
            TournamentRegion::NorthAmerica => "NorthAmerica",
            TournamentRegion::SouthAmerica => "SouthAmerica",
            TournamentRegion::Mena => "Mena",
            TournamentRegion::Africa => "Africa",
            TournamentRegion::Asia => "Asia",
            TournamentRegion::Oceania => "Oceania",
            TournamentRegion::Gulf => "Gulf",
            TournamentRegion::Levant => "Levant",
            TournamentRegion::Egypt => "Egypt",
            TournamentRegion::Maghreb => "Maghreb",
        }
    }

    /// What a filter by this region finds: the Middle East and North Africa
    /// takes in the four finer regions saved before it existed
    pub fn covers(self) -> &'static [TournamentRegion] {
        use TournamentRegion::*;
        match self {
            All => &[All],
            Europe => &[Europe],
            NorthAmerica => &[NorthAmerica],
            SouthAmerica => &[SouthAmerica],
            Mena => &[Mena, Gulf, Levant, Egypt, Maghreb],
            Africa => &[Africa],
            Asia => &[Asia],
            Oceania => &[Oceania],
            Gulf => &[Gulf],
            Levant => &[Levant],
            Egypt => &[Egypt],
            Maghreb => &[Maghreb],
        }
    }
}

/// The region names a filter by `text` finds (teams keep their region as
/// text): a known region with what it covers, anything else as it is
pub fn region_family(text: &str) -> Vec<String> {
    match TournamentRegion::parse(text) {
        Some(region) => region.covers().iter().map(|r| r.as_str().to_string()).collect(),
        None => vec![text.to_string()],
    }
}

#[cfg(test)]
mod region_tests {
    use super::*;

    #[test]
    fn regions_read_back_and_mena_takes_in_the_older_ones() {
        for name in [
            "All", "Europe", "NorthAmerica", "SouthAmerica", "Mena", "Africa", "Asia",
            "Oceania", "Gulf", "Levant", "Egypt", "Maghreb",
        ] {
            assert_eq!(TournamentRegion::parse(name).unwrap().as_str(), name);
        }
        assert_eq!(
            region_family("Mena"),
            vec!["Mena", "Gulf", "Levant", "Egypt", "Maghreb"]
        );
        assert_eq!(region_family("Levant"), vec!["Levant"]);
        assert_eq!(region_family("Somewhere"), vec!["Somewhere"]);
        assert!(TournamentRegion::parse("Mars").is_none());
    }
}

impl TournamentMatch {
    /// The participant on a side
    pub fn side(&self, slot: TournamentSlot) -> Option<&String> {
        match slot {
            TournamentSlot::A => self.a.as_ref(),
            TournamentSlot::B => self.b.as_ref(),
        }
    }

    /// Which side a participant is on
    pub fn slot_of(&self, participant: &str) -> Option<TournamentSlot> {
        if self.a.as_deref() == Some(participant) {
            Some(TournamentSlot::A)
        } else if self.b.as_deref() == Some(participant) {
            Some(TournamentSlot::B)
        } else {
            None
        }
    }

    /// Not decided yet
    pub fn is_open(&self) -> bool {
        self.status != TournamentMatchStatus::Done
    }
}
