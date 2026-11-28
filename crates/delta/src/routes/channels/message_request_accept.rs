use revolt_database::{
    util::{message_requests, permissions::DatabasePermissionQuery, reference::Reference},
    Database, User,
};
use revolt_permissions::{calculate_channel_permissions, ChannelPermission};
use revolt_result::{create_error, Result};
use rocket::State;
use rocket_empty::EmptyResponse;

/// # Accept Message Request
///
/// Accept a message request: the direct message joins your other
/// conversations. Replying to it accepts it too. To decline, close the
/// conversation (`DELETE /channels/{target}`) or block the person.
///
/// Fails with `NoEffect` when the conversation is not a request for you.
#[openapi(tag = "Direct Messaging")]
#[post("/<target>/accept_request")]
pub async fn accept_request(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
) -> Result<EmptyResponse> {
    let mut channel = target.as_channel(db).await?;
    let mut query = DatabasePermissionQuery::new(db, &user).channel(&channel);
    calculate_channel_permissions(&mut query)
        .await
        .throw_if_lacking_channel_permission(ChannelPermission::ViewChannel)?;

    if message_requests::accept(db, &mut channel, &user.id).await? {
        Ok(EmptyResponse)
    } else {
        Err(create_error!(NoEffect))
    }
}

#[cfg(test)]
mod test {
    use crate::{rocket, util::test::TestHarness};
    use revolt_database::{util::message_requests, Channel, RelationshipStatus, User};
    use revolt_models::v0;
    use rocket::http::{ContentType, Header, Status};

    async fn befriend(harness: &TestHarness, a: &mut User, b: &mut User) {
        #[allow(clippy::disallowed_methods)]
        a.apply_relationship(
            &harness.db,
            b,
            RelationshipStatus::Friend,
            RelationshipStatus::Friend,
        )
        .await
        .unwrap();
    }

    /// Lets anyone start a conversation with this user
    async fn open_to_everyone(harness: &TestHarness, token: &str) {
        privacy(harness, token, json!({ "direct_messages": "Everyone" })).await;
    }

    async fn privacy(harness: &TestHarness, token: &str, body: serde_json::Value) -> v0::UserPrivacy {
        let response = harness
            .client
            .patch("/users/@me/privacy")
            .header(Header::new("x-session-token", token.to_string()))
            .header(ContentType::JSON)
            .body(body.to_string())
            .dispatch()
            .await;
        assert_eq!(response.status(), Status::Ok);
        response.into_json().await.unwrap()
    }

    async fn open_dm(harness: &TestHarness, token: &str, target: &str) -> v0::Channel {
        let response = harness
            .client
            .get(format!("/users/{target}/dm"))
            .header(Header::new("x-session-token", token.to_string()))
            .dispatch()
            .await;
        assert_eq!(response.status(), Status::Ok);
        response.into_json().await.unwrap()
    }

    async fn send(harness: &TestHarness, token: &str, channel: &str) -> Status {
        harness
            .client
            .post(format!("/channels/{channel}/messages"))
            .header(Header::new("x-session-token", token.to_string()))
            .header(ContentType::JSON)
            .body(json!({ "content": "hello" }).to_string())
            .dispatch()
            .await
            .status()
    }

    async fn accept(harness: &TestHarness, token: &str, channel: &str) -> Status {
        harness
            .client
            .post(format!("/channels/{channel}/accept_request"))
            .header(Header::new("x-session-token", token.to_string()))
            .dispatch()
            .await
            .status()
    }

    fn request_for(channel: &v0::Channel) -> Option<String> {
        match channel {
            v0::Channel::DirectMessage { request_for, .. } => request_for.clone(),
            _ => panic!("not a direct message"),
        }
    }

    async fn stored_request_for(harness: &TestHarness, channel: &str) -> Option<String> {
        match harness.db.fetch_channel(channel).await.unwrap() {
            Channel::DirectMessage { request_for, .. } => request_for,
            _ => panic!("not a direct message"),
        }
    }

    async fn make_teen(harness: &TestHarness, account: &mut revolt_database::Account) {
        let now = revolt_database::iso8601_timestamp::Timestamp::now_utc();
        account.age = Some(revolt_database::AccountAge::declare((
            now.year() - 16,
            u8::from(now.month()),
        )));
        account.save(&harness.db).await.unwrap();
    }

