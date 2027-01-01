use std::{collections::HashMap, sync::Arc};

use futures::lock::Mutex;

use crate::{
    Account, AccountInvite, AuditLogEntry, Bot, Channel, ChannelCompositeKey, ChannelUnread,
    BillingOrder, CommunityItem, CommunityReview, CreatorPermissionLog, DiscoverPromotion, PlatformRole, DiscoverWaitlistEntry, PlusSubscription,
    Supercharge,
    DiscoverBan, DiscoverRequest, DiscoverRequestType, Emoji, File, FileHash, Invite, MFATicket,
    Member, MemberCompositeKey, Message, PolicyChange, RatelimitEvent, Report, Server, ServerBan,
    ServerEvent, ServerEventInterest, ServerEventInterestKey, ServerEventRoster, ServerInsightDay,
    ServerJoinRequest,
    Session, Snapshot,
    User, UserSettings, Webhook,
};

database_derived!(
    /// Reference implementation
    #[derive(Default, Debug)]
    pub struct ReferenceDb {
        pub audit_logs: Arc<Mutex<HashMap<String, AuditLogEntry>>>,
        pub badge_store: Arc<Mutex<crate::BadgeStore>>,
        pub badge_programs: Arc<Mutex<crate::ProgramStore>>,
        pub plugin_store: Arc<Mutex<crate::PluginStore>>,
        pub bots: Arc<Mutex<HashMap<String, Bot>>>,
        pub channels: Arc<Mutex<HashMap<String, Channel>>>,
        pub channel_invites: Arc<Mutex<HashMap<String, Invite>>>,
        pub channel_unreads: Arc<Mutex<HashMap<ChannelCompositeKey, ChannelUnread>>>,
        pub channel_webhooks: Arc<Mutex<HashMap<String, Webhook>>>,
        pub application_commands:
            Arc<Mutex<HashMap<String, revolt_models::v0::ApplicationCommand>>>,
        pub command_permissions:
            Arc<Mutex<HashMap<String, revolt_models::v0::CommandPermissions>>>,
        pub interactions: Arc<Mutex<HashMap<String, crate::Interaction>>>,
        pub desk_pending: Arc<Mutex<HashMap<String, crate::DeskPending>>>,
        pub oauth: Arc<Mutex<crate::ReferenceOAuth>>,
        pub emojis: Arc<Mutex<HashMap<String, Emoji>>>,
        pub soundboard_sounds: Arc<Mutex<HashMap<String, crate::SoundboardSound>>>,
        pub stickers: Arc<Mutex<HashMap<String, crate::Sticker>>>,
        pub user_stickers: Arc<Mutex<HashMap<String, crate::UserSticker>>>,
        pub game_invites: Arc<Mutex<HashMap<String, crate::GameInvite>>>,
        pub voice_captures: Arc<Mutex<HashMap<String, revolt_models::v0::VoiceCapture>>>,
        pub discover_requests: Arc<Mutex<HashMap<(DiscoverRequestType, String), DiscoverRequest>>>,
        pub discover_bans: Arc<Mutex<HashMap<String, DiscoverBan>>>,
        pub community_items: Arc<Mutex<HashMap<String, CommunityItem>>>,
        pub platform_words: Arc<Mutex<HashMap<String, revolt_models::v0::PlatformWord>>>,
        pub activity_blocks: Arc<Mutex<HashMap<String, revolt_models::v0::ActivityBlock>>>,
        pub media_blocks: Arc<Mutex<HashMap<String, crate::MediaBlock>>>,
        pub media_block_hits: Arc<Mutex<HashMap<String, crate::MediaBlockHit>>>,
        pub file_fingerprints: Arc<Mutex<HashMap<String, String>>>,
        pub trust_safety: Arc<Mutex<crate::TrustSafetyStore>>,
        pub platform_staff: Arc<Mutex<crate::PlatformStaffStore>>,
        pub bot_verifications: Arc<Mutex<HashMap<String, crate::BotVerification>>>,
        pub account_change_requests: Arc<Mutex<HashMap<String, crate::AccountChangeRequest>>>,
        pub official_mark_requests: Arc<Mutex<HashMap<String, crate::OfficialMarkRequest>>>,
        pub platform_notices: Arc<Mutex<HashMap<String, crate::PlatformNotice>>>,
        pub notice_dismissals: Arc<Mutex<std::collections::HashSet<(String, String)>>>,
        pub support_tickets: Arc<Mutex<HashMap<String, crate::SupportTicket>>>,
        pub support_replies: Arc<Mutex<HashMap<String, crate::SupportReply>>>,
        pub email_log: Arc<Mutex<HashMap<String, crate::EmailLogEntry>>>,
        pub team_applications: Arc<Mutex<HashMap<String, crate::TeamApplication>>>,
        pub team_identities: Arc<Mutex<HashMap<String, crate::TeamIdentity>>>,
        pub team_members: Arc<Mutex<HashMap<String, crate::TeamMember>>>,
        pub team_activity_days: Arc<Mutex<HashMap<String, crate::TeamActivityDay>>>,
        pub teams: Arc<Mutex<HashMap<String, crate::Team>>>,
        pub team_memberships: Arc<Mutex<HashMap<crate::TeamMemberKey, crate::TeamMembership>>>,
        pub team_requests: Arc<Mutex<HashMap<String, crate::TeamRequest>>>,
        pub linked_accounts: Arc<Mutex<HashMap<String, crate::LinkedAccount>>>,
        pub saved_messages: Arc<Mutex<HashMap<String, crate::SavedMessage>>>,
        pub e2ee_bundles: Arc<Mutex<HashMap<String, crate::E2eeBundle>>>,
        pub e2ee_devices: Arc<Mutex<HashMap<String, crate::E2eeDevice>>>,
        pub e2ee_key_packages: Arc<Mutex<HashMap<String, crate::E2eeKeyPackage>>>,
        pub e2ee_groups: Arc<Mutex<HashMap<String, crate::E2eeGroup>>>,
        pub e2ee_commits: Arc<Mutex<HashMap<String, crate::E2eeCommit>>>,
        pub e2ee_welcomes: Arc<Mutex<HashMap<String, crate::E2eeWelcome>>>,
        pub e2ee_archive: Arc<Mutex<HashMap<String, crate::E2eeArchiveEntry>>>,
        pub channel_follows: Arc<Mutex<HashMap<String, crate::ChannelFollow>>>,
        pub channel_follow_jobs: Arc<Mutex<HashMap<String, crate::ChannelFollowJob>>>,
        pub message_reminders: Arc<Mutex<HashMap<String, crate::MessageReminder>>>,
        pub scheduled_messages: Arc<Mutex<HashMap<String, crate::ScheduledMessage>>>,
        pub room_app_ads: Arc<Mutex<HashMap<String, revolt_models::v0::RoomAppAd>>>,
        pub room_app_prints: Arc<Mutex<HashMap<String, crate::RoomAppPrint>>>,
        pub room_app_links: Arc<Mutex<HashMap<String, revolt_models::v0::RoomAppLink>>>,
        pub room_app_days: Arc<Mutex<HashMap<String, crate::RoomAppDayCount>>>,
        pub room_app_ad_days: Arc<Mutex<HashMap<String, crate::RoomAppAdCount>>>,
        pub room_app_consents: Arc<Mutex<HashMap<String, crate::RoomAppConsent>>>,
        pub user_notes: Arc<Mutex<HashMap<String, crate::UserNote>>>,
        pub price_regions: Arc<Mutex<HashMap<String, crate::PriceRegion>>>,
        pub gift_codes: Arc<Mutex<HashMap<String, crate::GiftCode>>>,
        pub linked_roles: Arc<Mutex<HashMap<String, crate::LinkedRole>>>,
        pub linked_role_claims: Arc<Mutex<HashMap<String, crate::LinkedRoleClaim>>>,
        pub discord_moves: Arc<Mutex<HashMap<String, crate::DiscordMove>>>,
        pub discord_role_maps: Arc<Mutex<HashMap<String, crate::DiscordRoleMap>>>,
        pub discord_member_roles: Arc<Mutex<HashMap<String, crate::DiscordMemberRoles>>>,
        pub community_reviews: Arc<Mutex<Vec<CommunityReview>>>,
        pub community_favourites: Arc<Mutex<Vec<(String, String)>>>,
        pub community_uses: Arc<Mutex<std::collections::HashSet<String>>>,
        pub platform_roles: Arc<Mutex<HashMap<String, PlatformRole>>>,
        pub creator_logs: Arc<Mutex<Vec<CreatorPermissionLog>>>,
        pub plus_subscriptions: Arc<Mutex<HashMap<String, PlusSubscription>>>,
        pub supercharges: Arc<Mutex<HashMap<String, Supercharge>>>,
        pub discover_promotions: Arc<Mutex<HashMap<String, DiscoverPromotion>>>,
        pub billing_orders: Arc<Mutex<HashMap<String, BillingOrder>>>,
        pub discover_waitlist: Arc<Mutex<HashMap<String, DiscoverWaitlistEntry>>>,
        pub billing_webhook_events: Arc<Mutex<HashMap<String, crate::BillingWebhookEvent>>>,
        pub billing_customers: Arc<Mutex<HashMap<String, crate::BillingCustomer>>>,
        pub billing_audit: Arc<Mutex<HashMap<String, crate::BillingAuditEntry>>>,
        pub billing_issues: Arc<Mutex<HashMap<String, crate::ReconciliationIssue>>>,
        pub file_hashes: Arc<Mutex<HashMap<String, FileHash>>>,
        pub files: Arc<Mutex<HashMap<String, File>>>,
        pub messages: Arc<Mutex<HashMap<String, Message>>>,
        pub policy_changes: Arc<Mutex<HashMap<String, PolicyChange>>>,
        pub ratelimit_events: Arc<Mutex<HashMap<String, RatelimitEvent>>>,
        pub user_settings: Arc<Mutex<HashMap<String, UserSettings>>>,
        pub users: Arc<Mutex<HashMap<String, User>>>,
        pub server_bans: Arc<Mutex<HashMap<MemberCompositeKey, ServerBan>>>,
        pub server_join_requests: Arc<Mutex<HashMap<MemberCompositeKey, ServerJoinRequest>>>,
        pub application_forms:
            Arc<Mutex<HashMap<String, revolt_models::v0::ApplicationForm>>>,
        pub server_applications:
            Arc<Mutex<HashMap<String, revolt_models::v0::ServerApplication>>>,
        pub server_events: Arc<Mutex<HashMap<String, ServerEvent>>>,
        pub tournaments: Arc<Mutex<HashMap<String, revolt_models::v0::Tournament>>>,
        pub league_seasons: Arc<Mutex<HashMap<String, revolt_models::v0::LeagueSeason>>>,
        pub league_results: Arc<Mutex<HashMap<String, revolt_models::v0::LeagueResult>>>,
        pub tournament_participants:
            Arc<Mutex<HashMap<String, revolt_models::v0::TournamentParticipant>>>,
        pub tournament_matches: Arc<Mutex<HashMap<String, revolt_models::v0::TournamentMatch>>>,
        pub tournament_log: Arc<Mutex<HashMap<String, revolt_models::v0::TournamentLogEntry>>>,
        pub tournament_votes: Arc<Mutex<HashMap<String, revolt_models::v0::TournamentVote>>>,
        /// Commentary seconds on air per `<server>:<YYYY-MM-DD>`
        pub tournament_air_time: Arc<Mutex<HashMap<String, u64>>>,
        pub server_event_interests:
            Arc<Mutex<HashMap<ServerEventInterestKey, ServerEventInterest>>>,
        pub server_event_rosters: Arc<Mutex<HashMap<String, ServerEventRoster>>>,
        pub server_insights: Arc<Mutex<HashMap<String, ServerInsightDay>>>,
        pub server_insights_cursor: Arc<Mutex<Option<(i64, Option<i64>)>>>,
        pub server_insights_attempts: Arc<Mutex<Option<(i64, u32)>>>,
        pub server_members: Arc<Mutex<HashMap<MemberCompositeKey, Member>>>,
        /// Members who left while timed out: kept apart (as MongoDB keeps them with
        /// `pending_deletion_at`) so no member query finds them until they rejoin
        pub pending_member_deletions: Arc<Mutex<HashMap<MemberCompositeKey, Member>>>,
        pub servers: Arc<Mutex<HashMap<String, Server>>>,
        pub safety_reports: Arc<Mutex<HashMap<String, Report>>>,
        pub safety_snapshots: Arc<Mutex<HashMap<String, Snapshot>>>,
        pub accounts: Arc<Mutex<HashMap<String, Account>>>,
        pub account_invites: Arc<Mutex<HashMap<String, AccountInvite>>>,
        pub sessions: Arc<Mutex<HashMap<String, Session>>>,
        pub tickets: Arc<Mutex<HashMap<String, MFATicket>>>,
        pub data_exports: Arc<Mutex<HashMap<String, crate::DataExport>>>,
        pub data_export_bytes: Arc<Mutex<HashMap<String, Vec<u8>>>>,
    }
);

