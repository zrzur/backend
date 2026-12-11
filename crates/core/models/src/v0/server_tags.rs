//! Server tags (proposal 0025, like Discord's Server Tags): a short label a
//! server turns on with Wings and its members wear beside their names, and
//! the perks a server buys with Wings apart from its level.

use iso8601_timestamp::Timestamp;

use super::{File, ServerAccess, TEAM_BADGES};

/// Perk id of the server tag itself, the one perk a server buys with Wings.
/// Badges are free: with the tag on, every badge in [`server_tag_badges`]
/// may be used (Maher, 2026-12-11: what costs us resources is paid, simple
/// things are not). Perk ids of the old badge packs (`badges_*`) may still
/// sit in a server's chosen list; they are unknown now and skipped.
pub const PERK_SERVER_TAG: &str = "server_tag";

/// The badge shown when a stored badge is not allowed (the tag off, or a
/// badge the code no longer knows)
pub const SERVER_TAG_FALLBACK_BADGE: &str = "shield";

/// Server tag badges beyond the base ones ([`TEAM_BADGES`], which are also
/// a team crest's symbols), by id. The apps draw each one and group them.
pub const SERVER_TAG_MORE_BADGES: &[&str] = &[
    "beetle", "spider", "butterfly", "snail", "bee", "ant", "cat", "dog", "rabbit", "fish",
    "hamster", "parrot", "fox", "owl", "panda", "penguin", "turtle", "frog", "whale", "octopus",
    "duck", "shark", "rose", "cactus", "mushroom", "clover", "tulip", "tree", "apple", "cherry",
    "pizza", "donut", "coffee", "icecream", "watermelon", "burger", "cake", "medal", "ring",
    "sparkles", "key", "coin", "laurel", "dice", "note", "headphones", "guitar", "book", "camera",
    "palette", "balloon", "bulb", "hourglass", "bell", "feather", "planet", "comet", "rainbow",
    "cloud", "umbrella",
];

/// Every perk id the code knows, in catalog order
pub fn server_perk_ids() -> Vec<&'static str> {
    vec![PERK_SERVER_TAG]
}

/// Every server tag badge: the base ones, then the rest
pub fn server_tag_all_badges() -> Vec<&'static str> {
    TEAM_BADGES
        .iter()
        .chain(SERVER_TAG_MORE_BADGES)
        .copied()
        .collect()
}

/// The badges a perk unlocks: every badge for `server_tag`, none for
/// anything else
pub fn server_perk_badges(perk: &str) -> Vec<&'static str> {
    if perk == PERK_SERVER_TAG {
        server_tag_all_badges()
    } else {
        vec![]
    }
}

/// The badges a server tag may use with these perks active: every badge
/// while `server_tag` is active, none otherwise
pub fn server_tag_badges<S: AsRef<str>>(active_perks: &[S]) -> Vec<&'static str> {
    if active_perks
        .iter()
        .any(|perk| perk.as_ref() == PERK_SERVER_TAG)
    {
        server_tag_all_badges()
    } else {
        vec![]
    }
}

/// The badge shown for a stored badge with these perks active: itself
/// when allowed, else [`SERVER_TAG_FALLBACK_BADGE`]
pub fn server_tag_shown_badge<S: AsRef<str>>(badge: &str, active_perks: &[S]) -> String {
    if server_tag_badges(active_perks).contains(&badge) {
        badge.to_string()
    } else {
        SERVER_TAG_FALLBACK_BADGE.to_string()
    }
}

