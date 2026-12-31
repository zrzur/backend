use iso8601_timestamp::Timestamp;
use revolt_database::{
    announce_request, check_team_room, check_team_slots, join_team, push_team_request, send_team_invite,
    team_leader_ids, teams_view, Database, RatelimitClaim, RatelimitEvent, RatelimitEventType,
    RelationshipStatus, Team, TeamPush, TeamRequest, User,
    AMQP, PACE_DAY,
};
use revolt_models::v0::{self, TeamRequestKind, TeamRequestStatus, TeamRole};
use revolt_result::{create_error, Result};
use rocket::{serde::json::Json, State};
use rocket_empty::EmptyResponse;

use super::validate::{check_text, invalid};
use super::{person, require_role, teams_on};

/// Invites one person sends in a day, over all their teams
const INVITES_A_DAY: usize = 50;

fn conflict(reason: &str) -> revolt_result::Error {
    create_error!(TeamConflict {
        reason: reason.to_string()
    })
}

/// Refuse when either person blocked the other
pub(crate) fn refuse_blocked(user: &User, other: &str) -> Result<()> {
    match user.relationship_with(other) {
        RelationshipStatus::Blocked => Err(create_error!(Blocked)),
        RelationshipStatus::BlockedOther => Err(create_error!(BlockedByOther)),
        _ => Ok(()),
    }
}

/// No open request of this kind yet, and none refused in the last 7 days
async fn check_no_recent(
    db: &Database,
    team: &str,
    user: &str,
    kind: TeamRequestKind,
) -> Result<()> {
    if let Some(last) = db.fetch_latest_team_request(team, user, kind).await? {
        let now = Timestamp::now_utc();
        if last.is_open(now) {
            return Err(conflict("pending"));
        }
        if last.blocks_again(now) {
            return Err(conflict("refused_recently"));
        }
    }
    Ok(())
}

fn new_request(
    team: &Team,
    user: &str,
    kind: TeamRequestKind,
    by: &str,
    message: Option<String>,
    answers: Vec<String>,
) -> TeamRequest {
    TeamRequest {
        id: ulid::Ulid::new().to_string(),
        team: team.id.clone(),
        user: user.to_string(),
        kind,
        by: by.to_string(),
        message,
        answers,
        status: TeamRequestStatus::Pending,
        reason: None,
        created_at: Timestamp::now_utc(),
        decided_at: None,
    }
}

/// A pending request that has not run out, or why not
fn open_request(request: &TeamRequest) -> Result<()> {
    if request.status != TeamRequestStatus::Pending {
        return Err(conflict("not_pending"));
    }
    if !request.is_open(Timestamp::now_utc()) {
        return Err(conflict("expired"));
    }
    Ok(())
}

/// Move a request on; someone deciding at the same moment wins once
async fn decide(
    db: &Database,
    request: &mut TeamRequest,
    to: TeamRequestStatus,
    reason: Option<String>,
) -> Result<()> {
    let now = Timestamp::now_utc();
    if !db
        .decide_team_request(&request.id, to.clone(), reason.clone(), now)
        .await?
    {
        return Err(conflict("not_pending"));
    }
    request.status = to;
    request.decided_at = Some(now);
    if reason.is_some() {
        request.reason = reason;
    }
    announce_request(db, request).await
}

/// Join after the request was accepted. When joining fails (the team
/// filled up, the person reached their team limit, a block) the request is
/// put back as it was, so it is not left "accepted" for someone who never
/// joined; when they are in the team already it is withdrawn.
async fn join_accepted(
    db: &Database,
    team: &Team,
    joiner: &User,
    by: &str,
    before: &TeamRequest,
) -> Result<revolt_database::TeamMembership> {
    match join_team(db, team, joiner, by).await {
        Ok(membership) => Ok(membership),
        Err(error) => {
            let mut back = before.clone();
            let member = matches!(
                &error.error_type,
                revolt_result::ErrorType::TeamConflict { reason } if reason == "already_member"
            );
            if member {
                back.status = TeamRequestStatus::Withdrawn;
                back.decided_at = Some(Timestamp::now_utc());
            }
            db.save_team_request(&back).await?;
            announce_request(db, &back).await?;
            Err(error)
        }
    }
}

