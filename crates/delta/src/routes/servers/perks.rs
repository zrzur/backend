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

#[cfg(test)]
mod test {
    use crate::util::test::TestHarness;
    use revolt_config::PerkValue::Count;
    use revolt_database::Member;
    use rocket::http::{Header, Status};

    #[rocket::async_test]
    async fn perks_show_the_level_and_the_top_values() {
        revolt_config::overwrite_config(|config| {
            let billing = &mut config.features.billing;
            billing.enabled = true;
            billing.test_mode = true;
            billing.provider.name = String::new();
            billing.free.set("widgets", Count(1));
            let top = billing.levels.len().max(1) - 1;
            billing.levels[top].limits.set("widgets", Count(5));
        })
        .await;
        let harness = TestHarness::new().await;
        let (_, session, owner) = harness.new_user().await;
        let (server, _) = harness.new_server(&owner).await;
        Member::create(&harness.db, &server, &owner, None).await.unwrap();
        let (_, other_session, _) = harness.new_user().await;

        let get = |token: String| {
            let client = &harness.client;
            let path = format!("/servers/{}/perks", server.id);
            async move {
                let response = client
                    .get(path)
                    .header(Header::new("x-session-token", token))
                    .dispatch()
                    .await;
                let status = response.status();
                let body: serde_json::Value =
                    serde_json::from_str(&response.into_string().await.unwrap_or_default())
                        .unwrap_or_default();
                (status, body)
            }
        };
        let (status, perks) = get(session.token.clone()).await;
        assert_eq!(status, Status::Ok, "{perks}");
        assert_eq!(perks["level"], 0);
        assert_eq!(perks["limits"]["widgets"], 1);
        assert_eq!(perks["top"]["widgets"], 5);

        // not for people outside the server
        let (status, _) = get(other_session.token.clone()).await;
        assert_eq!(status, Status::NotFound);
    }
}
