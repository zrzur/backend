//! Invites to play and Ask to Join (proposal 0031). An invite is sent as a
//! message (`game_invite` on `POST /channels/<id>/messages`); these routes
//! join one, and ask to join, accept or decline.

use iso8601_timestamp::{Duration, Timestamp};
use revolt_database::{
    events::client::EventV1,
    millis,
    util::{activity, permissions::DatabasePermissionQuery, reference::Reference},
    Database, GameInvite, GameInviteKind, RelationshipStatus, User, JOIN_REQUEST_SECONDS,
    PENDING_REQUESTS_MAX,
};
use revolt_models::v0;
use revolt_permissions::{calculate_channel_permissions, ChannelPermission};
use revolt_result::{create_error, Result};
use revolt_rocket_okapi::revolt_okapi::openapi3::OpenApi;
use rocket::{serde::json::Json, Route, State};
use rocket_empty::EmptyResponse;
use ulid::Ulid;

pub fn routes() -> (Vec<Route>, OpenApi) {
    openapi_get_routes_spec![join_invite, ask_to_join, accept_request, decline_request]
}

/// Whether either of them blocked the other
fn blocked_between(user: &User, other: &str) -> bool {
    matches!(
        user.relationship_with(other),
        RelationshipStatus::Blocked | RelationshipStatus::BlockedOther
    )
}

/// # Join a Game Invite
///
/// Where to go for an invite to play: the game, its join secret (when the
/// game gave one) and the voice channel to meet in. For members who can see
/// the chat the invite was sent to, before it expires; not for the person
/// who sent it.
#[openapi(tag = "Game Invites")]
// ranked after `/requests/<target>`, which would otherwise match `requests/join`
#[post("/<target>/join", rank = 2)]
pub async fn join_invite(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
) -> Result<Json<v0::GameJoin>> {
    if user.bot.is_some() {
        return Err(create_error!(IsBot));
    }
    let invite = db
        .fetch_game_invite(target.id, millis(Timestamp::now_utc()))
        .await?;
    if !matches!(invite.kind, GameInviteKind::Invite) {
        return Err(create_error!(NotFound));
    }
    if invite.host == user.id {
        return Err(create_error!(InvalidOperation));
    }
    if blocked_between(&user, &invite.host) {
        return Err(create_error!(NotFound));
    }
    let (Some(channel_id), Some(message_id)) = (&invite.channel, &invite.message) else {
        return Err(create_error!(NotFound));
    };
    let channel = db.fetch_channel(channel_id).await?;
    let mut query = DatabasePermissionQuery::new(db, &user).channel(&channel);
    let permissions = calculate_channel_permissions(&mut query).await;
    if !permissions.has_channel_permission(ChannelPermission::ViewChannel)
        || !permissions.has_channel_permission(ChannelPermission::ReadMessageHistory)
    {
        return Err(create_error!(NotFound));
    }
    // the message was deleted: so is the invite
    if db.fetch_message(message_id).await.is_err() {
        let _ = db.delete_game_invite(&invite.id).await;
        return Err(create_error!(NotFound));
    }
    Ok(Json(v0::GameJoin {
        game: invite.game,
        secret: invite.secret,
        voice_channel: invite.voice_channel,
    }))
}

