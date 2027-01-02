use revolt_rocket_okapi::revolt_okapi::openapi3::OpenApi;
use rocket::Route;

#[cfg(test)]
mod activity_tests;
mod add_friend;
#[cfg(test)]
mod appearance_fanout_tests;
mod block_user;
mod change_username;
pub(crate) mod connections;
pub(crate) mod connections_oauth;
mod connections_bluesky;
#[cfg(test)]
mod connections_bluesky_tests;
#[cfg(test)]
mod connections_oauth_tests;
#[cfg(test)]
mod connections_tests;
pub(crate) mod change_requests;
mod edit_user;
mod fetch_dms;
mod fetch_mentions;
mod reminders;
mod room_apps;
#[cfg(test)]
mod saved_reminders_tests;
mod saved;
mod notes;
#[cfg(test)]
mod notes_tests;
mod fetch_profile;
mod server_tags;
mod tournaments;
mod fetch_self;
mod fetch_user;
mod fetch_user_flags;
mod find_mutual;
mod get_default_avatar;
mod ignore;
mod open_dm;
mod privacy;
pub(crate) mod profile_fields;
#[cfg(test)]
mod profile_tests;
mod scheduled_messages;
#[cfg(test)]
mod scheduled_messages_tests;
#[cfg(test)]
mod status_mutual_tests;
mod remove_friend;
mod send_friend_request;
mod spam_requests;
mod stickers;
#[cfg(test)]
mod stickers_tests;
#[cfg(test)]
mod spam_tests;
mod unblock_user;

pub fn routes() -> (Vec<Route>, OpenApi) {
    openapi_get_routes_spec![
        // User Information
        super::servers::discord_move::my_carried_roles,
        fetch_self::fetch,
        fetch_user::fetch,
        fetch_user_flags::fetch_user_flags,
        edit_user::edit,
        change_username::change_username,
        get_default_avatar::default_avatar,
        fetch_profile::profile,
        tournaments::tournaments,
        fetch_mentions::fetch_mentions,
        // Saved messages and reminders
        saved::list,
        saved::save,
        saved::unsave,
        reminders::list,
        reminders::create,
        reminders::edit,
        reminders::delete,
        // Scheduled messages
        scheduled_messages::list,
        scheduled_messages::create,
        scheduled_messages::edit,
        scheduled_messages::delete,
        // Your own stickers
        stickers::list,
        stickers::create,
        stickers::save,
        stickers::edit,
        stickers::delete,
        // Private notes about other people
        notes::list,
        super::channels::running_activities::of_private_chats,
        room_apps::fetch_allowed,
        room_apps::take_back,
        notes::fetch,
        notes::edit,
        // Your events across your servers
        crate::routes::servers::events::mine,
        // Teams you are in and invites waiting for you
        crate::routes::teams::profile::user_teams,
        // Server tags you can wear
        server_tags::wearable,
        crate::routes::teams::requests::mine,
        // Your applications across your servers
        crate::routes::servers::applications::mine,
        privacy::fetch_privacy,
        privacy::edit_privacy,
        // Linked accounts
        connections::list,
        connections::steam_start,
        connections::steam_finish,
        connections::steam_edit,
        connections::steam_refresh,
        connections::steam_disconnect,
        connections_oauth::service_start,
        connections_oauth::service_finish,
        connections_oauth::service_edit,
        connections_oauth::service_refresh,
        connections_oauth::service_disconnect,
        connections_bluesky::bluesky_start,
        connections_bluesky::bluesky_finish,
        connections_bluesky::bluesky_edit,
        connections_bluesky::bluesky_disconnect,
        // Direct Messaging
        fetch_dms::direct_messages,
        open_dm::open_dm,
        // Relationships
        find_mutual::mutual,
        add_friend::add,
        remove_friend::remove,
        block_user::block,
        unblock_user::unblock,
        ignore::list,
        ignore::ignore,
        ignore::unignore,
        send_friend_request::send_friend_request,
        spam_requests::spam_friend_requests,
        // Changes Zrzur asks you to agree to
        change_requests::list,
        change_requests::answer,
    ]
}
