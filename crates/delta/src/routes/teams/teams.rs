use iso8601_timestamp::Timestamp;
use revolt_database::{
    announce_team, captain_plus, check_team_slots, create_team_chat, disband_team,
    events::client::EventV1, refresh_shown_tags, refuse_by_plan, team_limits, team_name_key,
    team_plan, Database, File, PartialChannel, Team, TeamMembership, User,
};
use revolt_models::v0::{self, FieldsTeam, TeamRecord, TeamRecruiting, TeamRole};
use revolt_config::PerkLimits;
use revolt_result::{create_error, Result};
use rocket::{serde::json::Json, State};
use rocket_empty::EmptyResponse;
use validator::Validate;

use super::validate::{
    check_colour, check_languages, check_list, check_name, check_region, check_tag, check_text,
    invalid,
};
use super::{person, require_role, teams_on};

/// Most games a team lists, and their length
const GAMES_MAX: usize = 5;
const GAME_LENGTH: usize = 48;

fn validation(error: &validator::ValidationErrors) -> revolt_result::Error {
    revolt_database::util::validation::validation_failed(error)
}

/// Refuse a logo the plan does not allow, too large (`team_logo_size`
/// bytes; 0 = no limit beyond the upload limit) or animated (the claimed
/// file is given back)
async fn check_logo(db: &Database, file: &File, limits: &PerkLimits) -> Result<()> {
    let max = limits.size("team_logo_size");
    let size = usize::try_from(file.size).unwrap_or(usize::MAX);
    if max > 0 && size > max {
        db.mark_attachment_as_deleted(&file.id).await.ok();
        let plus_max = revolt_config::config()
            .await
            .features
            .teams
            .limits(true)
            .size("team_logo_size");
        // only when Plus raises the limit (a team on Plus already has it)
        let plus_max = (plus_max == 0 || plus_max > max).then_some(plus_max);
        return Err(create_error!(TeamLogoTooLarge { max, plus_max }));
    }
    if file.is_animated() && !limits.flag("team_animated_logo") {
        db.mark_attachment_as_deleted(&file.id).await.ok();
        return Err(refuse_by_plan(
            "team_animated_logo",
            |l| l.flag("team_animated_logo"),
            invalid("logo", "animated"),
        )
        .await);
    }
    Ok(())
}

/// # Create Team
///
/// Create a team with you as its captain, and its group chat. You can be in
/// at most `teams_per_user` teams. Names are unique whatever the capitals;
/// tags may repeat.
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

    check_team_slots(db, &user.id).await?;
    let name = check_name(db, &data.name).await?;
    let tag = check_tag(db, &data.tag).await?;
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

    let now = Timestamp::now_utc();
    let id = ulid::Ulid::new().to_string();
    let plus = captain_plus(&user).await;
    let limits = team_limits(plus).await;
    let logo = match &data.logo {
        Some(logo) => {
            let file = File::use_team_logo(db, logo, &id, &user.id).await?;
            check_logo(db, &file, &limits).await?;
            Some(file)
        }
        None => None,
    };

    let mut team = Team {
        id: id.clone(),
        name_ci: team_name_key(&name),
        name,
        tag,
        logo,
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
        created_at: now,
        updated_at: now,
    };
    if let Err(error) = db.insert_team(&team).await {
        if let Some(logo) = &team.logo {
            db.mark_attachment_as_deleted(&logo.id).await.ok();
        }
        return Err(error);
    }

    db.save_team_membership(&TeamMembership::new(&id, &user.id, TeamRole::Captain))
        .await?;
    let chat = create_team_chat(db, &team).await?;
    team.chat = Some(chat.id().to_string());
    db.save_team(&team).await?;

    let view = team.clone().into_view(plus, &limits, true);
    EventV1::TeamUpdate(view.clone()).private(user.id.clone()).await;
    Ok(Json(view))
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
/// Captain only. The banner, the tag colour, an animated logo and more than
/// the free number of application questions need the captain's Plus
/// (`PlusRequired`).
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
    let (plus, limits) = team_plan(db, &team).await?;

    let old_name = team.name.clone();
    let old_tag = team.tag.clone();
    let mut released: Vec<String> = vec![];

    if let Some(name) = &data.name {
        let name = check_name(db, name).await?;
        team.name_ci = team_name_key(&name);
        team.name = name;
    }
    if let Some(tag) = &data.tag {
        team.tag = check_tag(db, tag).await?;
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
        if !limits.flag("team_banner") {
            return Err(refuse_by_plan(
                "team_banner",
                |l| l.flag("team_banner"),
                invalid("tag_colour", "plan"),
            )
            .await);
        }
        team.tag_colour = Some(check_colour(colour)?);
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
                return Err(refuse_by_plan(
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
            FieldsTeam::Description => team.description = None,
            FieldsTeam::Region => team.region = None,
        }
    }

    if let Some(logo) = &data.logo {
        let file = File::use_team_logo(db, logo, &team.id, &user.id).await?;
        check_logo(db, &file, &limits).await?;
        if let Some(old) = team.logo.replace(file) {
            released.push(old.id);
        }
    }
    if let Some(banner) = &data.banner {
        if !limits.flag("team_banner") {
            return Err(refuse_by_plan(
                "team_banner",
                |l| l.flag("team_banner"),
                invalid("banner", "plan"),
            )
            .await);
        }
        let file = File::use_team_banner(db, banner, &team.id, &user.id).await?;
        if let Some(old) = team.banner.replace(file) {
            released.push(old.id);
        }
    }

    team.updated_at = Timestamp::now_utc();
    db.save_team(&team).await?;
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
    if team.tag != old_tag {
        refresh_shown_tags(db, &team).await?;
    }
    announce_team(db, &team).await?;
    Ok(Json(team.into_view(plus, &limits, true)))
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