/// # Ask to Join
///
/// Ask the person playing to let you join their game. Only when their game
/// can take people in and they allow join requests from you (friends, or
/// people sharing a server or group with them). They get a notice; the
/// answer comes as `GameJoinAnswer`. Expires after 2 minutes; asking again
/// while one waits gives the waiting one.
#[openapi(tag = "Game Invites")]
#[post("/requests/<target>")]
pub async fn ask_to_join(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
) -> Result<Json<v0::GameJoinRequest>> {
    if user.bot.is_some() {
        return Err(create_error!(IsBot));
    }
    if target.id == user.id {
        return Err(create_error!(InvalidOperation));
    }
    let host = db.fetch_user(target.id).await?;
    if host.bot.is_some() || blocked_between(&user, &host.id) {
        return Err(create_error!(NotFound));
    }

    // what the host allows now, not what the activity said when it was set
    let privacy = host.effective_privacy(db).await;
    let audience = activity::join_hint(true, &privacy, privacy.activity_friends_only);
    let allowed = match audience {
        None => false,
        Some(v0::JoinAudience::Friends) => host.is_friends_with(&user.id),
        Some(v0::JoinAudience::Mutual) => {
            host.is_friends_with(&user.id) || host.shares_server_or_group(db, &user.id).await?
        }
    };
    // a game that takes people in, on show now
    let playing = activity::list(&host.id)
        .await
        .into_iter()
        .find(|activity| activity.join_requests.is_some());
    let (true, Some(playing)) = (allowed && privacy.share_activity == Some(true), playing) else {
        // nothing tells a stranger whether the person plays or refuses
        return Err(create_error!(NotFound));
    };

    let now = Timestamp::now_utc();
    let now_ms = millis(now);
    let waiting = db.fetch_join_requests_by(&user.id, now_ms).await?;
    if let Some(same) = waiting.iter().find(|request| request.host == host.id) {
        return Ok(Json(same.request_part()));
    }
    if waiting.len() >= PENDING_REQUESTS_MAX {
        let soonest = waiting
            .iter()
            .map(|request| request.expires_at)
            .min()
            .unwrap_or(now_ms);
        return Err(create_error!(RateLimited {
            retry_after: (soonest - now_ms).max(1000) as u64,
            global: false,
        }));
    }

    let request = GameInvite {
        id: Ulid::new().to_string(),
        kind: GameInviteKind::Request,
        host: host.id.clone(),
        channel: None,
        message: None,
        requester: Some(user.id.clone()),
        game: v0::GameRef {
            name: playing.name,
            application_id: playing.application_id,
            game_id: None,
            large_image: playing.large_image,
        },
        party: playing.party,
        voice_channel: None,
        secret: None,
        expires_at: millis(now + Duration::seconds(JOIN_REQUEST_SECONDS)),
    };
    db.insert_game_invite(&request, now_ms).await?;
    let part = request.request_part();
    EventV1::GameJoinRequest(part.clone())
        .private(host.id.clone())
        .await;
    Ok(Json(part))
}

/// A waiting request to `user` (the host)
async fn waiting_request(db: &Database, user: &User, id: &str) -> Result<GameInvite> {
    let request = db
        .fetch_game_invite(id, millis(Timestamp::now_utc()))
        .await?;
    if !matches!(request.kind, GameInviteKind::Request) || request.host != user.id {
        return Err(create_error!(NotFound));
    }
    Ok(request)
}

/// # Accept a Join Request
///
/// Let the person in. The game's join secret, if the desktop app has one,
/// is passed to them in one private event and not kept.
#[openapi(tag = "Game Invites")]
#[post("/requests/<target>/accept", data = "<data>")]
pub async fn accept_request(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
    data: Json<v0::DataAcceptJoinRequest>,
) -> Result<EmptyResponse> {
    let data = data.into_inner();
    let request = waiting_request(db, &user, target.id).await?;
    let secret = revolt_database::check_secret(data.secret)?;
    let voice_channel = match data.voice_channel {
        None => None,
        Some(id) => {
            let channel = db.fetch_channel(&id).await?;
            if channel.voice().is_none() {
                return Err(create_error!(InvalidOperation));
            }
            Some(id)
        }
    };
    db.delete_game_invite(&request.id).await?;
    let requester = request.requester.clone().unwrap_or_default();
    EventV1::GameJoinAnswer {
        id: request.id,
        accepted: true,
        join: Some(v0::GameJoin {
            game: request.game,
            secret,
            voice_channel,
        }),
    }
    .private(requester)
    .await;
    Ok(EmptyResponse)
}

/// # Decline a Join Request
///
/// Say no. The person who asked is told it was declined.
#[openapi(tag = "Game Invites")]
#[post("/requests/<target>/decline")]
pub async fn decline_request(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
) -> Result<EmptyResponse> {
    let request = waiting_request(db, &user, target.id).await?;
    db.delete_game_invite(&request.id).await?;
    EventV1::GameJoinAnswer {
        id: request.id,
        accepted: false,
        join: None,
    }
    .private(request.requester.unwrap_or_default())
    .await;
    Ok(EmptyResponse)
}

#[cfg(test)]
#[path = "game_invites_tests.rs"]
mod tests;