async fn optional_text(
    db: &Database,
    field: &str,
    text: &Option<String>,
    max: usize,
) -> Result<Option<String>> {
    match text {
        Some(text) => check_text(db, field, text, max).await,
        None => Ok(None),
    }
}

/// # Invite to Team
///
/// Captain or co-captain: invite a person. Refused while an invite to them
/// is open, for 7 days after they declined one, when either of you blocked
/// the other, or when the team is full. At most 50 invites a day per person
/// (`too_many_invites`).
#[openapi(tag = "Teams")]
#[post("/<target>/invites", data = "<data>")]
pub async fn invite(
    db: &State<Database>,
    amqp: &State<AMQP>,
    user: User,
    target: &str,
    data: Json<v0::DataTeamInvite>,
) -> Result<Json<v0::TeamRequest>> {
    teams_on().await?;
    person(&user)?;
    let data = data.into_inner();
    let team = db.fetch_team(target).await?;
    require_role(db, &team, &user.id, TeamRole::CoCaptain).await?;
    let invited = db.fetch_user(&data.user).await?;
    if invited.bot.is_some() {
        return Err(create_error!(IsBot));
    }
    if invited.id == user.id || db.fetch_team_membership(&team.id, &invited.id).await.is_ok() {
        return Err(conflict("already_member"));
    }
    refuse_blocked(&user, &invited.id)?;
    check_no_recent(db, &team.id, &invited.id, TeamRequestKind::Invite).await?;
    check_team_room(db, &team).await?;
    let message = optional_text(db, "message", &data.message, 300).await?;

    // the invited person gets a message from Zrzur itself: one person sends
    // only so many a day, over all their teams
    let claim = RatelimitEvent::claim(
        db,
        &user.id,
        RatelimitEventType::TeamInvite,
        &[(PACE_DAY, INVITES_A_DAY)],
    )
    .await?;
    if matches!(claim, RatelimitClaim::Over { .. }) {
        return Err(conflict("too_many_invites"));
    }

    let request = new_request(&team, &invited.id, TeamRequestKind::Invite, &user.id, message, vec![]);
    db.save_team_request(&request).await?;
    announce_request(db, &request).await?;
    // a message from Zrzur that stays in their messages (with its push)
    send_team_invite(db, amqp, &invited, &team, &user).await;
    Ok(Json(request.into()))
}

/// # Apply to Team
///
/// Ask to join a team that is recruiting, with a short message and answers
/// to its questions (one per question, in order). Refused while an
/// application is open, for 7 days after one was refused, when you and the
/// captain or a co-captain blocked each other, or when you are already in
/// `teams_per_user` teams.
#[openapi(tag = "Teams")]
#[post("/<target>/apply", data = "<data>")]
pub async fn apply(
    db: &State<Database>,
    user: User,
    target: &str,
    data: Json<v0::DataTeamApply>,
) -> Result<Json<v0::TeamRequest>> {
    teams_on().await?;
    person(&user)?;
    let data = data.into_inner();
    let team = db.fetch_team(target).await?;
    if db.fetch_team_membership(&team.id, &user.id).await.is_ok() {
        return Err(conflict("already_member"));
    }
    if !team.recruiting.open {
        return Err(conflict("not_recruiting"));
    }
    for leader in team_leader_ids(db, &team.id).await? {
        refuse_blocked(&user, &leader)?;
    }
    check_no_recent(db, &team.id, &user.id, TeamRequestKind::Application).await?;
    check_team_slots(db, &user.id).await?;

    if data.answers.len() != team.recruiting.questions.len() {
        return Err(invalid("answers", "count"));
    }
    let mut answers = Vec::with_capacity(data.answers.len());
    for answer in &data.answers {
        answers.push(
            check_text(db, "answers", answer, 300)
                .await?
                .ok_or_else(|| invalid("answers", "empty"))?,
        );
    }
    let message = optional_text(db, "message", &data.message, 300).await?;

    let request = new_request(
        &team,
        &user.id,
        TeamRequestKind::Application,
        &user.id,
        message,
        answers,
    );
    db.save_team_request(&request).await?;
    announce_request(db, &request).await?;
    Ok(Json(request.into()))
}

