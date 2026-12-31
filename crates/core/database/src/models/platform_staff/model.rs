auto_derived!(
    /// A platform staff role. Roles are defined in code (see
    /// `StaffRole::permissions`), never edited in the database, so a
    /// changed document can't widen what a role means.
    #[derive(Hash, Copy, PartialOrd, Ord)]
    pub enum StaffRole {
        /// Everything, including staff management. Granted only from the
        /// command line on the server.
        #[serde(rename = "owner")]
        Owner,
        #[serde(rename = "security")]
        Security,
        #[serde(rename = "operations")]
        Operations,
        #[serde(rename = "trust_safety")]
        TrustSafety,
        #[serde(rename = "senior_support")]
        SeniorSupport,
        #[serde(rename = "support")]
        Support,
        #[serde(rename = "billing")]
        Billing,
        #[serde(rename = "analyst")]
        Analyst,
        #[serde(rename = "auditor")]
        Auditor,
        /// Reviews what people ask for: bot verification, Discover
        /// listings, designs. Can't punish anyone or delete anything.
        #[serde(rename = "reviewer")]
        Reviewer,
        /// Narrow roles of the department ladder (plan step 2b): each one
        /// works in its own part of Zrzur only. Designs alone.
        #[serde(rename = "design_reviewer")]
        DesignReviewer,
        /// Bot verification and bot profiles alone
        #[serde(rename = "bot_reviewer")]
        BotReviewer,
        /// Discover listings alone
        #[serde(rename = "discover_reviewer")]
        DiscoverReviewer,
        /// Reports: read and decide; a suspension needs Senior Moderator
        #[serde(rename = "moderator")]
        Moderator,
        /// Moderator, plus suspending accounts and restricting servers
        #[serde(rename = "senior_moderator")]
        SeniorModerator,
        /// Reads reports to learn; decides nothing
        #[serde(rename = "trial_moderator")]
        TrialModerator,
        /// Reads tickets to learn; answers nothing
        #[serde(rename = "trial_support")]
        TrialSupport,
    }

    /// A platform administration permission. Server roles, server
    /// ownership and the `privileged` flag never grant any of these.
    #[derive(Hash, Copy, PartialOrd, Ord)]
    pub enum StaffPermission {
        #[serde(rename = "platform.dashboard.read")]
        DashboardRead,
        #[serde(rename = "platform.analytics.read")]
        AnalyticsRead,
        #[serde(rename = "platform.users.read")]
        UsersRead,
        /// Email, IP and other personal data
        #[serde(rename = "platform.users.pii.read")]
        UsersPiiRead,
        /// Account recovery by support: remove two-step sign-in, set the
        /// sign-in address, end single sessions (with a recorded identity
        /// check)
        #[serde(rename = "platform.users.recover")]
        UsersRecover,
        #[serde(rename = "platform.users.suspend")]
        UsersSuspend,
        #[serde(rename = "platform.users.sessions.revoke")]
        UsersSessionsRevoke,
        #[serde(rename = "platform.users.delete.request")]
        UsersDeleteRequest,
        #[serde(rename = "platform.servers.read")]
        ServersRead,
        #[serde(rename = "platform.servers.restrict")]
        ServersRestrict,
        #[serde(rename = "platform.servers.delete.request")]
        ServersDeleteRequest,
        #[serde(rename = "platform.reports.read")]
        ReportsRead,
        #[serde(rename = "platform.reports.resolve")]
        ReportsResolve,
        #[serde(rename = "platform.support.read")]
        SupportRead,
        #[serde(rename = "platform.support.manage")]
        SupportManage,
        #[serde(rename = "platform.security.read")]
        SecurityRead,
        #[serde(rename = "platform.security.respond")]
        SecurityRespond,
        #[serde(rename = "platform.operations.read")]
        OperationsRead,
        #[serde(rename = "platform.operations.manage")]
        OperationsManage,
        #[serde(rename = "platform.billing.read")]
        BillingRead,
        #[serde(rename = "platform.billing.manage")]
        BillingManage,
        #[serde(rename = "platform.audit.read")]
        AuditRead,
        #[serde(rename = "platform.staff.read")]
        StaffRead,
        #[serde(rename = "platform.staff.manage")]
        StaffManage,
        #[serde(rename = "platform.settings.read")]
        SettingsRead,
        #[serde(rename = "platform.settings.manage")]
        SettingsManage,
        #[serde(rename = "platform.badges.manage")]
        BadgesManage,
        #[serde(rename = "platform.creators.manage")]
        CreatorsManage,
        /// Propose and confirm the official mark (two different people)
        #[serde(rename = "platform.official.manage")]
        OfficialManage,
        /// Ads in the shelf of activities: make, plan, stop, numbers
        #[serde(rename = "platform.ads.manage")]
        AdsManage,
        /// The volunteer team: list, notes, identity, confirm, away, remove
        #[serde(rename = "platform.team.manage")]
        TeamManage,
        /// Decide on bot verification, Discover listings and designs: the
        /// first, wide review power. Roles that hold it hold the three
        /// narrow ones below too; routes check the narrow ones.
        #[serde(rename = "platform.reviews.decide")]
        ReviewsDecide,
        /// Decide designs (and plugins) only
        #[serde(rename = "platform.reviews.designs")]
        ReviewsDesigns,
        /// Decide bot verification and edit bot profiles only
        #[serde(rename = "platform.reviews.bots")]
        ReviewsBots,
        /// Decide Discover listings only
        #[serde(rename = "platform.reviews.discover")]
        ReviewsDiscover,
        /// Read what people wrote and uploaded (messages and files), always
        /// with a recorded reason. In no rank: the Owner holds it, and it
        /// never opens direct messages or groups (those are Owner-only)
        #[serde(rename = "platform.messages.read")]
        MessagesRead,
    }

    /// Staff roles of one user (`platform_staff`)
    pub struct StaffGrant {
        /// User id
        #[serde(rename = "_id")]
        pub id: String,
        #[serde(default)]
        pub roles: Vec<StaffRole>,
        /// Access switched off; roles are kept for the record
        #[serde(default)]
        pub disabled: bool,
        /// Break-glass grants end here (milliseconds since the epoch)
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub expires_at: Option<i64>,
        /// Last TOTP time step used to sign in or step up (replay guard)
        #[serde(default)]
        pub last_totp_step: u64,
        /// Bumped on every change, for optimistic concurrency
        #[serde(default)]
        pub version: i64,
        pub updated_at: i64,
        /// User id, or `system:cli`
        pub updated_by: String,
        /// When the grant last went from no access to access (milliseconds
        /// since the epoch). Kept across role changes; `None` for grants
        /// from before it was recorded.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub active_since: Option<i64>,
        /// Who gave that access: a user id, or `system:cli`
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub activated_by: Option<String>,
    }

    /// The team ranks of one user (`staff_ranks`): see `ranks.rs`. Kept
    /// apart from the grant: a rank without platform power (a moderator, a
    /// translator) has no grant at all.
    pub struct StaffRanks {
        /// User id
        #[serde(rename = "_id")]
        pub id: String,
        /// Rank keys (`TeamRank::key`)
        #[serde(default)]
        pub ranks: Vec<String>,
        /// Bumped on every change, for optimistic concurrency
        #[serde(default)]
        pub version: i64,
        pub updated_at: i64,
        /// User id, or `system:cli`
        pub updated_by: String,
        /// When the person first held a rank; kept while they hold any,
        /// cleared when the last one goes (time on the team, for appointed
        /// ranks)
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub since: Option<i64>,
        /// The owner or Leadership checked who this person is (an identity
        /// document) and that they are 18 or older. Needed for an
        /// appointed rank; the document itself is never stored here.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub identity_checked: Option<StaffIdentityCheck>,
    }

    /// One identity check (see `StaffRanks::identity_checked`)
    pub struct StaffIdentityCheck {
        /// Who checked: an owner or a Leadership holder
        pub by: String,
        pub at: i64,
    }

    /// A staff session (`staff_sessions`). Only the SHA-256 of the token is
    /// stored. It is bound to the ordinary session it was opened from.
    pub struct StaffSession {
        #[serde(rename = "_id")]
        pub id: String,
        pub token_hash: String,
        pub user_id: String,
        /// Id of the ordinary session this staff session belongs to
        pub session_id: String,
        pub created_at: i64,
        pub last_seen_at: i64,
        /// Hard end, whatever the activity
        pub expires_at: i64,
        /// Re-authenticated for high-risk actions until then
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub step_up_until: Option<i64>,
        /// When the last step-up was made (`step_up_until` is capped at the
        /// session's end, so it cannot tell)
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub step_up_at: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub revoked_at: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub user_agent: Option<String>,
        /// Where it was opened: the console (default, also for old rows) or
        /// the Zrzur Desk bot
        #[serde(default)]
        pub kind: StaffSessionKind,
        /// The desk bot a `Desk` session belongs to
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub bot_id: Option<String>,
    }

    /// What opened a staff session. A desk session is never accepted by the
    /// console guard, and a console session never by a desk route.
    #[derive(Default)]
    pub enum StaffSessionKind {
        #[default]
        #[serde(rename = "console")]
        Console,
        #[serde(rename = "desk")]
        Desk,
    }

    /// Result of an audited operation
    pub enum AuditOutcome {
        #[serde(rename = "success")]
        Success,
        #[serde(rename = "denied")]
        Denied,
        #[serde(rename = "failed")]
        Failed,
    }

    /// One record of the platform audit log (`platform_audit`). Records
    /// are only ever inserted; each one carries the hash of the one before,
    /// so a changed or removed record breaks the chain.
    pub struct PlatformAuditEntry {
        #[serde(rename = "_id")]
        pub id: String,
        /// Position in the chain, starting at 1 (unique)
        pub seq: i64,
        pub prev_hash: String,
        pub hash: String,
        /// User id, or `system:cli`
        pub actor_id: String,
        /// `staff.session.create`, `staff.grant.update`, ...
        pub action: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub permission: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub target_kind: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub target_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub reason: Option<String>,
        pub outcome: AuditOutcome,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub staff_session_id: Option<String>,
        /// Short, sanitised before/after summary; never secrets or content
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub summary: Option<String>,
        pub created_at: i64,
    }
);

