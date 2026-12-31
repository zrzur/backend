use std::collections::BTreeSet;

use revolt_database::{
    util::{permissions::DatabasePermissionQuery, reference::Reference},
    voice::{sync_voice_permissions, VoiceClient},
    AuditLogEntryAction, Database, PartialChannel, User,
};
use revolt_models::v0;
use revolt_permissions::{calculate_channel_permissions, ChannelPermission, PermissionQuery};
use revolt_result::{create_error, Result};
use rocket::{serde::json::Json, State};

use crate::util::audit_log_reason::AuditLogReason;

/// # Sync Permissions With Category
///
/// The channel follows its category's permissions again; its own default
/// and role overrides are cleared. Per-member overrides stay.
///
/// Every override this changes needs what changing it by hand needs: a
/// role below your own, and the permissions given or no longer denied.
#[openapi(tag = "Channel Permissions")]
#[post("/<target>/permissions/sync")]
pub async fn sync_permissions(
    db: &State<Database>,
    voice_client: &State<VoiceClient>,
    user: User,
    reason: AuditLogReason,
    target: Reference<'_>,
) -> Result<Json<v0::Channel>> {
    let mut channel = target.as_channel(db).await?;
    let (permissions, server, own_rank) = {
        let mut query = DatabasePermissionQuery::new(db, &user).channel(&channel);
        let permissions = calculate_channel_permissions(&mut query).await;
        if channel.server().is_none() {
            return Err(create_error!(InvalidOperation));
        }
        query.set_server_from_channel().await;
        let server = query.server_ref().as_deref().cloned();
        let own_rank = query.get_member_rank().unwrap_or(i64::MIN);
        (permissions, server, own_rank)
    };
    permissions.throw_if_lacking_channel_permission(ChannelPermission::ManagePermissions)?;

    let server = server.ok_or_else(|| create_error!(NotFound))?;
    // only a channel inside a category has something to follow
    let category = server
        .categories
        .iter()
        .flatten()
        .find(|category| category.channels.iter().any(|id| id == channel.id()))
        .ok_or_else(|| create_error!(InvalidOperation))?;

    let (default, roles) = channel
        .effective_overrides(Some(&server))
        .ok_or_else(|| create_error!(InvalidOperation))?;

    let now = default.unwrap_or_default();
    let next = category.default_permissions.unwrap_or_default();
    if now != next {
        permissions
            .throw_permission_override(Some(now.into()), &next.into())
            .await?;
    }

    // (a role that is gone gives nobody anything)
    let touched: BTreeSet<&String> = roles
        .keys()
        .chain(category.role_permissions.keys())
        .collect();
    for role_id in touched {
        let Some(role) = server.roles.get(role_id) else {
            continue;
        };
        let now = roles.get(role_id).copied().unwrap_or_default();
        let next = category
            .role_permissions
            .get(role_id)
            .copied()
            .unwrap_or_default();
        if now == next {
            continue;
        }
        if server.owner != user.id && role.rank <= own_rank {
            return Err(create_error!(NotElevated));
        }
        permissions
            .throw_permission_override(Some(now.into()), &next.into())
            .await?;
    }

    let after = PartialChannel {
        permissions_synced: Some(true),
        ..Default::default()
    };
    let before = channel.generate_diff(&after, &[]);

    channel.sync_permissions(db).await?;

    AuditLogEntryAction::ChannelEdit {
        channel: channel.id().to_string(),
        before,
        after,
    }
    .insert(db, server.id.clone(), reason, user.id.clone(), None)
    .await;

    sync_voice_permissions(db, voice_client, &channel, Some(&server), None).await?;

    Ok(Json(channel.into()))
}

#[cfg(test)]
mod test {
    use crate::{rocket, util::test::TestHarness};
    use revolt_database::{Category, Channel, Member, PartialMember, PartialServer, Role};
    use revolt_permissions::{ChannelPermission, OverrideField};
    use rocket::http::{Header, Status};

