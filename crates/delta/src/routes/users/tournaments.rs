use std::collections::HashMap;

use revolt_database::{
    strip_tournament_private, tournaments_on,
    util::{permissions::DatabasePermissionQuery, reference::Reference},
    Database, Server, User,
};
use revolt_models::v0::{self, Tournament, TournamentParticipant, TournamentStatus};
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
/// server you are in; never of a server with tournaments off or one
/// age-restricted for you), and nothing when the person shows their
/// profile to fewer people (their `profile` privacy setting). Outside the
/// server, the tournament shows as on Discover.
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

    let mut seen = Viewer {
        user: user.clone(),
        own: target.id == user.id,
        mature: revolt_database::util::age::may_open_mature(db, &user)
            .await
            .unwrap_or(false),
        servers: Default::default(),
        member_of: Default::default(),
    };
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
        let champion = tournament.champion.as_ref() == Some(&participant.id);
        let mvp = tournament.mvp.as_ref() == Some(&target.id);
        let Some((tournament, participant)) = seen.show(db, tournament, participant).await? else {
            continue;
        };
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
        let Some((tournament, participant)) = seen.show(db, tournament, participant).await? else {
            continue;
        };
        trophies.push(v0::TournamentProfileEntry {
            tournament: revolt_database::presented(tournament).await,
            participant,
            champion,
            mvp,
        });
    }
    Ok(Json(v0::TournamentProfile { entries, trophies }))
}

/// Who looks at a profile, and what they may see of its tournaments
struct Viewer {
    user: User,
    /// Their own profile
    own: bool,
    /// May open age-restricted servers
    mature: bool,
    /// The servers looked at, by id (None: gone)
    servers: HashMap<String, Option<Server>>,
    /// Whether the viewer is in a server, asked once per server
    member_of: HashMap<String, bool>,
}

impl Viewer {
    /// A tournament and an entry as this viewer may see them, or nothing:
    /// a server gone, with tournaments off or age-restricted for them, and
    /// a tournament not public of a server they are not in stay out. People
    /// outside the server get what Discover shows; the entry's invitations
    /// and who accepted the rules stay with its own people.
    async fn show(
        &mut self,
        db: &Database,
        mut tournament: Tournament,
        mut participant: TournamentParticipant,
    ) -> Result<Option<(Tournament, TournamentParticipant)>> {
        if !self.servers.contains_key(&tournament.server) {
            let server = db.fetch_server(&tournament.server).await.ok();
            self.servers.insert(tournament.server.clone(), server);
        }
        let Some(Some(server)) = self.servers.get(&tournament.server) else {
            return Ok(None);
        };
        if !tournaments_on(server) || (server.nsfw && !self.mature) {
            return Ok(None);
        }
        let member = match self.member_of.get(&tournament.server) {
            Some(member) => *member,
            None => {
                let member = db
                    .fetch_member(&tournament.server, &self.user.id)
                    .await
                    .is_ok();
                self.member_of.insert(tournament.server.clone(), member);
                member
            }
        };
        if !tournament.public && !member {
            return Ok(None);
        }
        participant.answers.clear();
        if !self.own {
            participant.invited.clear();
            participant.invited_substitutes.clear();
            participant.rules_accepted_by.clear();
        }
        if !member {
            strip_tournament_private(&mut tournament);
            if !self.own {
                participant.substitutes.clear();
            }
        }
        Ok(Some((tournament, participant)))
    }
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
