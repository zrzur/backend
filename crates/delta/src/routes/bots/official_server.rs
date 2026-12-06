//! A verified bot's official server (owner rule of 2026-12-03): once the bot
//! is verified, its owner links it to its official server and picks the
//! server's custom invite link (zrzur.cc/<name>; the bot's name is offered).
//! The link is held by way of `VanityPath::VerifiedBot` and follows the
//! usual rule: when the bot stops being verified or leaves, the owner is
//! told and the name is released after the notice period.

use revolt_database::{util::reference::Reference, Database, FieldsBot, PartialBot, User};
use revolt_models::v0;
use revolt_result::{create_error, Result};
use rocket::{serde::json::Json, State};
use rocket_empty::EmptyResponse;

use crate::routes::servers::vanity::{
    is_official, normalise_bot_link, normalise_vanity, store_vanity,
};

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
    for other in db.fetch_bots_by_official_server(&server.id).await? {
        if other.id == bot.id {
            continue;
        }
        if other.owner == server.owner {
            return Err(create_error!(OfficialServerTaken));
        }
        // a bot of someone who no longer owns the server (it changed hands)
        // holds nothing here: its link ends, the server's link stays
        let mut stale = other;
        stale
            .update(db, PartialBot::default(), vec![FieldsBot::OfficialServer])
            .await?;
    }

    let bot_user = db.fetch_user(&bot.id).await?;
    let vanity = match server.vanity_invite.clone().filter(|_| keeps_own_link(&server)) {
        // an official or partner server keeps its own link (zrzur.cc/zrzur
        // is never renamed after a bot); the bot's button uses it
        Some(own) => own,
        None => {
            let channel = revolt_database::landing_channel(db, &server, None).await?;
            match data.code.as_deref().map(str::trim).filter(|code| !code.is_empty()) {
                // the name the owner picked: taken or not allowed is said as
                // such, nothing else is tried in its place
                Some(code) => {
                    let code = normalise_bot_link(code, is_official(&server))?;
                    store_vanity(
                        db,
                        &mut server,
                        code,
                        channel,
                        &user.id,
                        Some(v0::VanityPath::VerifiedBot),
                    )
                    .await?
                }
                None => {
                    claim_bot_link(
                        db,
                        &mut server,
                        &link_names(&bot_user.username, &bot_user.discriminator, &bot.id),
                        channel,
                        &user.id,
                    )
                    .await?
                }
            }
        }
    };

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
        // only the server's owner frees the server's link: after the server
        // changed hands the former owner just ends their bot's own link
        let still_theirs = match db.fetch_server(&server_id).await {
            Ok(server) => server.owner == user.id,
            Err(_) => true,
        };
        if still_theirs {
            revolt_database::release_official_server_link(db, &server_id).await?;
        }
    }
    Ok(EmptyResponse)
}

/// An official or partner server keeps the link it has
fn keeps_own_link(server: &revolt_database::Server) -> bool {
    revolt_database::server_is_official(server) || revolt_database::server_is_partner(server)
}

/// The names a bot's official server link is tried under, in order:
/// the bot's name ("valk"), then its name with its number ("valk-5678",
/// unique because name and number together are), and for a name with no
/// Latin letters or digits "bot-5678" then "bot-<end of its id>". Each fits
/// the 32 characters a link may have.
pub fn link_names(username: &str, discriminator: &str, bot_id: &str) -> Vec<String> {
    let base = bot_vanity_slug(username);
    let number: String = discriminator.chars().filter(char::is_ascii_digit).collect();
    let tail = bot_id
        .chars()
        .rev()
        .take(8)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect::<String>()
        .to_ascii_lowercase();
    let with = |name: &str, suffix: &str| {
        let room = 32usize.saturating_sub(suffix.len() + 1);
        let cut: String = name.chars().take(room).collect();
        format!("{}-{suffix}", cut.trim_end_matches('-'))
    };
    let mut names = Vec::new();
    if !base.is_empty() {
        names.push(base.chars().take(32).collect::<String>().trim_end_matches('-').to_string());
        if !number.is_empty() {
            names.push(with(&base, &number));
        }
    } else if !number.is_empty() {
        names.push(format!("bot-{number}"));
    }
    names.push(with("bot", &tail));
    names.dedup();
    names
}

