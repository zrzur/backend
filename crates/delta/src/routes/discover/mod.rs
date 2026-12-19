use revolt_rocket_okapi::revolt_okapi::openapi3::OpenApi;
use rocket::Route;

pub(crate) mod decide;
pub mod listing;
mod list_bots;
pub(crate) mod list_servers;
pub(crate) mod queue;
#[cfg(test)]
mod requirements_tests;
pub(crate) mod tournaments;

pub fn routes() -> (Vec<Route>, OpenApi) {
    openapi_get_routes_spec![
        tournaments::list_tournaments,
        tournaments::tournaments_summary,
        tournaments::public_bracket,
        tournaments::public_calendar,
        list_servers::list_servers,
        list_servers::fetch_server,
        list_servers::promoted,
        list_servers::server_event,
        crate::routes::teams::profile::discover,
        list_bots::list_bots,
        list_bots::fetch_bot,
        list_bots::promoted_bots,
        list_bots::bot_event,
        queue::queue,
        decide::decide,
    ]
}
