use revolt_database::{Database, PartialUser, User};
use revolt_models::v0;
use revolt_result::{create_error, Result};
use rocket::{serde::json::Json, State};

/// # Fetch Privacy Settings
///
/// Who can message you, add you to group chats, send you friend requests,
/// see your profile and see what you have in common, as enforced.
#[openapi(tag = "User Information")]
#[get("/@me/privacy")]
pub async fn fetch_privacy(db: &State<Database>, user: User) -> Result<Json<v0::UserPrivacy>> {
    if user.bot.is_some() {
        return Err(create_error!(IsBot));
    }

    Ok(Json(user.effective_privacy(db).await))
}

/// # Edit Privacy Settings
///
/// Change who can message you, add you to group chats, send you friend
/// requests, see your profile and see what you have in common, and whether
/// others see what you are doing right now. Fields left out stay the same.
/// Turning activity sharing off removes what others see at once. Under 18
/// (or with no stated age) wider choices than the law allows are not taken.
#[openapi(tag = "User Information")]
#[patch("/@me/privacy", data = "<data>")]
pub async fn edit_privacy(
    db: &State<Database>,
    user: User,
    data: Json<v0::DataEditPrivacy>,
) -> Result<Json<v0::UserPrivacy>> {
    if user.bot.is_some() {
        return Err(create_error!(IsBot));
    }

    let data = data.into_inner();
    let before = user.effective_privacy(db).await;
    let shared_before = before.share_activity == Some(true);
    // start from what the age rules allow now, so changing one setting
    // never loosens another (for example the friends-only default under
    // 18); the private account is not folded in, so turning it off brings
    // back the person's own choices
    let mut privacy = user.age_privacy(db).await;
    if let Some(direct_messages) = data.direct_messages {
        privacy.direct_messages = direct_messages;
    }
    if let Some(group_invites) = data.group_invites {
        privacy.group_invites = group_invites;
    }
    // activity sharing stays "the default for your age" until chosen, so
    // turning 18 changes it for someone who never picked
    privacy.share_activity = data
        .share_activity
        .or(user.privacy().share_activity);
    if let Some(steam) = data.share_steam_activity {
        privacy.share_steam_activity = steam;
    }
    if let Some(seen) = data.activity_intro_seen {
        privacy.activity_intro_seen = seen;
    }
    if let Some(off) = data.message_requests_off {
        privacy.message_requests_off = off;
    }
    if let Some(friend_requests) = data.friend_requests {
        privacy.friend_requests = friend_requests;
    }
    if let Some(profile) = data.profile {
        privacy.profile = profile;
    }
    if let Some(mutuals) = data.mutuals {
        privacy.mutuals = mutuals;
    }
    if let Some(private_account) = data.private_account {
        privacy.private_account = private_account;
    }
    if let Some(join_requests) = data.join_requests {
        privacy.join_requests = join_requests;
    }

    if let Some(media_filter) = data.media_filter {
        privacy.media_filter = media_filter;
    }
    // under 18 the server keeps direct messages to friends, so that is what
    // is saved and answered, whatever was asked for
    let mut privacy_user = user.clone();
    privacy_user.privacy = Some(privacy.clone());
    let mut saved = privacy_user.age_privacy(db).await;
    saved.share_activity = privacy.share_activity;
    // worked out by the server on every answer, never saved
    saved.activity_friends_only = false;

    // Written directly: a user update event would go to everyone
    // subscribed to this user, and the settings are private
    db.update_user(
        &user.id,
        &PartialUser {
            privacy: Some(saved),
            ..Default::default()
        },
        vec![],
    )
    .await?;

    let answer = privacy_user.effective_privacy(db).await;
    // the person's other sessions (and the desktop app behind them) learn
    // the new settings at once: sharing off stops the desktop from scanning
    revolt_database::events::client::EventV1::PrivacyUpdate {
        privacy: answer.clone(),
    }
    .private(user.id.clone())
    .await;
    if before.private_account != answer.private_account {
        privacy_user
            .announce_private_switch(db, answer.private_account)
            .await;
    }
    let shared_now = answer.share_activity == Some(true);
    let steam_off = !answer.share_steam_activity;
    if shared_before && shared_now && before.activity_friends_only != answer.activity_friends_only {
        // the private account changed who may see it: the audience follows,
        // and those who may no longer see it lose it at once
        if answer.activity_friends_only {
            revolt_database::util::activity::withdraw(db, &privacy_user).await;
        }
        revolt_database::util::activity::publish(db, &privacy_user).await;
    } else if shared_before && !shared_now {
        // nothing of what you were doing stays on show
        if revolt_database::util::activity::forget_all(&user.id).await {
            revolt_database::util::activity::publish(db, &user).await;
        }
    } else if steam_off
        && revolt_database::util::activity::store(
            &user.id,
            revolt_models::v0::ActivitySource::Steam,
            None,
            None,
        )
        .await
    {
        revolt_database::util::activity::publish(db, &user).await;
    }

    Ok(Json(answer))
}