auto_derived!(
    /// A server's tag, as stored: the badge is the one chosen
    pub struct ServerTag {
        /// 1 to 4 characters, upper case
        pub tag: String,
        /// Badge id: one of [`server_tag_all_badges`]
        pub badge: String,
        /// `#rrggbb`
        pub colour: String,
        /// When the tag was last set or changed (the cooldown counts from it)
        #[cfg_attr(
            feature = "serde",
            serde(default, skip_serializing_if = "Option::is_none")
        )]
        pub changed_at: Option<Timestamp>,
    }

    /// The server tag a person wears beside their name: a copy, kept in
    /// step by the server, so nothing looks the server up per message
    pub struct WornServerTag {
        /// Server id
        pub server: String,
        /// The tag text
        pub tag: String,
        /// The badge shown
        pub badge: String,
        /// `#rrggbb`
        pub colour: String,
    }

    /// # Server Tag Data
    pub struct DataServerTag {
        /// 1 to 4 characters (trimmed and upper-cased)
        pub tag: String,
        /// Badge id
        pub badge: String,
        /// `#rrggbb`
        pub colour: String,
    }

    /// # Perk Order
    pub struct DataServerPerkOrder {
        /// The chosen perks in their new order (the same set)
        pub order: Vec<String>,
    }

    /// One perk a server can buy with Wings
    pub struct ServerPerkInfo {
        /// Perk id
        pub id: String,
        /// Wings it uses while active
        pub wings: u32,
        /// The badges it unlocks (every badge, for `server_tag`)
        pub badges: Vec<String>,
    }

    /// How a server's placed Wings are split
    #[derive(Default)]
    pub struct ServerWingsSplit {
        /// Wings that count on the server
        pub count: u32,
        /// Wings used by the active perks
        pub used: u32,
        /// Wings left for the level
        pub free: u32,
    }

    /// A tag the person can wear (`GET /users/@me/server_tags`)
    pub struct WearableServerTag {
        /// Server id
        pub server: String,
        pub server_name: String,
        #[cfg_attr(
            feature = "serde",
            serde(default, skip_serializing_if = "Option::is_none")
        )]
        pub server_icon: Option<File>,
        pub tag: String,
        /// The badge shown
        pub badge: String,
        pub colour: String,
    }

    /// A server's public card (`GET /servers/<id>/profile`)
    pub struct ServerProfile {
        #[cfg_attr(feature = "serde", serde(rename = "_id"))]
        pub id: String,
        pub name: String,
        #[cfg_attr(
            feature = "serde",
            serde(default, skip_serializing_if = "Option::is_none")
        )]
        pub icon: Option<File>,
        #[cfg_attr(
            feature = "serde",
            serde(default, skip_serializing_if = "Option::is_none")
        )]
        pub banner: Option<File>,
        #[cfg_attr(
            feature = "serde",
            serde(default, skip_serializing_if = "Option::is_none")
        )]
        pub description: Option<String>,
        pub member_count: usize,
        /// Approximate number of members online (cached, as on Discover;
        /// missing for very large servers)
        #[cfg_attr(
            feature = "serde",
            serde(default, skip_serializing_if = "Option::is_none")
        )]
        pub online_count: Option<usize>,
        /// The server's custom link name, if it has one
        #[cfg_attr(
            feature = "serde",
            serde(default, skip_serializing_if = "Option::is_none")
        )]
        pub link: Option<String>,
        /// Its Discover listing tags, while it is listed
        #[cfg_attr(
            feature = "serde",
            serde(default, skip_serializing_if = "Vec::is_empty")
        )]
        pub tags: Vec<String>,
        /// Who can join: `Open`, `Approval` or `Locked`
        pub access: ServerAccess,
        /// The tag as it shows (badge falls back to `shield`), while active
        #[cfg_attr(
            feature = "serde",
            serde(default, skip_serializing_if = "Option::is_none")
        )]
        pub tag: Option<WornServerTag>,
        /// Whether the caller is a member
        pub member: bool,
    }
);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_badge_comes_with_the_tag() {
        let none: [&str; 0] = [];
        assert!(server_tag_badges(&none).is_empty());
        // an old pack id gives nothing on its own
        assert!(server_tag_badges(&["badges_pets"]).is_empty());
        let all = server_tag_badges(&["server_tag"]);
        assert_eq!(all.len(), TEAM_BADGES.len() + SERVER_TAG_MORE_BADGES.len());
        assert!(all.contains(&"cat") && all.contains(&"rose") && all.contains(&"fox"));
        assert_eq!(server_tag_shown_badge("cat", &["server_tag"]), "cat");
        assert_eq!(server_tag_shown_badge("nope", &["server_tag"]), "shield");
        // no badge twice
        let mut ids = all.clone();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), all.len());
        assert_eq!(server_perk_ids(), vec!["server_tag"]);
        assert!(server_perk_badges("badges_pets").is_empty());
    }
}
