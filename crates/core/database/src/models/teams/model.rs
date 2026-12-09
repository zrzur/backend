//! Teams (proposal 0008): lasting groups of players across Zrzur.
//!
//! A team has one captain, up to `team_cocaptains` co-captains and members
//! up to `team_members` (both from the team's Wings level, see `logic.rs`). A
//! person is in at most `teams_per_user` teams. People join through an
//! invite they accept or an application the team accepts; a pending request
//! runs out after [`TEAM_REQUEST_DAYS`] days, and the same invite (or
//! application) cannot be made again for [`TEAM_REFUSAL_COOLDOWN_DAYS`]
//! days after it was refused.
//!
//! Each team has a private group chat (the existing group channel type)
//! whose people are kept in step with the roster (`chat.rs`).
//!
//! Collections: `teams`, `team_memberships` and `team_requests`. (The
//! proposal names the second `team_members`; that name already belongs to
//! the Zrzur volunteer team.)

use iso8601_timestamp::{Duration, Timestamp};
use revolt_models::v0::{
    self, TeamRecord, TeamRecruiting, TeamRequestKind, TeamRequestStatus, TeamRole, TeamTrophy,
};

use crate::File;

/// Days a pending invite or application stays open
pub const TEAM_REQUEST_DAYS: i64 = 14;
/// Days after a refusal before the same invite or application can be made
pub const TEAM_REFUSAL_COOLDOWN_DAYS: i64 = 7;

auto_derived_partial!(
    /// A team
    pub struct Team {
        #[serde(rename = "_id")]
        pub id: String,
        /// Name as typed
        pub name: String,
        /// The name folded for the unique index (case-blind)
        pub name_ci: String,
        pub tag: String,
        /// Badge id of the tag (`v0::TEAM_BADGES`); kept below `team_tag`,
        /// shown only with it
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub tag_badge: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub logo: Option<File>,
        /// Ready-made crest (free)
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub crest: Option<v0::TeamCrest>,
        /// Home server id (teams made before homes have none; it is never
        /// cleared, only changed)
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub server: Option<String>,
        /// Kept below `team_banner`; shown only with it
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub banner: Option<File>,
        /// Kept below `team_tag_colour`; shown only with it
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub tag_colour: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub description: Option<String>,
        #[serde(default)]
        pub games: Vec<String>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub region: Option<String>,
        #[serde(default)]
        pub languages: Vec<String>,
        pub captain: String,
        #[serde(default)]
        pub recruiting: TeamRecruiting,
        #[serde(default)]
        pub record: TeamRecord,
        #[serde(default)]
        pub trophies: Vec<TeamTrophy>,
        /// Kept in step with `team_memberships` after every change
        #[serde(default)]
        pub member_count: u32,
        /// The team's group chat
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub chat: Option<String>,
        /// Wings given to the team that count, and the level they reach
        /// (before the store-closed rule), like `Server::supercharge`
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub wings: Option<v0::ServerSupercharge>,
        /// The level the members' `team_tag` copies were last written for;
        /// the billing worker rewrites them when it no longer matches
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub tag_level: Option<u32>,
        /// The level of its home server's Wings (as counted, before the
        /// store-closed rule), written when that level changes or the team
        /// moves. The team has the higher of this and its own `wings.level`
        /// (owner, 2026-12-09: a team follows its home server).
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub home_level: Option<u32>,
        pub created_at: Timestamp,
        pub updated_at: Timestamp,
    }
,
    "PartialTeam"
);

auto_derived!(
    /// Optional fields of a team (cleared with `$unset`)
    pub enum FieldsTeam {
        TagBadge,
        Logo,
        Banner,
        TagColour,
        Description,
        Region,
        Chat,
        Wings,
        TagLevel,
        Crest,
    }

    /// Team and person
    #[derive(Hash, Default)]
    pub struct TeamMemberKey {
        pub team: String,
        pub user: String,
    }

    /// A person in a team
    pub struct TeamMembership {
        #[serde(rename = "_id")]
        pub id: TeamMemberKey,
        pub role: TeamRole,
        pub joined_at: Timestamp,
    }

    /// An invite or an application
    pub struct TeamRequest {
        #[serde(rename = "_id")]
        pub id: String,
        pub team: String,
        pub user: String,
        pub kind: TeamRequestKind,
        pub by: String,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub message: Option<String>,
        #[serde(default)]
        pub answers: Vec<String>,
        pub status: TeamRequestStatus,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub reason: Option<String>,
        pub created_at: Timestamp,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub decided_at: Option<Timestamp>,
    }
);

