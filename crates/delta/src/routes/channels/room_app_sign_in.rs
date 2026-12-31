//! Signing in to an activity's own server with OAuth2, inside a session
//! (proposal 0067, 4.3): what `authorize` and `authenticate` of the library in
//! the page ask the app for.
//!
//! The person's app asks here, never the page. A code of this kind carries its
//! session; `/oauth2/token` tells it from the code of a website by that alone.
use iso8601_timestamp::Timestamp;
use revolt_config::config;
use revolt_database::{hash_secret, in_seconds, util::reference::Reference, Database, OAuthCode, OAuthSession, User};
use revolt_models::v0::{
    self,
    oauth_limits, oauth_scopes, DataRoomAppAuthenticate, DataRoomAppAuthorize, RoomAppAuthenticated, RoomAppAuthorized,
};
use revolt_result::{create_error, Result};
use rocket::{serde::json::Json, State};

use super::{room_activity::room_of, room_apps::seat_in};
use crate::routes::{
    bots::room_app::apps_on,
    oauth::{invalid, resources::{number, shown}, session_holds},
};

/// # Authorize In An Activity
///
/// The page wants to know who you are (OAuth2). The first time, and when it
/// asks for more, the answer is `consent_needed`: ask the person, then send
/// `approve`. What they allowed on a website of the same application does not
/// count. The code is for the activity's own server: a minute, once, and only
/// while you are in this session.
#[openapi(tag = "Voice")]
#[post("/<target>/room_apps/<app>/authorize", data = "<data>")]
pub async fn authorize_in_room_app(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
    app: &str,
    data: Json<DataRoomAppAuthorize>,
) -> Result<Json<RoomAppAuthorized>> {
    if user.bot.is_some() {
        return Err(create_error!(IsBot));
    }
    let settings = config().await;
    let features = apps_on(&settings)?;
    let mut data = data.into_inner();
    data.scopes.sort();
    data.scopes.dedup();
    if data.scopes.is_empty() || data.scopes.iter().any(|scope| !oauth_scopes::IN_A_SESSION.contains(&scope.as_str())) {
        return Err(invalid("an activity may ask for identify and servers.read"));
    }
    match &data.code_challenge {
        // S256: 32 bytes as base64url
        Some(challenge) => {
            if challenge.len() != 43 || !challenge.chars().all(|c| c.is_ascii_alphanumeric() || "-_".contains(c)) {
                return Err(invalid("code_challenge must be one of S256"));
            }
        }
        None => {
            if db.fetch_oauth_client(app).await?.is_none_or(|client| client.client_secret_hash.is_none()) {
                return Err(invalid("without a client secret a code_challenge is required"));
            }
        }
    }
    let room = room_of(db, &user, &target).await?;
    let (_, activity) = seat_in(db, features, &user, &room, app, &data.session).await?;
    let test = activity.app.is_some_and(|app| app.test);

    let bot = db.fetch_bot(app).await?;
    let developer = bot.room_app.map(|app| app.developer).ok_or_else(|| create_error!(NotFound))?;
    let mut consent = db.fetch_room_app_consent(&user.id, app, test).await?.ok_or_else(|| create_error!(NotFound))?;
    if consent.developer != developer {
        // the start card comes first, with the new name on it
        return Err(create_error!(NotFound));
    }
    if data.scopes.iter().any(|scope| !consent.signed_in.contains(scope)) {
        if !data.approve {
            return Ok(Json(RoomAppAuthorized::ConsentNeeded { scopes: data.scopes }));
        }
        consent.signed_in.extend(data.scopes.iter().cloned());
        consent.signed_in.sort();
        consent.signed_in.dedup();
        db.save_room_app_consent(&consent).await?;
    }

    let code = format!("zac_{}", nanoid::nanoid!(48));
    db.insert_oauth_code(&OAuthCode {
        code_hash: hash_secret(&code),
        application_id: app.to_string(),
        user_id: user.id,
        redirect_uri: String::new(),
        scopes: data.scopes,
        code_challenge: data.code_challenge.unwrap_or_default(),
        session: Some(OAuthSession { channel_id: room.channel.id().to_string(), id: data.session }),
        expires_at: in_seconds(oauth_limits::SESSION_CODE_LIFETIME_SECS),
    })
    .await?;
    Ok(Json(RoomAppAuthorized::Code { code }))
}

/// # Authenticate In An Activity
///
/// The page shows the access token its server got. It is good only if it is
/// this application's, for you and for this session.
#[openapi(tag = "Voice")]
#[post("/<target>/room_apps/<app>/authenticate", data = "<data>")]
pub async fn authenticate_in_room_app(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
    app: &str,
    data: Json<DataRoomAppAuthenticate>,
) -> Result<Json<RoomAppAuthenticated>> {
    if user.bot.is_some() {
        return Err(create_error!(IsBot));
    }
    apps_on(&config().await)?;
    let room = room_of(db, &user, &target).await?;
    let here = OAuthSession { channel_id: room.channel.id().to_string(), id: data.session.clone() };
    let token = db
        .fetch_oauth_token_by_access(&hash_secret(&data.access_token))
        .await?
        .filter(|token| {
            token.is_access_valid()
                && token.application_id == app
                && token.user_id == user.id
                && token.session.as_ref() == Some(&here)
        })
        // one answer for all of them: nothing is learned about a token. Not
        // `InvalidSession`: that is about the person's own sign-in
        .ok_or_else(|| create_error!(NotFound))?;
    if !session_holds(db, app, &user.id, &here, &token.scopes).await? {
        return Err(create_error!(NotFound));
    }
    let number = number(app, &user.id).await;
    let user = token.scopes.iter().any(|scope| scope == oauth_scopes::IDENTIFY).then(|| shown(user));
    Ok(Json(RoomAppAuthenticated {
        user: user.map(|user| v0::OAuthUser { activity_user_id: Some(number), ..user }),
        expires_at: token.access_expires_at.duration_since(Timestamp::UNIX_EPOCH).whole_milliseconds() as i64,
        scopes: token.scopes,
    }))
}
