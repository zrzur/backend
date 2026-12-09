//! Teams (proposal 0008): lasting groups of players across Zrzur, with a
//! name, a tag shown beside their members' names, a captain, a team chat, a
//! record and trophies. A team belongs to people and has a home server it
//! was made in (shown like an invite preview).

use std::collections::BTreeMap;

use iso8601_timestamp::Timestamp;

#[cfg(feature = "rocket")]
use rocket::FromForm;
#[cfg(feature = "validator")]
use validator::Validate;

use super::{File, PerkValue, User};

/// The badges a team tag can carry (proposal 0008), by id. This is the one
/// list: the API checks against it and the apps ship an icon for each id.
pub const TEAM_BADGES: &[&str] = &[
    "sword", "shield", "crown", "flame", "star", "bolt", "skull", "dragon", "wolf", "falcon",
    "lion", "bird", "trophy", "target", "rocket", "gem", "heart", "moon", "sun", "leaf", "wave",
    "mountain", "ghost", "controller",
];

/// The shapes of a team crest, by id (the apps draw each one)
pub const TEAM_CREST_SHAPES: &[&str] = &[
    "shield", "round", "hexagon", "diamond", "badge", "pennant", "blade", "royal", "winged", "roundel",
    "star", "chevron",
];

/// The drawn emblems a crest can carry instead of a badge, by collection
/// (Arena, Sky, Levant, Beasts), by id (the apps draw each one). No id is
/// also a badge's, as both are a crest's `symbol`.
pub const TEAM_CREST_FIGURES: &[&str] = &[
    "gamepad", "headset", "crossed-swords", "bow", "royal-crown", "cup", "lightning", "fire",
    "bullseye", "sword-shield", "rocket-ship", "dice", "starling", "feather", "wings", "crescent",
    "comet", "north-star", "storm", "jasmine", "khatam", "lantern", "khanjar", "saker", "horse",
    "olive", "palm", "wolf-head", "lion-head", "eagle-head", "dragon-head", "viper-head",
    "bear-head",
];

/// The colours of a team crest, by id (the apps map each to their palette)
pub const TEAM_CREST_COLOURS: &[&str] = &[
    "raspberry", "crimson", "ember", "gold", "lime", "emerald", "teal", "sky", "cobalt", "violet",
    "rose", "slate", "night", "aurum", "silver", "bronze", "obsidian",
];

