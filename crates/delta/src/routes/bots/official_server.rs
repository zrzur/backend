//! A verified bot's official server (owner rule of 2026-12-03): once the bot
//! is verified, its owner links it to its official server, which gets the
//! custom invite link named after the bot (zrzur.cc/<bot name>). The link is
//! held by way of `VanityPath::VerifiedBot` and follows the usual rule: when
//! the bot stops being verified or leaves, the owner is told and the name is
//! released after the notice period.

use revolt_database::{util::reference::Reference, Bot, Database, FieldsBot, PartialBot, User};
use revolt_models::v0;
use revolt_result::{create_error, Result};
use rocket::{serde::json::Json, State};
use rocket_empty::EmptyResponse;

use crate::routes::servers::vanity::{is_official, normalise_vanity, store_vanity};

/// # Link Official Server
///
/// Link a verified bot to its official server. The server gets the custom
/// invite link named after the bot (zrzur.cc/<bot name>), replacing any link
/// it had. Only the bot's owner, who must also own the server, and only
/// once the bot is verified and in the server. One bot per server.
#[openapi(tag = "Bots")]
#[put("/<bot_id>/official_server", data = "<data>")]
pub async fn set_official_server(
    db: &State<Database>,
    user: User,
    bot_id: Reference<'_>,
    data: Json<v0::DataBotOfficialServer>,
) -> Result<Json<v0::ServerVanityInvite>> {
    let mut bot = bot_id.as_bot(db).await?;
    if bot.owner != user.id {
        return Err(create_error!(NotFound));
    }
    if !bot.is_verified() {
        return Err(create_error!(BotNotVerified));
    }

    let mut server = db.fetch_server(&data.server).await?;
    if server.owner != user.id {
        return Err(create_error!(NotOwner));
    }
    if db.fetch_member(&server.id, &bot.id).await.is_err() {
        return Err(create_error!(BotNotInServer));
    }
    if db
        .fetch_bots_by_official_server(&server.id)
        .await?
        .iter()
        .any(|other| other.id != bot.id)
    {
        return Err(create_error!(OfficialServerTaken));
    }

    let bot_user = db.fetch_user(&bot.id).await?;
    let code = normalise_vanity(&bot_vanity_slug(&bot_user.username), is_official(&server))?;
    let channel = revolt_database::landing_channel(db, &server, None).await?;
    let vanity = store_vanity(
        db,
        &mut server,
        code,
        channel,
        &user.id,
        Some(v0::VanityPath::VerifiedBot),
    )
    .await?;

    let previous = bot.official_server.clone();
    if previous.as_deref() != Some(server.id.as_str()) {
        bot.update(
            db,
            PartialBot {
                official_server: Some(server.id.clone()),
                ..Default::default()
            },
            vec![],
        )
        .await?;
        // the server it was linked to before loses the link named after it
        if let Some(previous) = previous {
            revolt_database::release_official_server_link(db, &previous).await?;
        }
    }

    Ok(Json(vanity))
}

/// # Unlink Official Server
///
/// Unlink the bot's official server. The server's custom invite link goes
/// if it is the one named after the bot.
#[openapi(tag = "Bots")]
#[delete("/<bot_id>/official_server")]
pub async fn remove_official_server(
    db: &State<Database>,
    user: User,
    bot_id: Reference<'_>,
) -> Result<EmptyResponse> {
    let mut bot = bot_id.as_bot(db).await?;
    if bot.owner != user.id {
        return Err(create_error!(NotFound));
    }
    if let Some(server_id) = bot.official_server.clone() {
        bot.update(db, PartialBot::default(), vec![FieldsBot::OfficialServer])
            .await?;
        revolt_database::release_official_server_link(db, &server_id).await?;
    }
    Ok(EmptyResponse)
}

/// A renamed bot's official server follows the new name. Best effort: a
/// name that is taken or not allowed keeps the old link, and the rename
/// goes through either way.
pub(crate) async fn follow_bot_name(db: &Database, bot: &Bot, username: &str) {
    if !bot.is_verified() {
        return;
    }
    let Some(server_id) = bot.official_server.as_deref() else {
        return;
    };
    let Ok(mut server) = db.fetch_server(server_id).await else {
        return;
    };
    let Some(vanity) = server.vanity_invite.clone() else {
        return;
    };
    if vanity.via != Some(v0::VanityPath::VerifiedBot) {
        return;
    }
    let Ok(code) = normalise_vanity(&bot_vanity_slug(username), is_official(&server)) else {
        return;
    };
    if code == vanity.code {
        return;
    }
    let creator = server.owner.clone();
    if let Err(error) = store_vanity(
        db,
        &mut server,
        code,
        vanity.channel,
        &creator,
        Some(v0::VanityPath::VerifiedBot),
    )
    .await
    {
        log::warn!(
            "official server link of bot {} kept its old name: {:?}",
            bot.id,
            error.error_type
        );
    }
}

