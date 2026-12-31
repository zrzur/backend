use revolt_database::{
    util::{permissions::DatabasePermissionQuery, reference::Reference},
    AuditLogEntryAction, Database, EmojiParent, User,
};
use revolt_permissions::{calculate_server_permissions, ChannelPermission};
use revolt_result::{create_error, Result};

use rocket::State;
use rocket_empty::EmptyResponse;

use crate::util::audit_log_reason::AuditLogReason;

/// # Delete Emoji
///
/// Delete an emoji by its id.
#[openapi(tag = "Emojis")]
#[delete("/emoji/<emoji_id>")]
pub async fn delete_emoji(
    db: &State<Database>,
    user: User,
    reason: AuditLogReason,
    emoji_id: Reference<'_>,
) -> Result<EmptyResponse> {
    // Fetch the emoji
    let emoji = emoji_id.as_emoji(db).await?;

    // If we uploaded the emoji, then we have permission to delete it, as
    // long as we still belong to the server it is in
    if emoji.creator_id == user.id {
        if let EmojiParent::Server { id } = &emoji.parent {
            if db.fetch_member(id, &user.id).await.is_err() {
                return Err(create_error!(MissingPermission {
                    permission: "ManageCustomisation".to_string()
                }));
            }
        }
    } else {
        // Otherwise, validate we have permission to delete from parent
        match &emoji.parent {
            EmojiParent::Server { id } => {
                let server = db.fetch_server(id.as_str()).await?;

                // Check for permission
                let mut query = DatabasePermissionQuery::new(db, &user).server(&server);
                calculate_server_permissions(&mut query)
                    .await
                    .throw_if_lacking_channel_permission(ChannelPermission::ManageCustomisation)?;
            }
            EmojiParent::Detached => return Ok(EmptyResponse),
        };
    }

    // Delete the emoji
    emoji.delete(db).await?;

    if let EmojiParent::Server { id: server_id } = emoji.parent {
        AuditLogEntryAction::EmojiDelete {
            emoji: emoji.id,
            name: emoji.name,
        }
        .insert(db, server_id, reason, user.id, Some(emoji.creator_id))
        .await;
    };

    Ok(EmptyResponse)
}

#[cfg(test)]
mod test {
    use crate::{rocket, util::test::TestHarness};
    use revolt_database::{Emoji, EmojiParent, Member, RemovalIntention};
    use rocket::http::{Header, Status};
    use ulid::Ulid;

    async fn emoji_of(harness: &TestHarness, server: &str, creator: &str) -> Emoji {
        let emoji = Emoji {
            id: Ulid::new().to_string(),
            parent: EmojiParent::Server {
                id: server.to_string(),
            },
            creator_id: creator.to_string(),
            name: "member_uploaded".to_string(),
            animated: false,
            nsfw: false,
        };
        assert!(emoji.create_within(&harness.db, 100).await.expect("`Emoji` created"));
        emoji
    }

    #[rocket::async_test]
    async fn a_member_can_delete_the_emoji_they_uploaded() {
        let harness = TestHarness::new().await;
        let (_, _, owner) = harness.new_user().await;
        let (_, session, creator) = harness.new_user().await;
        let (server, _) = harness.new_server(&owner).await;
        Member::create(&harness.db, &server, &creator, None).await.unwrap();
        let emoji = emoji_of(&harness, &server.id, &creator.id).await;

        let response = harness
            .client
            .delete(format!("/custom/emoji/{}", emoji.id))
            .header(Header::new("x-session-token", session.token.to_string()))
            .dispatch()
            .await;
        assert_eq!(response.status(), Status::NoContent);
    }

    #[rocket::async_test]
    async fn a_former_member_cannot_delete_what_they_uploaded() {
        let harness = TestHarness::new().await;
        let (_, _, owner) = harness.new_user().await;
        let (_, session, creator) = harness.new_user().await;
        let (server, _) = harness.new_server(&owner).await;
        let (member, _) = Member::create(&harness.db, &server, &creator, None).await.unwrap();
        let emoji = emoji_of(&harness, &server.id, &creator.id).await;
        member
            .remove(&harness.db, &server, RemovalIntention::Kick, true)
            .await
            .unwrap();

        let response = harness
            .client
            .delete(format!("/custom/emoji/{}", emoji.id))
            .header(Header::new("x-session-token", session.token.to_string()))
            .dispatch()
            .await;
        assert_eq!(response.status(), Status::Forbidden);
        let stored = harness.db.fetch_emoji(&emoji.id).await.unwrap();
        assert!(matches!(stored.parent, EmojiParent::Server { .. }));
    }
}
