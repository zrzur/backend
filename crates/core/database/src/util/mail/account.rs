//! The emails about a person's own account and its security. Each one is
//! best effort: the change it reports is already saved.

use futures::future::BoxFuture;
use revolt_config::config;

use super::{date, date_short, date_time, date_time_row, mask_email, now_ms, send, send_soon, Mail};
use crate::{Account, Database, DeletionInfo};

/// Whom an email speaks to: the name to greet, the `@handle` and the
/// language of the app
#[derive(Clone, Debug)]
pub struct Person {
    pub name: String,
    pub handle: String,
    pub language: &'static str,
}

/// The person behind `user_id`; without a user yet (before onboarding)
/// nobody is named and the email is in English
pub fn person<'a>(db: &'a Database, user_id: &'a str) -> BoxFuture<'a, Person> {
    Box::pin(person_inner(db, user_id))
}

async fn person_inner(db: &Database, user_id: &str) -> Person {
    match db.fetch_user(user_id).await {
        Ok(user) => Person {
            name: user
                .display_name
                .clone()
                .map(|name| name.trim().to_string())
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| user.username.clone()),
            handle: revolt_models::v0::user_handle(&user.username, &user.discriminator),
            language: super::language(user.locale.as_deref()),
        },
        Err(_) => Person {
            name: String::new(),
            handle: String::new(),
            language: super::LANGUAGES[0],
        },
    }
}

/// The email `key` to `user_id`'s person, with `{name}` and `{username}`
/// filled in, written down in the e-mail log for that account
pub fn mail_for<'a>(db: &'a Database, user_id: &'a str, key: &'a str) -> BoxFuture<'a, Mail> {
    Box::pin(async move {
        let person = person(db, user_id).await;
        Mail::new(key, person.language)
            .var("name", person.name)
            .var("username", person.handle)
            .log(db, Some(user_id))
    })
}

/// Sent after a security change on the account: `password-changed`,
/// `mfa-on`, `mfa-off`, `passkey-added`, `passkey-removed` or
/// `recovery-codes`
pub fn security_notice<'a>(db: &'a Database, account: &'a Account, key: &'static str) -> BoxFuture<'a, ()> {
    Box::pin(async move {
        let app = config().await.hosts.app;
        let mail = mail_for(db, &account.id, key).await;
        let when = date_time(mail.language(), now_ms());
        let mail = mail.var("when", when).button_url(format!("{app}/login/reset"));
        send_soon(account.email.clone(), mail).await;
    })
}

/// After the first confirmation of a new account's address
pub fn welcome<'a>(db: &'a Database, account: &'a Account) -> BoxFuture<'a, ()> {
    Box::pin(async move {
        let app = config().await.hosts.app;
        let mail = mail_for(db, &account.id, "welcome").await.button_url(app);
        send_soon(account.email.clone(), mail).await;
    })
}

/// To the address the account had before its email move completed
///
/// With `revert_token` it carries "This wasn't me", which undoes the change;
/// without (an earlier change can still be undone) it points to support.
pub fn email_changed<'a>(
    db: &'a Database,
    account: &'a Account,
    old_email: String,
    revert_token: Option<String>,
) -> BoxFuture<'a, ()> {
    Box::pin(async move {
        let key = if revert_token.is_some() {
            "email-changed"
        } else {
            "email-changed-again"
        };
        let mail = mail_for(db, &account.id, key).await;
        let when = date_time(mail.language(), now_ms());
        let mail = mail
            .var("email", mask_email(&account.email))
            .var("when", when)
            .var("hours", crate::EMAIL_REVERT_HOURS.to_string());
        let mail = match revert_token {
            Some(token) => {
                let app = config().await.hosts.app;
                mail.button_url(format!("{app}/login/revert-email/{}/{token}", account.id))
                    .token(&token)
            }
            None => mail.button_url(format!("mailto:{}", super::contact_email())),
        };
        send_soon(old_email, mail).await;
    })
}

/// A sign-in from a device the account has no session for
pub fn new_sign_in<'a>(db: &'a Database, account: &'a Account, device: String) -> BoxFuture<'a, ()> {
    Box::pin(async move {
        let app = config().await.hosts.app;
        let mail = mail_for(db, &account.id, "new-sign-in").await;
        let when = date_time_row(mail.language(), now_ms());
        let mail = mail
            .row("device", device)
            .row("when", when)
            .button_url(format!("{app}/settings/sessions"));
        send_soon(account.email.clone(), mail).await;
    })
}

/// After the person confirmed deleting their account: the day it is erased
pub fn deletion_scheduled<'a>(db: &'a Database, account: &'a Account) -> BoxFuture<'a, ()> {
    Box::pin(async move {
        let Some(DeletionInfo::Scheduled { after, .. }) = &account.deletion else {
            return;
        };
        let at = crate::epoch_ms(*after);
        let mail = mail_for(db, &account.id, "deletion-scheduled").await;
        let language = mail.language();
        let mail = mail
            .var("date", date(language, at))
            .var("date_short", date_short(language, at))
            .var("contact", crate::ACCOUNT_CONTACT_EMAIL);
        send_soon(account.email.clone(), mail).await;
    })
}

/// The person signed in during the grace period and kept their account
pub fn deletion_cancelled<'a>(db: &'a Database, account: &'a Account) -> BoxFuture<'a, ()> {
    Box::pin(async move {
        let mail = mail_for(db, &account.id, "deletion-cancelled").await;
        let when = date_time(mail.language(), now_ms());
        let mail = mail.var("when", when);
        send_soon(account.email.clone(), mail).await;
    })
}

/// When the account was finally erased; the address and language were read
/// before the erasing
pub fn deletion_done(email: String, locale: Option<String>) -> BoxFuture<'static, ()> {
    Box::pin(async move {
        let mail = Mail::new("deletion-done", super::language(locale.as_deref()));
        send(email, mail).await;
    })
}