/// Requests with their teams and people, for `viewer`
async fn request_list(
    db: &Database,
    viewer: &User,
    requests: Vec<TeamRequest>,
) -> Result<v0::TeamRequestList> {
    let mut team_ids: Vec<String> = requests.iter().map(|r| r.team.clone()).collect();
    team_ids.sort();
    team_ids.dedup();
    let mut user_ids: Vec<String> = requests
        .iter()
        .flat_map(|r| [r.user.clone(), r.by.clone()])
        .collect();
    user_ids.sort();
    user_ids.dedup();
    let member_of: Vec<String> = db
        .fetch_user_team_memberships(&viewer.id)
        .await?
        .into_iter()
        .map(|m| m.id.team)
        .collect();
    let teams = teams_view(db, db.fetch_teams(&team_ids).await?, &member_of).await?;
    let mut users = Vec::with_capacity(user_ids.len());
    for user in db.fetch_users(&user_ids).await? {
        users.push(user.into(db, Some(viewer)).await);
    }
    Ok(v0::TeamRequestList {
        requests: requests.into_iter().map(Into::into).collect(),
        teams,
        users,
    })
}

fn parse_status(status: Option<&str>) -> Result<TeamRequestStatus> {
    Ok(match status.unwrap_or("Pending") {
        "Pending" => TeamRequestStatus::Pending,
        "Accepted" => TeamRequestStatus::Accepted,
        "Refused" => TeamRequestStatus::Refused,
        "Withdrawn" => TeamRequestStatus::Withdrawn,
        _ => return Err(invalid("status", "unknown")),
    })
}

/// # Fetch Team Requests
///
/// Captain or co-captain: the team's invites and applications (pending by
/// default; pending ones that ran out are left out).
#[openapi(tag = "Teams")]
#[get("/<target>/requests?<options..>")]
pub async fn list(
    db: &State<Database>,
    user: User,
    target: &str,
    options: v0::OptionsTeamRequests,
) -> Result<Json<v0::TeamRequestList>> {
    teams_on().await?;
    person(&user)?;
    let team = db.fetch_team(target).await?;
    require_role(db, &team, &user.id, TeamRole::CoCaptain).await?;
    let status = parse_status(options.status.as_deref())?;
    let now = Timestamp::now_utc();
    let requests: Vec<TeamRequest> = db
        .fetch_team_requests(&team.id, status.clone())
        .await?
        .into_iter()
        .filter(|r| status != TeamRequestStatus::Pending || r.is_open(now))
        .collect();
    Ok(Json(request_list(db, &user, requests).await?))
}

/// The request of this team, or `NotFound`
async fn team_request(db: &Database, team: &Team, id: &str) -> Result<TeamRequest> {
    let request = db.fetch_team_request(id).await?;
    if request.team != team.id {
        return Err(create_error!(NotFound));
    }
    Ok(request)
}

/// # Accept Application
///
/// Captain or co-captain: let an applicant in.
#[openapi(tag = "Teams")]
#[post("/<target>/requests/<request>/accept")]
pub async fn accept(
    db: &State<Database>,
    amqp: &State<AMQP>,
    user: User,
    target: &str,
    request: &str,
) -> Result<Json<v0::TeamMember>> {
    teams_on().await?;
    person(&user)?;
    let team = db.fetch_team(target).await?;
    require_role(db, &team, &user.id, TeamRole::CoCaptain).await?;
    let mut request = team_request(db, &team, request).await?;
    if request.kind != TeamRequestKind::Application {
        return Err(conflict("not_an_application"));
    }
    open_request(&request)?;
    let applicant = db.fetch_user(&request.user).await?;
    check_team_slots(db, &applicant.id).await?;
    check_team_room(db, &team).await?;
    let before = request.clone();
    decide(db, &mut request, TeamRequestStatus::Accepted, None).await?;
    let membership = join_accepted(db, &team, &applicant, &user.id, &before).await?;
    push_team_request(amqp, &applicant, &team, TeamPush::Accepted).await;
    Ok(Json(membership.into()))
}

