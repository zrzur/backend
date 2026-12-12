//! Linked roles (P7-15): a role stays only while the account that earned it
//! stays linked. Every place that removes a linked account goes through
//! [`unlink`], so the roles go with it.

use revolt_database::{events::client::EventV1, AuditLogEntryAction, Database, PartialMember};
use revolt_result::Result;

use crate::util::audit_log_reason::AuditLogReason;

/// Remove a person's linked account on one service and take back every
/// linked role it gave them.
pub async fn unlink(db: &Database, user_id: &str, service: &str) -> Result<()> {
    db.delete_linked_account(user_id, service).await?;
    revoke(db, user_id, service).await
}

/// Take back the roles a service gave this person, on every server
pub async fn revoke(db: &Database, user_id: &str, service: &str) -> Result<()> {
    for claim in db.fetch_linked_role_claims(user_id, service).await? {
        take_role(db, &claim.server_id, &claim.role_id, user_id, "Linked account removed").await;
        db.delete_linked_role_claim(&claim.server_id, &claim.role_id, user_id)
            .await?;
    }
    Ok(())
}

/// Remove one role from a member, if they still have it. Members who left
/// or roles that went are fine: there is nothing to take.
pub async fn take_role(db: &Database, server_id: &str, role_id: &str, user_id: &str, why: &str) {
    let Ok(member) = db.fetch_member(server_id, user_id).await else {
        return;
    };
    if !member.roles.iter().any(|r| r == role_id) {
        return;
    }
    let partial = PartialMember {
        roles: Some(member.roles.iter().filter(|r| *r != role_id).cloned().collect()),
        ..Default::default()
    };
    let before = member.generate_diff(&partial, &[]);
    let Ok(member) = db.remove_member_role(&member.id, role_id).await else {
        return;
    };
    let partial = PartialMember {
        roles: Some(member.roles.clone()),
        ..Default::default()
    };
    EventV1::ServerMemberUpdate {
        id: member.id.clone().into(),
        data: partial.clone().into(),
        clear: vec![],
    }
    .p(server_id.to_string())
    .await;
    AuditLogEntryAction::MemberEdit {
        user: user_id.to_string(),
        before,
        after: partial,
    }
    .insert(
        db,
        server_id.to_string(),
        AuditLogReason(Some(why.into())),
        user_id.to_string(),
        Some(user_id.to_string()),
    )
    .await;
}
