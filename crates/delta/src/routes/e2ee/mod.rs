//! The end-to-end encryption delivery service (proposal 0023, "Server
//! contract, phase 1").
//!
//! The server keeps and relays only locked bytes. The device is the signed-in
//! session: every route here needs a session (bots have none), and every
//! route answers `FeatureDisabled` while `features.e2ee.enabled` is off.
//!
//! The routes on a chat (`/channels/{id}/e2ee/...`) live in `groups` and
//! are mounted with the channel routes.

use revolt_rocket_okapi::revolt_okapi::openapi3::OpenApi;
use rocket::Route;

mod archive;
mod bundle;
mod devices;
pub(crate) mod groups;
#[cfg(test)]
mod tests;

pub fn routes() -> (Vec<Route>, OpenApi) {
    openapi_get_routes_spec![
        bundle::fetch_bundle,
        bundle::save_bundle,
        devices::fetch_state,
        devices::save_state,
        devices::delete_own_device,
        devices::upload_key_packages,
        devices::claim_key_packages,
        groups::fetch_welcomes,
        groups::ack_welcome,
        archive::save_archive,
        archive::fetch_archive,
    ]
}
