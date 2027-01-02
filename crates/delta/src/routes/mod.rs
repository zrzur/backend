use revolt_config::Settings;
use revolt_rocket_okapi::{revolt_okapi::openapi3::OpenApi, settings::OpenApiSettings};
pub use rocket::http::Status;
pub use rocket::response::Redirect;
use rocket::{Build, Rocket};

mod applications;
mod badges;
mod billing;
pub(crate) mod bots;
mod connections;
pub(crate) mod channels;
mod customisation;
mod community;
mod discover;
mod game_invites;
mod games;
mod discover_review;
mod e2ee;
mod team_desk;
pub(crate) mod interactions;
mod invites;
mod oauth;
mod onboard;
mod plugins;
mod policy;
mod push;
mod root;
pub(crate) mod safety;
pub mod servers;
mod soundboard_library;
pub(crate) mod staff;
mod support;
mod sync;
pub(crate) mod teams;
pub(crate) mod leagues;
pub(crate) mod users;
mod webhooks;
mod account;
mod session;
mod mfa;
mod passkey;
mod openapi_security;
mod openapi_tidy;

/// `revolt_rocket_okapi::mount_endpoints_and_merged_docs`, with the security
/// section of the merged document set right (see `openapi_security`)
macro_rules! mount_endpoints_and_fixed_docs {
    ($rocket_builder:ident, $base_path:expr, $openapi_settings:ident,
     $($path:expr => $route_and_docs:expr),* $(,)*) => {{
        let base_path = $base_path.to_string();
        let mut openapi_list: Vec<(_, revolt_rocket_okapi::revolt_okapi::openapi3::OpenApi)> = Vec::new();
        $({
            let (routes, openapi) = $route_and_docs;
            $rocket_builder = $rocket_builder.mount(format!("{}{}", base_path, $path), routes);
            openapi_list.push(($path, openapi));
        })*
        let mut openapi_docs = match revolt_rocket_okapi::revolt_okapi::merge::marge_spec_list(&openapi_list) {
            Ok(docs) => docs,
            Err(err) => panic!("Could not merge OpenAPI spec: {}", err),
        };
        openapi_security::fix_security(&mut openapi_docs);
        openapi_tidy::tidy(&mut openapi_docs);
        $rocket_builder = $rocket_builder.mount(
            $base_path,
            vec![revolt_rocket_okapi::get_openapi_route(openapi_docs, &$openapi_settings)],
        );
    }};
}

#[cfg(test)]
mod age_safety_tests;

/// Per-route request counts for the admin console
pub use staff::Metrics as StaffMetrics;

pub fn mount(config: Settings, mut rocket: Rocket<Build>) -> Rocket<Build> {
    let settings = OpenApiSettings::default();

    if config.features.webhooks_enabled {
        mount_endpoints_and_fixed_docs! {
            rocket, "/".to_owned(), settings,
            "/" => (vec![], custom_openapi_spec()),
            "" => openapi_get_routes_spec![root::root, root::gateway_schema],
            "/users" => users::routes(),
            "/bots" => bots::routes(),
            "/applications" => applications::routes(),
            "/interactions" => interactions::routes(),
            "/oauth2" => oauth::routes(),
            "/channels" => channels::routes(),
            "/room_apps" => channels::shelf_routes(),
            "/servers" => servers::routes(),
            "/teams" => teams::routes(),
            "/leagues" => leagues::routes(),
            "/team-requests" => teams::request_routes(),
            "/soundboard" => soundboard_library::routes(),
            "/invites" => invites::routes(),
            "/discover" => discover::routes(),
            "/games" => games::routes(),
            "/game-invites" => game_invites::routes(),
            "/community" => community::routes(),
            "/plugins" => plugins::routes(),
            "/admin" => community::admin_routes(),
            "/badges" => badges::routes(),
            "/beta" => badges::beta::routes(),
            "/bugs" => badges::bugs::routes(),
            "/billing" => billing::routes(),
            "/custom" => customisation::routes(),
            "/safety" => safety::routes(),
            "/auth/account" => account::routes(),
            "/auth/session" => session::routes(),
            "/auth/mfa" => mfa::routes(),
            "/auth/passkey" => passkey::routes(),
            "/onboard" => onboard::routes(),
            "/policy" => policy::routes(),
            "/push" => push::routes(),
            "/support" => support::routes(),
            "/sync" => sync::routes(),
            "/e2ee" => e2ee::routes(),
            "/webhooks" => webhooks::routes(),
            "/connections" => connections::routes()
        };
    } else {
        mount_endpoints_and_fixed_docs! {
            rocket, "/".to_owned(), settings,
            "/" => (vec![], custom_openapi_spec()),
            "" => openapi_get_routes_spec![root::root, root::gateway_schema],
            "/users" => users::routes(),
            "/bots" => bots::routes(),
            "/applications" => applications::routes(),
            "/interactions" => interactions::routes(),
            "/oauth2" => oauth::routes(),
            "/channels" => channels::routes(),
            "/room_apps" => channels::shelf_routes(),
            "/servers" => servers::routes(),
            "/teams" => teams::routes(),
            "/leagues" => leagues::routes(),
            "/team-requests" => teams::request_routes(),
            "/soundboard" => soundboard_library::routes(),
            "/invites" => invites::routes(),
            "/discover" => discover::routes(),
            "/games" => games::routes(),
            "/game-invites" => game_invites::routes(),
            "/community" => community::routes(),
            "/plugins" => plugins::routes(),
            "/admin" => community::admin_routes(),
            "/badges" => badges::routes(),
            "/beta" => badges::beta::routes(),
            "/bugs" => badges::bugs::routes(),
            "/billing" => billing::routes(),
            "/custom" => customisation::routes(),
            "/safety" => safety::routes(),
            "/auth/account" => account::routes(),
            "/auth/session" => session::routes(),
            "/auth/mfa" => mfa::routes(),
            "/auth/passkey" => passkey::routes(),
            "/onboard" => onboard::routes(),
            "/policy" => policy::routes(),
            "/push" => push::routes(),
            "/support" => support::routes(),
            "/sync" => sync::routes(),
            "/e2ee" => e2ee::routes(),
            "/connections" => connections::routes()
        };
    }

    // platform staff, the Discover review desk, the team desk and the
    // owner's badge command: kept out of the public OpenAPI document
    rocket
        .mount("/staff", staff::routes())
        .mount("/activities", channels::activity_service_routes())
        .mount("/discover/review", discover_review::routes())
        .mount("/team/desk", team_desk::routes())
        .mount("/badges/command", badges::command::routes())
}

