use iso8601_timestamp::Timestamp;
use revolt_database::{
    announce_team, check_team_slots, create_team_chat, disband_team, events::client::EventV1,
    refresh_team_tags, refuse_by_level, save_team_changes, team_level_required, team_name_key,
    team_plan, team_slots, with_home, Database,
    File, PartialChannel, Team, TeamMembership, User,
};
use revolt_models::v0::{self, FieldsTeam, TeamRecord, TeamRecruiting, TeamRole, TEAM_BADGES};
use revolt_config::PerkLimits;
use revolt_result::{create_error, Result};
use rocket::{serde::json::Json, State};
use rocket_empty::EmptyResponse;
use validator::Validate;

use super::validate::{
    check_colour, check_crest, check_languages, check_list, check_name, check_region, check_tag, check_text,
    invalid,
};
use super::{person, require_role, teams_on};

/// Most games a team lists, and their length
const GAMES_MAX: usize = 5;
const GAME_LENGTH: usize = 48;

fn validation(error: &validator::ValidationErrors) -> revolt_result::Error {
    revolt_database::util::validation::validation_failed(error)
}

/// A logo size limit lets this file in (0 = no limit beyond the upload
/// limit)
fn logo_fits(limits: &PerkLimits, size: usize) -> bool {
    let max = limits.size("team_logo_size");
    max == 0 || size <= max
}

/// Refuse a logo the level does not allow, too large (`team_logo_size`
/// bytes) or animated (the claimed file is given back)
async fn check_logo(db: &Database, file: &File, limits: &PerkLimits) -> Result<()> {
    let max = limits.size("team_logo_size");
    let size = usize::try_from(file.size).unwrap_or(usize::MAX);
    if !logo_fits(limits, size) {
        db.mark_attachment_as_deleted(&file.id).await.ok();
        // the lowest level that would take it, and its limit
        let teams = revolt_config::config().await.features.teams;
        let level = teams.level_allowing(|l| logo_fits(l, size));
        let level_max = level.map(|level| teams.limits_at(level).size("team_logo_size"));
        return Err(create_error!(TeamLogoTooLarge {
            max,
            level,
            level_max
        }));
    }
    if file.is_animated() && !limits.flag("team_animated_logo") {
        db.mark_attachment_as_deleted(&file.id).await.ok();
        return Err(refuse_by_level(
            "team_animated_logo",
            |l| l.flag("team_animated_logo"),
            invalid("logo", "animated"),
        )
        .await);
    }
    Ok(())
}

/// The server a team is made for (owner, 2026-12-10): one you own, with no
/// team yet. A server you are not in stays hidden (`NotFound`); one you are
/// in but do not own is `NotOwner`, whoever you are; one with a team
/// already is `TeamConflict { reason: "server_has_team" }`.
async fn check_team_server(db: &Database, server: &str, user: &str) -> Result<String> {
    let found = db
        .fetch_server(server)
        .await
        .map_err(|_| create_error!(NotFound))?;
    if found.owner != user {
        db.fetch_member(server, user)
            .await
            .map_err(|_| create_error!(NotFound))?;
        return Err(create_error!(NotOwner));
    }
    if !db.fetch_server_teams(server, 1).await?.is_empty() {
        return Err(server_has_team());
    }
    Ok(server.to_string())
}

fn server_has_team() -> revolt_result::Error {
    create_error!(TeamConflict {
        reason: "server_has_team".to_string()
    })
}