#[cfg(test)]
mod test {
    use crate::{rocket, util::test::TestHarness};
    use revolt_database::{Channel, RelationshipStatus, User};
    use revolt_models::v0;
    use rocket::http::{ContentType, Header, Status};

    async fn set_privacy(
        harness: &TestHarness,
        token: &str,
        body: serde_json::Value,
    ) -> (Status, Option<v0::UserPrivacy>) {
        let response = harness
            .client
            .patch("/users/@me/privacy")
            .header(Header::new("x-session-token", token.to_string()))
            .header(ContentType::JSON)
            .body(body.to_string())
            .dispatch()
            .await;
        let status = response.status();
        let body = if status == Status::Ok {
            response.into_json::<v0::UserPrivacy>().await
        } else {
            None
        };
        (status, body)
    }

    async fn error_type(response: rocket::local::asynchronous::LocalResponse<'_>) -> String {
        let body: serde_json::Value = response.into_json().await.expect("error body");
        body["type"].as_str().unwrap_or_default().to_string()
    }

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

    async fn block(harness: &TestHarness, a: &mut User, b: &mut User) {
        #[allow(clippy::disallowed_methods)]
        a.apply_relationship(
            &harness.db,
            b,
            RelationshipStatus::Blocked,
            RelationshipStatus::BlockedOther,
        )
        .await
        .unwrap();
    }

    async fn share_group(harness: &TestHarness, a: &User, b: &User) -> Channel {
        let mut group = Channel::create_group(
            &harness.db,
            v0::DataCreateGroup {
                name: TestHarness::rand_string(),
                ..Default::default()
            },
            a.id.to_string(),
        )
        .await
        .unwrap();
        group
            .add_user_to_group(&harness.db, &harness.amqp, b, &a.id)
            .await
            .unwrap();
        group
    }

    async fn open_dm(harness: &TestHarness, token: &str, target: &str) -> (Status, String) {
        let response = harness
            .client
            .get(format!("/users/{target}/dm"))
            .header(Header::new("x-session-token", token.to_string()))
            .dispatch()
            .await;
        let status = response.status();
        let kind = if status == Status::Ok {
            String::new()
        } else {
            error_type(response).await
        };
        (status, kind)
    }

    async fn send(harness: &TestHarness, token: &str, channel: &str) -> (Status, String) {
        let response = harness
            .client
            .post(format!("/channels/{channel}/messages"))
            .header(Header::new("x-session-token", token.to_string()))
            .header(ContentType::JSON)
            .body(json!({ "content": "hello" }).to_string())
            .dispatch()
            .await;
        let status = response.status();
        let kind = if status == Status::Ok {
            String::new()
        } else {
            error_type(response).await
        };
        (status, kind)
    }

    #[rocket::async_test]
    async fn defaults_and_partial_edit() {
        let harness = TestHarness::new().await;
        let (_, session, user) = harness.new_user().await;

        let response = harness
            .client
            .get("/users/@me/privacy")
            .header(Header::new("x-session-token", session.token.to_string()))
            .dispatch()
            .await;
        assert_eq!(response.status(), Status::Ok);
        let privacy: v0::UserPrivacy = response.into_json().await.unwrap();
        // the answer carries the activity sharing in force (off until
        // chosen); the test account is an adult, so not friends only
        assert_eq!(
            privacy,
            v0::UserPrivacy {
                share_activity: Some(false),
                activity_friends_only: false,
                ..Default::default()
            }
        );
        assert_eq!(privacy.direct_messages, v0::DirectMessagePrivacy::Mutual);
        assert_eq!(privacy.group_invites, v0::GroupInvitePrivacy::Friends);

        let (status, privacy) = set_privacy(
            &harness,
            &session.token,
            json!({ "group_invites": "Nobody" }),
        )
        .await;
        assert_eq!(status, Status::Ok);
        let privacy = privacy.unwrap();
        assert_eq!(privacy.direct_messages, v0::DirectMessagePrivacy::Mutual);
        assert_eq!(privacy.group_invites, v0::GroupInvitePrivacy::Nobody);

        let stored = harness.db.fetch_user(&user.id).await.unwrap();
        // activity sharing stays "the default for your age" until chosen
        assert_eq!(
            stored.privacy(),
            v0::UserPrivacy {
                share_activity: None,
                activity_friends_only: false,
                ..privacy
            }
        );
    }

