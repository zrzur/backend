use revolt_database::{
    util::{permissions::DatabasePermissionQuery, reference::Reference},
    Database, User,
};
use revolt_models::v0::{self, TournamentStatus};
use revolt_permissions::{calculate_user_permissions, UserPermission};
use revolt_result::Result;
use rocket::{serde::json::Json, State};

/// Entries read for the trophies
const TROPHY_SCAN: i64 = 500;
const PAGE: i64 = 30;

/// # Fetch User Tournaments
///
/// Tournaments a person took part in, newest first, and the ones they
/// won. Only tournaments you could see yourself (public ones, or of a
/// server you are in), and nothing when the person shows their profile to
/// fewer people (their `profile` privacy setting).
#[openapi(tag = "User Information")]
#[get("/<target>/tournaments?<options..>")]
pub async fn tournaments(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
    options: v0::OptionsUserTournaments,
) -> Result<Json<v0::TournamentProfile>> {
    let empty = v0::TournamentProfile {
        entries: vec![],
        trophies: vec![],
    };
    if !revolt_database::tournaments_feature_on().await {
        return Ok(Json(empty));
    }
    let target = if target.id == "@me" || target.id == user.id {
        user.clone()
    } else {
        let target = target.as_user(db).await?;
        let mut query = DatabasePermissionQuery::new(db, &user).user(&target);
        calculate_user_permissions(&mut query)
            .await
            .throw_if_lacking_user_permission(UserPermission::ViewProfile)?;
        if !target.audience_includes(&target.effective_privacy(db).await.profile, &user.id) {
            return Ok(Json(empty));
        }
        target
    };

    // whether you are in a server, asked once per server
    let mut member_of: std::collections::HashMap<String, bool> = Default::default();
    let mut entries = vec![];
    let listed = db
        .fetch_tournament_entries_of_user(&target.id, options.after.as_deref(), options.limit.unwrap_or(PAGE).clamp(1, PAGE))
        .await?;
    // their tournaments in one read
    let tournaments = tournaments_of(db, &listed).await?;
    for participant in listed {
        let Some(tournament) = tournaments.get(&participant.tournament).cloned() else {
            continue;
        };
        if tournament.status == TournamentStatus::Draft {
            continue;
        }
        if !tournament.public {
            let member = match member_of.get(&tournament.server) {
                Some(member) => *member,
                None => {
                    let member = db.fetch_member(&tournament.server, &user.id).await.is_ok();
                    member_of.insert(tournament.server.clone(), member);
                    member
                }
            };
            if !member {
                continue;
            }
        }
        let champion = tournament.champion.as_ref() == Some(&participant.id);
        let mvp = tournament.mvp.as_ref() == Some(&target.id);
        let mut participant = participant;
        participant.answers.clear();
        entries.push(v0::TournamentProfileEntry {
            tournament: revolt_database::presented(tournament).await,
            participant,
            champion,
            mvp,
        });
    }

    let mut trophies = vec![];
    let scanned = db
        .fetch_tournament_entries_of_user(&target.id, None, TROPHY_SCAN)
        .await?;
    let tournaments = tournaments_of(db, &scanned).await?;
    for participant in scanned {
        let Some(tournament) = tournaments.get(&participant.tournament).cloned() else {
            continue;
        };
        let champion = tournament.champion.as_ref() == Some(&participant.id);
        let mvp = tournament.mvp.as_ref() == Some(&target.id);
        if !champion && !mvp {
            continue;
        }
        if !tournament.public {
            let member = match member_of.get(&tournament.server) {
                Some(member) => *member,
                None => {
                    let member = db.fetch_member(&tournament.server, &user.id).await.is_ok();
                    member_of.insert(tournament.server.clone(), member);
                    member
                }
            };
            if !member {
                continue;
            }
        }
        let mut participant = participant;
        participant.answers.clear();
        trophies.push(v0::TournamentProfileEntry {
            tournament: revolt_database::presented(tournament).await,
            participant,
            champion,
            mvp,
        });
    }
    Ok(Json(v0::TournamentProfile { entries, trophies }))
}

/// The tournaments of some entries, by id, in one read
async fn tournaments_of(
    db: &Database,
    entries: &[revolt_models::v0::TournamentParticipant],
) -> revolt_result::Result<std::collections::HashMap<String, revolt_models::v0::Tournament>> {
    let mut ids: Vec<String> = entries.iter().map(|p| p.tournament.clone()).collect();
    ids.sort();
    ids.dedup();
    Ok(db
        .fetch_tournaments_by_ids(&ids)
        .await?
        .into_iter()
        .map(|t| (t.id.clone(), t))
        .collect())
}