/// Give the server the first of `names` that is allowed and free (a name
/// another server holds is never taken from it). The server's own current
/// link, if it is one of them, is kept as it is. `VanityTaken` when none is
/// left, `VanityReserved` when none is allowed at all.
async fn claim_bot_link(
    db: &Database,
    server: &mut revolt_database::Server,
    names: &[String],
    channel: String,
    creator: &str,
) -> Result<v0::ServerVanityInvite> {
    let official = is_official(server);
    let mut refusal = create_error!(VanityReserved);
    for name in names {
        let Ok(code) = normalise_vanity(name, official) else {
            continue;
        };
        match store_vanity(
            db,
            server,
            code,
            channel.clone(),
            creator,
            Some(v0::VanityPath::VerifiedBot),
        )
        .await
        {
            Ok(vanity) => return Ok(vanity),
            Err(error) if matches!(error.error_type, revolt_result::ErrorType::VanityTaken) => {
                refusal = error;
            }
            Err(error) => return Err(error),
        }
    }
    Err(refusal)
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
    use super::{bot_vanity_slug, link_names};
    use crate::{rocket, routes::servers::vanity::store_vanity, util::test::TestHarness};
    use revolt_database::{Bot, Member, PartialBot, PartialServer, Server, User};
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

    #[test]
    fn names_tried_for_a_bot_link() {
        assert_eq!(
            link_names("Valk", "5678", "01M7YRG8BYPP7QTVNC5WGR23T5"),
            vec!["valk", "valk-5678", "bot-5wgr23t5"]
        );
        // no Latin letters or digits in the name
        assert_eq!(
            link_names("زرزور", "0042", "01M7YRG8BYPP7QTVNC5WGR23T5"),
            vec!["bot-0042", "bot-5wgr23t5"]
        );
        // every name fits the 32 characters of a link
        let long = "a".repeat(40);
        for name in link_names(&long, "1234", "01M7YRG8BYPP7QTVNC5WGR23T5") {
            assert!(name.len() <= 32, "{name}");
            assert!(!name.ends_with('-') && !name.starts_with('-'), "{name}");
        }
        assert_eq!(link_names(&long, "1234", "X")[1], format!("{}-1234", "a".repeat(27)));
    }

    #[rocket::async_test]
    async fn two_verified_bots_with_one_name_get_different_links() {
        let h = TestHarness::new().await;
        let (_, session, owner) = h.new_user().await;
        let (first, first_user) = verified_bot(&h, &owner, "Valk").await;
        let (second, second_user) = verified_bot(&h, &owner, "Valk").await;
        let one = owned_server(&h, &owner).await;
        let two = owned_server(&h, &owner).await;
        join(&h, &one, &first_user).await;
        join(&h, &two, &second_user).await;

        let (status, body) = link(&h, &session.token, &first.id, &one.id).await;
        assert_eq!(status, Status::Ok, "{body}");
        assert_eq!(body["code"], "valk");
        let (status, body) = link(&h, &session.token, &second.id, &two.id).await;
        assert_eq!(status, Status::Ok, "{body}");
        assert_eq!(body["code"], format!("valk-{}", second_user.discriminator));
        // the first keeps its link
        assert_eq!(fetch_invite(&h, "valk").await, Status::Ok);
    }

    #[rocket::async_test]
    async fn a_name_another_server_holds_is_never_taken() {
        let h = TestHarness::new().await;
        let (_, session, owner) = h.new_user().await;
        let (_, _, stranger) = h.new_user().await;
        let mut other = owned_server(&h, &stranger).await;
        let channel = other.channels[0].clone();
        store_vanity(&h.db, &mut other, "liro".into(), channel, &stranger.id, None)
            .await
            .unwrap();

        let (bot, bot_user) = verified_bot(&h, &owner, "Liro").await;
        let server = owned_server(&h, &owner).await;
        join(&h, &server, &bot_user).await;
        let (status, body) = link(&h, &session.token, &bot.id, &server.id).await;
        assert_eq!(status, Status::Ok, "{body}");
        assert_eq!(body["code"], format!("liro-{}", bot_user.discriminator));
        let kept = h.db.fetch_server(&other.id).await.unwrap().vanity_invite.unwrap();
        assert_eq!(kept.code, "liro");
    }

    #[rocket::async_test]
    async fn an_official_server_keeps_its_own_link() {
        let h = TestHarness::new().await;
        let (_, session, owner) = h.new_user().await;
        let (bot, bot_user) = verified_bot(&h, &owner, "Haris").await;
        let mut server = owned_server(&h, &owner).await;
        server
            .update(
                &h.db,
                PartialServer {
                    flags: Some(revolt_database::SERVER_FLAG_OFFICIAL),
                    ..Default::default()
                },
                vec![],
            )
            .await
            .unwrap();
        let channel = server.channels[0].clone();
        store_vanity(
            &h.db,
            &mut server,
            "lounge".into(),
            channel,
            &owner.id,
            Some(v0::VanityPath::Official),
        )
        .await
        .unwrap();
        join(&h, &server, &bot_user).await;

        let (status, body) = link(&h, &session.token, &bot.id, &server.id).await;
        assert_eq!(status, Status::Ok, "{body}");
        assert_eq!(body["code"], "lounge");
        let stored = h.db.fetch_server(&server.id).await.unwrap().vanity_invite.unwrap();
        assert_eq!(stored.code, "lounge");
        assert_eq!(stored.via, Some(v0::VanityPath::Official));
        let bot = h.db.fetch_bot(&bot.id).await.unwrap();
        assert_eq!(
            revolt_database::official_server_invite(&h.db, &bot).await.as_deref(),
            Some("lounge")
        );
    }

    #[rocket::async_test]
    async fn deleting_the_server_unlinks_the_bot() {
        let h = TestHarness::new().await;
        let (_, session, owner) = h.new_user().await;
        let (bot, bot_user) = verified_bot(&h, &owner, "Melzo").await;
        let server = owned_server(&h, &owner).await;
        join(&h, &server, &bot_user).await;
        let (status, body) = link(&h, &session.token, &bot.id, &server.id).await;
        assert_eq!(status, Status::Ok, "{body}");

        h.db.fetch_server(&server.id).await.unwrap().delete(&h.db).await.unwrap();
        assert_eq!(h.db.fetch_bot(&bot.id).await.unwrap().official_server, None);
        assert_eq!(fetch_invite(&h, "melzo").await, Status::NotFound);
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

    async fn link_named(h: &TestHarness, token: &str, bot: &str, server: &str, code: &str) -> (Status, serde_json::Value) {
        let response = h
            .client
            .put(format!("/bots/{bot}/official_server"))
            .header(ContentType::JSON)
            .header(Header::new("x-session-token", token.to_string()))
            .body(json!({ "server": server, "code": code }).to_string())
            .dispatch()
            .await;
        let status = response.status();
        (status, response.into_json().await.unwrap_or_default())
    }

    #[rocket::async_test]
    async fn the_owner_picks_the_name_and_can_change_it() {
        let h = TestHarness::new().await;
        let (_, session, owner) = h.new_user().await;
        let (bot, bot_user) = verified_bot(&h, &owner, "Valk").await;
        let server = owned_server(&h, &owner).await;
        join(&h, &server, &bot_user).await;

        let (status, body) = link_named(&h, &session.token, &bot.id, &server.id, "Valk-Support").await;
        assert_eq!(status, Status::Ok, "{body}");
        assert_eq!(body["code"], "valk-support");
        assert_eq!(fetch_invite(&h, "valk-support").await, Status::Ok);

        // a new name replaces the old one, which is free again
        let (status, body) = link_named(&h, &session.token, &bot.id, &server.id, "valk-help").await;
        assert_eq!(status, Status::Ok, "{body}");
        assert_eq!(fetch_invite(&h, "valk-help").await, Status::Ok);
        assert_eq!(fetch_invite(&h, "valk-support").await, Status::NotFound);
    }

    #[rocket::async_test]
    async fn a_picked_name_that_is_taken_or_not_allowed_is_refused() {
        let h = TestHarness::new().await;
        let (_, session, owner) = h.new_user().await;
        let (_, _, stranger) = h.new_user().await;
        let mut other = owned_server(&h, &stranger).await;
        let channel = other.channels[0].clone();
        store_vanity(&h.db, &mut other, "taken-name".into(), channel, &stranger.id, None)
            .await
            .unwrap();

        let (bot, bot_user) = verified_bot(&h, &owner, "Liro").await;
        let server = owned_server(&h, &owner).await;
        join(&h, &server, &bot_user).await;

        let (status, body) = link_named(&h, &session.token, &bot.id, &server.id, "taken-name").await;
        assert_eq!(status, Status::Conflict, "{body}");
        assert_eq!(body["type"], "VanityTaken");
        let (status, body) = link_named(&h, &session.token, &bot.id, &server.id, "zrzur").await;
        assert_eq!(status, Status::BadRequest, "{body}");
        assert_eq!(body["type"], "VanityReserved");
        let (status, body) = link_named(&h, &session.token, &bot.id, &server.id, "support").await;
        assert_eq!(status, Status::BadRequest, "{body}");
        assert_eq!(body["type"], "VanityReserved");
        let (status, body) = link_named(&h, &session.token, &bot.id, &server.id, "a b").await;
        assert_eq!(status, Status::BadRequest, "{body}");
        // nothing was linked, and the other server keeps its link
        assert_eq!(h.db.fetch_bot(&bot.id).await.unwrap().official_server, None);
        assert_eq!(fetch_invite(&h, "taken-name").await, Status::Ok);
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

    /// After the server changed hands the former owner has no say over its link
    #[rocket::async_test]
    async fn a_former_owner_cannot_unlink_the_new_owners_server() {
        let h = TestHarness::new().await;
        let (_, session, owner) = h.new_user().await;
        let (bot, bot_user) = verified_bot(&h, &owner, "Valk").await;
        let server = owned_server(&h, &owner).await;
        join(&h, &server, &bot_user).await;
        let (status, body) = link(&h, &session.token, &bot.id, &server.id).await;
        assert_eq!(status, Status::Ok, "{body}");

        // a staff transfer: the server has a new owner, the bot link stays
        let (_, heir_session, heir) = h.new_user().await;
        h.db.update_server(
            &server.id,
            &PartialServer {
                owner: Some(heir.id.clone()),
                ..Default::default()
            },
            vec![],
        )
        .await
        .unwrap();

        // the heir's own verified bot is not blocked by the former owner's
        let (heir_bot, heir_bot_user) = verified_bot(&h, &heir, "Liro").await;
        join(&h, &server, &heir_bot_user).await;
        let (status, body) = link(&h, &heir_session.token, &heir_bot.id, &server.id).await;
        assert_eq!(status, Status::Ok, "{body}");

        // and the former owner unlinking their bot leaves the server's link alone
        let before = h.db.fetch_server(&server.id).await.unwrap().vanity_invite;
        assert!(before.is_some());
        assert_eq!(unlink(&h, &session.token, &bot.id).await, Status::NoContent);
        let after = h.db.fetch_server(&server.id).await.unwrap().vanity_invite;
        assert_eq!(after.map(|v| v.code), before.map(|v| v.code));
    }

    /// A link record that names another server's invite never deletes it
    #[rocket::async_test]
    async fn removing_a_link_never_deletes_an_invite_of_another_server() {
        let h = TestHarness::new().await;
        let (_, session, owner) = h.new_user().await;
        let mine = owned_server(&h, &owner).await;
        let (_, _, other) = h.new_user().await;
        let theirs = owned_server(&h, &other).await;
        let channel = theirs.channels[0].clone();
        h.db.insert_invite(&revolt_database::Invite::Server {
            code: "theirs".to_string(),
            server: theirs.id.clone(),
            creator: other.id.clone(),
            channel: channel.clone(),
            max_uses: None,
            uses: 0,
            expires: None,
            vanity: true,
        })
        .await
        .unwrap();
        // a stale record on my server that still names that code
        h.db.update_server(
            &mine.id,
            &PartialServer {
                vanity_invite: Some(v0::ServerVanityInvite {
                    code: "theirs".to_string(),
                    channel,
                    claimed_at: iso8601_timestamp::Timestamp::now_utc(),
                    below_level_since: None,
                    via: None,
                    notice_sent_at: None,
                }),
                ..Default::default()
            },
            vec![],
        )
        .await
        .unwrap();

        let response = h
            .client
            .delete(format!("/servers/{}/vanity", mine.id))
            .header(Header::new("x-session-token", session.token.clone()))
            .dispatch()
            .await;
        assert_eq!(response.status(), Status::NoContent);
        assert_eq!(fetch_invite(&h, "theirs").await, Status::Ok);
    }
}
