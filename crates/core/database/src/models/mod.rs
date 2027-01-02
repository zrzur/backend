mod account_invites;
mod application_commands;
mod accounts;
mod admin_migrations;
mod audit_logs;
mod badges;
mod bots;
mod channel_invites;
mod channel_unreads;
mod channel_follows;
mod channel_webhooks;
mod billing;
mod channels;
mod community_items;
mod platform_words;
mod activity_blocks;
mod media_blocks;
mod desk_pending;
mod discover_requests;
mod emojis;
mod file_hashes;
mod files;
mod interactions;
mod linked_accounts;
mod messages;
mod oauth;
mod room_apps;
mod mfa_tickets;
mod platform_staff;
mod bot_verifications;
mod account_change_requests;
mod official_mark_requests;
mod badge_programs;
mod platform_notices;
mod staff_admin;
mod support_tickets;
mod email_log;
mod team_applications;
mod team_volunteers;
mod teams;
mod leagues;
mod plugins;
mod scheduled_messages;
mod policy_changes;
mod ratelimit_events;
mod safety_reports;
mod safety_snapshots;
mod saved_reminders;
mod user_notes;
mod price_regions;
mod gift_codes;
mod linked_roles;
mod discord_moves;
mod e2ee;
mod server_bans;
mod server_events;
mod tournaments;
mod server_insights;
mod server_join_requests;
mod server_applications;
mod server_members;
mod servers;
mod sessions;
mod soundboard;
mod stickers;
mod user_stickers;
mod game_invites;
mod voice_captures;
mod trust_safety;
mod user_settings;
mod users;

pub use account_invites::*;
pub use application_commands::*;
pub use accounts::*;
pub use admin_migrations::*;
pub use audit_logs::*;
pub use badges::*;
pub use bots::*;
pub use channel_invites::*;
pub use channel_unreads::*;
pub use channel_follows::*;
pub use channel_webhooks::*;
pub use billing::*;
pub use channels::*;
pub use community_items::*;
pub use platform_words::*;
pub use activity_blocks::*;
pub use media_blocks::*;
pub use desk_pending::*;
pub use discover_requests::*;
pub use emojis::*;
pub use file_hashes::*;
pub use files::*;
pub use interactions::*;
pub use linked_accounts::*;
pub use messages::*;
pub use oauth::*;
pub use room_apps::*;
pub use mfa_tickets::*;
pub use platform_staff::*;
pub use bot_verifications::*;
pub use account_change_requests::*;
pub use official_mark_requests::*;
pub use badge_programs::*;
pub use platform_notices::*;
pub use staff_admin::*;
pub use support_tickets::*;
pub use email_log::*;
pub use team_applications::*;
pub use team_volunteers::*;
pub use teams::*;
pub use leagues::*;
pub use plugins::*;
pub use scheduled_messages::*;
pub use policy_changes::*;
pub use ratelimit_events::*;
pub use safety_reports::*;
pub use safety_snapshots::*;
pub use saved_reminders::*;
pub use user_notes::*;
pub use price_regions::*;
pub use gift_codes::*;
pub use linked_roles::*;
pub use discord_moves::*;
pub use e2ee::*;
pub use server_bans::*;
pub use server_events::*;
pub use tournaments::*;
pub use server_insights::*;
pub use server_join_requests::*;
pub use server_applications::*;
pub use server_members::*;
pub use servers::*;
pub use sessions::*;
pub use soundboard::*;
pub use stickers::*;
pub use user_stickers::*;
pub use game_invites::*;
pub use voice_captures::*;
pub use trust_safety::*;
pub use user_settings::*;
pub use users::*;

use crate::{Database, ReferenceDb};

#[cfg(feature = "mongodb")]
use crate::MongoDb;

pub trait AbstractDatabase:
    Sync
    + Send
    + admin_migrations::AbstractMigrations
    + application_commands::AbstractApplicationCommands
    + interactions::AbstractInteractions
    + oauth::AbstractOAuth
    + room_apps::AbstractRoomApps
    + audit_logs::AbstractAuditLogs
    + badges::AbstractBadges
    + bots::AbstractBots
    + channels::AbstractChannels
    + channel_invites::AbstractChannelInvites
    + channel_unreads::AbstractChannelUnreads
    + channel_follows::AbstractChannelFollows
    + channel_webhooks::AbstractWebhooks
    + emojis::AbstractEmojis
    + soundboard::AbstractSoundboard
    + stickers::AbstractStickers
    + user_stickers::AbstractUserStickers
    + game_invites::AbstractGameInvites
    + voice_captures::AbstractVoiceCaptures
    + file_hashes::AbstractAttachmentHashes
    + files::AbstractAttachments
    + messages::AbstractMessages
    + policy_changes::AbstractPolicyChange
    + ratelimit_events::AbstractRatelimitEvents
    + safety_reports::AbstractReport
    + safety_snapshots::AbstractSnapshot
    + server_bans::AbstractServerBans
    + server_events::AbstractServerEvents
    + tournaments::AbstractTournaments
    + server_insights::AbstractServerInsights
    + server_join_requests::AbstractServerJoinRequests
    + server_applications::AbstractServerApplications
    + server_members::AbstractServerMembers
    + servers::AbstractServers
    + user_settings::AbstractUserSettings
    + users::AbstractUsers
    + accounts::AbstractAccounts
    + account_invites::AbstractAccountInvites
    + sessions::AbstractSessions
    + mfa_tickets::AbstractMFATickets
    + discover_requests::AbstractDiscoverRequest
    + community_items::AbstractCommunityItems
    + platform_words::AbstractPlatformWords
    + activity_blocks::AbstractActivityBlocks
    + media_blocks::AbstractMediaBlocks
    + plugins::AbstractPlugins
    + billing::AbstractBilling
    + trust_safety::AbstractTrustSafety
    + platform_staff::AbstractPlatformStaff
    + staff_admin::AbstractStaffAdmin
    + bot_verifications::AbstractBotVerification
    + account_change_requests::AbstractAccountChangeRequest
    + official_mark_requests::AbstractOfficialMarkRequest
    + badge_programs::AbstractBadgePrograms
    + platform_notices::AbstractPlatformNotice
    + support_tickets::AbstractSupportTicket
    + email_log::AbstractEmailLog
    + team_applications::AbstractTeamApplications
    + team_volunteers::AbstractTeamVolunteers
    + teams::AbstractTeams
    + leagues::AbstractLeagues
    + linked_accounts::AbstractLinkedAccounts
    + saved_reminders::AbstractSavedReminders
    + scheduled_messages::AbstractScheduledMessages
    + user_notes::AbstractUserNotes
    + price_regions::AbstractPriceRegions
    + gift_codes::AbstractGiftCodes
    + linked_roles::AbstractLinkedRoles
    + discord_moves::AbstractDiscordMoves
    + e2ee::AbstractE2ee
    + desk_pending::AbstractDeskPending
{
}

impl AbstractDatabase for ReferenceDb {}

#[cfg(feature = "mongodb")]
impl AbstractDatabase for MongoDb {}

impl std::ops::Deref for Database {
    type Target = dyn AbstractDatabase;

    fn deref(&self) -> &Self::Target {
        match &self {
            Database::Reference(dummy) => dummy,
            #[cfg(feature = "mongodb")]
            Database::MongoDb(mongo) => mongo,
        }
    }
}