    #[rocket::async_test]
    async fn under_18_default_is_friends_only() {
        let harness = TestHarness::new().await;
        let (mut account, session, teen) = harness.new_user().await;
        let now = revolt_database::iso8601_timestamp::Timestamp::now_utc();
        account.age = Some(revolt_database::AccountAge::declare((
            now.year() - 16,
            u8::from(now.month()),
        )));
        account.save(&harness.db).await.unwrap();

        let response = harness
            .client
            .get("/users/@me/privacy")
            .header(Header::new("x-session-token", session.token.to_string()))
            .dispatch()
            .await;
        let privacy: v0::UserPrivacy = response.into_json().await.unwrap();
        assert_eq!(privacy.direct_messages, v0::DirectMessagePrivacy::Friends);

        // a shared group is not enough for a stranger
        let (_, session_s, stranger) = harness.new_user().await;
        share_group(&harness, &stranger, &teen).await;
        let (status, kind) = open_dm(&harness, &session_s.token, &teen.id).await;
        assert_eq!(status, Status::Forbidden);
        assert_eq!(kind, "DirectMessagesRestricted");

        // changing only group adds keeps the friends-only default
        let (_, privacy) = set_privacy(
            &harness,
            &session.token,
            json!({ "group_invites": "Nobody" }),
        )
        .await;
        assert_eq!(
            privacy.unwrap().direct_messages,
            v0::DirectMessagePrivacy::Friends
        );

        // a wider choice is not taken: the server keeps friends only (PR-9)
        for wider in ["Mutual", "Everyone"] {
            let (status, privacy) = set_privacy(
                &harness,
                &session.token,
                json!({ "direct_messages": wider }),
            )
            .await;
            assert_eq!(status, Status::Ok);
            assert_eq!(
                privacy.unwrap().direct_messages,
                v0::DirectMessagePrivacy::Friends,
                "{wider}"
            );
            let (status, kind) = open_dm(&harness, &session_s.token, &teen.id).await;
            assert_eq!(status, Status::Forbidden, "{wider}");
            assert_eq!(kind, "DirectMessagesRestricted");
        }
        let stored = harness.db.fetch_user(&teen.id).await.unwrap();
        assert_eq!(stored.privacy().direct_messages, v0::DirectMessagePrivacy::Friends);
    }