auto_derived!(
    /// A person's place in a team
    pub enum TeamRole {
        /// One per team: everything, hands over the captaincy, disbands
        Captain,
        /// Invites, accepts applications, removes members (not the captain
        /// or other co-captains), registers for tournaments
        CoCaptain,
        /// Leaves, shows the tag, plays in rosters
        Member,
    }

    /// What a team has done in tournaments
    #[derive(Default)]
    pub struct TeamRecord {
        #[cfg_attr(feature = "serde", serde(default))]
        pub tournaments: u32,
        #[cfg_attr(feature = "serde", serde(default))]
        pub wins: u32,
        #[cfg_attr(feature = "serde", serde(default))]
        pub matches_won: u32,
        #[cfg_attr(feature = "serde", serde(default))]
        pub matches_lost: u32,
    }

    /// A place a team won in a tournament
    pub struct TeamTrophy {
        /// Tournament id
        pub tournament: String,
        /// The tournament's name when it was won (kept, so clients need no
        /// other fetch and it stays readable after the tournament is gone)
        #[cfg_attr(feature = "serde", serde(default))]
        pub tournament_name: String,
        /// Server the tournament ran in
        pub server: String,
        /// The server's name when it was won
        #[cfg_attr(feature = "serde", serde(default))]
        pub server_name: String,
        /// 1 for the champion
        pub placed: u32,
        /// When it was won
        pub at: Timestamp,
    }

    /// Whether and how a team looks for players on Discover
    #[derive(Default)]
    pub struct TeamRecruiting {
        /// Listed under "Recruiting now"; applications are open
        #[cfg_attr(feature = "serde", serde(default))]
        pub open: bool,
        /// Games the team looks for players in (at most 5)
        #[cfg_attr(feature = "serde", serde(default, skip_serializing_if = "Vec::is_empty"))]
        pub games: Vec<String>,
        /// A short note for applicants (at most 200 characters)
        #[cfg_attr(feature = "serde", serde(default, skip_serializing_if = "Option::is_none"))]
        pub note: Option<String>,
        /// Questions an applicant answers (each at most 100 characters; as
        /// many as the team's `team_questions` limit)
        #[cfg_attr(feature = "serde", serde(default, skip_serializing_if = "Vec::is_empty"))]
        pub questions: Vec<String>,
    }

    /// What a team may do at its Wings level: the level, the Wings that
    /// count and every limit by key (`team_tag`, `team_tag_colour`,
    /// `team_banner`, `team_animated_logo`, `team_logo_size`,
    /// `team_questions`, `team_members`, `team_cocaptains`, `team_featured`,
    /// `teams_per_user`). Clients show a lock on what is above it; a key
    /// they do not know they leave alone.
    pub struct TeamPerks {
        /// Level the limits come from (3 while the store is closed)
        pub level: u32,
        /// Wings given to the team that count right now
        pub wings: u32,
        /// The level of its home server's Wings, when it has one: a team
        /// has the higher of this and the level of its own Wings
        #[cfg_attr(feature = "serde", serde(default, skip_serializing_if = "Option::is_none"))]
        pub server_level: Option<u32>,
        pub limits: BTreeMap<String, PerkValue>,
        /// Every level with the Wings it needs and its limits, from level
        /// 0 (only in `GET /teams/<id>/perks`, not in the team object)
        #[cfg_attr(feature = "serde", serde(default, skip_serializing_if = "Vec::is_empty"))]
        pub levels: Vec<TeamLevelInfo>,
    }

    /// One team level: the Wings it needs and what it allows
    pub struct TeamLevelInfo {
        pub level: u32,
        /// Wings needed (0 for level 0)
        pub wings: u32,
        pub limits: BTreeMap<String, PerkValue>,
    }

    /// A ready-made crest: a shape, a symbol (any of [`TEAM_BADGES`] or
    /// [`TEAM_CREST_FIGURES`]), a colour and an optional second colour, all
    /// from fixed lists. Free at every level.
    pub struct TeamCrest {
        /// One of [`TEAM_CREST_SHAPES`]
        pub shape: String,
        /// One of [`TEAM_BADGES`] or [`TEAM_CREST_FIGURES`]
        pub symbol: String,
        /// One of [`TEAM_CREST_COLOURS`]
        pub colour: String,
        /// One of [`TEAM_CREST_COLOURS`]: eyes, bands and rings
        #[cfg_attr(feature = "serde", serde(default, skip_serializing_if = "Option::is_none"))]
        pub accent: Option<String>,
    }

    /// A team's home server as a preview: only its name and icon
    pub struct TeamHome {
        /// Server id
        #[cfg_attr(feature = "serde", serde(rename = "_id"))]
        pub id: String,
        pub name: String,
        #[cfg_attr(feature = "serde", serde(default, skip_serializing_if = "Option::is_none"))]
        pub icon: Option<File>,
    }

    /// A team
    pub struct Team {
        /// Unique id
        #[cfg_attr(feature = "serde", serde(rename = "_id"))]
        pub id: String,
        /// Name, 2 to 32 characters, unique whatever the capitals
        pub name: String,
        /// Tag of 2 to 4 letters (A-Z, Arabic) or digits, shown beside the
        /// members' names. Rendered left to right inside right-to-left text.
        pub tag: String,
        /// Badge of the tag (one of [`TEAM_BADGES`]); only while the level
        /// has `team_tag` (kept, not shown, below it)
        #[cfg_attr(feature = "serde", serde(default, skip_serializing_if = "Option::is_none"))]
        pub tag_badge: Option<String>,
        /// Logo (an animated one shows still while `team_animated_logo` is
        /// off)
        #[cfg_attr(feature = "serde", serde(default, skip_serializing_if = "Option::is_none"))]
        pub logo: Option<File>,
        /// Ready-made crest (shape, symbol, colour)
        #[cfg_attr(feature = "serde", serde(default, skip_serializing_if = "Option::is_none"))]
        pub crest: Option<TeamCrest>,
        /// Id of the home server (teams made before homes have none)
        #[cfg_attr(feature = "serde", serde(default, skip_serializing_if = "Option::is_none"))]
        pub server: Option<String>,
        /// The home server's name and icon; absent when the team has no home
        /// or the server is gone
        #[cfg_attr(feature = "serde", serde(default, skip_serializing_if = "Option::is_none"))]
        pub home: Option<TeamHome>,
        /// Banner; only while the level has `team_banner` (kept, not shown,
        /// below it)
        #[cfg_attr(feature = "serde", serde(default, skip_serializing_if = "Option::is_none"))]
        pub banner: Option<File>,
        /// Colour of the tag (`#rrggbb`); only while the level has
        /// `team_tag_colour` (kept, not shown, below it)
        #[cfg_attr(feature = "serde", serde(default, skip_serializing_if = "Option::is_none"))]
        pub tag_colour: Option<String>,
        /// At most 500 characters
        #[cfg_attr(feature = "serde", serde(default, skip_serializing_if = "Option::is_none"))]
        pub description: Option<String>,
        /// Games the team plays (at most 5 names)
        #[cfg_attr(feature = "serde", serde(default, skip_serializing_if = "Vec::is_empty"))]
        pub games: Vec<String>,
        /// Region, e.g. `Europe`, `NorthAmerica`, `Mena`, `Asia` (as
        /// `TournamentRegion`; older teams may hold `Gulf`, `Levant`, `Egypt`,
        /// `Maghreb`, found under `Mena`)
        #[cfg_attr(feature = "serde", serde(default, skip_serializing_if = "Option::is_none"))]
        pub region: Option<String>,
        /// Languages the team speaks (codes such as `ar`, `en`, `de`)
        #[cfg_attr(feature = "serde", serde(default, skip_serializing_if = "Vec::is_empty"))]
        pub languages: Vec<String>,
        /// The captain's user id
        pub captain: String,
        #[cfg_attr(feature = "serde", serde(default))]
        pub recruiting: TeamRecruiting,
        #[cfg_attr(feature = "serde", serde(default))]
        pub record: TeamRecord,
        #[cfg_attr(feature = "serde", serde(default, skip_serializing_if = "Vec::is_empty"))]
        pub trophies: Vec<TeamTrophy>,
        /// How many people are in the team
        pub member_count: u32,
        /// The team's group chat (only for its members)
        #[cfg_attr(feature = "serde", serde(default, skip_serializing_if = "Option::is_none"))]
        pub chat: Option<String>,
        /// Highlighted in "Recruiting now" (recruiting, and `team_featured`)
        #[cfg_attr(feature = "serde", serde(default, skip_serializing_if = "crate::if_false"))]
        pub featured: bool,
        /// What the team may do right now
        pub perks: TeamPerks,
        pub created_at: Timestamp,
        pub updated_at: Timestamp,
    }

    /// A person in a team
    pub struct TeamMember {
        pub team: String,
        pub user: String,
        pub role: TeamRole,
        pub joined_at: Timestamp,
    }

    /// The team asked the person, or the person asked the team
    pub enum TeamRequestKind {
        /// The captain or a co-captain invited the person
        Invite,
        /// The person applied
        Application,
    }

    /// Where a request stands. A pending request runs out after 14 days.
    pub enum TeamRequestStatus {
        Pending,
        Accepted,
        /// Refused by the team (an application) or declined by the person
        /// (an invite). The same request cannot be made again for 7 days.
        Refused,
        /// Taken back by whoever made it, or ended because the team went
        Withdrawn,
    }

    /// An invite to a team or an application to join one
    pub struct TeamRequest {
        #[cfg_attr(feature = "serde", serde(rename = "_id"))]
        pub id: String,
        pub team: String,
        /// The person invited or applying
        pub user: String,
        pub kind: TeamRequestKind,
        /// Who made it (the inviting captain or co-captain, or the applicant)
        pub by: String,
        /// A short message (at most 300 characters)
        #[cfg_attr(feature = "serde", serde(default, skip_serializing_if = "Option::is_none"))]
        pub message: Option<String>,
        /// Answers to the team's questions, in their order
        #[cfg_attr(feature = "serde", serde(default, skip_serializing_if = "Vec::is_empty"))]
        pub answers: Vec<String>,
        pub status: TeamRequestStatus,
        /// Why it was refused (at most 200 characters)
        #[cfg_attr(feature = "serde", serde(default, skip_serializing_if = "Option::is_none"))]
        pub reason: Option<String>,
        pub created_at: Timestamp,
        /// When it was accepted, refused or withdrawn
        #[cfg_attr(feature = "serde", serde(default, skip_serializing_if = "Option::is_none"))]
        pub decided_at: Option<Timestamp>,
        /// When a pending request runs out
        pub expires_at: Timestamp,
    }

    /// The team whose tag a person chose to wear, with a copy of its tag
    pub struct ShownTeam {
        /// Team id
        pub id: String,
        /// The team's tag
        pub tag: String,
    }

    /// The tag pill beside a person's name, as clients render it: present
    /// only while the worn team's level has `team_tag`
    pub struct TeamTag {
        /// Team id
        pub team: String,
        /// The team's tag (2 to 4 characters)
        pub tag: String,
        /// Badge id (one of [`TEAM_BADGES`])
        #[cfg_attr(feature = "serde", serde(default, skip_serializing_if = "Option::is_none"))]
        pub badge: Option<String>,
        /// `#rrggbb`, only while the team has `team_tag_colour`
        #[cfg_attr(feature = "serde", serde(default, skip_serializing_if = "Option::is_none"))]
        pub colour: Option<String>,
    }

    /// The members of a team with their users
    pub struct TeamMemberList {
        pub members: Vec<TeamMember>,
        pub users: Vec<User>,
    }

    /// Requests with the teams and people they name
    pub struct TeamRequestList {
        pub requests: Vec<TeamRequest>,
        pub teams: Vec<Team>,
        pub users: Vec<User>,
    }

    /// A person's teams and their place in each
    pub struct UserTeams {
        pub teams: Vec<Team>,
        pub memberships: Vec<TeamMember>,
    }

    /// A page of teams on Discover
    pub struct DiscoverTeams {
        pub teams: Vec<Team>,
        /// Give it as `after` for the next page; absent on the last page
        #[cfg_attr(feature = "serde", serde(default, skip_serializing_if = "Option::is_none"))]
        pub next: Option<String>,
    }

    /// Fields of a team that can be cleared
    pub enum FieldsTeam {
        Logo,
        Banner,
        TagColour,
        TagBadge,
        Description,
        Region,
        Crest,
    }

    /// A new team
    #[cfg_attr(feature = "validator", derive(Validate))]
    pub struct DataCreateTeam {
        /// 2 to 32 characters after spaces are collapsed (checked by the
        /// route, which answers `TeamInvalid`)
        #[cfg_attr(feature = "validator", validate(length(max = 100)))]
        pub name: String,
        /// 2 to 4 letters or digits (checked by the route)
        #[cfg_attr(feature = "validator", validate(length(max = 16)))]
        pub tag: String,
        #[cfg_attr(feature = "validator", validate(length(max = 500)))]
        #[cfg_attr(feature = "serde", serde(default))]
        pub description: Option<String>,
        #[cfg_attr(feature = "serde", serde(default))]
        pub games: Vec<String>,
        #[cfg_attr(feature = "validator", validate(length(min = 1, max = 32)))]
        #[cfg_attr(feature = "serde", serde(default))]
        pub region: Option<String>,
        #[cfg_attr(feature = "serde", serde(default))]
        pub languages: Vec<String>,
        /// Id of an uploaded icon (`icons`)
        #[cfg_attr(feature = "validator", validate(length(min = 1, max = 128)))]
        #[cfg_attr(feature = "serde", serde(default))]
        pub logo: Option<String>,
        /// Home server id; you must be a member of it
        #[cfg_attr(feature = "validator", validate(length(min = 1, max = 128)))]
        pub server: String,
        /// Ready-made crest (free)
        #[cfg_attr(feature = "serde", serde(default))]
        pub crest: Option<TeamCrest>,
    }

    /// Recruiting settings; what is absent stays
    #[derive(Default)]
    pub struct DataTeamRecruiting {
        #[cfg_attr(feature = "serde", serde(default))]
        pub open: Option<bool>,
        #[cfg_attr(feature = "serde", serde(default))]
        pub games: Option<Vec<String>>,
        #[cfg_attr(feature = "serde", serde(default))]
        pub note: Option<String>,
        #[cfg_attr(feature = "serde", serde(default))]
        pub questions: Option<Vec<String>>,
    }

    /// Changes to a team; what is absent stays
    #[cfg_attr(feature = "validator", derive(Validate))]
    #[derive(Default)]
    pub struct DataEditTeam {
        #[cfg_attr(feature = "validator", validate(length(max = 100)))]
        #[cfg_attr(feature = "serde", serde(default))]
        pub name: Option<String>,
        #[cfg_attr(feature = "validator", validate(length(max = 16)))]
        #[cfg_attr(feature = "serde", serde(default))]
        pub tag: Option<String>,
        #[cfg_attr(feature = "validator", validate(length(max = 500)))]
        #[cfg_attr(feature = "serde", serde(default))]
        pub description: Option<String>,
        #[cfg_attr(feature = "serde", serde(default))]
        pub games: Option<Vec<String>>,
        #[cfg_attr(feature = "validator", validate(length(min = 1, max = 32)))]
        #[cfg_attr(feature = "serde", serde(default))]
        pub region: Option<String>,
        #[cfg_attr(feature = "serde", serde(default))]
        pub languages: Option<Vec<String>>,
        /// Id of an uploaded icon (`icons`)
        #[cfg_attr(feature = "validator", validate(length(min = 1, max = 128)))]
        #[cfg_attr(feature = "serde", serde(default))]
        pub logo: Option<String>,
        /// Id of an uploaded banner (`banners`); needs `team_banner`
        #[cfg_attr(feature = "validator", validate(length(min = 1, max = 128)))]
        #[cfg_attr(feature = "serde", serde(default))]
        pub banner: Option<String>,
        /// `#rrggbb`; needs `team_tag_colour`
        #[cfg_attr(feature = "serde", serde(default))]
        pub tag_colour: Option<String>,
        /// Badge id (one of [`TEAM_BADGES`]); needs `team_tag`
        #[cfg_attr(feature = "validator", validate(length(min = 1, max = 32)))]
        #[cfg_attr(feature = "serde", serde(default))]
        pub tag_badge: Option<String>,
        #[cfg_attr(feature = "serde", serde(default))]
        pub recruiting: Option<DataTeamRecruiting>,
        /// New home server id (captain only; you must be a member of it).
        /// It cannot be cleared.
        #[cfg_attr(feature = "validator", validate(length(min = 1, max = 128)))]
        #[cfg_attr(feature = "serde", serde(default))]
        pub server: Option<String>,
        /// Ready-made crest (free)
        #[cfg_attr(feature = "serde", serde(default))]
        pub crest: Option<TeamCrest>,
        #[cfg_attr(feature = "serde", serde(default))]
        pub remove: Vec<FieldsTeam>,
    }

    /// The team's name, typed again to confirm disbanding
    pub struct DataDeleteTeam {
        pub name: String,
    }

    /// A new role for a member: `CoCaptain` or `Member`
    pub struct DataEditTeamMember {
        pub role: TeamRole,
    }

    /// Who becomes captain (a member of the team)
    pub struct DataTeamCaptain {
        pub user: String,
    }

    /// Invite a person
    pub struct DataTeamInvite {
        pub user: String,
        #[cfg_attr(feature = "serde", serde(default))]
        pub message: Option<String>,
    }

    /// Apply to a team
    #[derive(Default)]
    pub struct DataTeamApply {
        #[cfg_attr(feature = "serde", serde(default))]
        pub message: Option<String>,
        #[cfg_attr(feature = "serde", serde(default))]
        pub answers: Vec<String>,
    }

    /// Refuse an application (or decline an invite)
    #[derive(Default)]
    pub struct DataTeamRefuse {
        #[cfg_attr(feature = "serde", serde(default))]
        pub reason: Option<String>,
    }

    /// Which requests to list
    #[cfg_attr(feature = "rocket", derive(FromForm))]
    pub struct OptionsTeamRequests {
        /// `Pending` (default), `Accepted`, `Refused` or `Withdrawn`
        pub status: Option<String>,
    }

    /// Filters of Discover's Teams tab
    #[cfg_attr(feature = "rocket", derive(FromForm))]
    pub struct OptionsDiscoverTeams {
        /// Only teams recruiting for this game
        pub game: Option<String>,
        pub region: Option<String>,
        pub language: Option<String>,
        /// `next` of the page before
        pub after: Option<String>,
        /// 1 to 50 (default 20)
        pub limit: Option<i64>,
    }
);