/// The link name for a bot: its username in lowercase ASCII, every run of
/// other characters one `-`, none at either end ("Valk Bot!" is valk-bot)
pub fn bot_vanity_slug(username: &str) -> String {
    let mut slug = String::new();
    let mut gap = false;
    for c in username.chars().map(|c| c.to_ascii_lowercase()) {
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            if gap && !slug.is_empty() {
                slug.push('-');
            }
            gap = false;
            slug.push(c);
        } else {
            gap = true;
        }
    }
    slug
}

#[cfg(test)]
mod tests {
    use super::bot_vanity_slug;
    use crate::{rocket, util::test::TestHarness};
    use revolt_database::{Bot, Member, PartialBot, Server, User};
    use revolt_models::v0;
    use rocket::http::{ContentType, Header, Status};

    #[test]
    fn slug_of_bot_names() {
        assert_eq!(bot_vanity_slug("Valk Bot!"), "valk-bot");
        assert_eq!(bot_vanity_slug("Valk_Bot"), "valk-bot");
        assert_eq!(bot_vanity_slug("Valk"), "valk");
        assert_eq!(bot_vanity_slug("__Melzo__"), "melzo");
        assert_eq!(bot_vanity_slug("Liro.2--x"), "liro-2-x");
        assert_eq!(bot_vanity_slug("بوت"), "");
        assert_eq!(bot_vanity_slug("Zrzur بوت 7"), "zrzur-7");
    }

    async fn set_bot_flags(h: &TestHarness, bot: &Bot, flags: i32) {
        h.db.update_bot(
            &bot.id,
            &PartialBot {
                flags: Some(flags),
                ..Default::default()
            },
            vec![],
        )
        .await
        .unwrap();
    }

    /// A verified bot named `name`, owned by `owner`
    async fn verified_bot(h: &TestHarness, owner: &User, name: &str) -> (Bot, User) {
        let (bot, bot_user) = Bot::create(&h.db, name.to_string(), owner, None)
            .await
            .expect("`Bot`");
        set_bot_flags(h, &bot, v0::BotFlags::Verified as i32).await;
        (bot, bot_user)
    }

    /// A server owned by `owner` with the owner as a member
    async fn owned_server(h: &TestHarness, owner: &User) -> Server {
        let (server, channels) = h.new_server(owner).await;
        Member::create(&h.db, &server, owner, Some(channels)).await.unwrap();
        h.db.fetch_server(&server.id).await.unwrap()
    }

    async fn join(h: &TestHarness, server: &Server, user: &User) {
        Member::create(&h.db, server, user, None).await.unwrap();
    }

    async fn link(h: &TestHarness, token: &str, bot: &str, server: &str) -> (Status, serde_json::Value) {
        let response = h
            .client
            .put(format!("/bots/{bot}/official_server"))
            .header(ContentType::JSON)
            .header(Header::new("x-session-token", token.to_string()))
            .body(json!({ "server": server }).to_string())
            .dispatch()
            .await;
        let status = response.status();
        (status, response.into_json().await.unwrap_or_default())
    }

    async fn unlink(h: &TestHarness, token: &str, bot: &str) -> Status {
        h.client
            .delete(format!("/bots/{bot}/official_server"))
            .header(Header::new("x-session-token", token.to_string()))
            .dispatch()
            .await
            .status()
    }

    async fn fetch_invite(h: &TestHarness, code: &str) -> Status {
        h.client.get(format!("/invites/{code}")).dispatch().await.status()
    }

    #[rocket::async_test]
    async fn an_unverified_bot_is_refused() {
        let h = TestHarness::new().await;
        let (_, session, owner) = h.new_user().await;
        let (bot, bot_user) = h.new_bot(&owner).await;
        let server = owned_server(&h, &owner).await;
        join(&h, &server, &bot_user).await;
        let (status, body) = link(&h, &session.token, &bot.id, &server.id).await;
        assert_eq!(status, Status::Forbidden, "{body}");
        assert_eq!(body["type"], "BotNotVerified");
        assert!(h.db.fetch_server(&server.id).await.unwrap().vanity_invite.is_none());
    }

