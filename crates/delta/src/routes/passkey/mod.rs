//! Passkeys (proposal 0026): sign-in challenges, adding, naming and
//! removing passkeys. Adding or removing one needs a fresh second check (an
//! MFA ticket: the password, or a code), so a stolen session alone cannot
//! leave a passkey of its own behind.
use iso8601_timestamp::Timestamp;
use revolt_database::{
    util::{mail, passkey},
    Account, Database, Passkey, Session, ValidatedTicket,
};
use revolt_models::v0;
use revolt_result::{create_error, Result};
use revolt_rocket_okapi::revolt_okapi::openapi3::OpenApi;
use rocket::{serde::json::Json, Route, State};
use rocket_empty::EmptyResponse;

pub fn routes() -> (Vec<Route>, OpenApi) {
    openapi_get_routes_spec![
        sign_in_challenge,
        register_challenge,
        register,
        list,
        rename,
        remove,
    ]
}

fn info(passkey: &Passkey) -> v0::PasskeyInfo {
    v0::PasskeyInfo {
        id: passkey.id.clone(),
        name: passkey.name.clone(),
        created_at: passkey.created_at,
        last_used_at: passkey.last_used_at,
    }
}

fn clean_name(name: &str) -> Result<String> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > passkey::PASSKEY_NAME_MAX {
        return Err(create_error!(InvalidOperation));
    }
    Ok(name.to_string())
}

async fn relying_party() -> Result<passkey::RelyingParty> {
    passkey::RelyingParty::current()
        .await
        .ok_or_else(|| create_error!(InvalidOperation))
}

async fn challenge(purpose: &str) -> Result<String> {
    passkey::issue_challenge(purpose)
        .await
        .ok_or_else(|| create_error!(InternalError))
}

/// # Passkey sign-in challenge
///
/// A one-time challenge for `navigator.credentials.get`, then
/// `POST /auth/session/login` with `passkey`. Not tied to any account.
#[openapi(tag = "Passkeys")]
#[post("/challenge")]
pub async fn sign_in_challenge() -> Result<Json<v0::PasskeyChallenge>> {
    let rp = relying_party().await?;
    Ok(Json(v0::PasskeyChallenge {
        challenge: challenge(&passkey::purpose_sign_in()).await?,
        rp_id: rp.id,
        user: None,
        exclude: vec![],
    }))
}

/// # New passkey challenge
///
/// A one-time challenge for `navigator.credentials.create`. Needs an MFA
/// ticket.
#[openapi(tag = "Passkeys")]
#[post("/register/challenge")]
pub async fn register_challenge(
    account: Account,
    _ticket: ValidatedTicket,
) -> Result<Json<v0::PasskeyChallenge>> {
    if account.passkeys.len() >= passkey::PASSKEY_LIMIT {
        return Err(create_error!(InvalidOperation));
    }
    let rp = relying_party().await?;
    Ok(Json(v0::PasskeyChallenge {
        challenge: challenge(&passkey::purpose_register(&account.id)).await?,
        rp_id: rp.id,
        user: Some(v0::PasskeyUser {
            id: passkey::b64(account.id.as_bytes()),
            name: account.email.clone(),
        }),
        exclude: account.passkeys.iter().map(|p| p.id.clone()).collect(),
    }))
}

/// # Add passkey
///
/// The answer of `navigator.credentials.create` to a challenge from
/// `POST /auth/passkey/register/challenge`.
#[openapi(tag = "Passkeys")]
#[post("/register", data = "<data>")]
pub async fn register(
    db: &State<Database>,
    mut account: Account,
    _session: Session,
    data: Json<v0::DataPasskeyRegister>,
) -> Result<Json<v0::PasskeyInfo>> {
    let data = data.into_inner();
    let name = clean_name(&data.name)?;
    let refused = || create_error!(InvalidOperation);
    let client_data = passkey::unb64(&data.client_data_json).ok_or_else(refused)?;
    let authenticator_data = passkey::unb64(&data.authenticator_data).ok_or_else(refused)?;
    let challenge = passkey::challenge_of(&client_data).ok_or_else(refused)?;
    if passkey::take_challenge(&challenge).await != Some(passkey::purpose_register(&account.id)) {
        return Err(refused());
    }
    let rp = relying_party().await?;
    let new = passkey::verify_registration(&rp, &challenge, &client_data, &authenticator_data)
        .map_err(|reason| {
            log::info!("passkey for {} refused: {reason}", account.id);
            refused()
        })?;
    if account.passkeys.len() >= passkey::PASSKEY_LIMIT
        || db.fetch_account_by_passkey(&new.credential_id).await?.is_some()
    {
        return Err(refused());
    }
    let passkey = Passkey {
        id: new.credential_id,
        public_key: new.public_key,
        counter: new.counter,
        name,
        created_at: Timestamp::now_utc(),
        last_used_at: None,
    };
    let answer = info(&passkey);
    account.passkeys.push(passkey);
    account.save(db).await?;
    mail::account::security_notice(db, &account, "passkey-added").await;
    Ok(Json(answer))
}

/// # Passkeys
///
/// This account's passkeys.
#[openapi(tag = "Passkeys")]
#[get("/")]
pub async fn list(account: Account) -> Json<Vec<v0::PasskeyInfo>> {
    Json(account.passkeys.iter().map(info).collect())
}

/// # Rename passkey
#[openapi(tag = "Passkeys")]
#[patch("/<id>", data = "<data>")]
pub async fn rename(
    db: &State<Database>,
    mut account: Account,
    id: String,
    data: Json<v0::DataPasskeyRename>,
) -> Result<Json<v0::PasskeyInfo>> {
    let name = clean_name(&data.name)?;
    let passkey = account
        .passkeys
        .iter_mut()
        .find(|passkey| passkey.id == id)
        .ok_or_else(|| create_error!(NotFound))?;
    passkey.name = name;
    let answer = info(passkey);
    account.save(db).await?;
    Ok(Json(answer))
}

/// # Remove passkey
///
/// Needs an MFA ticket.
#[openapi(tag = "Passkeys")]
#[delete("/<id>")]
pub async fn remove(
    db: &State<Database>,
    mut account: Account,
    _ticket: ValidatedTicket,
    id: String,
) -> Result<EmptyResponse> {
    let before = account.passkeys.len();
    account.passkeys.retain(|passkey| passkey.id != id);
    if account.passkeys.len() == before {
        return Err(create_error!(NotFound));
    }
    account.save(db).await?;
    mail::account::security_notice(db, &account, "passkey-removed").await;
    Ok(EmptyResponse)
}

#[cfg(test)]
mod tests;
