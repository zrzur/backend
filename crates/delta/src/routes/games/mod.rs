//! The game catalogue (`/games`): games found by name, searched on the
//! server so clients never call the sources. See `util::games`.

use revolt_database::User;
use revolt_models::v0;
use revolt_result::Result;
use revolt_rocket_okapi::revolt_okapi::openapi3::OpenApi;
use rocket::{serde::json::Json, Route};

use crate::util::games;

pub fn routes() -> (Vec<Route>, OpenApi) {
    openapi_get_routes_spec![search_games, fetch_game]
}

/// # Search Games
///
/// Games whose name matches `q` (2 to 64 characters), at most `limit`
/// (1 to 20, default 10). Pictures are addresses on Zrzur's proxy.
#[openapi(tag = "Games")]
#[get("/search?<options..>")]
pub async fn search_games(
    _user: User,
    options: v0::OptionsGameSearch,
) -> Result<Json<Vec<v0::Game>>> {
    games::search(&options.q, options.limit).await.map(Json)
}

/// # Fetch Game
///
/// One game by its catalogue id (`igdb:<id>` or `steam:<app id>`).
#[openapi(tag = "Games")]
#[get("/<id>")]
pub async fn fetch_game(_user: User, id: &str) -> Result<Json<v0::Game>> {
    games::get(id).await.map(Json)
}

#[cfg(test)]
mod test {
    use rocket::http::{Header, Status};

    use crate::util::{games::test_games, test::TestHarness};

    async fn get(harness: &TestHarness, token: &str, path: &str) -> (Status, serde_json::Value) {
        let response = harness
            .client
            .get(path)
            .header(Header::new("x-session-token", token.to_string()))
            .dispatch()
            .await;
        let status = response.status();
        let body = response.into_string().await.unwrap_or_default();
        (status, serde_json::from_str(&body).unwrap_or_default())
    }

    #[rocket::async_test]
    async fn steam_answers_without_igdb_and_pictures_go_through_the_proxy() {
        revolt_config::overwrite_config(|c| {
            c.api.games.igdb_client_id = String::new();
            c.hosts.january_public = "https://proxy.example".into();
        })
        .await;
        let harness = TestHarness::new().await;
        let (_, session, _) = harness.new_user().await;
        crate::util::games::forget("dota", 10, &["steam:570"]).await;

        let (status, body) = get(&harness, &session.token, "/games/search?q=dota").await;
        assert_eq!(status, Status::Ok, "{body}");
        let game = &body[0];
        assert_eq!(game["id"], "steam:570");
        assert_eq!(game["name"], "Dota 2");
        assert_eq!(game["source"], "Steam");
        let cover = game["cover"].as_str().unwrap();
        assert!(cover.starts_with("https://proxy.example/proxy?url=https%3A%2F%2F"), "{cover}");
        assert!(cover.contains("570"), "{cover}");

        // the second time comes from the cache
        let before = test_games::calls();
        let (status, again) = get(&harness, &session.token, "/games/search?q=DOTA").await;
        assert_eq!(status, Status::Ok);
        assert_eq!(again, body);
        assert_eq!(test_games::calls(), before, "no call to the source");

        let (status, one) = get(&harness, &session.token, "/games/steam:570").await;
        assert_eq!(status, Status::Ok, "{one}");
        assert_eq!(one["name"], "Dota 2");
        let (status, error) = get(&harness, &session.token, "/games/steam:1").await;
        assert_eq!(status, Status::NotFound, "{error}");
        assert_eq!(error["type"], "GameNotFound");
        let (status, error) = get(&harness, &session.token, "/games/nothing").await;
        assert_eq!(status, Status::NotFound, "{error}");

        // too short, and no session
        let (status, _) = get(&harness, &session.token, "/games/search?q=d").await;
        assert_eq!(status, Status::BadRequest);
        let response = harness.client.get("/games/search?q=dota").dispatch().await;
        assert_eq!(response.status(), Status::Unauthorized);
    }

    #[rocket::async_test]
    async fn igdb_comes_first_when_it_is_set() {
        revolt_config::overwrite_config(|c| {
            c.api.games.igdb_client_id = "test-client".into();
            c.api.games.igdb_client_secret = "test-secret".into();
            c.hosts.january_public = "https://proxy.example".into();
        })
        .await;
        let harness = TestHarness::new().await;
        let (_, session, _) = harness.new_user().await;
        crate::util::games::forget("valorant", 5, &["igdb:126459"]).await;

        let (status, body) =
            get(&harness, &session.token, "/games/search?q=valorant&limit=5").await;
        assert_eq!(status, Status::Ok, "{body}");
        let list = body.as_array().unwrap();
        assert_eq!(list[0]["id"], "igdb:126459");
        assert_eq!(list[0]["name"], "VALORANT");
        assert_eq!(list[0]["source"], "Igdb");
        assert!(list[0]["cover"].as_str().unwrap().contains("t_cover_big%2Fco2mvt.jpg"));
        // a name with a hidden character is cleaned, a game without a cover has none
        assert_eq!(list[1]["name"], "Valorant: \"Fan\" Edition");
        assert!(list[1].get("cover").is_none());

        let (status, one) = get(&harness, &session.token, "/games/igdb:126459").await;
        assert_eq!(status, Status::Ok, "{one}");
        assert_eq!(one["name"], "VALORANT");
    }

    #[rocket::async_test]
    async fn the_catalogue_can_be_off() {
        revolt_config::overwrite_config(|c| {
            c.api.games.igdb_client_id = String::new();
            c.api.games.steam = false;
        })
        .await;
        let harness = TestHarness::new().await;
        let (_, session, _) = harness.new_user().await;
        let (status, error) = get(&harness, &session.token, "/games/search?q=dota").await;
        assert_eq!(status, Status::ServiceUnavailable, "{error}");
        assert_eq!(error["type"], "GameCatalogueUnavailable");
    }
}