    const MANAGE_MESSAGES: i64 = ChannelPermission::ManageMessages as i64;
    const SEND_MESSAGE: i64 = ChannelPermission::SendMessage as i64;

    struct Setup {
        harness: TestHarness,
        channel: Channel,
        /// above the moderator, theirs, below them
        roles: Vec<Role>,
        owner: String,
        moderator: String,
    }

    /// A channel in a category; the moderator may manage permissions, not
    /// messages.
    async fn setup() -> Setup {
        let harness = TestHarness::new().await;
        let (_, owner_session, owner) = harness.new_user().await;
        let (_, moderator_session, moderator) = harness.new_user().await;
        let (server, _) = harness.new_server(&owner).await;
        let channel = harness.new_channel(&server).await;

        let mut roles = Vec::new();
        for rank in 0..3 {
            // ranks come from the role count: read the server again
            let server = harness.db.fetch_server(&server.id).await.unwrap();
            let a = if rank == 1 {
                ChannelPermission::ManagePermissions as i64
            } else {
                0
            };
            roles.push(
                harness
                    .new_role(&server, rank, Some(OverrideField { a, d: 0 }))
                    .await,
            );
        }

        let mut server = harness.db.fetch_server(&server.id).await.unwrap();
        server
            .update(
                &harness.db,
                PartialServer {
                    categories: Some(vec![Category {
                        id: "category".to_string(),
                        title: "Rooms".to_string(),
                        channels: vec![channel.id().to_string()],
                        ..Default::default()
                    }]),
                    ..Default::default()
                },
                vec![],
            )
            .await
            .unwrap();

        let (mut member, _) = Member::create(&harness.db, &server, &moderator, None)
            .await
            .expect("member");
        member
            .update(
                &harness.db,
                PartialMember {
                    roles: Some(vec![roles[1].id.clone()]),
                    ..Default::default()
                },
                vec![],
            )
            .await
            .expect("member roles");

        Setup {
            harness,
            channel,
            roles,
            owner: owner_session.token,
            moderator: moderator_session.token,
        }
    }

    async fn stored(setup: &Setup) -> Channel {
        setup
            .harness
            .db
            .fetch_channel(setup.channel.id())
            .await
            .unwrap()
    }

    async fn deny(setup: &Setup, role: &Role, d: i64) {
        stored(setup)
            .await
            .set_role_permission(&setup.harness.db, &role.id, OverrideField { a: 0, d })
            .await
            .unwrap();
    }

    async fn sync(setup: &Setup, token: &str) -> (Status, bool) {
        let status = setup
            .harness
            .client
            .post(format!("/channels/{}/permissions/sync", setup.channel.id()))
            .header(Header::new("X-Session-Token", token.to_string()))
            .dispatch()
            .await
            .status();
        let synced = matches!(
            stored(setup).await,
            Channel::TextChannel {
                permissions_synced: true,
                ..
            }
        );
        (status, synced)
    }

    #[rocket::async_test]
    async fn syncing_does_not_lift_what_the_caller_may_not() {
        let setup = setup().await;
        let refused = (Status::Forbidden, false);

        // a deny on a role above theirs
        deny(&setup, &setup.roles[0], SEND_MESSAGE).await;
        assert_eq!(sync(&setup, &setup.moderator).await, refused);
        deny(&setup, &setup.roles[0], 0).await;

        // a deny of something they do not hold
        deny(&setup, &setup.roles[2], MANAGE_MESSAGES).await;
        assert_eq!(sync(&setup, &setup.moderator).await, refused);

        // the owner may
        assert_eq!(sync(&setup, &setup.owner).await, (Status::Ok, true));
    }

    #[rocket::async_test]
    async fn a_moderator_syncs_what_they_could_change_by_hand() {
        let setup = setup().await;
        deny(&setup, &setup.roles[2], SEND_MESSAGE).await;
        assert_eq!(
            sync(&setup, &setup.moderator).await,
            (Status::Ok, true)
        );
    }
}
