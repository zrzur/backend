use mongodb::options::{FindOptions, ReplaceOptions};
use revolt_result::Result;

use crate::{
    BadgeChangeRequest, BadgeGrant, BadgeLogEntry, BadgeRequestStatus, BetaFeature, BetaMember,
    BetaStatus, BugKind, BugReport, CommunityBadgeCheck, CommunityCheckStatus, MongoDb,
    OwnerGrantRequest, OwnerGrantStatus, StaffAppointment,
};

use super::{AbstractBadges, BugReportQuery};

static GRANTS: &str = "badge_grants";
static LOG: &str = "badge_log";
static FEATURES: &str = "beta_features";
static MEMBERS: &str = "beta_members";
static BUGS: &str = "bug_reports";
static APPOINTMENTS: &str = "staff_appointments";
static REQUESTS: &str = "badge_change_requests";
static COMMUNITY: &str = "community_badge_checks";
static OWNER_GRANTS: &str = "owner_grant_requests";

fn to_bson<T: serde::Serialize>(value: &T) -> bson::Bson {
    bson::to_bson(value).expect("failed to serialize")
}

fn is_duplicate(error: &mongodb::error::Error) -> bool {
    error.to_string().contains("E11000")
}

/// Ids are `{user_id}:...`, so a user's documents are found with the `_id`
/// index alone
fn user_prefix(user_id: &str) -> bson::Document {
    doc! { "$regex": format!("^{}:", regex::escape(user_id)) }
}

#[async_trait]
impl AbstractBadges for MongoDb {
    async fn fetch_badge_grants(&self, user_id: &str) -> Result<Vec<BadgeGrant>> {
        self.find_with_options(GRANTS, doc! { "_id": user_prefix(user_id) }, None)
            .await
            .map_err(|_| create_database_error!("find", GRANTS))
    }

    async fn fetch_badge_grants_for(&self, user_ids: &[String]) -> Result<Vec<BadgeGrant>> {
        self.find_with_options(GRANTS, doc! { "user_id": { "$in": user_ids } }, None)
            .await
            .map_err(|_| create_database_error!("find", GRANTS))
    }

    async fn insert_badge_grant(&self, grant: &BadgeGrant) -> Result<bool> {
        match self.col::<BadgeGrant>(GRANTS).insert_one(grant).await {
            Ok(_) => Ok(true),
            Err(error) if is_duplicate(&error) => Ok(false),
            Err(_) => Err(create_database_error!("insert_one", GRANTS)),
        }
    }

