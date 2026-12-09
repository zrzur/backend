use revolt_database::{
    teams_view, util::permissions::DatabasePermissionQuery, util::reference::Reference, Database,
    TeamDiscoverQuery, User,
};
use revolt_models::v0;
use revolt_permissions::{calculate_user_permissions, UserPermission};
use revolt_result::{create_error, Result};
use rocket::{serde::json::Json, State};

use super::teams_on;

/// # Fetch User's Teams
///
/// The teams a person is in, with their role in each. Follows their
/// profile privacy: empty when you may not see their profile.
#[openapi(tag = "Teams")]
#[get("/<target>/teams")]
pub async fn user_teams(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
) -> Result<Json<v0::UserTeams>> {
    teams_on().await?;
    let target = if target.id == "@me" || target.id == user.id {
        user.clone()
    } else {
        let target = target.as_user(db).await?;
        let mut query = DatabasePermissionQuery::new(db, &user).user(&target);
        let can_see = calculate_user_permissions(&mut query)
            .await
            .has_user_permission(UserPermission::ViewProfile)
            && target.audience_includes(&target.effective_privacy(db).await.profile, &user.id);
        if !can_see {
            return Ok(Json(v0::UserTeams {
                teams: vec![],
                memberships: vec![],
            }));
        }
        target
    };

    let memberships = db.fetch_user_team_memberships(&target.id).await?;
    let ids: Vec<String> = memberships.iter().map(|m| m.id.team.clone()).collect();
    let mine: Vec<String> = if target.id == user.id {
        ids.clone()
    } else {
        db.fetch_user_team_memberships(&user.id)
            .await?
            .into_iter()
            .map(|m| m.id.team)
            .collect()
    };
    let teams = teams_view(db, db.fetch_teams(&ids).await?, &mine).await?;
    Ok(Json(v0::UserTeams {
        teams,
        memberships: memberships.into_iter().map(Into::into).collect(),
    }))
}

/// Most teams `GET /servers/<id>/teams` lists
const SERVER_TEAMS_MAX: i64 = 100;

/// # Fetch Server Teams
///
/// The teams whose home is this server, most members first (at most 100).
/// Members of the server only (bots too); `NotFound` for anyone else.
#[openapi(tag = "Teams")]
#[get("/<target>/teams")]
pub async fn server_teams(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
) -> Result<Json<Vec<v0::Team>>> {
    teams_on().await?;
    let server = target.as_server(db).await?;
    db.fetch_member(&server.id, &user.id)
        .await
        .map_err(|_| create_error!(NotFound))?;
    let teams = db.fetch_server_teams(&server.id, SERVER_TEAMS_MAX).await?;
    let mine: Vec<String> = db
        .fetch_user_team_memberships(&user.id)
        .await?
        .into_iter()
        .map(|m| m.id.team)
        .collect();
    Ok(Json(teams_view(db, teams, &mine).await?))
}

/// # Discover Teams
///
/// Teams recruiting now, newest first, filtered by game, region and
/// language. `featured` marks the ones to highlight (the captain's Plus).
/// Public, like the rest of Discover.
#[openapi(tag = "Teams")]
#[get("/teams?<options..>")]
pub async fn discover(
    db: &State<Database>,
    user: Option<User>,
    options: v0::OptionsDiscoverTeams,
) -> Result<Json<v0::DiscoverTeams>> {
    teams_on().await?;
    let limit = options.limit.unwrap_or(20).clamp(1, 50);
    let clean = |value: Option<String>| value.map(|v| v.trim().to_string()).filter(|v| !v.is_empty());
    let mut teams = db
        .fetch_discover_teams(&TeamDiscoverQuery {
            game: clean(options.game),
            region: clean(options.region),
            language: clean(options.language),
            after: clean(options.after),
            limit: limit + 1,
        })
        .await?;
    let more = teams.len() as i64 > limit;
    teams.truncate(limit as usize);
    let next = if more { teams.last().map(|t| t.id.clone()) } else { None };
    let mine: Vec<String> = match &user {
        Some(user) => db
            .fetch_user_team_memberships(&user.id)
            .await?
            .into_iter()
            .map(|m| m.id.team)
            .collect(),
        None => vec![],
    };
    Ok(Json(v0::DiscoverTeams {
        teams: teams_view(db, teams, &mine).await?,
        next,
    }))
}
