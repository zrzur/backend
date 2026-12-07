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
    }
);
