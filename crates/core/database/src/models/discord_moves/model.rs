//! "Move your server from Discord" (proposal 0047): the move jobs, the role
//! map a moved server keeps, and the Discord role ids of members who linked
//! Discord. Nothing here holds a Discord token, a message or a member list.

use std::collections::HashMap;

use iso8601_timestamp::Timestamp;
use revolt_models::v0;

auto_derived!(
    /// One move (`discord_moves`). Only its owner sees it.
    pub struct DiscordMove {
        #[serde(rename = "_id")]
        pub id: String,
        /// Zrzur user who moves the server
        pub owner_id: String,
        /// Their Discord account (checked against the guild's owner)
        pub discord_user_id: String,
        pub guild_id: String,
        pub guild_name: String,
        /// Discord's icon hash of the guild
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub guild_icon: Option<String>,
        pub role: v0::DiscordGuildRole,
        #[serde(default)]
        pub manage_server: bool,
        /// Web app origin the bot-add page returns to
        pub origin: String,
        pub state: v0::DiscordMoveState,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub phase: Option<String>,
        #[serde(default)]
        pub progress: v0::DiscordMoveProgress,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub error: Option<v0::DiscordMoveError>,
        /// The state the move was in when it failed (resume goes back there)
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub failed_in: Option<v0::DiscordMoveState>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub server_id: Option<String>,
        pub created_at: Timestamp,
        pub updated_at: Timestamp,
        /// When the bot was added (the sweeper makes it leave 24 h later)
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub bot_added_at: Option<Timestamp>,
        /// The bot left the guild (or was never added)
        #[serde(default)]
        pub bot_left: bool,
        /// What was read from Discord, cleaned of anything about a person
        /// (JSON). Deleted when the move ends.
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub source: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub preview: Option<v0::DiscordMovePreview>,
        /// The owner's choices for the build
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub build: Option<v0::DataDiscordMoveBuild>,
        /// Items already built (`emoji:<id>`, `sticker:<id>`, `look:icon`…):
        /// a resumed build skips them
        #[serde(default)]
        pub done_keys: Vec<String>,
        /// Layout role key → Zrzur role id
        #[serde(default)]
        pub role_ids: HashMap<String, String>,
        /// Layout channel key → Zrzur channel id
        #[serde(default)]
        pub channel_ids: HashMap<String, String>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub result: Option<v0::DiscordMoveResult>,
        /// The owner asked to stop; the worker stops after the current item
        #[serde(default)]
        pub cancel_requested: bool,
        /// SHA-256 of the secret the file service takes this move's pictures
        /// with, while it builds
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub upload_secret: Option<String>,
        /// A worker holds the move until then (milliseconds since the epoch)
        #[serde(default)]
        pub lease_until: i64,
    }

    /// One Discord role of a moved server
    pub struct DiscordRoleLink {
        pub discord_role_id: String,
        /// Zrzur role id
        pub role_id: String,
        /// Members who held it in Discord get it here
        pub carry: bool,
        /// Held control of the Discord server: never carried
        #[serde(default)]
        pub held_back: bool,
    }

    /// What a moved server keeps of its source (`discord_role_maps`, id =
    /// server id): the only thing the move keeps after it ends
    pub struct DiscordRoleMap {
        #[serde(rename = "_id")]
        pub server_id: String,
        pub guild_id: String,
        pub guild_name: String,
        pub verified_owner: bool,
        pub carry_over: bool,
        pub roles: Vec<DiscordRoleLink>,
        pub moved_at: Timestamp,
    }

    /// The Discord roles a member held in a moved server, read with their
    /// own token when they linked Discord (`discord_member_roles`, id =
    /// `{user}:{guild}`). Deleted when they unlink.
    pub struct DiscordMemberRoles {
        #[serde(rename = "_id")]
        pub id: String,
        pub user_id: String,
        pub guild_id: String,
        pub role_ids: Vec<String>,
        pub read_at: Timestamp,
    }
);

impl DiscordMove {
    /// Still running or waiting for its owner
    pub fn is_open(&self) -> bool {
        !matches!(
            self.state,
            v0::DiscordMoveState::Done
                | v0::DiscordMoveState::Failed
                | v0::DiscordMoveState::Cancelled
        )
    }

    /// The move as its owner sees it
    pub fn view(&self, with_preview: bool) -> v0::DiscordMove {
        v0::DiscordMove {
            id: self.id.clone(),
            guild_id: self.guild_id.clone(),
            guild_name: self.guild_name.clone(),
            guild_icon_url: self
                .guild_icon
                .as_ref()
                .map(|hash| crate::util::discord_move::guild_icon_url(&self.guild_id, hash)),
            role: self.role,
            manage_server: self.manage_server,
            state: self.state,
            phase: self.phase.clone(),
            progress: self.progress.clone(),
            error: self.error.clone(),
            server: self.server_id.clone(),
            created_at: self.created_at,
            updated_at: self.updated_at,
            bot_in_guild: self.bot_added_at.is_some() && !self.bot_left,
            preview: if with_preview {
                self.preview.clone()
            } else {
                None
            },
            result: self.result.clone(),
        }
    }
}

impl DiscordMemberRoles {
    pub fn key(user_id: &str, guild_id: &str) -> String {
        format!("{user_id}:{guild_id}")
    }
}

impl DiscordMove {
    /// Tell the owner how the move stands
    pub async fn publish(&self) {
        crate::events::client::EventV1::DiscordMoveUpdate {
            discord_move: self.view(false),
        }
        .private(self.owner_id.clone())
        .await;
    }

    /// Save and tell the owner
    pub async fn save_and_publish(&mut self, db: &crate::Database) -> revolt_result::Result<()> {
        self.updated_at = Timestamp::now_utc();
        db.save_discord_move(self).await?;
        self.publish().await;
        Ok(())
    }

    /// Stop with an error
    pub fn fail(&mut self, code: &str, resumable: bool) {
        if self.state != v0::DiscordMoveState::Failed {
            self.failed_in = Some(self.state);
        }
        self.state = v0::DiscordMoveState::Failed;
        self.error = Some(v0::DiscordMoveError {
            code: code.to_string(),
            resumable,
            resets_at: None,
        });
        self.lease_until = 0;
    }

    /// The move ended: drop what was read and the upload secret
    pub fn forget_source(&mut self) {
        self.source = None;
        self.upload_secret = None;
    }
}