/// # Create Team
///
/// Create a team with you as its captain, and its group chat. `server` is
/// the team's home: a server you own, which has no team yet (one team per
/// server; the server's owner is always its captain). You can be in at most
/// `teams_per_user` teams. Names are unique whatever the capitals; tags may
/// repeat. `crest` (shape, symbol, colour from the fixed lists) is free.
#[openapi(tag = "Teams")]
#[post("/", data = "<data>")]
pub async fn create(
    db: &State<Database>,
    user: User,
    data: Json<v0::DataCreateTeam>,
) -> Result<Json<v0::Team>> {
    teams_on().await?;
    person(&user)?;
    revolt_database::Account::assert_confirmed(db, &user.id).await?;
    let data = data.into_inner();
    data.validate().map_err(|e| validation(&e))?;
    let server = check_team_server(db, &data.server, &user.id).await?;
    let crest = data.crest.as_ref().map(check_crest).transpose()?;

    check_team_slots(db, &user.id).await?;
    let owner = revolt_database::is_platform_owner(db, &user.id).await;
    let name = check_name(db, &data.name, owner).await?;
    let tag = check_tag(db, &data.tag, owner).await?;
    let description = match &data.description {
        Some(text) => check_text(db, "description", text, 500).await?,
        None => None,
    };
    let games = check_list(db, "games", &data.games, GAMES_MAX, GAME_LENGTH).await?;
    let languages = check_languages(&data.languages)?;
    let region = match &data.region {
        Some(region) => check_region(region)?,
        None => None,
    };

    // a new team takes its home server's level from the start
    let home_level = revolt_database::home_level_of(db, &server).await;
    let now = Timestamp::now_utc();
    let id = ulid::Ulid::new().to_string();
    let mut team = Team {
        id: id.clone(),
        name_ci: team_name_key(&name),
        name,
        tag,
        tag_badge: None,
        logo: None,
        crest,
        server: Some(server),
        banner: None,
        tag_colour: None,
        description,
        games,
        region,
        languages,
        captain: user.id.clone(),
        recruiting: TeamRecruiting::default(),
        record: TeamRecord::default(),
        trophies: vec![],
        member_count: 1,
        chat: None,
        wings: None,
        tag_level: None,
        home_level: Some(home_level),
        created_at: now,
        updated_at: now,
    };
    // a new team has no Wings yet
    let plan = team_plan(&team).await;
    team.logo = match &data.logo {
        Some(logo) => {
            let file = File::use_team_logo(db, logo, &id, &user.id).await?;
            check_logo(db, &file, &plan.limits).await?;
            Some(file)
        }
        None => None,
    };

    if let Err(error) = db.insert_team(&team).await {
        if let Some(logo) = &team.logo {
            db.mark_attachment_as_deleted(&logo.id).await.ok();
        }
        return Err(error);
    }

    db.save_team_membership(&TeamMembership::new(&id, &user.id, TeamRole::Captain))
        .await?;
    // two teams made at once may both have passed the slots check: counted
    // again with this membership, the team over the limit is taken back
    if let Err(error) = team_slots(db, &user.id, 1).await {
        db.delete_team_membership(&id, &user.id).await?;
        db.delete_team(&id).await?;
        if let Some(logo) = &team.logo {
            db.mark_attachment_as_deleted(&logo.id).await.ok();
        }
        return Err(error);
    }
    // two teams made for one server at once: the older one stays
    let rivals = db.fetch_server_teams(&data.server, 10).await?;
    if rivals.iter().any(|other| other.id < id) {
        db.delete_team_membership(&id, &user.id).await?;
        db.delete_team(&id).await?;
        if let Some(logo) = &team.logo {
            db.mark_attachment_as_deleted(&logo.id).await.ok();
        }
        return Err(server_has_team());
    }
    let chat = create_team_chat(db, &team).await?;
    team.chat = Some(chat.id().to_string());
    db.save_team(&team).await?;

    let view = with_home(db, team.clone().into_view(&plan, true)).await;
    EventV1::TeamUpdate(view.clone()).private(user.id.clone()).await;
    Ok(Json(view))
}

/// # Fetch Team Perks
///
/// The team's Wings level, the Wings that count and every limit it has
/// there, by key (the same as the team's `perks`), plus `levels`: every
/// level with the Wings it needs and its limits (one level: 2 Wings unlock
/// every team feature). While the store is closed every team has the top
/// level. Anyone signed in.
#[openapi(tag = "Teams")]
#[get("/<target>/perks")]
pub async fn perks(db: &State<Database>, _user: User, target: &str) -> Result<Json<v0::TeamPerks>> {
    teams_on().await?;
    let team = db.fetch_team(target).await?;
    let mut perks = team_plan(&team).await.perks();
    perks.levels = revolt_database::team_level_table().await;
    Ok(Json(perks))
}