    /// A wider setting saved before (or written around the route) does not
    /// open direct messages to someone aged 16 or 17, not even for a
    /// stranger who shares nothing with them
    #[rocket::async_test]
    async fn under_18_saved_wider_setting_is_not_enforced() {
        let harness = TestHarness::new().await;
        let (mut account, session, teen) = harness.new_user().await;
        let now = revolt_database::iso8601_timestamp::Timestamp::now_utc();
        account.age = Some(revolt_database::AccountAge::declare((
            now.year() - 17,
            u8::from(now.month()),
        )));
        account.save(&harness.db).await.unwrap();
        harness
            .db
            .update_user(
                &teen.id,
                &revolt_database::PartialUser {
                    privacy: Some(v0::UserPrivacy {
                        direct_messages: v0::DirectMessagePrivacy::Everyone,
                        group_invites: v0::GroupInvitePrivacy::Everyone,
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                vec![],
            )
            .await
            .unwrap();

        let response = harness
            .client
            .get("/users/@me/privacy")
            .header(Header::new("x-session-token", session.token.to_string()))
            .dispatch()
            .await;
        let privacy: v0::UserPrivacy = response.into_json().await.unwrap();
        assert_eq!(privacy.direct_messages, v0::DirectMessagePrivacy::Friends);
        // the other setting stays theirs
        assert_eq!(privacy.group_invites, v0::GroupInvitePrivacy::Everyone);

        // a stranger sharing nothing
        let (_, session_s, mut stranger) = harness.new_user().await;
        let (status, kind) = open_dm(&harness, &session_s.token, &teen.id).await;
        assert_eq!(status, Status::Forbidden);
        assert_eq!(kind, "DirectMessagesRestricted");

        // a stranger sharing a group
        share_group(&harness, &stranger, &teen).await;
        let (status, _) = open_dm(&harness, &session_s.token, &teen.id).await;
        assert_eq!(status, Status::Forbidden);

        // a friend can
        let mut teen = harness.db.fetch_user(&teen.id).await.unwrap();
        befriend(&harness, &mut stranger, &mut teen).await;
        let (status, _) = open_dm(&harness, &session_s.token, &teen.id).await;
        assert_eq!(status, Status::Ok);
    }

    #[rocket::async_test]
    async fn rejects_unknown_values() {
        let harness = TestHarness::new().await;
        let (_, session, _) = harness.new_user().await;

        let (status, _) = set_privacy(
            &harness,
            &session.token,
            json!({ "direct_messages": "Strangers" }),
        )
        .await;
        assert!(status.code >= 400 && status.code < 500, "{status}");
    }

    #[rocket::async_test]
    async fn privacy_is_not_sent_to_others() {
        let harness = TestHarness::new().await;
        let (_, session_a, mut user_a) = harness.new_user().await;
        let (_, session_b, mut user_b) = harness.new_user().await;
        befriend(&harness, &mut user_a, &mut user_b).await;
        set_privacy(
            &harness,
            &session_a.token,
            json!({ "direct_messages": "Friends" }),
        )
        .await;

        let response = harness
            .client
            .get(format!("/users/{}", user_a.id))
            .header(Header::new("x-session-token", session_b.token.to_string()))
            .dispatch()
            .await;
        assert_eq!(response.status(), Status::Ok);
        let body = response.into_string().await.unwrap();
        assert!(!body.contains("privacy"), "{body}");
        assert!(!body.contains("direct_messages"), "{body}");
    }

    #[rocket::async_test]
    async fn dm_default_allows_shared_group_not_strangers() {
        let harness = TestHarness::new().await;
        let (_, session_a, user_a) = harness.new_user().await;
        let (_, _, user_b) = harness.new_user().await;

        // No shared server or group yet
        let (status, kind) = open_dm(&harness, &session_a.token, &user_b.id).await;
        assert_eq!(status, Status::Forbidden);
        assert_eq!(kind, "DirectMessagesRestricted");

        // Sharing a group is enough by default
        share_group(&harness, &user_b, &user_a).await;
        let (status, _) = open_dm(&harness, &session_a.token, &user_b.id).await;
        assert_eq!(status, Status::Ok);
    }

    #[rocket::async_test]
    async fn dm_everyone_and_friends_only() {
        let harness = TestHarness::new().await;
        let (_, session_a, mut user_a) = harness.new_user().await;
        let (_, session_b, mut user_b) = harness.new_user().await;

        // Everyone: a stranger can open the DM and write first
        set_privacy(
            &harness,
            &session_b.token,
            json!({ "direct_messages": "Everyone" }),
        )
        .await;
        let response = harness
            .client
            .get(format!("/users/{}/dm", user_b.id))
            .header(Header::new("x-session-token", session_a.token.to_string()))
            .dispatch()
            .await;
        assert_eq!(response.status(), Status::Ok);
        let channel: v0::Channel = response.into_json().await.unwrap();
        let (status, _) = send(&harness, &session_a.token, channel.id()).await;
        assert_eq!(status, Status::Ok);

        // Friends only: people in a shared group are refused
        let (_, session_c, user_c) = harness.new_user().await;
        share_group(&harness, &user_b, &user_c).await;
        set_privacy(
            &harness,
            &session_b.token,
            json!({ "direct_messages": "Friends" }),
        )
        .await;
        let (status, kind) = open_dm(&harness, &session_c.token, &user_b.id).await;
        assert_eq!(status, Status::Forbidden);
        assert_eq!(kind, "DirectMessagesRestricted");

        // ... but friends always can
        befriend(&harness, &mut user_a, &mut user_b).await;
        let (status, _) = open_dm(&harness, &session_a.token, &user_b.id).await;
        assert_eq!(status, Status::Ok);
    }

    #[rocket::async_test]
    async fn dm_first_message_refused_and_reply_allowed() {
        let harness = TestHarness::new().await;
        let (_, session_a, user_a) = harness.new_user().await;
        let (_, session_b, user_b) = harness.new_user().await;

        // b only accepts friends, a accepts everyone
        set_privacy(
            &harness,
            &session_b.token,
            json!({ "direct_messages": "Friends" }),
        )
        .await;
        set_privacy(
            &harness,
            &session_a.token,
            json!({ "direct_messages": "Everyone" }),
        )
        .await;

        // A DM channel that already exists does not let a write first
        let channel = Channel::create_dm(&harness.db, &user_a, &user_b)
            .await
            .unwrap();
        let (status, kind) = send(&harness, &session_a.token, channel.id()).await;
        assert_eq!(status, Status::Forbidden);
        assert_eq!(kind, "DirectMessagesRestricted");

        // b writes first, so a can reply and open the DM again
        let (status, _) = send(&harness, &session_b.token, channel.id()).await;
        assert_eq!(status, Status::Ok);
        let (status, _) = send(&harness, &session_a.token, channel.id()).await;
        assert_eq!(status, Status::Ok);
        let (status, _) = open_dm(&harness, &session_a.token, &user_b.id).await;
        assert_eq!(status, Status::Ok);
    }

    #[rocket::async_test]
    async fn dm_blocked_never() {
        let harness = TestHarness::new().await;
        let (_, session_a, mut user_a) = harness.new_user().await;
        let (_, session_b, mut user_b) = harness.new_user().await;

        set_privacy(
            &harness,
            &session_b.token,
            json!({ "direct_messages": "Everyone" }),
        )
        .await;
        block(&harness, &mut user_b, &mut user_a).await;

        let (status, kind) = open_dm(&harness, &session_a.token, &user_b.id).await;
        assert_eq!(status, Status::Forbidden);
        assert_ne!(kind, "DirectMessagesRestricted");
    }

    async fn add_to_group(harness: &TestHarness, token: &str, group: &str, user: &str) -> (Status, String) {
        let response = harness
            .client
            .put(format!("/channels/{group}/recipients/{user}"))
            .header(Header::new("x-session-token", token.to_string()))
            .dispatch()
            .await;
        let status = response.status();
        let kind = if status == Status::NoContent {
            String::new()
        } else {
            error_type(response).await
        };
        (status, kind)
    }

    async fn own_group(harness: &TestHarness, owner: &User) -> Channel {
        Channel::create_group(
            &harness.db,
            v0::DataCreateGroup {
                name: TestHarness::rand_string(),
                ..Default::default()
            },
            owner.id.to_string(),
        )
        .await
        .unwrap()
    }

    #[rocket::async_test]
    async fn group_add_follows_setting() {
        let harness = TestHarness::new().await;
        let (_, session_a, mut user_a) = harness.new_user().await;
        let (_, session_b, mut user_b) = harness.new_user().await;
        let (_, session_c, user_c) = harness.new_user().await;

        // Default: friends only
        let group = own_group(&harness, &user_a).await;
        let (status, kind) = add_to_group(&harness, &session_a.token, group.id(), &user_b.id).await;
        assert_eq!(status, Status::Forbidden);
        assert_eq!(kind, "GroupInvitesRestricted");

        befriend(&harness, &mut user_a, &mut user_b).await;
        let (status, _) = add_to_group(&harness, &session_a.token, group.id(), &user_b.id).await;
        assert_eq!(status, Status::NoContent);

        // Everyone: a stranger can add b
        set_privacy(
            &harness,
            &session_b.token,
            json!({ "group_invites": "Everyone" }),
        )
        .await;
        let group_c = own_group(&harness, &user_c).await;
        let (status, _) = add_to_group(&harness, &session_c.token, group_c.id(), &user_b.id).await;
        assert_eq!(status, Status::NoContent);

        // Nobody: not even a friend, and not at group creation either
        set_privacy(
            &harness,
            &session_b.token,
            json!({ "group_invites": "Nobody" }),
        )
        .await;
        let group_2 = own_group(&harness, &user_a).await;
        let (status, kind) = add_to_group(&harness, &session_a.token, group_2.id(), &user_b.id).await;
        assert_eq!(status, Status::Forbidden);
        assert_eq!(kind, "GroupInvitesRestricted");

        let response = harness
            .client
            .post("/channels/create")
            .header(Header::new("x-session-token", session_a.token.to_string()))
            .header(ContentType::JSON)
            .body(json!({ "name": "group", "users": [user_b.id] }).to_string())
            .dispatch()
            .await;
        assert_eq!(response.status(), Status::Forbidden);
        assert_eq!(error_type(response).await, "GroupInvitesRestricted");

        // b can still make their own group
        let response = harness
            .client
            .post("/channels/create")
            .header(Header::new("x-session-token", session_b.token.to_string()))
            .header(ContentType::JSON)
            .body(json!({ "name": "mine", "users": [user_a.id] }).to_string())
            .dispatch()
            .await;
        assert_eq!(response.status(), Status::Ok);
    }
    async fn ask_friend(harness: &TestHarness, token: &str, username: &str) -> (Status, String) {
        let response = harness
            .client
            .post("/users/friend")
            .header(Header::new("x-session-token", token.to_string()))
            .header(ContentType::JSON)
            .body(json!({ "username": username }).to_string())
            .dispatch()
            .await;
        let status = response.status();
        let kind = if status == Status::Ok {
            String::new()
        } else {
            error_type(response).await
        };
        (status, kind)
    }

    #[rocket::async_test]
    async fn friend_requests_follow_setting() {
        let harness = TestHarness::new().await;
        let (_, session_a, user_a) = harness.new_user().await;
        let (_, session_b, user_b) = harness.new_user().await;
        let (_, session_c, _) = harness.new_user().await;
        let (_, session_d, _) = harness.new_user().await;

        // Nobody: no one can ask, not even someone in a shared group
        let (status, privacy) = set_privacy(
            &harness,
            &session_b.token,
            json!({ "friend_requests": "Nobody" }),
        )
        .await;
        assert_eq!(status, Status::Ok);
        assert_eq!(privacy.unwrap().friend_requests, v0::FriendRequestPrivacy::Nobody);
        share_group(&harness, &user_a, &user_b).await;
        let (status, kind) = ask_friend(&harness, &session_a.token, &user_b.username).await;
        assert_eq!(status, Status::Forbidden);
        assert_eq!(kind, "FriendRequestsRestricted");

        // Mutual: someone in a shared group can, a stranger can't
        set_privacy(
            &harness,
            &session_b.token,
            json!({ "friend_requests": "Mutual" }),
        )
        .await;
        let (status, kind) = ask_friend(&harness, &session_c.token, &user_b.username).await;
        assert_eq!(status, Status::Forbidden);
        assert_eq!(kind, "FriendRequestsRestricted");
        let (status, _) = ask_friend(&harness, &session_a.token, &user_b.username).await;
        assert_eq!(status, Status::Ok);

        // and b can answer it
        let (status, _) = ask_friend(&harness, &session_b.token, &user_a.username).await;
        assert_eq!(status, Status::Ok);

        // Everyone (the adult default): a stranger can ask
        set_privacy(
            &harness,
            &session_b.token,
            json!({ "friend_requests": "Everyone" }),
        )
        .await;
        let (status, _) = ask_friend(&harness, &session_d.token, &user_b.username).await;
        assert_eq!(status, Status::Ok);
    }

    /// Someone who has not stated an age counts as under 18: friends only
    /// for direct messages, friend requests only from shared servers or
    /// groups, message requests on (fails closed)
    #[rocket::async_test]
    async fn no_stated_age_counts_as_under_18() {
        let harness = TestHarness::new().await;
        let (_, _, mut unknown) = harness.new_user_without_age().await;
        unknown.privacy = Some(v0::UserPrivacy {
            direct_messages: v0::DirectMessagePrivacy::Everyone,
            friend_requests: v0::FriendRequestPrivacy::Everyone,
            message_requests_off: true,
            ..Default::default()
        });
        let privacy = unknown.effective_privacy(&harness.db).await;
        assert_eq!(privacy.direct_messages, v0::DirectMessagePrivacy::Friends);
        assert_eq!(privacy.friend_requests, v0::FriendRequestPrivacy::Mutual);
        assert!(!privacy.message_requests_off);
        assert!(privacy.activity_friends_only);

        // a narrower choice stays theirs
        unknown.privacy = Some(v0::UserPrivacy {
            friend_requests: v0::FriendRequestPrivacy::Nobody,
            ..Default::default()
        });
        let privacy = unknown.effective_privacy(&harness.db).await;
        assert_eq!(privacy.friend_requests, v0::FriendRequestPrivacy::Nobody);
    }

    async fn fetch_profile(harness: &TestHarness, token: &str, target: &str) -> v0::UserProfile {
        let response = harness
            .client
            .get(format!("/users/{target}/profile"))
            .header(Header::new("x-session-token", token.to_string()))
            .dispatch()
            .await;
        assert_eq!(response.status(), Status::Ok);
        response.into_json().await.unwrap()
    }

    async fn fetch_user(harness: &TestHarness, token: &str, target: &str) -> v0::User {
        let response = harness
            .client
            .get(format!("/users/{target}"))
            .header(Header::new("x-session-token", token.to_string()))
            .dispatch()
            .await;
        assert_eq!(response.status(), Status::Ok);
        response.into_json().await.unwrap()
    }

    /// A private account: someone who is not a friend gets the name and
    /// picture only, never the pronouns, badges, profile look or status,
    /// wherever the user reaches them (the user route, a member list, a
    /// message sent to a channel, a moderator's list)
    #[rocket::async_test]
    async fn private_account_hides_everything_but_name_and_picture() {
        let harness = TestHarness::new().await;
        let (_, session, mut user) = harness.new_user().await;
        let (_, session_s, stranger) = harness.new_user().await;
        let (_, session_f, mut friend) = harness.new_user().await;
        share_group(&harness, &user, &stranger).await;
        befriend(&harness, &mut user, &mut friend).await;
        harness
            .db
            .update_user(
                &user.id,
                &revolt_database::PartialUser {
                    display_name: Some("Layla".into()),
                    pronouns: Some("she/her".into()),
                    style: Some(v0::UserStyle {
                        theme: vec!["#112233".into()],
                        ..Default::default()
                    }),
                    status: Some(revolt_database::UserStatus {
                        text: Some("hello".into()),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                vec![],
            )
            .await
            .unwrap();

        let seen = fetch_user(&harness, &session_s.token, &user.id).await;
        assert_eq!(seen.pronouns.as_deref(), Some("she/her"));
        assert!(seen.style.is_some());

        set_privacy(&harness, &session.token, json!({ "private_account": true })).await;

        let seen = fetch_user(&harness, &session_s.token, &user.id).await;
        assert_eq!(seen.display_name.as_deref(), Some("Layla"));
        assert_eq!(seen.pronouns, None);
        assert_eq!(seen.style, None);
        assert_eq!(seen.badges, 0);
        assert_eq!(seen.status, None);
        assert!(!seen.online);

        // friends and the person see everything
        let seen = fetch_user(&harness, &session_f.token, &user.id).await;
        assert_eq!(seen.pronouns.as_deref(), Some("she/her"));
        assert!(seen.style.is_some());
        let own = fetch_user(&harness, &session.token, &user.id).await;
        assert!(own.style.is_some());

        // the copy sent with a message to everyone in a channel, and the
        // one in a member list or a moderator's list
        let stored = harness.db.fetch_user(&user.id).await.unwrap();
        let everyone = stored.clone().into_known_static(true).await;
        assert_eq!(everyone.pronouns, None);
        assert_eq!(everyone.style, None);
        let listed = stored.clone().into_listed().await;
        assert_eq!(listed.style, None);
        assert_eq!(listed.status, None);
        let stranger_user = harness.db.fetch_user(&stranger.id).await.unwrap();
        let known = stored.clone().into_known(&stranger_user, true).await;
        assert_eq!(known.pronouns, None);
        let friend_user = harness.db.fetch_user(&friend.id).await.unwrap();
        let known = stored.into_known(&friend_user, true).await;
        assert_eq!(known.pronouns.as_deref(), Some("she/her"));

        // off again: all of it is back for the stranger
        set_privacy(&harness, &session.token, json!({ "private_account": false })).await;
        let seen = fetch_user(&harness, &session_s.token, &user.id).await;
        assert_eq!(seen.pronouns.as_deref(), Some("she/her"));
        assert!(seen.style.is_some());
    }

    #[rocket::async_test]
    async fn profile_audience() {
        let harness = TestHarness::new().await;
        let (_, session_a, mut user_a) = harness.new_user().await;
        let (_, session_b, mut user_b) = harness.new_user().await;
        let (_, session_c, user_c) = harness.new_user().await;
        share_group(&harness, &user_b, &user_c).await;
        harness
            .db
            .update_user(
                &user_b.id,
                &revolt_database::PartialUser {
                    profile: Some(revolt_database::UserProfile {
                        content: Some("hello".to_string()),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                vec![],
            )
            .await
            .unwrap();

        // default: someone sharing a group sees the profile
        let profile = fetch_profile(&harness, &session_c.token, &user_b.id).await;
        assert_eq!(profile.content.as_deref(), Some("hello"));

        // friends only: the shared group is not enough, a friend sees it
        set_privacy(&harness, &session_b.token, json!({ "profile": "Friends" })).await;
        let profile = fetch_profile(&harness, &session_c.token, &user_b.id).await;
        assert_eq!(profile.content, None);
        assert_eq!(profile.sections, Some(vec![]));
        assert!(profile.private);
        befriend(&harness, &mut user_a, &mut user_b).await;
        let profile = fetch_profile(&harness, &session_a.token, &user_b.id).await;
        assert_eq!(profile.content.as_deref(), Some("hello"));

        // nobody: not even a friend, but always the person themselves
        set_privacy(&harness, &session_b.token, json!({ "profile": "Nobody" })).await;
        let profile = fetch_profile(&harness, &session_a.token, &user_b.id).await;
        assert_eq!(profile.content, None);
        let profile = fetch_profile(&harness, &session_b.token, &user_b.id).await;
        assert_eq!(profile.content.as_deref(), Some("hello"));
    }

    async fn fetch_mutual(harness: &TestHarness, token: &str, target: &str) -> v0::MutualResponse {
        let response = harness
            .client
            .get(format!("/users/{target}/mutual"))
            .header(Header::new("x-session-token", token.to_string()))
            .dispatch()
            .await;
        assert_eq!(response.status(), Status::Ok);
        response.into_json().await.unwrap()
    }

    #[rocket::async_test]
    async fn mutuals_audience() {
        let harness = TestHarness::new().await;
        let (_, session_a, user_a) = harness.new_user().await;
        let (_, session_b, user_b) = harness.new_user().await;
        let group = share_group(&harness, &user_a, &user_b).await;

        let found = fetch_mutual(&harness, &session_a.token, &user_b.id).await;
        assert_eq!(found.channels, vec![group.id().to_string()]);

        set_privacy(&harness, &session_b.token, json!({ "mutuals": "Nobody" })).await;
        let found = fetch_mutual(&harness, &session_a.token, &user_b.id).await;
        assert!(found.users.is_empty() && found.servers.is_empty() && found.channels.is_empty());
    }
    /// The private account narrows everything while on, and the person's
    /// own choices are back when it is off
    #[rocket::async_test]
    async fn private_account_on_and_off() {
        let harness = TestHarness::new().await;
        let (_, session, user) = harness.new_user().await;
        let (_, session_s, stranger) = harness.new_user().await;
        share_group(&harness, &user, &stranger).await;

        set_privacy(
            &harness,
            &session.token,
            json!({ "direct_messages": "Everyone", "group_invites": "Everyone" }),
        )
        .await;

        // on: answered and enforced at the narrow choices
        let (status, privacy) =
            set_privacy(&harness, &session.token, json!({ "private_account": true })).await;
        assert_eq!(status, Status::Ok);
        let privacy = privacy.unwrap();
        assert!(privacy.private_account);
        assert_eq!(privacy.direct_messages, v0::DirectMessagePrivacy::Friends);
        assert_eq!(privacy.group_invites, v0::GroupInvitePrivacy::Friends);
        assert_eq!(privacy.friend_requests, v0::FriendRequestPrivacy::Mutual);
        assert_eq!(privacy.profile, v0::PrivacyAudience::Friends);
        assert_eq!(privacy.mutuals, v0::PrivacyAudience::Friends);
        assert!(privacy.activity_friends_only);
        let (status, kind) = open_dm(&harness, &session_s.token, &user.id).await;
        assert_eq!(status, Status::Forbidden);
        assert_eq!(kind, "DirectMessagesRestricted");
        // a stranger sharing a group sees only that the account is private
        let profile = fetch_profile(&harness, &session_s.token, &user.id).await;
        assert!(profile.private);
        assert_eq!(profile.sections, Some(vec![]));
        let found = fetch_mutual(&harness, &session_s.token, &user.id).await;
        assert!(found.channels.is_empty());

        // the saved choices are untouched
        let stored = harness.db.fetch_user(&user.id).await.unwrap();
        assert!(stored.privacy().private_account);
        assert_eq!(stored.privacy().direct_messages, v0::DirectMessagePrivacy::Everyone);
        assert_eq!(stored.privacy().group_invites, v0::GroupInvitePrivacy::Everyone);

        // off: the person's own choices are back
        let (_, privacy) =
            set_privacy(&harness, &session.token, json!({ "private_account": false })).await;
        let privacy = privacy.unwrap();
        assert!(!privacy.private_account);
        assert_eq!(privacy.direct_messages, v0::DirectMessagePrivacy::Everyone);
        assert_eq!(privacy.group_invites, v0::GroupInvitePrivacy::Everyone);
        assert_eq!(privacy.profile, v0::PrivacyAudience::Mutual);
        let (status, _) = open_dm(&harness, &session_s.token, &user.id).await;
        assert_eq!(status, Status::Ok);
        let profile = fetch_profile(&harness, &session_s.token, &user.id).await;
        assert!(!profile.private);
    }
}