/// A copy of everything stored, to compare with later or to put back (tests only).
/// The field list is taken apart in full: a new collection that is missing here does not compile.
#[cfg(any(test, feature = "test-utils"))]
macro_rules! every_collection {
    ($self:ident, $name:ident, $lock:ident => $each:expr) => {{
        let ReferenceDb {
            audit_logs, badge_store, badge_programs, plugin_store, bots, channels,
            channel_invites, channel_unreads, channel_webhooks, application_commands,
            command_permissions, interactions, desk_pending, oauth, emojis, soundboard_sounds,
            stickers, user_stickers, game_invites, voice_captures, discover_requests,
            discover_bans, community_items, platform_words, activity_blocks, media_blocks,
            media_block_hits, file_fingerprints, trust_safety, platform_staff,
            bot_verifications, account_change_requests, official_mark_requests,
            platform_notices, notice_dismissals, support_tickets, support_replies, email_log,
            team_applications, team_identities, team_members, team_activity_days, teams,
            team_memberships, team_requests, linked_accounts, saved_messages, e2ee_bundles,
            e2ee_devices, e2ee_key_packages, e2ee_groups, e2ee_commits, e2ee_welcomes,
            e2ee_archive, message_reminders, scheduled_messages, room_app_ads, room_app_prints, room_app_links,
            room_app_days, room_app_ad_days, room_app_consents, user_notes, price_regions,
            gift_codes, linked_roles, linked_role_claims, community_reviews,
            community_favourites, community_uses, platform_roles, creator_logs,
            plus_subscriptions, supercharges, discover_promotions, billing_orders,
            discover_waitlist, billing_webhook_events, billing_customers, billing_audit,
            billing_issues, file_hashes, files, messages, policy_changes, ratelimit_events,
            user_settings, users, server_bans, server_join_requests, application_forms,
            server_applications, server_events, tournaments, league_seasons, league_results,
            tournament_participants, tournament_matches, tournament_log, tournament_votes,
            tournament_air_time, server_event_interests, server_event_rosters, server_insights,
            server_insights_cursor, server_insights_attempts, server_members,
            pending_member_deletions, servers, safety_reports, safety_snapshots, accounts,
            account_invites, sessions, tickets, data_exports, data_export_bytes, channel_follows, channel_follow_jobs, discord_moves, discord_role_maps, discord_member_roles,
        } = $self;
        every_collection!(@ $name, $lock, $each;
            audit_logs, badge_store, badge_programs, plugin_store, bots, channels,
            channel_invites, channel_unreads, channel_webhooks, application_commands,
            command_permissions, interactions, desk_pending, oauth, emojis, soundboard_sounds,
            stickers, user_stickers, game_invites, voice_captures, discover_requests,
            discover_bans, community_items, platform_words, activity_blocks, media_blocks,
            media_block_hits, file_fingerprints, trust_safety, platform_staff,
            bot_verifications, account_change_requests, official_mark_requests,
            platform_notices, notice_dismissals, support_tickets, support_replies, email_log,
            team_applications, team_identities, team_members, team_activity_days, teams,
            team_memberships, team_requests, linked_accounts, saved_messages, e2ee_bundles,
            e2ee_devices, e2ee_key_packages, e2ee_groups, e2ee_commits, e2ee_welcomes,
            e2ee_archive, message_reminders, scheduled_messages, room_app_ads, room_app_prints, room_app_links,
            room_app_days, room_app_ad_days, room_app_consents, user_notes, price_regions,
            gift_codes, linked_roles, linked_role_claims, community_reviews,
            community_favourites, community_uses, platform_roles, creator_logs,
            plus_subscriptions, supercharges, discover_promotions, billing_orders,
            discover_waitlist, billing_webhook_events, billing_customers, billing_audit,
            billing_issues, file_hashes, files, messages, policy_changes, ratelimit_events,
            user_settings, users, server_bans, server_join_requests, application_forms,
            server_applications, server_events, tournaments, league_seasons, league_results,
            tournament_participants, tournament_matches, tournament_log, tournament_votes,
            tournament_air_time, server_event_interests, server_event_rosters, server_insights,
            server_insights_cursor, server_insights_attempts, server_members,
            pending_member_deletions, servers, safety_reports, safety_snapshots, accounts,
            account_invites, sessions, tickets, data_exports, data_export_bytes, channel_follows, channel_follow_jobs, discord_moves, discord_role_maps, discord_member_roles,
        )
    }};
    (@ $name:ident, $lock:ident, $each:expr; $($field:ident,)*) => {{
        $({
            let $name = stringify!($field);
            let $lock = $field;
            $each;
        })*
    }};
}

