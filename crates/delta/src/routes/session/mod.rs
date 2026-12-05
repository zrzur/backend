use revolt_rocket_okapi::revolt_okapi::openapi3::OpenApi;
use rocket::Route;

pub mod edit;
pub mod fetch_all;
pub mod handoff;
pub mod login;
pub mod logout;
pub mod proxy_ticket;
pub mod revoke;
pub mod revoke_all;

pub fn routes() -> (Vec<Route>, OpenApi) {
    openapi_get_routes_spec![
        login::login,
        logout::logout,
        proxy_ticket::proxy_ticket,
        fetch_all::fetch_all,
        revoke::revoke,
        revoke_all::revoke_all,
        edit::edit,
        handoff::start,
        handoff::fetch,
        handoff::allow,
        handoff::claim
    ]
}