fn custom_openapi_spec() -> OpenApi {
    use revolt_rocket_okapi::revolt_okapi::openapi3::*;

    let mut extensions = schemars::Map::new();
    extensions.insert(
        "x-logo".to_owned(),
        json!({
            "url": "https://zrzur.com/header.png",
            "altText": "Zrzur Header"
        }),
    );

    extensions.insert(
        "x-tagGroups".to_owned(),
        json!([
          {
            "name": "Zrzur",
            "tags": [
              "Core"
            ]
          },
          {
            "name": "Users",
            "tags": [
              "User Information",
              "Direct Messaging",
              "Relationships"
            ]
          },
          {
            "name": "Bots",
            "tags": [
              "Bots",
              "Application Commands"
            ]
          },
          {
            "name": "Channels",
            "tags": [
              "Channel Information",
              "Channel Invites",
              "Channel Permissions",
              "Messaging",
              "Interactions",
              "Groups",
              "Voice",
              "Webhooks",
            ]
          },
          {
            "name": "Servers",
            "tags": [
              "Server Information",
              "Server Members",
              "Server Permissions",
              "Server Events"
            ]
          },
          {
            "name": "Teams",
            "tags": [
              "Teams"
            ]
          },
          {
            "name": "Invites",
            "tags": [
              "Invites"
            ]
          },
          {
            "name": "Customisation",
            "tags": [
              "Emojis"
            ]
          },
          {
            "name": "Platform Administration",
            "tags": [
              "Admin",
              "User Safety"
            ]
          },
          {
            "name": "Authentication",
            "tags": [
              "Account",
              "Session",
              "Onboarding",
              "MFA"
            ]
          },
          {
            "name": "Miscellaneous",
            "tags": [
              "Sync",
              "Web Push",
              "End-to-end Encryption"
            ]
          }
        ]),
    );

    OpenApi {
        openapi: OpenApi::default_version(),
        info: Info {
            title: "Zrzur API".to_owned(),
            description: Some(
                "The API of Zrzur, the chat and voice platform. A fork of Stoat, under the AGPL (see the license)."
                    .to_owned(),
            ),
            // Legal pages not yet published — leave unset rather than invent or link upstream.
            terms_of_service: None,
            contact: Some(Contact {
                name: Some("Zrzur".to_owned()),
                url: Some("https://zrzur.com".to_owned()),
                email: Some("support@zrzur.com".to_owned()),
                ..Default::default()
            }),
            license: Some(License {
                name: "AGPLv3".to_owned(),
                url: Some(
                    "https://github.com/zrzur/backend/blob/main/crates/delta/LICENSE"
                        .to_owned(),
                ),
                ..Default::default()
            }),
            version: env!("CARGO_PKG_VERSION").to_string(),
            ..Default::default()
        },
        // generators take the first server as the default address
        servers: vec![
            Server {
                url: "https://api.zrzur.com".to_owned(),
                description: Some("Zrzur".to_owned()),
                ..Default::default()
            },
            Server {
                url: "http://127.0.0.1:14702".to_owned(),
                description: Some("A server running on this computer".to_owned()),
                ..Default::default()
            },
        ],
        external_docs: Some(ExternalDocs {
            url: "https://app.zrzur.com/developers/docs".to_owned(),
            description: Some("Zrzur developer documentation".to_owned()),
            ..Default::default()
        }),
        extensions,
        tags: vec![
            Tag {
                name: "Core".to_owned(),
                description: Some(
                    "Use in your applications to determine information about the Zrzur node"
                        .to_owned(),
                ),
                ..Default::default()
            },
            Tag {
                name: "User Information".to_owned(),
                description: Some("Query and fetch users on Zrzur".to_owned()),
                ..Default::default()
            },
            Tag {
                name: "Direct Messaging".to_owned(),
                description: Some("Direct message other users on Zrzur".to_owned()),
                ..Default::default()
            },
            Tag {
                name: "Relationships".to_owned(),
                description: Some(
                    "Manage your friendships and block list on the platform".to_owned(),
                ),
                ..Default::default()
            },
            Tag {
                name: "Bots".to_owned(),
                description: Some("Create and edit bots".to_owned()),
                ..Default::default()
            },
            Tag {
                name: "Channel Information".to_owned(),
                description: Some("Query and fetch channels on Zrzur".to_owned()),
                ..Default::default()
            },
            Tag {
                name: "Channel Invites".to_owned(),
                description: Some("Create and manage invites for channels".to_owned()),
                ..Default::default()
            },
            Tag {
                name: "Channel Permissions".to_owned(),
                description: Some("Manage permissions for channels".to_owned()),
                ..Default::default()
            },
            Tag {
                name: "Messaging".to_owned(),
                description: Some("Send and manipulate messages".to_owned()),
                ..Default::default()
            },
            Tag {
                name: "Groups".to_owned(),
                description: Some("Create, invite users and manipulate groups".to_owned()),
                ..Default::default()
            },
            Tag {
                name: "Voice".to_owned(),
                description: Some("Join and talk with other users".to_owned()),
                ..Default::default()
            },
            Tag {
                name: "Server Information".to_owned(),
                description: Some("Query and fetch servers on Zrzur".to_owned()),
                ..Default::default()
            },
            Tag {
                name: "Server Members".to_owned(),
                description: Some("Find and edit server members".to_owned()),
                ..Default::default()
            },
            Tag {
                name: "Server Permissions".to_owned(),
                description: Some("Manage permissions for servers".to_owned()),
                ..Default::default()
            },
            Tag {
                name: "Server Events".to_owned(),
                description: Some("Schedule events in servers and mark them Interested".to_owned()),
                ..Default::default()
            },
            Tag {
                name: "Teams".to_owned(),
                description: Some(
                    "Lasting teams of players across Zrzur: members, invites, applications and Discover"
                        .to_owned(),
                ),
                ..Default::default()
            },
            Tag {
                name: "Invites".to_owned(),
                description: Some("View, join and delete invites".to_owned()),
                ..Default::default()
            },
            Tag {
                name: "Account".to_owned(),
                description: Some("Manage your account".to_owned()),
                ..Default::default()
            },
            Tag {
                name: "Session".to_owned(),
                description: Some("Create and manage sessions".to_owned()),
                ..Default::default()
            },
            Tag {
                name: "MFA".to_owned(),
                description: Some("Multi-factor Authentication".to_owned()),
                ..Default::default()
            },
            Tag {
                name: "Onboarding".to_owned(),
                description: Some(
                    "After signing up to Zrzur, users must pick a unique username".to_owned(),
                ),
                ..Default::default()
            },
            Tag {
                name: "Sync".to_owned(),
                description: Some("Upload and retrieve any JSON data between clients".to_owned()),
                ..Default::default()
            },
            Tag {
                name: "Web Push".to_owned(),
                description: Some(
                    "Subscribe to and receive Zrzur push notifications while offline".to_owned(),
                ),
                ..Default::default()
            },
            Tag {
                name: "End-to-end Encryption".to_owned(),
                description: Some(
                    "Deliver locked keys, MLS commits and Welcomes for encrypted direct messages and groups; the server cannot read them".to_owned(),
                ),
                ..Default::default()
            },
            Tag {
                name: "Webhooks".to_owned(),
                description: Some("Send messages from 3rd party services".to_owned()),
                ..Default::default()
            },
        ],
        ..Default::default()
    }
}