#[cfg(any(test, feature = "test-utils"))]
impl ReferenceDb {
    /// Every record as text, as `collection: record`, in a set
    pub async fn records(&self) -> std::collections::BTreeSet<String> {
        let mut all = std::collections::BTreeSet::new();
        every_collection!(self, name, lock => {
            let text = format!("{:#?}", *lock.lock().await);
            // a record starts at one level of indentation and ends before the next one
            let mut record = String::new();
            for line in text.lines().skip(1) {
                // the end of the collection, not of its last record
                if matches!(line, "}" | "]") {
                    continue;
                }
                let inside = line.strip_prefix("    ").unwrap_or("");
                let closes = inside.starts_with(['}', ')', ']']);
                if !inside.is_empty() && !inside.starts_with(' ') && !closes && !record.is_empty() {
                    all.insert(format!("{name}: {record}"));
                    record.clear();
                }
                record.push_str(line.trim());
                record.push(' ');
            }
            if !record.is_empty() && record.trim() != "}" {
                all.insert(format!("{name}: {record}"));
            }
        });
        all
    }

    /// A second database with the same content
    pub async fn deep_copy(&self) -> ReferenceDb {
        let copy = ReferenceDb::default();
        copy.put_back(self).await;
        copy
    }

    /// Make the content of this database the content of `other`
    pub async fn put_back(&self, other: &ReferenceDb) {
        let ReferenceDb {
            audit_logs, badge_store, badge_programs, plugin_store, bots, channels,
            channel_invites, channel_unreads, channel_webhooks, application_commands,
            command_permissions, interactions, desk_pending, oauth, emojis, soundboard_sounds,
            stickers, user_stickers, game_invites, voice_captures, discover_requests,
            discover_bans, community_items, platform_words, activity_blocks, media_blocks,
            media_block_hits, file_fingerprints, trust_safety, platform_staff,
            bot_verifications, account_change_requests, official_mark_requests,
            platform_notices, notice_dismissals, support_tickets, support_replies, email_log,
            team_applications, team_identities, team_members, team_activity_days, teams,
            team_memberships, team_requests, linked_accounts, saved_messages, e2ee_bundles,
            e2ee_devices, e2ee_key_packages, e2ee_groups, e2ee_commits, e2ee_welcomes,
            e2ee_archive, message_reminders, scheduled_messages, room_app_ads, room_app_prints, room_app_links,
            room_app_days, room_app_ad_days, room_app_consents, user_notes, price_regions,
            gift_codes, linked_roles, linked_role_claims, community_reviews,
            community_favourites, community_uses, platform_roles, creator_logs,
            plus_subscriptions, supercharges, discover_promotions, billing_orders,
            discover_waitlist, billing_webhook_events, billing_customers, billing_audit,
            billing_issues, file_hashes, files, messages, policy_changes, ratelimit_events,
            user_settings, users, server_bans, server_join_requests, application_forms,
            server_applications, server_events, tournaments, league_seasons, league_results,
            tournament_participants, tournament_matches, tournament_log, tournament_votes,
            tournament_air_time, server_event_interests, server_event_rosters, server_insights,
            server_insights_cursor, server_insights_attempts, server_members,
            pending_member_deletions, servers, safety_reports, safety_snapshots, accounts,
            account_invites, sessions, tickets, data_exports, data_export_bytes, channel_follows, channel_follow_jobs, discord_moves, discord_role_maps, discord_member_roles,
        } = self;
        *audit_logs.lock().await = other.audit_logs.lock().await.clone();
        *badge_store.lock().await = other.badge_store.lock().await.clone();
        *badge_programs.lock().await = other.badge_programs.lock().await.clone();
        *plugin_store.lock().await = other.plugin_store.lock().await.clone();
        *bots.lock().await = other.bots.lock().await.clone();
        *channels.lock().await = other.channels.lock().await.clone();
        *channel_invites.lock().await = other.channel_invites.lock().await.clone();
        *channel_unreads.lock().await = other.channel_unreads.lock().await.clone();
        *channel_webhooks.lock().await = other.channel_webhooks.lock().await.clone();
        *application_commands.lock().await = other.application_commands.lock().await.clone();
        *command_permissions.lock().await = other.command_permissions.lock().await.clone();
        *interactions.lock().await = other.interactions.lock().await.clone();
        *desk_pending.lock().await = other.desk_pending.lock().await.clone();
        *oauth.lock().await = other.oauth.lock().await.clone();
        *emojis.lock().await = other.emojis.lock().await.clone();
        *soundboard_sounds.lock().await = other.soundboard_sounds.lock().await.clone();
        *stickers.lock().await = other.stickers.lock().await.clone();
        *user_stickers.lock().await = other.user_stickers.lock().await.clone();
        *game_invites.lock().await = other.game_invites.lock().await.clone();
        *voice_captures.lock().await = other.voice_captures.lock().await.clone();
        *discover_requests.lock().await = other.discover_requests.lock().await.clone();
        *discover_bans.lock().await = other.discover_bans.lock().await.clone();
        *community_items.lock().await = other.community_items.lock().await.clone();
        *platform_words.lock().await = other.platform_words.lock().await.clone();
        *activity_blocks.lock().await = other.activity_blocks.lock().await.clone();
        *media_blocks.lock().await = other.media_blocks.lock().await.clone();
        *media_block_hits.lock().await = other.media_block_hits.lock().await.clone();
        *file_fingerprints.lock().await = other.file_fingerprints.lock().await.clone();
        *trust_safety.lock().await = other.trust_safety.lock().await.clone();
        *platform_staff.lock().await = other.platform_staff.lock().await.clone();
        *bot_verifications.lock().await = other.bot_verifications.lock().await.clone();
        *account_change_requests.lock().await = other.account_change_requests.lock().await.clone();
        *official_mark_requests.lock().await = other.official_mark_requests.lock().await.clone();
        *platform_notices.lock().await = other.platform_notices.lock().await.clone();
        *notice_dismissals.lock().await = other.notice_dismissals.lock().await.clone();
        *support_tickets.lock().await = other.support_tickets.lock().await.clone();
        *support_replies.lock().await = other.support_replies.lock().await.clone();
        *email_log.lock().await = other.email_log.lock().await.clone();
        *team_applications.lock().await = other.team_applications.lock().await.clone();
        *team_identities.lock().await = other.team_identities.lock().await.clone();
        *team_members.lock().await = other.team_members.lock().await.clone();
        *team_activity_days.lock().await = other.team_activity_days.lock().await.clone();
        *teams.lock().await = other.teams.lock().await.clone();
        *team_memberships.lock().await = other.team_memberships.lock().await.clone();
        *team_requests.lock().await = other.team_requests.lock().await.clone();
        *linked_accounts.lock().await = other.linked_accounts.lock().await.clone();
        *saved_messages.lock().await = other.saved_messages.lock().await.clone();
        *e2ee_bundles.lock().await = other.e2ee_bundles.lock().await.clone();
        *e2ee_devices.lock().await = other.e2ee_devices.lock().await.clone();
        *e2ee_key_packages.lock().await = other.e2ee_key_packages.lock().await.clone();
        *e2ee_groups.lock().await = other.e2ee_groups.lock().await.clone();
        *e2ee_commits.lock().await = other.e2ee_commits.lock().await.clone();
        *e2ee_welcomes.lock().await = other.e2ee_welcomes.lock().await.clone();
        *e2ee_archive.lock().await = other.e2ee_archive.lock().await.clone();
        *message_reminders.lock().await = other.message_reminders.lock().await.clone();
        *scheduled_messages.lock().await = other.scheduled_messages.lock().await.clone();
        *room_app_ads.lock().await = other.room_app_ads.lock().await.clone();
        *room_app_prints.lock().await = other.room_app_prints.lock().await.clone();
        *room_app_links.lock().await = other.room_app_links.lock().await.clone();
        *room_app_days.lock().await = other.room_app_days.lock().await.clone();
        *room_app_ad_days.lock().await = other.room_app_ad_days.lock().await.clone();
        *room_app_consents.lock().await = other.room_app_consents.lock().await.clone();
        *user_notes.lock().await = other.user_notes.lock().await.clone();
        *price_regions.lock().await = other.price_regions.lock().await.clone();
        *gift_codes.lock().await = other.gift_codes.lock().await.clone();
        *linked_roles.lock().await = other.linked_roles.lock().await.clone();
        *linked_role_claims.lock().await = other.linked_role_claims.lock().await.clone();
        *community_reviews.lock().await = other.community_reviews.lock().await.clone();
        *community_favourites.lock().await = other.community_favourites.lock().await.clone();
        *community_uses.lock().await = other.community_uses.lock().await.clone();
        *platform_roles.lock().await = other.platform_roles.lock().await.clone();
        *creator_logs.lock().await = other.creator_logs.lock().await.clone();
        *plus_subscriptions.lock().await = other.plus_subscriptions.lock().await.clone();
        *supercharges.lock().await = other.supercharges.lock().await.clone();
        *discover_promotions.lock().await = other.discover_promotions.lock().await.clone();
        *billing_orders.lock().await = other.billing_orders.lock().await.clone();
        *discover_waitlist.lock().await = other.discover_waitlist.lock().await.clone();
        *billing_webhook_events.lock().await = other.billing_webhook_events.lock().await.clone();
        *billing_customers.lock().await = other.billing_customers.lock().await.clone();
        *billing_audit.lock().await = other.billing_audit.lock().await.clone();
        *billing_issues.lock().await = other.billing_issues.lock().await.clone();
        *file_hashes.lock().await = other.file_hashes.lock().await.clone();
        *files.lock().await = other.files.lock().await.clone();
        *messages.lock().await = other.messages.lock().await.clone();
        *policy_changes.lock().await = other.policy_changes.lock().await.clone();
        *ratelimit_events.lock().await = other.ratelimit_events.lock().await.clone();
        *user_settings.lock().await = other.user_settings.lock().await.clone();
        *users.lock().await = other.users.lock().await.clone();
        *server_bans.lock().await = other.server_bans.lock().await.clone();
        *server_join_requests.lock().await = other.server_join_requests.lock().await.clone();
        *application_forms.lock().await = other.application_forms.lock().await.clone();
        *server_applications.lock().await = other.server_applications.lock().await.clone();
        *server_events.lock().await = other.server_events.lock().await.clone();
        *tournaments.lock().await = other.tournaments.lock().await.clone();
        *league_seasons.lock().await = other.league_seasons.lock().await.clone();
        *league_results.lock().await = other.league_results.lock().await.clone();
        *tournament_participants.lock().await = other.tournament_participants.lock().await.clone();
        *tournament_matches.lock().await = other.tournament_matches.lock().await.clone();
        *tournament_log.lock().await = other.tournament_log.lock().await.clone();
        *tournament_votes.lock().await = other.tournament_votes.lock().await.clone();
        *tournament_air_time.lock().await = other.tournament_air_time.lock().await.clone();
        *server_event_interests.lock().await = other.server_event_interests.lock().await.clone();
        *server_event_rosters.lock().await = other.server_event_rosters.lock().await.clone();
        *server_insights.lock().await = other.server_insights.lock().await.clone();
        *server_insights_cursor.lock().await = other.server_insights_cursor.lock().await.clone();
        *server_insights_attempts.lock().await = other.server_insights_attempts.lock().await.clone();
        *server_members.lock().await = other.server_members.lock().await.clone();
        *pending_member_deletions.lock().await = other.pending_member_deletions.lock().await.clone();
        *servers.lock().await = other.servers.lock().await.clone();
        *safety_reports.lock().await = other.safety_reports.lock().await.clone();
        *safety_snapshots.lock().await = other.safety_snapshots.lock().await.clone();
        *accounts.lock().await = other.accounts.lock().await.clone();
        *account_invites.lock().await = other.account_invites.lock().await.clone();
        *sessions.lock().await = other.sessions.lock().await.clone();
        *tickets.lock().await = other.tickets.lock().await.clone();
        *data_exports.lock().await = other.data_exports.lock().await.clone();
        *data_export_bytes.lock().await = other.data_export_bytes.lock().await.clone();
        *channel_follows.lock().await = other.channel_follows.lock().await.clone();
        *channel_follow_jobs.lock().await = other.channel_follow_jobs.lock().await.clone();
        *discord_moves.lock().await = other.discord_moves.lock().await.clone();
        *discord_role_maps.lock().await = other.discord_role_maps.lock().await.clone();
        *discord_member_roles.lock().await = other.discord_member_roles.lock().await.clone();
    }
}
