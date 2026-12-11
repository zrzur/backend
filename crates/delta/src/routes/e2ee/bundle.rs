use revolt_database::{
    util::e2ee::{assert_enabled, now_millis},
    util::validation::validation_failed,
    Database, E2eeBundle, E2eeWrap, Session, ValidatedTicket, E2EE_MAX_WRAPS,
};
use revolt_models::v0;
use revolt_result::{create_error, Result};
use rocket::{serde::json::Json, State};
use rocket_empty::EmptyResponse;
use validator::Validate;

/// # Fetch Encryption Bundle
///
/// The wraps of your account's bundle key: one per passkey and one for the
/// recovery words. The server cannot open any of them.
#[openapi(tag = "End-to-end Encryption")]
#[get("/bundle")]
pub async fn fetch_bundle(
    db: &State<Database>,
    session: Session,
) -> Result<Json<v0::E2eeBundleWraps>> {
    assert_enabled().await?;
    let bundle = db
        .fetch_e2ee_bundle(&session.user_id)
        .await?
        .ok_or_else(|| create_error!(NotFound))?;

    Ok(Json(v0::E2eeBundleWraps {
        wraps: bundle
            .wraps
            .into_iter()
            .map(|wrap| v0::E2eeWrap {
                kind: wrap.kind,
                credential_id: wrap.credential_id,
                data: wrap.data,
            })
            .collect(),
    }))
}

/// # Save Encryption Bundle
///
/// Set the wraps of your account's bundle key, replacing all before.
///
/// The first save needs only the session. Changing wraps that exist needs a
/// validated MFA ticket (`X-MFA-Ticket`), like other security changes: a
/// stolen session alone cannot swap the wraps.
#[openapi(tag = "End-to-end Encryption")]
#[put("/bundle", data = "<data>")]
pub async fn save_bundle(
    db: &State<Database>,
    session: Session,
    validated_ticket: Option<ValidatedTicket>,
    data: Json<v0::E2eeBundleWraps>,
) -> Result<EmptyResponse> {
    assert_enabled().await?;
    let data = data.into_inner();
    data.validate().map_err(|error| validation_failed(&error))?;

    if data.wraps.is_empty() || data.wraps.len() > E2EE_MAX_WRAPS {
        return Err(create_error!(InvalidOperation));
    }

    let mut recovery = 0;
    for wrap in &data.wraps {
        match (wrap.kind.as_str(), &wrap.credential_id) {
            ("passkey", Some(_)) => {}
            ("recovery", None) => recovery += 1,
            _ => return Err(create_error!(InvalidOperation)),
        }
    }
    if recovery > 1 {
        return Err(create_error!(InvalidOperation));
    }

    if db.fetch_e2ee_bundle(&session.user_id).await?.is_some() && validated_ticket.is_none() {
        return Err(create_error!(InvalidCredentials));
    }

    db.save_e2ee_bundle(&E2eeBundle {
        id: session.user_id,
        wraps: data
            .wraps
            .into_iter()
            .map(|wrap| E2eeWrap {
                kind: wrap.kind,
                credential_id: wrap.credential_id,
                data: wrap.data,
            })
            .collect(),
        updated_at: now_millis(),
    })
    .await
    .map(|_| EmptyResponse)
}
