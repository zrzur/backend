use revolt_database::{util::reference::Reference, Database, User};
use revolt_models::v0::{PublicBot, PublicBotCreator};
use revolt_result::{create_error, Result};

use rocket::serde::json::Json;
use rocket::State;

/// # Fetch Public Bot
///
/// Fetch details of a public (or owned) bot by its id: its profile, the
/// permissions it asks for, whether it is verified, how many servers it is
/// in and, if its owner chose to show it, who made it.
#[openapi(tag = "Bots")]
#[get("/<target>/invite")]
pub async fn fetch_public_bot(
    db: &State<Database>,
    user: Option<User>,
    target: Reference<'_>,
) -> Result<Json<PublicBot>> {
    let bot = db.fetch_bot(target.id).await?;
    if !bot.public && user.is_none_or(|x| x.id != bot.owner) {
        return Err(create_error!(NotFound));
    }

    let bot_user = db.fetch_user(&bot.id).await?;
    // who made it is the owner's choice (`show_creator`, off by default)
    let creator = if bot.show_creator {
        db.fetch_user(&bot.owner)
            .await
            .ok()
            .map(|owner| PublicBotCreator {
                // the owner chose to be shown: their profile opens from here
                id: owner.id,
                username: owner.username,
                display_name: owner.display_name,
                // their face beside their name, as everywhere else
                avatar: owner.avatar.map(|file| file.id).unwrap_or_default(),
            })
    } else {
        None
    };
    let server_count = db.fetch_server_count(&bot.id).await.ok().map(|n| n as i64);
    // a verified bot's official server, by the link named after it
    let official_server_invite = revolt_database::official_server_invite(db, &bot).await;

    let mut public = bot.into_public_bot(bot_user);
    public.creator = creator;
    public.server_count = server_count;
    public.official_server_invite = official_server_invite;
    Ok(Json(public))
}

#[cfg(test)]
mod test {
    use crate::{rocket, util::test::TestHarness};
    use revolt_database::{Bot, PartialBot};
    use revolt_models::v0;

    #[rocket::async_test]
    async fn fetch_public() {
        let harness = TestHarness::new().await;
        let (_, _, user) = harness.new_user().await;

        let (mut bot, _) = Bot::create(&harness.db, TestHarness::rand_string(), &user, None)
            .await
            .expect("`Bot`");

        bot.update(
            &harness.db,
            PartialBot {
                public: Some(true),
                default_permissions: Some(1 << 22),
                ..Default::default()
            },
            vec![],
        )
        .await
        .unwrap();

        let bot_user = harness.db.fetch_user(&bot.id).await.expect("`User`");
        let response = harness
            .client
            .get(format!("/bots/{}/invite", bot.id))
            .dispatch()
            .await;

        let public_bot: v0::PublicBot = response.into_json().await.expect("`PublicBot`");
        let mut expected = bot.into_public_bot(bot_user);
        // the maker stays hidden until the owner turns on show_creator
        expected.server_count = Some(0);
        assert_eq!(public_bot, expected);
        // the add dialog needs these to ask for the right permissions
        assert_eq!(public_bot.default_permissions, Some(1 << 22));
        assert!(!public_bot.verified);
    }

    #[rocket::async_test]
    async fn a_shown_creator_comes_with_their_profile() {
        let harness = TestHarness::new().await;
        let (_, _, user) = harness.new_user().await;
        let (mut bot, _) = Bot::create(&harness.db, TestHarness::rand_string(), &user, None)
            .await
            .expect("`Bot`");
        bot.update(
            &harness.db,
            PartialBot {
                public: Some(true),
                show_creator: Some(true),
                ..Default::default()
            },
            vec![],
        )
        .await
        .unwrap();

        let response = harness
            .client
            .get(format!("/bots/{}/invite", bot.id))
            .dispatch()
            .await;
        let public_bot: v0::PublicBot = response.into_json().await.expect("`PublicBot`");
        let creator = public_bot.creator.expect("the owner chose to show it");
        // their id opens their profile from the bot's
        assert_eq!(creator.id, user.id);
        assert_eq!(creator.username, user.username);
    }
}
