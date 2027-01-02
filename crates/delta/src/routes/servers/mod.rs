use revolt_rocket_okapi::revolt_okapi::openapi3::OpenApi;
use rocket::Route;

mod audit_log_query;
mod automod;
mod webhook_fetch_all;
mod ban_create;
mod ban_list;
mod ban_remove;
mod channel_create;
mod discover;
mod emoji_list;
pub(crate) mod events;
pub(crate) mod applications;
mod perks;
pub(crate) mod tournaments;
mod insights;
mod invites_fetch;
mod join_requests;
mod linked_roles;
#[cfg(test)]
mod linked_roles_tests;
mod on_join;
mod lobby_answer;
mod tickets;
pub(crate) mod vanity;
pub(crate) mod vanity_reserved;
mod member_edit;
mod member_experimental_query;
mod member_fetch;
mod member_fetch_all;
mod member_remove;
mod message_search;
mod category_edit;
mod category_permissions;
mod permissions_set;
mod permissions_set_default;
mod roles_create;
#[cfg(test)]
mod role_rank_tests;
#[cfg(test)]
mod role_name_style_tests;
mod roles_delete;
mod roles_edit;
mod roles_edit_positions;
mod roles_fetch;
mod rules_accept;
mod room_apps;
mod safety_pause;
mod server_ack;
mod server_create;
#[cfg(test)]
mod creation_limits_tests;
mod server_import;
pub mod discord_move;
#[cfg(test)]
mod discord_move_tests;
pub(crate) mod server_delete;
mod server_edit;
pub(crate) mod server_tags;
#[cfg(test)]
mod server_tags_tests;
mod server_fetch;
mod soundboard;
mod stickers;
#[cfg(test)]
mod stickers_tests;
#[cfg(test)]
mod soundboard_tests;
#[cfg(test)]
mod soundboard_library_tests;

#[cfg(test)]
mod member_timeout_tests;

#[cfg(test)]
mod administrator_tests;

#[cfg(test)]
mod locked_discover_tests;

#[cfg(test)]
mod member_page_tests;

#[cfg(test)]
mod verification_level_tests;

#[cfg(test)]
mod default_notifications_tests;

#[cfg(test)]
mod safety_pause_tests;

#[cfg(test)]
mod automod_tests;

#[cfg(test)]
mod rules_screening_tests;

#[cfg(test)]
mod kick_reason_tests;

#[cfg(test)]
mod message_search_tests;

#[cfg(test)]
mod events_tests;
#[cfg(test)]
mod applications_tests;
#[cfg(test)]
mod tournaments_tests;

#[cfg(test)]
mod events_answers_tests;

#[cfg(test)]
mod events_organiser_tests;

#[cfg(test)]
mod events_notices_tests;

#[cfg(test)]
mod insights_tests;

