use revolt_database::{
    creator_is_active,
    util::{
        age::{may_see_personal_sections, owner_band},
        bridge::v0::ProfileViewer,
        permissions::DatabasePermissionQuery,
        reference::Reference,
    },
    Database, User,
};
use revolt_models::v0;
use revolt_permissions::{calculate_user_permissions, UserPermission};
use revolt_result::Result;
use rocket::{serde::json::Json, State};

/// # Fetch User Profile
///
/// Retrieve a user's profile data.
///
/// Will fail if you do not have permission to access the other user's profile.
/// Empty when the other user shows their profile to fewer people (their
/// `profile` privacy setting).
#[openapi(tag = "User Information")]
#[get("/<target>/profile")]
pub async fn profile(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
) -> Result<Json<v0::UserProfile>> {
    if user.id == target.id {
        let creator = creator_is_active(db, &user.id).await?;
        // what others see: shown, without hidden games
        let games = if user.bot.is_none() {
            super::connections::profile_games(db, &user.id, &user).await?
        } else {
            None
        };
        let connections = if user.bot.is_none() {
            super::connections_oauth::profile_connections(db, &user.id).await?
        } else {
            vec![]
        };
        return Ok(Json(v0::UserProfile {
            creator,
            games,
            connections,
            ..user
                .profile
                .unwrap_or_default()
                .for_viewer(ProfileViewer::Owner)
        }));
    }

    let target = target.as_user(db).await?;

    let mut query = DatabasePermissionQuery::new(db, &user).user(&target);
    calculate_user_permissions(&mut query)
        .await
        .throw_if_lacking_user_permission(UserPermission::ViewProfile)?;

    // kept to fewer people: nothing of the profile, every section hidden
    if !target.audience_includes(&target.effective_privacy(db).await.profile, &user.id) {
        return Ok(Json(v0::UserProfile {
            creator: false,
            content: None,
            background: None,
            links: vec![],
            interests: vec![],
            sections: Some(vec![]),
            hidden_sections: vec![],
            games: None,
            connections: vec![],
            private: true,
        }));
    }

    let band = owner_band(db, &target).await;
    let personal = may_see_personal_sections(band, false, target.is_friends_with(&user.id));
    // what a minor made or wears goes no further than their links do
    let creator = personal
        && target.bot.is_none()
        && target.shows_section("creations")
        && creator_is_active(db, &target.id).await?;
    // linked games follow the same rule as links: on a minor's profile, or
    // one of unknown age, friends only; never when the section is hidden
    // bots never get linked accounts: the services' data is not for third parties
    let games = if personal
        && user.bot.is_none()
        && target.bot.is_none()
        && target.shows_section("games")
    {
        super::connections::profile_games(db, &target.id, &user).await?
    } else {
        None
    };
    // Twitch, GitHub, Battle.net: the same rule, under their own section
    let connections =
        if personal && user.bot.is_none() && target.bot.is_none() && target.shows_section("connections")
        {
            super::connections_oauth::profile_connections(db, &target.id).await?
        } else {
            vec![]
        };
    Ok(Json(v0::UserProfile {
        creator,
        games,
        connections,
        ..target
            .profile
            .unwrap_or_default()
            .for_viewer(ProfileViewer::Other { personal })
    }))
}