    async fn save_badge_grant(&self, grant: &BadgeGrant) -> Result<()> {
        self.col::<BadgeGrant>(GRANTS)
            .replace_one(doc! { "_id": &grant.id }, grant)
            .with_options(ReplaceOptions::builder().upsert(true).build())
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("replace_one", GRANTS))
    }

    async fn fetch_badge_holders(&self, badge: &str, limit: usize) -> Result<Vec<BadgeGrant>> {
        self.find_with_options(
            GRANTS,
            doc! { "badge": badge, "revoked_at": { "$exists": false } },
            FindOptions::builder()
                .sort(doc! { "granted_at": -1 })
                .limit(limit.clamp(1, 200) as i64)
                .build(),
        )
        .await
        .map_err(|_| create_database_error!("find", GRANTS))
    }

    async fn fetch_all_badge_holders(&self, badge: &str) -> Result<Vec<BadgeGrant>> {
        // served by the `badge_held` index
        self.find_with_options(
            GRANTS,
            doc! { "badge": badge, "revoked_at": { "$exists": false } },
            FindOptions::builder().sort(doc! { "_id": 1 }).build(),
        )
        .await
        .map_err(|_| create_database_error!("find", GRANTS))
    }

    async fn fetch_expired_badge_grants(&self, now: i64) -> Result<Vec<BadgeGrant>> {
        self.find_with_options(
            GRANTS,
            doc! { "expires_at": { "$lte": now }, "revoked_at": { "$exists": false } },
            FindOptions::builder().limit(500).build(),
        )
        .await
        .map_err(|_| create_database_error!("find", GRANTS))
    }

    async fn insert_badge_log(&self, entry: &BadgeLogEntry) -> Result<()> {
        query!(self, insert_one, LOG, &entry).map(|_| ())
    }

    async fn fetch_badge_logs(&self, user_id: &str) -> Result<Vec<BadgeLogEntry>> {
        self.find_with_options(
            LOG,
            doc! { "_id": user_prefix(user_id) },
            FindOptions::builder()
                .sort(doc! { "_id": -1 })
                .limit(200)
                .build(),
        )
        .await
        .map_err(|_| create_database_error!("find", LOG))
    }

    async fn fetch_beta_features(&self) -> Result<Vec<BetaFeature>> {
        self.find_with_options(FEATURES, doc! {}, None)
            .await
            .map_err(|_| create_database_error!("find", FEATURES))
    }

    async fn save_beta_feature(&self, feature: &BetaFeature) -> Result<()> {
        self.col::<BetaFeature>(FEATURES)
            .replace_one(doc! { "_id": &feature.id }, feature)
            .with_options(ReplaceOptions::builder().upsert(true).build())
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("replace_one", FEATURES))
    }

    async fn fetch_beta_member(&self, user_id: &str) -> Result<Option<BetaMember>> {
        query!(self, find_one_by_id, MEMBERS, user_id)
    }

    async fn fetch_beta_members(&self, status: Option<BetaStatus>) -> Result<Vec<BetaMember>> {
        let filter = match status {
            Some(status) => doc! { "status": to_bson(&status) },
            None => doc! {},
        };
        self.find_with_options(
            MEMBERS,
            filter,
            FindOptions::builder()
                .sort(doc! { "created_at": -1 })
                .limit(500)
                .build(),
        )
        .await
        .map_err(|_| create_database_error!("find", MEMBERS))
    }

    async fn save_beta_member(&self, member: &BetaMember) -> Result<()> {
        self.col::<BetaMember>(MEMBERS)
            .replace_one(doc! { "_id": &member.id }, member)
            .with_options(ReplaceOptions::builder().upsert(true).build())
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("replace_one", MEMBERS))
    }

    async fn add_beta_contribution(&self, user_id: &str) -> Result<()> {
        self.col::<BetaMember>(MEMBERS)
            .update_one(doc! { "_id": user_id }, doc! { "$inc": { "contributions": 1_i64 } })
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("update_one", MEMBERS))
    }

    async fn insert_bug_report(&self, report: &BugReport) -> Result<()> {
        query!(self, insert_one, BUGS, &report).map(|_| ())
    }

    async fn fetch_bug_report(&self, id: &str) -> Result<BugReport> {
        query!(self, find_one_by_id, BUGS, id)?.ok_or_else(|| create_error!(NotFound))
    }

    async fn update_bug_report(&self, report: &BugReport, expected_updated_at: i64) -> Result<bool> {
        self.col::<BugReport>(BUGS)
            .replace_one(
                doc! { "_id": &report.id, "updated_at": expected_updated_at },
                report,
            )
            .await
            .map(|result| result.matched_count == 1)
            .map_err(|_| create_database_error!("replace_one", BUGS))
    }

    async fn fetch_bug_reports(&self, query: BugReportQuery<'_>) -> Result<Vec<BugReport>> {
        let mut filter = doc! {};
        if let Some(author) = query.author_id {
            filter.insert("author_id", author);
        }
        if !query.statuses.is_empty() {
            filter.insert(
                "status",
                doc! { "$in": query.statuses.iter().map(to_bson).collect::<Vec<_>>() },
            );
        }
        if query.only_security {
            filter.insert("kind", to_bson(&BugKind::Security));
        } else if !query.include_security {
            filter.insert("kind", doc! { "$ne": to_bson(&BugKind::Security) });
        }
        self.find_with_options(
            BUGS,
            filter,
            FindOptions::builder()
                .sort(doc! { "created_at": -1 })
                .limit(query.limit.clamp(1, 200) as i64)
                .build(),
        )
        .await
        .map_err(|_| create_database_error!("find", BUGS))
    }

    async fn count_bug_reports_since(&self, author_id: &str, since: i64) -> Result<usize> {
        self.col::<BugReport>(BUGS)
            .count_documents(doc! { "author_id": author_id, "created_at": { "$gte": since } })
            .await
            .map(|count| count as usize)
            .map_err(|_| create_database_error!("count_documents", BUGS))
    }

    async fn fetch_staff_appointment(&self, id: &str) -> Result<Option<StaffAppointment>> {
        self.col::<StaffAppointment>(APPOINTMENTS)
            .find_one(doc! { "_id": id })
            .await
            .map_err(|_| create_database_error!("find_one", APPOINTMENTS))
    }

    async fn fetch_staff_appointments(&self) -> Result<Vec<StaffAppointment>> {
        self.find_with_options(
            APPOINTMENTS,
            doc! {},
            FindOptions::builder().sort(doc! { "_id": 1 }).limit(1000).build(),
        )
        .await
        .map_err(|_| create_database_error!("find", APPOINTMENTS))
    }

    async fn save_staff_appointment(&self, appointment: &StaffAppointment) -> Result<()> {
        self.col::<StaffAppointment>(APPOINTMENTS)
            .replace_one(doc! { "_id": &appointment.id }, appointment)
            .with_options(ReplaceOptions::builder().upsert(true).build())
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("replace_one", APPOINTMENTS))
    }

    async fn insert_badge_request(&self, request: &BadgeChangeRequest) -> Result<()> {
        self.col::<BadgeChangeRequest>(REQUESTS)
            .insert_one(request)
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("insert_one", REQUESTS))
    }

    async fn fetch_badge_request(&self, id: &str) -> Result<BadgeChangeRequest> {
        self.col::<BadgeChangeRequest>(REQUESTS)
            .find_one(doc! { "_id": id })
            .await
            .map_err(|_| create_database_error!("find_one", REQUESTS))?
            .ok_or_else(|| create_error!(NotFound))
    }

    async fn fetch_badge_requests(&self) -> Result<Vec<BadgeChangeRequest>> {
        self.find_with_options(
            REQUESTS,
            doc! {},
            FindOptions::builder().sort(doc! { "_id": -1 }).limit(200).build(),
        )
        .await
        .map_err(|_| create_database_error!("find", REQUESTS))
    }

    async fn fetch_open_badge_request(
        &self,
        user_id: &str,
        badge: &str,
        grant: bool,
        now: i64,
    ) -> Result<Option<BadgeChangeRequest>> {
        // served by the `open_change` index
        self.col::<BadgeChangeRequest>(REQUESTS)
            .find_one(doc! {
                "status": to_bson(&BadgeRequestStatus::Pending),
                "user_id": user_id,
                "badge": badge,
                "grant": grant,
                "expires_at": { "$gt": now },
            })
            .sort(doc! { "_id": -1 })
            .await
            .map_err(|_| create_database_error!("find_one", REQUESTS))
    }

    async fn fetch_pending_badge_requests(&self) -> Result<Vec<BadgeChangeRequest>> {
        self.find_with_options(
            REQUESTS,
            doc! { "status": to_bson(&BadgeRequestStatus::Pending) },
            FindOptions::builder().sort(doc! { "_id": -1 }).build(),
        )
        .await
        .map_err(|_| create_database_error!("find", REQUESTS))
    }

    async fn decide_badge_request(
        &self,
        request: &BadgeChangeRequest,
        expected: BadgeRequestStatus,
    ) -> Result<bool> {
        // approved twice at the same moment: only the first counts
        self.col::<BadgeChangeRequest>(REQUESTS)
            .replace_one(doc! { "_id": &request.id, "status": to_bson(&expected) }, request)
            .await
            .map(|result| result.matched_count == 1)
            .map_err(|_| create_database_error!("replace_one", REQUESTS))
    }

    async fn insert_owner_grant_request(&self, request: &OwnerGrantRequest) -> Result<()> {
        self.col::<OwnerGrantRequest>(OWNER_GRANTS)
            .insert_one(request)
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("insert_one", OWNER_GRANTS))
    }

    async fn fetch_owner_grant_request(&self, id: &str) -> Result<OwnerGrantRequest> {
        self.col::<OwnerGrantRequest>(OWNER_GRANTS)
            .find_one(doc! { "_id": id })
            .await
            .map_err(|_| create_database_error!("find_one", OWNER_GRANTS))?
            .ok_or_else(|| create_error!(NotFound))
    }

    async fn fetch_pending_owner_grant_requests(&self) -> Result<Vec<OwnerGrantRequest>> {
        self.find_with_options(
            OWNER_GRANTS,
            doc! { "status": to_bson(&OwnerGrantStatus::Pending) },
            FindOptions::builder().sort(doc! { "_id": -1 }).build(),
        )
        .await
        .map_err(|_| create_database_error!("find", OWNER_GRANTS))
    }

    async fn decide_owner_grant_request(
        &self,
        request: &OwnerGrantRequest,
        expected: OwnerGrantStatus,
    ) -> Result<bool> {
        // confirmed twice at the same moment: only the first counts
        self.col::<OwnerGrantRequest>(OWNER_GRANTS)
            .replace_one(doc! { "_id": &request.id, "status": to_bson(&expected) }, request)
            .await
            .map(|result| result.matched_count == 1)
            .map_err(|_| create_database_error!("replace_one", OWNER_GRANTS))
    }

    async fn fetch_community_check(&self, server_id: &str) -> Result<Option<CommunityBadgeCheck>> {
        self.col::<CommunityBadgeCheck>(COMMUNITY)
            .find_one(doc! { "_id": server_id })
            .await
            .map_err(|_| create_database_error!("find_one", COMMUNITY))
    }

    async fn save_community_check(&self, check: &CommunityBadgeCheck) -> Result<()> {
        self.col::<CommunityBadgeCheck>(COMMUNITY)
            .replace_one(doc! { "_id": &check.id }, check)
            .with_options(ReplaceOptions::builder().upsert(true).build())
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("replace_one", COMMUNITY))
    }

    async fn fetch_community_checks(
        &self,
        status: Option<CommunityCheckStatus>,
        limit: usize,
    ) -> Result<Vec<CommunityBadgeCheck>> {
        let filter = match status {
            Some(status) => doc! { "status": to_bson(&status) },
            None => doc! {},
        };
        self.find_with_options(
            COMMUNITY,
            filter,
            FindOptions::builder()
                .sort(doc! { "checked_at": -1 })
                .limit(limit as i64)
                .build(),
        )
        .await
        .map_err(|_| create_database_error!("find", COMMUNITY))
    }
}
