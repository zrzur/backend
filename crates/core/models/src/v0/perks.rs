//! What a server may do at its Wings level (proposal 0007), as clients read
//! it from `GET /servers/<id>/perks`.

use std::collections::BTreeMap;

auto_derived!(
    /// One feature limit: a switch, a number or a list of names
    #[cfg_attr(feature = "serde", serde(untagged))]
    pub enum PerkValue {
        Flag(bool),
        Count(u64),
        List(Vec<String>),
    }

    /// The server's level and every feature limit it has there. Clients
    /// show a lock on what is above it; a key they do not know they leave
    /// alone.
    pub struct ServerPerks {
        /// Wings level the limits come from (3 while the store is closed)
        pub level: u32,
        /// Limits by key, e.g. `{"widgets": 1, "fancy_widgets": false}`
        pub limits: BTreeMap<String, PerkValue>,
        /// The same keys at the highest level, for hints such as "up to 16;
        /// 1024 with Level 3"
        pub top: BTreeMap<String, PerkValue>,
        /// Perks the server chose, in order (proposal 0025): the order
        /// decides which stay active when Wings fall
        #[cfg_attr(feature = "serde", serde(default))]
        pub chosen: Vec<String>,
        /// The chosen perks active right now
        #[cfg_attr(feature = "serde", serde(default))]
        pub active: Vec<String>,
        /// Every perk on offer with its price in Wings and its badges
        #[cfg_attr(feature = "serde", serde(default))]
        pub catalog: Vec<super::ServerPerkInfo>,
        /// How the server's Wings are split between perks and the level
        #[cfg_attr(feature = "serde", serde(default))]
        pub wings: super::ServerWingsSplit,
    }
);
