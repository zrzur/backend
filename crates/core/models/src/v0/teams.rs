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

/// The base badges, by id: a server tag's (proposal 0025, the rest are in
/// `SERVER_TAG_MORE_BADGES`) and a team crest's symbol. This is the one list: the
/// API checks against it and the apps ship an icon for each id.
pub const TEAM_BADGES: &[&str] = &[
    "sword", "shield", "crown", "flame", "star", "bolt", "skull", "dragon", "wolf", "falcon",
    "lion", "bird", "trophy", "target", "rocket", "gem", "heart", "moon", "sun", "leaf", "wave",
    "mountain", "ghost", "controller",
];

/// The shapes of a team crest, by id (the apps draw each one)
pub const TEAM_CREST_SHAPES: &[&str] = &[
    "shield", "round", "hexagon", "diamond", "badge", "pennant", "blade", "royal", "winged", "roundel",
    "star", "chevron",
    "arch", "dome", "banner", "heater", "fang", "horned", "crystal", "octagon",
];

/// The drawn emblems a crest can carry instead of a badge, by collection
/// (Arena, Sky, Levant, Beasts, then the larger library), by id (the apps draw each one). No id is
/// also a badge's, as both are a crest's `symbol`.
pub const TEAM_CREST_FIGURES: &[&str] = &[
    "gamepad", "headset", "crossed-swords", "bow", "royal-crown", "cup", "lightning", "fire",
    "bullseye", "sword-shield", "rocket-ship", "dice", "starling", "feather", "wings", "crescent",
    "comet", "north-star", "storm", "jasmine", "khatam", "lantern", "khanjar", "saker", "horse",
    "olive", "palm", "wolf-head", "lion-head", "eagle-head", "dragon-head", "viper-head",
    "bear-head",
    // syria
    "syria-map", "syria-dawn", "broken-chains", "tadmur-arch", "hama-noria", "word-suriya",
    "word-halab", "word-homs", "word-hama", "word-latakia", "word-tartus", "word-idlib",
    "word-daraa", "word-suwayda", "word-quneitra", "word-deir-ezzor", "word-raqqa",
    "word-hasaka", "word-qamishli", "word-manbij", "word-al-bab", "word-salamiyah",
    "word-maarra", "word-jableh", "word-tadmur",
    // damascus
    "umayyad-mosque", "qasioun", "word-dimashq", "word-rif-dimashq", "word-sham", "word-midan",
    "word-qaboun", "word-barzeh", "word-zabadani", "word-madaya", "word-qalamoun",
    "word-yabroud", "word-nabek", "word-tall", "word-qatana",
    // ghouta
    "ghouta-tree", "ghouta-fist", "ghouta-rescuer", "douma-grapes", "word-ghouta",
    "word-ghouta-east", "word-douma", "word-harasta", "word-arbin", "word-zamalka", "word-saqba",
    "word-kafr-batna", "word-hamouriyah", "word-jisreen", "word-mleha", "word-ein-tarma",
    "word-misraba", "word-mudayra", "word-beit-sawa", "word-hazzeh", "word-aftris", "word-jobar",
    "word-jaramana", "word-zabdin", "word-adra", "word-rihan", "word-shifuniyah", "word-maydaa",
    "word-tal-swan", "word-hawsh-nasri", "word-hawsh-dawahira", "word-hawsh-fara",
    "word-hufayr-tahta", "word-wafidin", "word-dahiyat-harasta", "word-shabaa",
    "word-deir-asafir", "word-hutaytat-turkman", "word-hawsh-sultan", "word-sahba", "word-marj",
    "word-marj-sultan", "word-nashabiyah", "word-otaybah", "word-ahmadiyah", "word-bahariyah",
    "word-bilaliyah", "word-beit-nayim", "word-bzeineh", "word-deir-salman",
    "word-harasta-qantara", "word-jarba", "word-khamisiyah", "word-mansoura", "word-nawla",
    "word-abadah", "word-autaya", "word-qasimiyah", "word-qisa", "word-salihiyah",
    "word-wadyan-rabi", "word-zamaniyah", "word-harran-awamid", "word-judaydat-khas",
    "word-kafrayn", "word-ghizlaniyah", "word-hayjanah", "word-qarahta", "word-sakka",
    "word-ghasulah", "word-dalbeh", "word-bitariyah", "word-deir-hajar", "word-tal-maskan",
    "word-babbila", "word-yalda", "word-beit-sahem", "word-aqraba", "word-hujayrah",
    "word-sbeneh", "word-buwaydah", "word-najha", "word-sayyidah-zaynab", "word-dhiyabiyah",
    "word-darayya", "word-moadamiyeh", "word-sahnaya", "word-ashrafiyat-sahnaya", "word-kisweh",
    "word-mezzeh", "word-kafr-souseh", "word-khan-dannun", "word-zakiyah", "word-harjalah",
    "word-deir-khabiyah", "word-deir-ali", "word-damin", "word-mubarakah", "word-qarmashiyah",
    "word-bayyad", "word-malikiyah", "word-husayniyah", "word-bahdaliyah", "word-hawsh-sahya",
    "word-khirbet-ward", "word-muallaqah", "word-judaydat-artouz", "word-taybah",
    "word-ein-bayda", "word-shaqhab", "word-muqaylibah", "word-adliyah", "word-maranah",
    // names
    "name-sa", "name-ae", "name-qa", "name-kw", "name-bh", "name-om", "name-ye", "name-iq",
    "name-sy", "name-lb", "name-jo", "name-ps", "name-eg", "name-sd", "name-ly", "name-tn",
    "name-dz", "name-ma", "name-mr", "name-so", "name-dj", "name-km", "name-ad", "name-af",
    "name-ag", "name-al", "name-am", "name-ao", "name-ar", "name-at", "name-au", "name-az",
    "name-ba", "name-bb", "name-bd", "name-be", "name-bf", "name-bg", "name-bi", "name-bj",
    "name-bn", "name-bo", "name-br", "name-bs", "name-bt", "name-bw", "name-by", "name-bz",
    "name-ca", "name-cd", "name-cf", "name-cg", "name-ch", "name-ci", "name-cl", "name-cm",
    "name-cn", "name-co", "name-cr", "name-cu", "name-cv", "name-cy", "name-cz", "name-de",
    "name-dk", "name-dm", "name-do", "name-ec", "name-ee", "name-er", "name-es", "name-et",
    "name-fi", "name-fj", "name-fm", "name-fr", "name-ga", "name-gb", "name-gd", "name-ge",
    "name-gh", "name-gm", "name-gn", "name-gq", "name-gr", "name-gt", "name-gw", "name-gy",
    "name-hn", "name-hr", "name-ht", "name-hu", "name-id", "name-ie", "name-in", "name-ir",
    "name-is", "name-it", "name-jm", "name-jp", "name-ke", "name-kg", "name-kh", "name-ki",
    "name-kn", "name-kp", "name-kr", "name-kz", "name-la", "name-lc", "name-li", "name-lk",
    "name-lr", "name-ls", "name-lt", "name-lu", "name-lv", "name-mc", "name-md", "name-me",
    "name-mg", "name-mh", "name-mk", "name-ml", "name-mm", "name-mn", "name-mt", "name-mu",
    "name-mv", "name-mw", "name-mx", "name-my", "name-mz", "name-na", "name-ne", "name-ng",
    "name-ni", "name-nl", "name-no", "name-np", "name-nr", "name-nz", "name-pa", "name-pe",
    "name-pg", "name-ph", "name-pk", "name-pl", "name-pt", "name-pw", "name-py", "name-ro",
    "name-rs", "name-ru", "name-rw", "name-sb", "name-sc", "name-se", "name-sg", "name-si",
    "name-sk", "name-sl", "name-sm", "name-sn", "name-sr", "name-ss", "name-st", "name-sv",
    "name-sz", "name-td", "name-tg", "name-th", "name-tj", "name-tl", "name-tm", "name-to",
    "name-tr", "name-tt", "name-tv", "name-tz", "name-ua", "name-ug", "name-us", "name-uy",
    "name-uz", "name-va", "name-vc", "name-ve", "name-vn", "name-vu", "name-ws", "name-za",
    "name-zm", "name-zw",
    // arabian
    "zenobia", "allat-lion", "ayyubid", "saladin-eagle", "mamluk", "raider", "war-horse",
    "shaheen", "twin-sabres", "aleppo-citadel", "sham-gazelle", "desert-ram", "corsair",
    "crescent-star",
    // warriors
    "immortal", "savaran", "assyrian", "lamassu", "war-elephant", "golden-pharaoh",
    "jackal-guard", "leonidas", "centurion", "gladiator", "ronin", "viking-jarl", "shadow-ninja",
    // beasts
    "dire-wolf", "tiger-lord", "leopard", "panther", "falcon-lord", "king-cobra", "silverback",
    "syrian-bear", "night-owl", "wild-boar", "sand-fox", "scorpion-king",
    // legends
    "tinnin", "anqa", "black-wyvern", "ifrit", "ghoul", "horned-skull", "sultan-crown",
    // flags
    "flag-sa", "flag-ae", "flag-qa", "flag-kw", "flag-bh", "flag-om", "flag-ye", "flag-iq",
    "flag-sy", "flag-lb", "flag-jo", "flag-ps", "flag-eg", "flag-sd", "flag-ly", "flag-tn",
    "flag-dz", "flag-ma", "flag-mr", "flag-so", "flag-dj", "flag-km", "flag-ad", "flag-af",
    "flag-ag", "flag-al", "flag-am", "flag-ao", "flag-ar", "flag-at", "flag-au", "flag-az",
    "flag-ba", "flag-bb", "flag-bd", "flag-be", "flag-bf", "flag-bg", "flag-bi", "flag-bj",
    "flag-bn", "flag-bo", "flag-br", "flag-bs", "flag-bt", "flag-bw", "flag-by", "flag-bz",
    "flag-ca", "flag-cd", "flag-cf", "flag-cg", "flag-ch", "flag-ci", "flag-cl", "flag-cm",
    "flag-cn", "flag-co", "flag-cr", "flag-cu", "flag-cv", "flag-cy", "flag-cz", "flag-de",
    "flag-dk", "flag-dm", "flag-do", "flag-ec", "flag-ee", "flag-er", "flag-es", "flag-et",
    "flag-fi", "flag-fj", "flag-fm", "flag-fr", "flag-ga", "flag-gb", "flag-gd", "flag-ge",
    "flag-gh", "flag-gm", "flag-gn", "flag-gq", "flag-gr", "flag-gt", "flag-gw", "flag-gy",
    "flag-hn", "flag-hr", "flag-ht", "flag-hu", "flag-id", "flag-ie", "flag-in", "flag-ir",
    "flag-is", "flag-it", "flag-jm", "flag-jp", "flag-ke", "flag-kg", "flag-kh", "flag-ki",
    "flag-kn", "flag-kp", "flag-kr", "flag-kz", "flag-la", "flag-lc", "flag-li", "flag-lk",
    "flag-lr", "flag-ls", "flag-lt", "flag-lu", "flag-lv", "flag-mc", "flag-md", "flag-me",
    "flag-mg", "flag-mh", "flag-mk", "flag-ml", "flag-mm", "flag-mn", "flag-mt", "flag-mu",
    "flag-mv", "flag-mw", "flag-mx", "flag-my", "flag-mz", "flag-na", "flag-ne", "flag-ng",
    "flag-ni", "flag-nl", "flag-no", "flag-np", "flag-nr", "flag-nz", "flag-pa", "flag-pe",
    "flag-pg", "flag-ph", "flag-pk", "flag-pl", "flag-pt", "flag-pw", "flag-py", "flag-ro",
    "flag-rs", "flag-ru", "flag-rw", "flag-sb", "flag-sc", "flag-se", "flag-sg", "flag-si",
    "flag-sk", "flag-sl", "flag-sm", "flag-sn", "flag-sr", "flag-ss", "flag-st", "flag-sv",
    "flag-sz", "flag-td", "flag-tg", "flag-th", "flag-tj", "flag-tl", "flag-tm", "flag-to",
    "flag-tr", "flag-tt", "flag-tv", "flag-tz", "flag-ua", "flag-ug", "flag-us", "flag-uy",
    "flag-uz", "flag-va", "flag-vc", "flag-ve", "flag-vn", "flag-vu", "flag-ws", "flag-za",
    "flag-zm", "flag-zw",
];

/// The writings a name on a crest (`name-de`, `word-douma`) can have besides
/// Arabic, as `name-de.fr`; `own` is the country's own language
pub const TEAM_CREST_WRITINGS: &[&str] = &["en", "de", "fr", "es", "ru", "own"];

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