/// Collections the admin console counts. Their ids are ULIDs, so a
/// time window is an `_id` range (served by the `_id` index).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StaffCounted {
    Users,
    Servers,
    Channels,
    Messages,
    Bots,
}

impl StaffCounted {
    pub fn collection(&self) -> &'static str {
        match self {
            StaffCounted::Users => "users",
            StaffCounted::Servers => "servers",
            StaffCounted::Channels => "channels",
            StaffCounted::Messages => "messages",
            StaffCounted::Bots => "bots",
        }
    }
}

/// Size of one collection (no contents)
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StaffCollectionStat {
    pub name: String,
    pub documents: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<u64>,
}

/// Database health and size, read-only
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StaffDbStats {
    /// `mongodb` or `reference`
    pub engine: String,
    pub collections: Vec<StaffCollectionStat>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub storage_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub index_bytes: Option<u64>,
}

auto_derived!(
    /// Who may open a staff session at all, console or desk
    /// (`staff_settings`, id `panel_gate`). Owners and the founder are
    /// always let in; nobody else unless the owner opened the gate. No row
    /// means closed. See `gate.rs`.
    pub struct StaffPanelGate {
        #[serde(rename = "_id")]
        pub id: String,
        /// 0: owners and the founder only. 1 to 5: also anyone holding a
        /// rank of this level or higher (1 Leadership ... 5 Trial).
        #[serde(default)]
        pub open_level: u8,
        /// When open: only ranks of these departments (`TeamRank::depts`);
        /// empty lets every department in. Leadership is never filtered.
        #[serde(default)]
        pub departments: Vec<String>,
        /// Every change made in the console (any request but a read)
        /// needs a fresh code of its own: a step-up is used up by the one
        /// change it allows. On unless the row says otherwise; the API
        /// never turns it off (test databases do, for older tests).
        #[serde(default = "default_true")]
        pub each_change_needs_code: bool,
        /// Bumped on every change, for optimistic concurrency
        #[serde(default)]
        pub version: i64,
        pub updated_at: i64,
        /// User id, or `system:cli`
        pub updated_by: String,
    }
);

