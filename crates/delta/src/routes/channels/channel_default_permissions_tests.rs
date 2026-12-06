//! Clearing a channel's default override through the edit route needs the
//! same rights as setting it through the permissions route.

use crate::{rocket, util::test::TestHarness};
use revolt_database::{Channel, Member, MemberCompositeKey, PartialChannel, PartialMember};
use revolt_permissions::{ChannelPermission, OverrideField};
use rocket::http::{ContentType, Header, Status};

struct Setup {
    harness: TestHarness,
    channel: String,
    session: String,
}

/// A member with ManageChannel but not ManagePermissions, in a server whose
/// text channel denies SendMessage to everybody
async fn setup(manage_permissions: bool) -> Setup {
    let harness = TestHarness::new().await;
    let (_, _, owner) = harness.new_user().await;
    let (server, channels) = harness.new_server(&owner).await;
    let (_, session, actor) = harness.new_user().await;
    Member::create(&harness.db, &server, &actor, None).await.unwrap();

    let mut allow = ChannelPermission::ManageChannel as i64;
    if manage_permissions {
        allow |= ChannelPermission::ManagePermissions as i64
            | ChannelPermission::SendMessage as i64;
    }
    let role = harness
        .new_role(&server, 1, Some(OverrideField { a: allow, d: 0 }))
        .await;
    harness
        .db
        .update_member(
            &MemberCompositeKey {
                server: server.id.clone(),
                user: actor.id.clone(),
            },
            &PartialMember {
                roles: Some(vec![role.id]),
                ..Default::default()
            },
            vec![],
        )
        .await
        .unwrap();

    let mut channel = harness.db.fetch_channel(channels[0].id()).await.unwrap();
    channel
        .update(
            &harness.db,
            PartialChannel {
                default_permissions: Some(OverrideField {
                    a: 0,
                    d: ChannelPermission::SendMessage as i64,
                }),
                ..Default::default()
            },
            vec![],
        )
        .await
        .unwrap();

    Setup {
        channel: channel.id().to_string(),
        harness,
        session: session.token,
    }
}

impl Setup {
    async fn patch(&self, body: serde_json::Value) -> (Status, String) {
        let response = self
            .harness
            .client
            .patch(format!("/channels/{}", self.channel))
            .header(ContentType::JSON)
            .header(Header::new("x-session-token", self.session.clone()))
            .body(body.to_string())
            .dispatch()
            .await;
        let status = response.status();
        (status, response.into_string().await.unwrap_or_default())
    }

    async fn stored_default(&self) -> Option<OverrideField> {
        match self.harness.db.fetch_channel(&self.channel).await.unwrap() {
            Channel::TextChannel {
                default_permissions,
                ..
            } => default_permissions,
            _ => panic!("text channel"),
        }
    }
}

#[rocket::async_test]
async fn managing_the_channel_alone_cannot_clear_the_default_override() {
    let setup = setup(false).await;
    let (status, body) = setup.patch(json!({ "remove": ["DefaultPermissions"] })).await;
    assert_eq!(status, Status::Forbidden, "{body}");
    assert_eq!(
        setup.stored_default().await.map(|o| (o.a, o.d)),
        Some((0, ChannelPermission::SendMessage as i64))
    );
}

#[rocket::async_test]
async fn a_member_who_may_manage_permissions_can_still_clear_it() {
    let setup = setup(true).await;
    let (status, body) = setup.patch(json!({ "remove": ["DefaultPermissions"] })).await;
    assert_eq!(status, Status::Ok, "{body}");
    assert!(setup.stored_default().await.is_none());
}