    #[rocket::async_test]
    async fn only_the_owner_of_the_bot_and_of_the_server() {
        let h = TestHarness::new().await;
        let (_, session, owner) = h.new_user().await;
        let (bot, bot_user) = verified_bot(&h, &owner, "Valk_Bot").await;
        // someone else's server, the bot and its owner both in it
        let (_, _, other) = h.new_user().await;
        let server = owned_server(&h, &other).await;
        join(&h, &server, &owner).await;
        join(&h, &server, &bot_user).await;
        let (status, body) = link(&h, &session.token, &bot.id, &server.id).await;
        assert_eq!(status, Status::Forbidden, "{body}");
        assert_eq!(body["type"], "NotOwner");

        // and someone else can't link the bot at all
        let (_, other_session, _) = h.new_user().await;
        let (status, _) = link(&h, &other_session.token, &bot.id, &server.id).await;
        assert_eq!(status, Status::NotFound);
        assert!(h.db.fetch_bot(&bot.id).await.unwrap().official_server.is_none());
    }

    #[rocket::async_test]
    async fn the_bot_has_to_be_in_the_server() {
        let h = TestHarness::new().await;
        let (_, session, owner) = h.new_user().await;
        let (bot, _) = verified_bot(&h, &owner, "Valk_Bot").await;
        let server = owned_server(&h, &owner).await;
        let (status, body) = link(&h, &session.token, &bot.id, &server.id).await;
        assert_eq!(status, Status::BadRequest, "{body}");
        assert_eq!(body["type"], "BotNotInServer");
    }

    #[rocket::async_test]
    async fn a_verified_bot_gets_the_link_named_after_it() {
        let h = TestHarness::new().await;
        let (_, session, owner) = h.new_user().await;
        let (bot, bot_user) = verified_bot(&h, &owner, "Valk_Bot").await;
        let server = owned_server(&h, &owner).await;
        join(&h, &server, &bot_user).await;

        let (status, body) = link(&h, &session.token, &bot.id, &server.id).await;
        assert_eq!(status, Status::Ok, "{body}");
        assert_eq!(body["code"], "valk-bot");
        assert_eq!(body["via"], "VerifiedBot");
        assert_eq!(fetch_invite(&h, "valk-bot").await, Status::Ok);
        let stored = h.db.fetch_server(&server.id).await.unwrap().vanity_invite.unwrap();
        assert_eq!(stored.code, "valk-bot");
        assert_eq!(stored.via, Some(v0::VanityPath::VerifiedBot));
        assert_eq!(h.db.fetch_bot(&bot.id).await.unwrap().official_server, Some(server.id.clone()));

        // its public page points to the server
        let public: serde_json::Value = h
            .client
            .get(format!("/bots/{}/invite", bot.id))
            .header(Header::new("x-session-token", session.token.clone()))
            .dispatch()
            .await
            .into_json()
            .await
            .unwrap();
        assert_eq!(public["official_server_invite"], "valk-bot", "{public}");

        // a second bot can't take the same server
        let (second, second_user) = verified_bot(&h, &owner, "Liro").await;
        join(&h, &server, &second_user).await;
        let (status, body) = link(&h, &session.token, &second.id, &server.id).await;
        assert_eq!(status, Status::Conflict, "{body}");
        assert_eq!(body["type"], "OfficialServerTaken");
        assert_eq!(fetch_invite(&h, "valk-bot").await, Status::Ok);
    }

    #[rocket::async_test]
    async fn the_server_cannot_rename_a_link_held_through_its_bot() {
        let h = TestHarness::new().await;
        let (_, session, owner) = h.new_user().await;
        let (bot, bot_user) = verified_bot(&h, &owner, "Melzo").await;
        let server = owned_server(&h, &owner).await;
        join(&h, &server, &bot_user).await;
        let (status, body) = link(&h, &session.token, &bot.id, &server.id).await;
        assert_eq!(status, Status::Ok, "{body}");

        // another name is refused, the bot's own name is fine
        let status = claim_server_link(&h, &session.token, &server.id, "another-name").await;
        assert_eq!(status, Status::BadRequest);
        assert_eq!(fetch_invite(&h, "another-name").await, Status::NotFound);
        let status = claim_server_link(&h, &session.token, &server.id, "melzo").await;
        assert_eq!(status, Status::Ok);
        assert_eq!(fetch_invite(&h, "melzo").await, Status::Ok);
    }