/// # Fetch Team
///
/// A team's page: name, tag, logo, members count, record, trophies and its
/// limits (`perks`). Anyone signed in, bots too; `chat` only for members.
#[openapi(tag = "Teams")]
#[get("/<target>")]
pub async fn fetch(db: &State<Database>, user: User, target: &str) -> Result<Json<v0::Team>> {
    teams_on().await?;
    let team = db.fetch_team(target).await?;
    Ok(Json(team.view_for(db, Some(&user.id)).await?))
}

/// # Edit Team
///
/// Captain only. The badge, the tag colour, the banner, an animated logo and
/// more application questions need the team's Wings level
/// (`LevelRequired`). A team belongs to its server: `server` cannot change
/// (`TeamConflict { reason: "team_server_fixed" }`). Only a team whose
/// server was deleted before deletions ended their teams sets a new one, a
/// server you own with no team, and it must do that first: anything else
/// answers `TeamConflict { reason: "home_required" }`. `crest` is free.
#[openapi(tag = "Teams")]
#[patch("/<target>", data = "<data>")]
pub async fn edit(
    db: &State<Database>,
    user: User,
    target: &str,
    data: Json<v0::DataEditTeam>,
) -> Result<Json<v0::Team>> {
    teams_on().await?;
    person(&user)?;
    let data = data.into_inner();
    data.validate().map_err(|e| validation(&e))?;
    let mut team = db.fetch_team(target).await?;
    require_role(db, &team, &user.id, TeamRole::Captain).await?;
    let before = team.clone();
    let plan = team_plan(&team).await;
    let limits = &plan.limits;

    // a team is always tied to a server (owner, 2026-12-10): a team whose
    // home was deleted (or made before homes) picks one before anything else
    let homed = revolt_database::has_home(db, &team).await;
    if data.server.is_none() && !homed {
        return Err(create_error!(TeamConflict {
            reason: "home_required".to_string()
        }));
    }

    let old_name = team.name.clone();
    let old_look = (team.tag.clone(), team.tag_badge.clone(), team.tag_colour.clone());
    let old_home_level = team.home_level;
    let mut released: Vec<String> = vec![];

    let owner = revolt_database::is_platform_owner(db, &user.id).await;
    if let Some(name) = &data.name {
        let name = check_name(db, name, owner).await?;
        team.name_ci = team_name_key(&name);
        team.name = name;
    }
    if let Some(tag) = &data.tag {
        team.tag = check_tag(db, tag, owner).await?;
    }
    if let Some(text) = &data.description {
        team.description = check_text(db, "description", text, 500).await?;
    }
    if let Some(games) = &data.games {
        team.games = check_list(db, "games", games, GAMES_MAX, GAME_LENGTH).await?;
    }
    if let Some(languages) = &data.languages {
        team.languages = check_languages(languages)?;
    }
    if let Some(region) = &data.region {
        team.region = check_region(region)?;
    }
    if let Some(colour) = &data.tag_colour {
        if !limits.flag("team_tag_colour") {
            return Err(team_level_required("team_tag_colour", |l| l.flag("team_tag_colour")).await);
        }
        team.tag_colour = Some(check_colour(colour)?);
    }
    if let Some(badge) = &data.tag_badge {
        if !limits.flag("team_tag") {
            return Err(team_level_required("team_tag", |l| l.flag("team_tag")).await);
        }
        if !TEAM_BADGES.contains(&badge.as_str()) {
            return Err(invalid("tag_badge", "unknown"));
        }
        team.tag_badge = Some(badge.clone());
    }
    if let Some(server) = data.server.as_ref().filter(|s| team.server.as_ref() != Some(*s) || !homed) {
        if homed {
            return Err(create_error!(TeamConflict {
                reason: "team_server_fixed".to_string()
            }));
        }
        let home = check_team_server(db, server, &user.id).await?;
        // the team takes its new home's level (written on its own: the
        // level is never part of an edit)
        let home_level = revolt_database::home_level_of(db, &home).await;
        if team.home_level != Some(home_level) {
            db.set_team_home_level(&team.id, home_level).await?;
            team.home_level = Some(home_level);
        }
        team.server = Some(home);
    }
    if let Some(crest) = &data.crest {
        team.crest = Some(check_crest(crest)?);
    }
    if let Some(recruiting) = &data.recruiting {
        if let Some(games) = &recruiting.games {
            team.recruiting.games =
                check_list(db, "recruiting.games", games, GAMES_MAX, GAME_LENGTH).await?;
        }
        if let Some(note) = &recruiting.note {
            team.recruiting.note = check_text(db, "recruiting.note", note, 200).await?;
        }
        if let Some(questions) = &recruiting.questions {
            let mut list = vec![];
            for question in questions {
                if let Some(question) =
                    check_text(db, "recruiting.questions", question, 100).await?
                {
                    list.push(question);
                }
            }
            let max = limits.size("team_questions");
            if list.len() > max {
                let wanted = list.len();
                return Err(refuse_by_level(
                    "team_questions",
                    |l| l.size("team_questions") >= wanted,
                    invalid("recruiting.questions", "too_many"),
                )
                .await);
            }
            team.recruiting.questions = list;
        }
        if let Some(open) = recruiting.open {
            team.recruiting.open = open;
        }
    }

    for field in &data.remove {
        match field {
            FieldsTeam::Logo => {
                if let Some(logo) = team.logo.take() {
                    released.push(logo.id);
                }
            }
            FieldsTeam::Banner => {
                if let Some(banner) = team.banner.take() {
                    released.push(banner.id);
                }
            }
            FieldsTeam::TagColour => team.tag_colour = None,
            FieldsTeam::TagBadge => team.tag_badge = None,
            FieldsTeam::Description => team.description = None,
            FieldsTeam::Region => team.region = None,
            FieldsTeam::Crest => team.crest = None,
        }
    }

    // refused before any upload is claimed, so a refusal leaves no file
    // tied to the team
    if data.banner.is_some() && !limits.flag("team_banner") {
        return Err(team_level_required("team_banner", |l| l.flag("team_banner")).await);
    }
    if let Some(logo) = &data.logo {
        let file = File::use_team_logo(db, logo, &team.id, &user.id).await?;
        check_logo(db, &file, limits).await?;
        if let Some(old) = team.logo.replace(file) {
            released.push(old.id);
        }
    }
    if let Some(banner) = &data.banner {
        let file = File::use_team_banner(db, banner, &team.id, &user.id).await?;
        if let Some(old) = team.banner.replace(file) {
            released.push(old.id);
        }
    }

    team.updated_at = Timestamp::now_utc();
    // only what this edit changed: the Wings state and member count stay as
    // they are now, whatever this copy of the team says
    save_team_changes(db, &before, &team).await?;
    let team = db.fetch_team(&team.id).await?;
    for id in released {
        db.mark_attachment_as_deleted(&id).await.ok();
    }

    if team.name != old_name {
        if let Some(chat) = &team.chat {
            if let Ok(mut channel) = db.fetch_channel(chat).await {
                channel
                    .update(
                        db,
                        PartialChannel {
                            name: Some(team.name.clone()),
                            ..Default::default()
                        },
                        vec![],
                    )
                    .await
                    .ok();
            }
        }
    }
    // a new look, or a new home with another level: the worn tags follow
    if (team.tag.clone(), team.tag_badge.clone(), team.tag_colour.clone()) != old_look
        || team.home_level != old_home_level
    {
        refresh_team_tags(db, &team).await?;
    }
    announce_team(db, &team).await?;
    let plan = team_plan(&team).await;
    Ok(Json(with_home(db, team.into_view(&plan, true)).await))
}

/// # Disband Team
///
/// Captain only; send the team's name to confirm. The team chat, every
/// member's tag and the pending requests go with it.
#[openapi(tag = "Teams")]
#[delete("/<target>", data = "<data>")]
pub async fn disband(
    db: &State<Database>,
    user: User,
    target: &str,
    data: Json<v0::DataDeleteTeam>,
) -> Result<EmptyResponse> {
    teams_on().await?;
    person(&user)?;
    let team = db.fetch_team(target).await?;
    require_role(db, &team, &user.id, TeamRole::Captain).await?;
    if team_name_key(&data.name) != team.name_ci {
        return Err(create_error!(TeamConflict {
            reason: "confirm_name".to_string()
        }));
    }
    disband_team(db, &team).await?;
    Ok(EmptyResponse)
}
