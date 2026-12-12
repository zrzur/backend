use rocket::Route;
use revolt_rocket_okapi::revolt_okapi::openapi3::OpenApi;

pub mod change_age;
mod change_request;
pub mod change_email;
pub mod change_password;
pub mod confirm_deletion;
pub mod create_account;
pub mod create_and_join;
pub mod data_export;
pub mod delete_account;
pub mod disable_account;
pub mod fetch_account;
pub mod password_reset;
pub mod resend_verification;
pub mod revert_email;
pub mod send_password_reset;
pub mod verify_email;

pub fn routes() -> (Vec<Route>, OpenApi) {
    openapi_get_routes_spec![
        create_account::create_account,
        create_and_join::create_and_join,
        resend_verification::resend_verification,
        confirm_deletion::confirm_deletion,
        fetch_account::fetch_account,
        delete_account::delete_account,
        disable_account::disable_account,
        change_password::change_password,
        change_email::change_email,
        change_age::change_age,
        data_export::fetch_data_export,
        data_export::request_data_export,
        data_export::download_data_export,
        verify_email::verify_email,
        verify_email::verify_email_info,
        revert_email::revert_email,
        password_reset::password_reset,
        send_password_reset::send_password_reset,
        change_request::fetch,
        change_request::answer
    ]
}