    async fn claim_server_link(h: &TestHarness, token: &str, server: &str, code: &str) -> Status {
        h.client
            .put(format!("/servers/{server}/vanity"))
            .header(ContentType::JSON)
            .header(Header::new("x-session-token", token.to_string()))
            .body(json!({ "code": code }).to_string())
            .dispatch()
            .await
            .status()
    }

    #[rocket::async_test]
    async fn unlinking_frees_the_name() {
        let h = TestHarness::new().await;
        let (_, session, owner) = h.new_user().await;
        let (bot, bot_user) = verified_bot(&h, &owner, "Melzo").await;
        let server = owned_server(&h, &owner).await;
        join(&h, &server, &bot_user).await;
        let (status, _) = link(&h, &session.token, &bot.id, &server.id).await;
        assert_eq!(status, Status::Ok);

        assert_eq!(unlink(&h, &session.token, &bot.id).await, Status::NoContent);
        assert!(h.db.fetch_bot(&bot.id).await.unwrap().official_server.is_none());
        assert!(h.db.fetch_server(&server.id).await.unwrap().vanity_invite.is_none());
        assert_eq!(fetch_invite(&h, "melzo").await, Status::NotFound);
        // nothing linked: still fine
        assert_eq!(unlink(&h, &session.token, &bot.id).await, Status::NoContent);
    }

    #[rocket::async_test]
    async fn eligible_while_the_bot_is_verified() {
        let h = TestHarness::new().await;
        let (_, session, owner) = h.new_user().await;
        let (bot, bot_user) = verified_bot(&h, &owner, "Valk").await;
        let server = owned_server(&h, &owner).await;
        join(&h, &server, &bot_user).await;
        let (status, _) = link(&h, &session.token, &bot.id, &server.id).await;
        assert_eq!(status, Status::Ok);

        let server = h.db.fetch_server(&server.id).await.unwrap();
        let check = revolt_database::vanity_eligibility(&h.db, &server, true).await.unwrap();
        assert!(check.eligible);
        assert_eq!(check.via, Some(v0::VanityPath::VerifiedBot));

        // Trust & Safety takes the mark away: the small server no longer qualifies
        set_bot_flags(&h, &bot, 0).await;
        let check = revolt_database::vanity_eligibility(&h.db, &server, true).await.unwrap();
        assert!(!check.eligible);
        assert_ne!(check.via, Some(v0::VanityPath::VerifiedBot));
    }

    #[rocket::async_test]
    async fn a_renamed_bot_takes_its_link_along() {
        let h = TestHarness::new().await;
        let (_, session, owner) = h.new_user().await;
        let (bot, bot_user) = verified_bot(&h, &owner, "Valk").await;
        let server = owned_server(&h, &owner).await;
        join(&h, &server, &bot_user).await;
        let (status, _) = link(&h, &session.token, &bot.id, &server.id).await;
        assert_eq!(status, Status::Ok);

        let status = h
            .client
            .patch(format!("/bots/{}", bot.id))
            .header(ContentType::JSON)
            .header(Header::new("x-session-token", session.token.clone()))
            .body(json!({ "name": "Valk Two" }).to_string())
            .dispatch()
            .await
            .status();
        assert_eq!(status, Status::Ok);
        let stored = h.db.fetch_server(&server.id).await.unwrap().vanity_invite.unwrap();
        assert_eq!(stored.code, "valk-two");
        assert_eq!(fetch_invite(&h, "valk-two").await, Status::Ok);
        assert_eq!(fetch_invite(&h, "valk").await, Status::NotFound);
    }

    #[rocket::async_test]
    async fn a_deleted_bot_frees_the_name() {
        let h = TestHarness::new().await;
        let (_, session, owner) = h.new_user().await;
        let (bot, bot_user) = verified_bot(&h, &owner, "Valk").await;
        let server = owned_server(&h, &owner).await;
        join(&h, &server, &bot_user).await;
        let (status, _) = link(&h, &session.token, &bot.id, &server.id).await;
        assert_eq!(status, Status::Ok);

        let bot = h.db.fetch_bot(&bot.id).await.unwrap();
        bot.delete(&h.db).await.unwrap();
        assert!(h.db.fetch_server(&server.id).await.unwrap().vanity_invite.is_none());
        assert_eq!(fetch_invite(&h, "valk").await, Status::NotFound);
    }
}
