use revolt_database::{server_perks, util::reference::Reference, Database, User};
use revolt_models::v0;
use revolt_result::{create_error, Result};
use rocket::{serde::json::Json, State};

/// # Fetch Server Perks
///
/// The server's Wings level and every feature limit it has there (proposal
/// 0007), by key. While the store is closed every server has level 3.
/// Members only.
#[openapi(tag = "Server Information")]
#[get("/<target>/perks")]
pub async fn perks(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
) -> Result<Json<v0::ServerPerks>> {
    let server = target.as_server(db).await?;
    if server.owner != user.id && db.fetch_member(&server.id, &user.id).await.is_err() {
        return Err(create_error!(NotFound));
    }
    Ok(Json(server_perks(&server).await))
}