/// Collections listed on the database health page
pub const STAFF_DB_COLLECTIONS: [&str; 14] = [
    "users",
    "accounts",
    "sessions",
    "servers",
    "server_members",
    "channels",
    "messages",
    "channel_invites",
    "bots",
    "attachments",
    "safety_cases",
    "platform_staff",
    "staff_sessions",
    "platform_audit",
];

/// Hard end of a staff session (10 minutes, the owner's rule: after that a
/// new sign-in with a fresh code, whatever the activity)
pub const STAFF_SESSION_MAX_MS: i64 = 10 * 60 * 1000;
/// A staff session ends after this much inactivity (the whole session)
pub const STAFF_SESSION_IDLE_MS: i64 = STAFF_SESSION_MAX_MS;
/// How long a step-up (fresh TOTP) lasts (5 minutes)
pub const STAFF_STEP_UP_MS: i64 = 5 * 60 * 1000;
/// How long a step-up of the admin panel waits for its one change. The panel
/// sends the change right after the code, and the guard uses the step-up up
/// on that change, so a minute is plenty; a step-up whose change never
/// arrived (a lost connection) must not stay usable for long.
pub const STAFF_PANEL_STEP_UP_MS: i64 = 60 * 1000;
/// Break-glass grants from the command line last 24 hours
pub const STAFF_BREAK_GLASS_MS: i64 = 24 * 60 * 60 * 1000;
/// Actor id used for changes made from the command line
pub const STAFF_ACTOR_CLI: &str = "system:cli";
/// Hash before the first audit record
pub const AUDIT_GENESIS_HASH: &str =
    "0000000000000000000000000000000000000000000000000000000000000000";

fn default_true() -> bool {
    true
}
