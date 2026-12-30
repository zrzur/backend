//! A quick reaction in a call: one small `VoiceReaction` event to the people
//! in it. Each app shows it for a few seconds over that person's tile;
//! nothing is stored and nothing goes through the voice server.
use revolt_database::{
    events::client::EventV1,
    util::{permissions::DatabasePermissionQuery, reference::Reference},
    voice::{get_voice_channel_members, is_in_voice_channel, UserVoiceChannel},
    Database, Emoji, User,
};
use revolt_permissions::{calculate_channel_permissions, ChannelPermission};
use revolt_result::{create_error, Result};
use rocket::State;
use rocket_empty::EmptyResponse;

/// # React in Call
///
/// Show an emoji to everyone in the call you are in, for a moment. Needs
/// Add Reactions there. Muted members and the audience of a stage may react.
/// Limited to a few every ten seconds.
#[openapi(tag = "Voice")]
#[post("/<target>/call_reactions/<emoji>")]
pub async fn react_in_call(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
    emoji: String,
) -> Result<EmptyResponse> {
    let channel = target.as_channel(db).await?;
    let mut query = DatabasePermissionQuery::new(db, &user).channel(&channel);
    calculate_channel_permissions(&mut query)
        .await
        .throw_if_lacking_channel_permission(ChannelPermission::React)?;

    let call = UserVoiceChannel::from_channel(&channel);
    if !is_in_voice_channel(&user.id, &call).await? {
        return Err(create_error!(NotConnected));
    }
    if !Emoji::can_use(db, &emoji).await? {
        return Err(create_error!(InvalidOperation));
    }

    let people = get_voice_channel_members(&call).await?.unwrap_or_default();
    EventV1::VoiceReaction {
        channel_id: channel.id().to_string(),
        user: user.id.clone(),
        emoji,
    }
    // their own topics: friends follow the public one
    .private_broadcast(people)
    .await;
    Ok(EmptyResponse)
}

#[cfg(test)]
mod test {
    use crate::{
        rocket,
        util::test::{PubSubTestHelper, TestHarness},
    };
    use revolt_database::{
        events::client::EventV1,
        iso8601_timestamp::Timestamp,
        voice::{create_voice_state, UserVoiceChannel},
        Channel,
    };
    use revolt_models::v0;
    use rocket::http::{Header, Status};

    #[rocket::async_test]
    async fn a_reaction_reaches_the_people_in_the_call() {
        let harness = TestHarness::new().await;
        let (_, session, user) = harness.new_user().await;
        let (_, _, other) = harness.new_user().await;
        let channel = Channel::create_group(
            &harness.db,
            v0::DataCreateGroup {
                name: "Call".to_string(),
                description: None,
                icon: None,
                users: [other.id.clone()].into_iter().collect(),
                nsfw: None,
            },
            user.id.clone(),
        )
        .await
        .unwrap();
        let react = |token: String, emoji: &str| {
            harness
                .client
                .post(format!("/channels/{}/call_reactions/{emoji}", channel.id()))
                .header(Header::new("x-session-token", token))
        };
        let thumb = "%F0%9F%91%8D";

        // not in the call
        let response = react(session.token.to_string(), thumb).dispatch().await;
        assert_ne!(response.status(), Status::NoContent);
        assert!(response.into_string().await.unwrap_or_default().contains("NotConnected"));

        let call = UserVoiceChannel::from_channel(&channel);
        for person in [&user, &other] {
            create_voice_state(&call, &person.id, Timestamp::now_utc())
                .await
                .unwrap();
        }
        // not an emoji
        let response = react(session.token.to_string(), "hello").dispatch().await;
        assert_ne!(response.status(), Status::NoContent);

        let mut events = PubSubTestHelper::new(&format!("{}!", other.id)).await;
        let response = react(session.token.to_string(), thumb).dispatch().await;
        assert_eq!(response.status(), Status::NoContent);
        let event = events
            .wait_for_event(|event| matches!(event, EventV1::VoiceReaction { .. }))
            .await;
        let EventV1::VoiceReaction { channel_id, user: from, emoji } = event else {
            unreachable!()
        };
        assert_eq!((channel_id.as_str(), from, emoji.as_str()), (channel.id(), user.id.clone(), "👍"));
    }
}
