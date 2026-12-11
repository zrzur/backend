//! Leagues (proposal 0030): a season for one game in one region, where
//! Zrzur teams earn ranking points from their places in finished public
//! tournaments. Prizes are placeholders: nothing here pays anything.

use iso8601_timestamp::Timestamp;

#[cfg(feature = "validator")]
use validator::Validate;

use super::{File, TeamCrest, TournamentRegion};

auto_derived!(
    /// The catalogue game of a season (as on a tournament's `game_ref`)
    pub struct LeagueGame {
        /// `igdb:<id>` or `steam:<app id>`
        pub id: String,
        pub name: String,
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub cover: Option<String>,
    }

    /// Ranking points for each placement tier
    #[derive(Copy)]
    pub struct LeaguePoints {
        pub first: u32,
        pub second: u32,
        /// 3rd and 4th
        pub top4: u32,
        /// 5th to 8th
        pub top8: u32,
        /// Played, placed lower
        pub played: u32,
    }

    /// A prize line of a season: a placeholder until Maher decides the
    /// amounts (proposal 0030, open question 1)
    pub struct LeaguePrize {
        /// First place covered (1-based)
        pub from: u32,
        /// Last place covered
        pub to: u32,
        /// Wings, when decided
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub wings: Option<u32>,
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub note: Option<String>,
    }

    /// A team that a closed season's prize would go to. Nothing is paid.
    pub struct LeaguePrizeHook {
        pub team: String,
        pub place: u32,
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub wings: Option<u32>,
        /// Always `NotAwarded` for now
        pub status: LeaguePrizeStatus,
    }

    #[derive(Copy)]
    pub enum LeaguePrizeStatus {
        NotAwarded,
    }

    /// Where a season stands (from its dates)
    #[derive(Copy)]
    pub enum LeagueState {
        Upcoming,
        Active,
        Closed,
    }

    /// The team of a table row
    pub struct LeagueTeam {
        #[cfg_attr(feature = "serde", serde(rename = "_id"))]
        pub id: String,
        pub name: String,
        pub tag: String,
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub logo: Option<File>,
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub crest: Option<TeamCrest>,
    }

    /// A row of a league table
    pub struct LeagueRow {
        /// Shared by tied teams
        pub rank: u32,
        pub team: LeagueTeam,
        pub points: u32,
        /// Results that count (the best ones, within the limits)
        pub counted: u32,
        /// Tournaments played in this season
        pub played: u32,
        /// First places
        pub titles: u32,
        /// Places 1 to 4
        pub top4: u32,
    }

    /// A season of a league
    pub struct LeagueSeason {
        #[cfg_attr(feature = "serde", serde(rename = "_id"))]
        pub id: String,
        pub name: String,
        pub game: LeagueGame,
        pub region: TournamentRegion,
        pub starts_at: Timestamp,
        pub ends_at: Timestamp,
        pub points: LeaguePoints,
        /// How many of a team's best results count
        pub best_results: u32,
        /// How many counted results may come from one server
        pub per_server: u32,
        /// Team entries a tournament needs to count
        pub min_entries: u32,
        #[cfg_attr(feature = "serde", serde(default))]
        pub prizes: Vec<LeaguePrize>,
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub closed_at: Option<Timestamp>,
        /// The table as it was when the season closed
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub final_table: Option<Vec<LeagueRow>>,
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub prize_hooks: Option<Vec<LeaguePrizeHook>>,
        pub created_by: String,
        pub created_at: Timestamp,
        pub updated_at: Timestamp,
    }

    /// Points one team got from one tournament in one season
    pub struct LeagueResult {
        /// `<season>:<tournament>:<team>`
        #[cfg_attr(feature = "serde", serde(rename = "_id"))]
        pub id: String,
        pub season: String,
        pub team: String,
        pub tournament: String,
        pub tournament_name: String,
        pub server: String,
        /// 1-based; tied entries share a place
        pub placement: u32,
        /// Team entries of the tournament
        pub entries: u32,
        pub points: u32,
        pub at: Timestamp,
    }

    /// A season as clients see it
    pub struct LeagueSeasonView {
        #[cfg_attr(feature = "serde", serde(flatten))]
        pub season: LeagueSeason,
        pub state: LeagueState,
    }

    /// A page of a league table
    pub struct LeagueTable {
        pub season: LeagueSeasonView,
        pub rows: Vec<LeagueRow>,
        pub total: u32,
    }

    /// One result of a team, and whether it counts
    pub struct LeagueTeamResult {
        #[cfg_attr(feature = "serde", serde(flatten))]
        pub result: LeagueResult,
        pub counted: bool,
    }

    /// A team in one season
    pub struct LeagueTeamDetail {
        pub season: LeagueSeasonView,
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub row: Option<LeagueRow>,
        pub results: Vec<LeagueTeamResult>,
    }

    /// A league mark on a team page: its place in an active season, or a
    /// top-3 finish in a closed one
    pub struct LeagueBadge {
        pub season: String,
        pub name: String,
        pub game: LeagueGame,
        pub region: TournamentRegion,
        pub state: LeagueState,
        pub rank: u32,
        pub points: u32,
    }

    /// New season (staff)
    #[cfg_attr(feature = "validator", derive(Validate))]
    pub struct DataCreateLeagueSeason {
        #[cfg_attr(feature = "validator", validate(length(min = 1, max = 48)))]
        pub name: String,
        /// A catalogue game id: `igdb:<id>` or `steam:<app id>`
        #[cfg_attr(feature = "validator", validate(length(min = 3, max = 64)))]
        pub game: String,
        pub region: TournamentRegion,
        pub starts_at: Timestamp,
        pub ends_at: Timestamp,
        #[cfg_attr(feature = "serde", serde(default))]
        pub points: Option<LeaguePoints>,
        #[cfg_attr(feature = "serde", serde(default))]
        pub best_results: Option<u32>,
        #[cfg_attr(feature = "serde", serde(default))]
        pub per_server: Option<u32>,
        #[cfg_attr(feature = "serde", serde(default))]
        pub min_entries: Option<u32>,
        #[cfg_attr(feature = "serde", serde(default))]
        pub prizes: Option<Vec<LeaguePrize>>,
        /// Why (written to the audit log)
        pub reason: String,
    }

    /// Change a season (staff). Before it starts, everything; after, the
    /// name and the end only.
    #[cfg_attr(feature = "validator", derive(Validate))]
    pub struct DataEditLeagueSeason {
        #[cfg_attr(feature = "validator", validate(length(min = 1, max = 48)))]
        #[cfg_attr(feature = "serde", serde(default))]
        pub name: Option<String>,
        #[cfg_attr(feature = "serde", serde(default))]
        pub starts_at: Option<Timestamp>,
        #[cfg_attr(feature = "serde", serde(default))]
        pub ends_at: Option<Timestamp>,
        #[cfg_attr(feature = "serde", serde(default))]
        pub points: Option<LeaguePoints>,
        #[cfg_attr(feature = "serde", serde(default))]
        pub best_results: Option<u32>,
        #[cfg_attr(feature = "serde", serde(default))]
        pub per_server: Option<u32>,
        #[cfg_attr(feature = "serde", serde(default))]
        pub min_entries: Option<u32>,
        #[cfg_attr(feature = "serde", serde(default))]
        pub prizes: Option<Vec<LeaguePrize>>,
        pub reason: String,
    }
);
