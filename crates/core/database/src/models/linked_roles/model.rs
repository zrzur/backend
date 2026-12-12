//! Linked roles (P7-15): a server role a member may take once they have
//! linked an account on another service (Steam, Twitch, Spotify, Xbox,
//! Bluesky…). The role stays only while the link does: disconnecting the
//! service takes every role it gave.

auto_derived!(
    /// A role that needs a linked account (`linked_roles`)
    pub struct LinkedRole {
        /// `{server}:{role}`
        #[serde(rename = "_id")]
        pub id: String,
        pub server_id: String,
        pub role_id: String,
        /// Service id, as in linked accounts
        pub service: String,
    }

    /// A member who took a linked role (`linked_role_claims`), so the role
    /// can be taken back when the link goes
    pub struct LinkedRoleClaim {
        /// `{server}:{role}:{user}`
        #[serde(rename = "_id")]
        pub id: String,
        pub server_id: String,
        pub role_id: String,
        pub user_id: String,
        pub service: String,
    }
);

/// Services a linked role can ask for
pub const LINKED_ROLE_SERVICES: [&str; 8] = [
    "steam",
    "twitch",
    "github",
    "battlenet",
    "spotify",
    "xbox",
    "playstation",
    "bluesky",
];

/// Most linked roles on one server
pub const MAX_LINKED_ROLES: usize = 25;

impl LinkedRole {
    pub fn key(server_id: &str, role_id: &str) -> String {
        format!("{server_id}:{role_id}")
    }
}

impl LinkedRoleClaim {
    pub fn key(server_id: &str, role_id: &str, user_id: &str) -> String {
        format!("{server_id}:{role_id}:{user_id}")
    }
}