    #[rocket::async_test]
    async fn first_dm_from_a_stranger_is_a_request() {
        let harness = TestHarness::new().await;
        let (_, sender_session, _) = harness.new_user().await;
        let (_, recipient_session, recipient) = harness.new_user().await;
        open_to_everyone(&harness, &recipient_session.token).await;

        let channel = open_dm(&harness, &sender_session.token, &recipient.id).await;
        assert_eq!(request_for(&channel), Some(recipient.id.clone()));

        // messages still arrive while it is a request
        assert_eq!(send(&harness, &sender_session.token, channel.id()).await, Status::Ok);
        assert_eq!(
            stored_request_for(&harness, channel.id()).await,
            Some(recipient.id.clone())
        );
    }

    #[rocket::async_test]
    async fn dm_from_a_friend_is_not_a_request() {
        let harness = TestHarness::new().await;
        let (_, sender_session, mut sender) = harness.new_user().await;
        let (_, _, mut recipient) = harness.new_user().await;
        befriend(&harness, &mut sender, &mut recipient).await;

        let channel = open_dm(&harness, &sender_session.token, &recipient.id).await;
        assert_eq!(request_for(&channel), None);
    }

    #[rocket::async_test]
    async fn accepting_clears_the_request() {
        let harness = TestHarness::new().await;
        let (_, sender_session, _) = harness.new_user().await;
        let (_, recipient_session, recipient) = harness.new_user().await;
        open_to_everyone(&harness, &recipient_session.token).await;
        let channel = open_dm(&harness, &sender_session.token, &recipient.id).await;

        // only the person it is for can accept it
        assert_eq!(
            accept(&harness, &sender_session.token, channel.id()).await,
            Status::BadRequest
        );
        assert_eq!(
            accept(&harness, &recipient_session.token, channel.id()).await,
            Status::NoContent
        );
        assert_eq!(stored_request_for(&harness, channel.id()).await, None);
        // nothing left to accept
        assert_eq!(
            accept(&harness, &recipient_session.token, channel.id()).await,
            Status::BadRequest
        );
    }

    #[rocket::async_test]
    async fn replying_accepts_the_request() {
        let harness = TestHarness::new().await;
        let (_, sender_session, _) = harness.new_user().await;
        let (_, recipient_session, recipient) = harness.new_user().await;
        open_to_everyone(&harness, &recipient_session.token).await;
        let channel = open_dm(&harness, &sender_session.token, &recipient.id).await;
        // they wrote first, so the recipient may answer (their own privacy
        // settings would not let them write to a stranger first)
        assert_eq!(send(&harness, &sender_session.token, channel.id()).await, Status::Ok);
        assert_eq!(
            stored_request_for(&harness, channel.id()).await,
            Some(recipient.id.clone())
        );

        assert_eq!(send(&harness, &recipient_session.token, channel.id()).await, Status::Ok);
        assert_eq!(stored_request_for(&harness, channel.id()).await, None);
    }

    #[rocket::async_test]
    async fn adults_may_turn_requests_off() {
        let harness = TestHarness::new().await;
        let (_, sender_session, _) = harness.new_user().await;
        let (_, recipient_session, recipient) = harness.new_user().await;
        open_to_everyone(&harness, &recipient_session.token).await;
        let answer = privacy(
            &harness,
            &recipient_session.token,
            json!({ "message_requests_off": true }),
        )
        .await;
        assert!(answer.message_requests_off);

        let channel = open_dm(&harness, &sender_session.token, &recipient.id).await;
        assert_eq!(request_for(&channel), None);
    }

    #[rocket::async_test]
    async fn requests_stay_on_under_18() {
        let harness = TestHarness::new().await;
        let (_, _, stranger) = harness.new_user().await;
        let (mut account, teen_session, teen) = harness.new_user().await;
        make_teen(&harness, &mut account).await;

        let answer = privacy(
            &harness,
            &teen_session.token,
            json!({ "message_requests_off": true }),
        )
        .await;
        assert!(!answer.message_requests_off);

        // a conversation a stranger starts is a request for the teen, even
        // with requests asked off (direct messages from people who aren't
        // friends are refused under 18 anyway; this guards the other paths)
        let teen = harness.db.fetch_user(&teen.id).await.unwrap();
        assert_eq!(
            message_requests::request_for(&harness.db, &stranger, &teen).await,
            Some(teen.id.clone())
        );
    }
}
