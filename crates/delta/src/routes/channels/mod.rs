use revolt_rocket_okapi::revolt_okapi::openapi3::OpenApi;
use rocket::Route;

mod channel_ack;
mod channel_delete;
mod channel_edit;
#[cfg(test)]
mod automod_embed_tests;
#[cfg(test)]
mod channel_default_permissions_tests;
mod channel_fetch;
mod channel_follows;
mod group_add_member;
mod group_create;
mod group_remove_member;
mod invite_create;
mod members_fetch;
mod message_bulk_delete;
mod call_react;
mod message_clear_reactions;
mod message_delete;
mod message_edit;
mod message_fetch;
mod message_forward;
mod message_embeds_remove;
mod message_pin;
mod message_polls;
mod message_query;
mod message_request_accept;
mod message_react;
pub(crate) mod message_search;
pub(crate) mod message_send;
mod message_unpin;
mod message_unreact;
mod permissions_set;
mod permissions_set_member;
mod permissions_set_default;
mod permissions_sync;
mod room_activity;
pub(crate) mod room_app_shelf;
mod room_app_sign_in;
pub(super) mod running_activities;
pub(crate) mod room_apps;
#[cfg(test)]
pub(crate) mod room_apps_tests;
#[cfg(test)]
mod room_app_shelf_tests;
#[cfg(test)]
mod chat_activities_tests;
#[cfg(test)]
mod activities_off_tests;
#[cfg(test)]
mod room_activity_tests;
mod soundboard_play;
mod stage;
mod stream_preview;
#[cfg(test)]
mod stream_preview_tests;
#[cfg(test)]
mod stage_tests;
#[cfg(test)]
mod voice_chat_tests;
mod forum_posts;
mod threads;
mod typing;
mod voice_capture;
#[cfg(test)]
mod voice_capture_tests;
mod voice_join;
mod voice_rooms;
mod voice_state;
mod voice_status;
mod voice_stop_ring;
pub(crate) mod webhook_create;
mod webhook_fetch_all;

#[cfg(test)]
mod bot_api_tests;

#[cfg(test)]
mod masquerade_tests;
#[cfg(test)]
mod reply_scope_tests;
#[cfg(test)]
mod official_tests;
#[cfg(test)]
mod forward_tests;
#[cfg(test)]
mod poll_tests;
#[cfg(test)]
mod link_safety_tests;

#[cfg(test)]
mod invite_defaults_tests;

#[cfg(test)]
mod masquerade_member_tests;

/// For the activities service only, not in the API's documentation
pub fn activity_service_routes() -> Vec<Route> {
    rocket::routes![room_activity::still_there, room_apps::place, room_apps::avatar, room_apps::launch_keys]
}

/// `/room_apps`: the shelf, for every kind of chat
pub fn shelf_routes() -> (Vec<Route>, OpenApi) {
    openapi_get_routes_spec![room_app_shelf::fetch_shelf, room_app_shelf::fetch_card, room_app_shelf::fetch_link, room_app_shelf::ad_seen]
}

pub fn routes() -> (Vec<Route>, OpenApi) {
    openapi_get_routes_spec![
        channel_ack::ack,
        channel_fetch::fetch,
        members_fetch::fetch_members,
        channel_delete::delete,
        channel_edit::edit,
        invite_create::create_invite,
        message_send::message_send,
        super::e2ee::groups::send_commit,
        super::e2ee::groups::fetch_commits,
        super::e2ee::groups::fetch_group_info,
        message_forward::forward,
        message_request_accept::accept_request,
        message_query::query,
        message_search::search,
        typing::start_typing,
        message_embeds_remove::message_embeds_remove,
        message_pin::message_pin,
        message_fetch::fetch,
        message_edit::edit,
        message_bulk_delete::bulk_delete_messages,
        message_delete::delete,
        message_unpin::message_unpin,
        group_create::create_group,
        group_add_member::add_member,
        group_remove_member::remove_member,
        voice_join::call,
        voice_rooms::make_room,
        voice_rooms::edit_room,
        voice_rooms::add_room_guest,
        voice_rooms::remove_room_guest,
        voice_rooms::remove_from_room,
        voice_rooms::mute_in_room,
        voice_rooms::unmute_in_room,
        voice_stop_ring::stop_ring,
        voice_state::update,
        voice_status::set_status,
        soundboard_play::play_sound,
        call_react::react_in_call,
        stream_preview::set_preview,
        stream_preview::fetch_preview,
        room_activity::fetch_activity,
        room_activity::join_activity,
        room_activity::leave_activity,
        room_activity::steer_watch,
        room_apps::fetch_room_apps,
        room_apps::open_room_app,
        room_apps::fresh_launch_token,
        room_apps::friends,
        room_app_sign_in::authorize_in_room_app,
        room_app_sign_in::authenticate_in_room_app,
        voice_capture::fetch_capture,
        voice_capture::switch_clips,
        voice_capture::set_consent,
        voice_capture::share_clip,
        voice_capture::start_recording,
        voice_capture::stop_recording,
        voice_capture::finish_recording,
        voice_capture::list_captures,
        voice_capture::delete_capture,
        stage::fetch_stage,
        stage::edit_stage,
        stage::end_stage,
        stage::raise_hand,
        stage::lower_hand,
        stage::add_speaker,
        stage::remove_speaker,
        permissions_set::set_role_permissions,
        permissions_set_member::set_member_permissions,
        permissions_set_default::set_default_channel_permissions,
        permissions_sync::sync_permissions,
        threads::create_thread,
        threads::list_threads,
        forum_posts::forum_posts,
        threads::edit_thread,
        threads::add_thread_member,
        threads::remove_thread_member,
        message_react::react_message,
        message_unreact::unreact_message,
        message_clear_reactions::clear_reactions,
        message_polls::vote,
        message_polls::unvote,
        message_polls::voters,
        message_polls::end,
        channel_follows::follow_channel,
        channel_follows::fetch_followers,
        channel_follows::fetch_follows,
        channel_follows::unfollow_channel,
        channel_follows::publish_message,
        webhook_create::create_webhook,
        webhook_fetch_all::fetch_webhooks,
    ]
}

#[cfg(test)]
mod thread_tests;
#[cfg(test)]
mod channel_follow_tests;
#[cfg(test)]
mod private_thread_tests;
#[cfg(test)]
mod thread_permission_tests;