pub fn routes() -> (Vec<Route>, OpenApi) {
    openapi_get_routes_spec![
        webhook_fetch_all::fetch_server_webhooks,
        server_create::create_server,
        server_import::preview,
        server_import::import,
        discord_move::link_start,
        discord_move::link_finish,
        discord_move::list,
        discord_move::create,
        discord_move::fetch,
        discord_move::bot_added,
        discord_move::build,
        discord_move::announce_channels,
        discord_move::announce,
        discord_move::finish,
        discord_move::cancel,
        discord_move::resume,
        discord_move::roles_fetch,
        discord_move::roles_edit,
        super::applications::server_commands::fetch_server_commands,
        super::applications::install::list_server_apps,
        super::applications::install::uninstall_server_app,
        super::applications::command_permissions::fetch_command_permissions,
        super::applications::command_permissions::fetch_app_commands,
        super::applications::command_permissions::edit_app_command_permissions,
        super::applications::command_permissions::edit_command_permissions,
        server_delete::delete,
        server_fetch::fetch,
        server_edit::edit,
        server_ack::ack,
        channel_create::create_server_channel,
        member_fetch_all::fetch_all,
        member_remove::kick,
        member_fetch::fetch,
        member_edit::edit,
        safety_pause::pause,
        room_apps::set_room_apps,
        super::channels::running_activities::of_server,
        rules_accept::accept,
        automod::fetch,
        automod::set,
        on_join::fetch,
        on_join::set,
        tickets::open,
        tickets::close,
        tickets::reopen,
        tickets::claim,
        tickets::unclaim,
        tickets::remind,
        tickets::delete,
        tickets::panel_create,
        tickets::panel_edit,
        tickets::panel_delete,
        tickets::room_create,
        applications::forms,
        applications::form_create,
        applications::form_edit,
        applications::form_delete,
        applications::panel,
        applications::apply,
        applications::list,
        applications::fetch,
        applications::vote,
        applications::note,
        applications::accept,
        applications::refuse,
        applications::withdraw,
        lobby_answer::answer,
        lobby_answer::remove,
        linked_roles::list,
        linked_roles::set,
        linked_roles::remove,
        linked_roles::claim,
        linked_roles::unclaim,
        vanity::claim,
        vanity::eligibility,
        vanity::remove,
        member_experimental_query::member_experimental_query,
        ban_create::ban,
        ban_remove::unban,
        ban_list::list,
        tournaments::list,
        tournaments::create,
        tournaments::fetch,
        tournaments::edit,
        tournaments::state,
        tournaments::referees,
        tournaments::register,
        tournaments::withdraw,
        tournaments::invite,
        tournaments::accept,
        tournaments::leave,
        tournaments::checkin,
        tournaments::participants,
        tournaments::approve,
        tournaments::reject,
        tournaments::disqualify,
        tournaments::seeds,
        tournaments::matches,
        tournaments::ready,
        tournaments::veto,
        tournaments::schedule,
        tournaments::run_again,
        tournaments::tournament_calendar,
        tournaments::mvp,
        tournaments::vote_mvp,
        tournaments::add_substitute,
        tournaments::remove_substitute,
        tournaments::withdraw_invite,
        tournaments::swap,
        tournaments::report,
        tournaments::resolve,
        tournaments::stream,
        tournaments::commentary_match,
        tournaments::commentary_open,
        tournaments::log,
        perks::perks,
        server_tags::perk_on,
        server_tags::perk_off,
        server_tags::perk_order,
        server_tags::profile,
        events::list,
        events::create,
        events::fetch,
        events::edit,
        events::start,
        events::end,
        events::cancel,
        events::delete,
        events::mark_interested,
        events::unmark_interested,
        events::interested,
        events::publish,
        events::copy,
        events::rsvp_set,
        events::rsvp_remove,
        events::attendees,
        events::attendee_remove,
        events::attendee_seat,
        events::clashes,
        events::stats,
        events::notices_set,
        events::link_set,
        events::link_remove,
        events::invitation_create,
        events::invitations,
        events::invitation_delete,
        insights::fetch,
        join_requests::list,
        join_requests::approve,
        join_requests::reject,
        join_requests::fetch_own,
        join_requests::cancel_own,
        invites_fetch::invites,
        roles_create::create,
        roles_edit::edit,
        roles_fetch::fetch,
        roles_delete::delete,
        permissions_set::set_role_permission,
        permissions_set_default::set_default_server_permissions,
        category_edit::edit_category,
        category_permissions::set_category_role_permission,
        category_permissions::set_category_default_permission,
        emoji_list::list_emoji,
        super::teams::profile::server_teams,
        soundboard::list_sounds,
        soundboard::create_sound,
        soundboard::add_library_sound,
        soundboard::edit_sound,
        soundboard::delete_sound,
        stickers::list_stickers,
        stickers::create_sticker,
        stickers::edit_sticker,
        stickers::delete_sticker,
        roles_edit_positions::edit_role_ranks,
        audit_log_query::query,
        message_search::search_server,
        discover::discover_add::discover_add,
        discover::discover_edit::discover_edit,
        discover::discover_get::discover_get,
        discover::discover_remove::discover_remove,
    ]
}