/// # Refuse Application
///
/// Captain or co-captain: refuse an applicant, with a reason they see. They
/// can apply again after 7 days.
#[openapi(tag = "Teams")]
#[post("/<target>/requests/<request>/refuse", data = "<data>")]
pub async fn refuse(
    db: &State<Database>,
    amqp: &State<AMQP>,
    user: User,
    target: &str,
    request: &str,
    data: Option<Json<v0::DataTeamRefuse>>,
) -> Result<Json<v0::TeamRequest>> {
    teams_on().await?;
    person(&user)?;
    let team = db.fetch_team(target).await?;
    require_role(db, &team, &user.id, TeamRole::CoCaptain).await?;
    let mut request = team_request(db, &team, request).await?;
    if request.kind != TeamRequestKind::Application {
        return Err(conflict("not_an_application"));
    }
    open_request(&request)?;
    let reason = match data.and_then(|d| d.into_inner().reason) {
        Some(reason) => check_text(db, "reason", &reason, 200).await?,
        None => None,
    };
    decide(db, &mut request, TeamRequestStatus::Refused, reason).await?;
    if let Ok(applicant) = db.fetch_user(&request.user).await {
        push_team_request(amqp, &applicant, &team, TeamPush::Refused).await;
    }
    Ok(Json(request.into()))
}

/// # Fetch Your Team Requests
///
/// Invites waiting for your answer and your open applications, with their
/// teams.
#[openapi(tag = "Teams")]
#[get("/@me/team-requests")]
pub async fn mine(db: &State<Database>, user: User) -> Result<Json<v0::TeamRequestList>> {
    teams_on().await?;
    person(&user)?;
    let now = Timestamp::now_utc();
    let requests: Vec<TeamRequest> = db
        .fetch_user_team_requests(&user.id, TeamRequestStatus::Pending)
        .await?
        .into_iter()
        .filter(|r| r.is_open(now))
        .collect();
    Ok(Json(request_list(db, &user, requests).await?))
}

/// # Accept Team Invite
///
/// Join the team that invited you.
#[openapi(tag = "Teams")]
#[post("/<request>/accept")]
pub async fn accept_invite(
    db: &State<Database>,
    user: User,
    request: &str,
) -> Result<Json<v0::TeamMember>> {
    teams_on().await?;
    person(&user)?;
    let mut request = db.fetch_team_request(request).await?;
    if request.user != user.id {
        return Err(create_error!(NotFound));
    }
    if request.kind != TeamRequestKind::Invite {
        return Err(conflict("not_an_invite"));
    }
    open_request(&request)?;
    let team = db.fetch_team(&request.team).await?;
    // whoever invited may since have been blocked
    refuse_blocked(&user, &request.by)?;
    check_team_slots(db, &user.id).await?;
    check_team_room(db, &team).await?;
    let before = request.clone();
    decide(db, &mut request, TeamRequestStatus::Accepted, None).await?;
    let membership = join_accepted(db, &team, &user, &request.by, &before).await?;
    Ok(Json(membership.into()))
}

/// # Decline Team Invite
///
/// Say no to an invite. The team cannot invite you again for 7 days.
#[openapi(tag = "Teams")]
#[post("/<request>/decline")]
pub async fn decline_invite(
    db: &State<Database>,
    user: User,
    request: &str,
) -> Result<Json<v0::TeamRequest>> {
    teams_on().await?;
    person(&user)?;
    let mut request = db.fetch_team_request(request).await?;
    if request.user != user.id {
        return Err(create_error!(NotFound));
    }
    if request.kind != TeamRequestKind::Invite {
        return Err(conflict("not_an_invite"));
    }
    open_request(&request)?;
    decide(db, &mut request, TeamRequestStatus::Refused, None).await?;
    Ok(Json(request.into()))
}

/// # Withdraw Team Request
///
/// Take back your application, or (captain or co-captain) an invite your
/// team sent.
#[openapi(tag = "Teams")]
#[delete("/<request>")]
pub async fn withdraw(db: &State<Database>, user: User, request: &str) -> Result<EmptyResponse> {
    teams_on().await?;
    person(&user)?;
    let mut request = db.fetch_team_request(request).await?;
    let allowed = match request.kind {
        TeamRequestKind::Application => request.user == user.id,
        TeamRequestKind::Invite => match db.fetch_team(&request.team).await {
            Ok(team) => require_role(db, &team, &user.id, TeamRole::CoCaptain).await.is_ok(),
            Err(_) => false,
        },
    };
    if !allowed {
        return Err(create_error!(NotFound));
    }
    open_request(&request)?;
    decide(db, &mut request, TeamRequestStatus::Withdrawn, None).await?;
    Ok(EmptyResponse)
}