/// A team name folded for comparing: lower case, spaces collapsed
pub fn team_name_key(name: &str) -> String {
    name.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

impl TeamMembership {
    pub fn new(team: &str, user: &str, role: TeamRole) -> Self {
        TeamMembership {
            id: TeamMemberKey {
                team: team.to_string(),
                user: user.to_string(),
            },
            role,
            joined_at: Timestamp::now_utc(),
        }
    }

    /// Captain or co-captain
    pub fn leads(&self) -> bool {
        matches!(self.role, TeamRole::Captain | TeamRole::CoCaptain)
    }
}

impl TeamRequest {
    /// When a pending request runs out
    pub fn expires_at(&self) -> Timestamp {
        self.created_at + Duration::days(TEAM_REQUEST_DAYS)
    }

    /// Pending and not run out
    pub fn is_open(&self, now: Timestamp) -> bool {
        self.status == TeamRequestStatus::Pending && now < self.expires_at()
    }

    /// Refused less than [`TEAM_REFUSAL_COOLDOWN_DAYS`] days ago
    pub fn blocks_again(&self, now: Timestamp) -> bool {
        self.status == TeamRequestStatus::Refused
            && self
                .decided_at
                .is_some_and(|at| now < at + Duration::days(TEAM_REFUSAL_COOLDOWN_DAYS))
    }
}

impl From<TeamMembership> for v0::TeamMember {
    fn from(value: TeamMembership) -> Self {
        v0::TeamMember {
            team: value.id.team,
            user: value.id.user,
            role: value.role,
            joined_at: value.joined_at,
        }
    }
}

impl From<TeamRequest> for v0::TeamRequest {
    fn from(value: TeamRequest) -> Self {
        let expires_at = value.expires_at();
        v0::TeamRequest {
            id: value.id,
            team: value.team,
            user: value.user,
            kind: value.kind,
            by: value.by,
            message: value.message,
            answers: value.answers,
            status: value.status,
            reason: value.reason,
            created_at: value.created_at,
            decided_at: value.decided_at,
            expires_at,
        }
    }
}

/// Filters of Discover's Teams tab
#[derive(Debug, Clone, Default)]
pub struct TeamDiscoverQuery {
    pub game: Option<String>,
    pub region: Option<String>,
    pub language: Option<String>,
    /// Teams older than this id (newest first)
    pub after: Option<String>,
    pub limit: i64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_compare_without_case_or_extra_spaces() {
        assert_eq!(team_name_key("  Desert   Falcons "), "desert falcons");
        assert_eq!(team_name_key("DESERT falcons"), team_name_key("desert Falcons"));
        assert_eq!(team_name_key("صقور الصحراء"), "صقور الصحراء");
    }

    fn request(status: TeamRequestStatus, created_days_ago: i64, decided_days_ago: Option<i64>) -> TeamRequest {
        let now = Timestamp::now_utc();
        TeamRequest {
            id: "r".into(),
            team: "t".into(),
            user: "u".into(),
            kind: TeamRequestKind::Invite,
            by: "c".into(),
            message: None,
            answers: vec![],
            status,
            reason: None,
            created_at: now - Duration::days(created_days_ago),
            decided_at: decided_days_ago.map(|d| now - Duration::days(d)),
        }
    }

    #[test]
    fn a_request_runs_out_after_fourteen_days() {
        let now = Timestamp::now_utc();
        assert!(request(TeamRequestStatus::Pending, 13, None).is_open(now));
        assert!(!request(TeamRequestStatus::Pending, 15, None).is_open(now));
        assert!(!request(TeamRequestStatus::Accepted, 1, Some(1)).is_open(now));
    }

    #[test]
    fn a_refusal_blocks_for_seven_days() {
        let now = Timestamp::now_utc();
        assert!(request(TeamRequestStatus::Refused, 10, Some(6)).blocks_again(now));
        assert!(!request(TeamRequestStatus::Refused, 10, Some(8)).blocks_again(now));
        assert!(!request(TeamRequestStatus::Withdrawn, 1, Some(1)).blocks_again(now));
    }
}

impl Team {
    /// Clear one optional field
    pub fn remove_field(&mut self, field: &FieldsTeam) {
        match field {
            FieldsTeam::TagBadge => self.tag_badge = None,
            FieldsTeam::Logo => self.logo = None,
            FieldsTeam::Banner => self.banner = None,
            FieldsTeam::TagColour => self.tag_colour = None,
            FieldsTeam::Description => self.description = None,
            FieldsTeam::Region => self.region = None,
            FieldsTeam::Chat => self.chat = None,
            FieldsTeam::Wings => self.wings = None,
            FieldsTeam::TagLevel => self.tag_level = None,
            FieldsTeam::Crest => self.crest = None,
        }
    }

    /// What changed from `before` to `self`, as fields to set and fields to
    /// clear, so a write touches only those. The Wings state (`wings`,
    /// `tag_level`) and the member count are never part of it: they have
    /// their own writes, and an edit made from an older copy of the team
    /// must not put old values back.
    pub fn changes_since(&self, before: &Team) -> (PartialTeam, Vec<FieldsTeam>) {
        let mut set = PartialTeam::default();
        let mut remove = vec![];
        macro_rules! plain {
            ($($field:ident),*) => {$(
                if self.$field != before.$field {
                    set.$field = Some(self.$field.clone());
                }
            )*};
        }
        macro_rules! optional {
            ($($field:ident => $clear:expr),*) => {$(
                if self.$field != before.$field {
                    match &self.$field {
                        Some(value) => set.$field = Some(value.clone()),
                        None => remove.push($clear),
                    }
                }
            )*};
        }
        plain!(
            name, name_ci, tag, games, languages, captain, recruiting, record, trophies,
            updated_at
        );
        optional!(
            tag_badge => FieldsTeam::TagBadge,
            logo => FieldsTeam::Logo,
            banner => FieldsTeam::Banner,
            tag_colour => FieldsTeam::TagColour,
            description => FieldsTeam::Description,
            region => FieldsTeam::Region,
            chat => FieldsTeam::Chat,
            crest => FieldsTeam::Crest
        );
        // the home server is changed, never cleared
        if self.server != before.server && self.server.is_some() {
            set.server = self.server.clone();
        }
        (set, remove)
    }
}
