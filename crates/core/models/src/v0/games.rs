//! The game catalogue: games found by name in IGDB or the Steam store,
//! searched on the server. Pictures are addresses on Zrzur's proxy.

auto_derived!(
    /// Where a game in the catalogue comes from
    #[derive(Copy, Hash)]
    pub enum GameSource {
        Igdb,
        Steam,
    }

    /// A game in the catalogue
    pub struct Game {
        /// `igdb:<id>` or `steam:<app id>`
        pub id: String,
        /// Name of the game
        pub name: String,
        /// Cover art (through Zrzur's proxy)
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub cover: Option<String>,
        /// Small picture (through Zrzur's proxy)
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub icon: Option<String>,
        pub source: GameSource,
    }

    /// Games found by name
    #[cfg_attr(feature = "rocket", derive(rocket::FromForm))]
    pub struct OptionsGameSearch {
        /// What to look for (2 to 64 characters)
        pub q: String,
        /// How many (1 to 20, default 10)
        pub limit: Option<usize>,
    }

    /// A game picked from the catalogue (`GET /games/search`)
    pub struct DataGameRef {
        /// The game's `id` from the catalogue
        pub id: String,
        pub source: GameSource,
    }
);
