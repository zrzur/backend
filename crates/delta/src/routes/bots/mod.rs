use revolt_rocket_okapi::revolt_okapi::openapi3::OpenApi;
use rocket::Route;

mod create;
pub(crate) mod delete;
mod discover;
mod edit;
mod fetch;
mod fetch_owned;
mod fetch_public;
mod fetch_public_commands;
mod interactions_endpoint;
mod invite;
pub(crate) mod official_server;
pub(crate) mod room_app;
pub(crate) mod room_app_links;
#[cfg(test)]
mod room_app_links_tests;
#[cfg(test)]
mod room_app_tests;
mod token_reset;
pub(crate) mod verification;

pub fn routes() -> (Vec<Route>, OpenApi) {
    openapi_get_routes_spec![
        create::create_bot,
        invite::invite_bot,
        token_reset::reset_token,
        interactions_endpoint::new_secret,
        interactions_endpoint::set_endpoint,
        interactions_endpoint::remove_endpoint,
        fetch_public::fetch_public_bot,
        fetch_public_commands::fetch_public_bot_commands,
        fetch::fetch_bot,
        fetch_owned::fetch_owned_bots,
        edit::edit_bot,
        delete::delete_bot,
        discover::discover_add_bot::discover_add_bot,
        discover::discover_edit_bot::discover_edit_bot,
        discover::discover_get_bot::discover_get_bot,
        discover::discover_remove_bot::discover_remove_bot,
        verification::verification_state,
        verification::apply_verification,
        verification::edit_verification,
        verification::withdraw_verification,
        official_server::set_official_server,
        official_server::remove_official_server,
        room_app::fetch_room_app,
        room_app::room_app_days,
        room_app::set_room_app,
        room_app::delete_room_app,
        room_app::verify_host,
        room_app::submit_room_app_route,
        room_app::pause_room_app_route,
        room_app_links::fetch_links,
        room_app_links::create_link,
        room_app_links::delete_link,
    ]
}

#[cfg(test)]
mod verification_tests;
#[cfg(test)]
mod group_tests;
#[cfg(test)]
mod owner_privacy_tests;
#[cfg(test)]
mod platform_audit_tests;
