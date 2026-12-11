//! Server tags (proposal 0025, like Discord's Server Tags): a short label a
//! server turns on with Wings and its members wear beside their names, and
//! the perks a server buys with Wings apart from its level.

use iso8601_timestamp::Timestamp;

use super::{File, ServerAccess, TEAM_BADGES};

/// Perk id of the server tag itself; every badge pack needs it first
pub const PERK_SERVER_TAG: &str = "server_tag";

/// The badge shown in place of a pack badge whose pack is not active
pub const SERVER_TAG_FALLBACK_BADGE: &str = "shield";

/// Badge packs by perk id, with the badge ids each one unlocks (the apps
/// draw each one). The base badges are [`TEAM_BADGES`].
pub const SERVER_TAG_PACKS: &[(&str, &[&str])] = &[
    (
        "badges_critters",
        &["beetle", "spider", "butterfly", "snail", "bee", "ant"],
    ),
    (
        "badges_pets",
        &["cat", "dog", "rabbit", "fish", "hamster", "parrot"],
    ),
    (
        "badges_plants",
        &["rose", "cactus", "mushroom", "clover", "tulip", "tree"],
    ),
    (
        "badges_flex",
        &["medal", "ring", "sparkles", "key", "coin", "laurel"],
    ),
];

/// Every perk id the code knows, in catalog order
pub fn server_perk_ids() -> Vec<&'static str> {
    std::iter::once(PERK_SERVER_TAG)
        .chain(SERVER_TAG_PACKS.iter().map(|(id, _)| *id))
        .collect()
}

/// The badges of one perk: the base badges for `server_tag`, a pack's own
/// for a pack, none for anything else
pub fn server_perk_badges(perk: &str) -> &'static [&'static str] {
    if perk == PERK_SERVER_TAG {
        return TEAM_BADGES;
    }
    SERVER_TAG_PACKS
        .iter()
        .find(|(id, _)| *id == perk)
        .map(|(_, badges)| *badges)
        .unwrap_or(&[])
}

/// The badges a server tag may use with these perks active: the base
/// badges while `server_tag` is active, plus every active pack's
pub fn server_tag_badges<S: AsRef<str>>(active_perks: &[S]) -> Vec<&'static str> {
    let active = |id: &str| active_perks.iter().any(|perk| perk.as_ref() == id);
    if !active(PERK_SERVER_TAG) {
        return vec![];
    }
    let mut badges: Vec<&'static str> = TEAM_BADGES.to_vec();
    for (id, pack) in SERVER_TAG_PACKS {
        if active(id) {
            badges.extend_from_slice(pack);
        }
    }
    badges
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
    /// A server's tag, as stored: the badge is the one chosen, even while
    /// its pack is not active (then `shield` shows)
    pub struct ServerTag {
        /// 1 to 4 characters, upper case
        pub tag: String,
        /// Badge id: one of [`TEAM_BADGES`] or a pack's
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
        /// The badge shown (`shield` while the chosen badge's pack is off)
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
        /// The badges it unlocks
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
    fn badges_follow_the_active_perks() {
        let none: [&str; 0] = [];
        assert!(server_tag_badges(&none).is_empty());
        // a pack without the tag gives nothing
        assert!(server_tag_badges(&["badges_pets"]).is_empty());
        let base = server_tag_badges(&["server_tag"]);
        assert_eq!(base.len(), TEAM_BADGES.len());
        let more = server_tag_badges(&["server_tag", "badges_pets"]);
        assert!(more.contains(&"cat") && !more.contains(&"rose"));
        assert_eq!(server_tag_shown_badge("cat", &["server_tag"]), "shield");
        assert_eq!(
            server_tag_shown_badge("cat", &["server_tag", "badges_pets"]),
            "cat"
        );
        // no pack badge is a base badge or another pack's
        let mut all: Vec<&str> = TEAM_BADGES.to_vec();
        for (_, pack) in SERVER_TAG_PACKS {
            all.extend_from_slice(pack);
        }
        let count = all.len();
        all.sort();
        all.dedup();
        assert_eq!(all.len(), count);
        assert_eq!(server_perk_ids().len(), 5);
    }
}
