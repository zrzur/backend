use std::{collections::HashSet, sync::LazyLock};

use lettre::{
    transport::smtp::{authentication::Credentials, client::Tls},
    SmtpTransport,
};
use regex::Regex;
use revolt_config::ApiSmtp;
use revolt_result::Result;

static SPLIT: LazyLock<Regex> = LazyLock::new(|| Regex::new("([^@]+)(@.+)").unwrap());
static SYMBOL_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new("\\+.+|\\.").unwrap());
static REVOLT_SOURCE_LIST: LazyLock<HashSet<String>> = LazyLock::new(|| {
    include_str!("../../assets/revolt_source_list.txt")
        .split('\n')
        .map(|x| x.into())
        .collect()
});

/// Strip special characters and aliases from emails
pub fn normalise_email(original: String) -> String {
    let split = SPLIT.captures(&original).unwrap();
    let mut clean = SYMBOL_RE
        .replace_all(split.get(1).unwrap().as_str(), "")
        .to_string();

    clean.push_str(split.get(2).unwrap().as_str());
    clean.to_lowercase()
}

/// Create SMTP transport, or `None` when the settings can't make one
pub fn try_create_transport(smtp: &ApiSmtp) -> Option<SmtpTransport> {
    let relay = if smtp.use_starttls == Some(true) {
        SmtpTransport::starttls_relay(&smtp.host).ok()?
    } else {
        SmtpTransport::relay(&smtp.host).ok()?
    };

    let relay = match smtp.port {
        Some(port) => relay.port(u16::try_from(port).ok()?),
        None => relay,
    };

    let relay = if smtp.use_tls == Some(false) {
        relay.tls(Tls::None)
    } else {
        relay
    };

    Some(
        relay
            .credentials(Credentials::new(
                smtp.username.clone(),
                smtp.password.clone(),
            ))
            .build(),
    )
}

/// Create SMTP transport
pub fn create_transport(smtp: &ApiSmtp) -> SmtpTransport {
    try_create_transport(smtp).expect("valid `smtp` settings")
}

/// Send one email with a plain text and an HTML part, as it is (see
/// [`crate::util::mail`] for writing one). Every problem is an error,
/// never a panic: an address that isn't one, settings that can't make a
/// transport, a mail server that refuses.
pub fn send_raw(
    smtp: &ApiSmtp,
    address: &str,
    subject: &str,
    text: String,
    html: String,
) -> Result<()> {
    use lettre::message::{Mailbox, MultiPart};

    let Ok(from) = smtp.from_address.parse::<Mailbox>() else {
        error!("`smtp.from_address` is not an address");
        return Err(create_error!(EmailFailed));
    };
    let Ok(to) = address.parse::<Mailbox>() else {
        return Err(create_error!(EmailFailed));
    };

    let mut builder = lettre::Message::builder()
        .from(from)
        .to(to)
        .subject(subject);
    if let Some(reply_to) = &smtp.reply_to {
        match reply_to.parse::<Mailbox>() {
            Ok(reply_to) => builder = builder.reply_to(reply_to),
            Err(_) => warn!("`smtp.reply_to` is not an address"),
        }
    }

    let Ok(message) = builder.multipart(MultiPart::alternative_plain_html(text, html)) else {
        return Err(create_error!(EmailFailed));
    };

    let Some(sender) = try_create_transport(smtp) else {
        error!("the `smtp` settings can't make a mail transport");
        return Err(create_error!(EmailFailed));
    };

    use lettre::Transport;
    match sender.send(&message) {
        Ok(_) => Ok(()),
        Err(error) => {
            error!("Failed to send email!\nlettre error: {}", error);

            revolt_config::capture_error(&error);

            Err(create_error!(EmailFailed))
        }
    }
}

pub fn validate_email(email: &str) -> Result<()> {
    // Make sure this is an actual email
    if !validator::validate_email(email) {
        return Err(create_error!(IncorrectData {
            with: "email".to_string()
        }));
    }

    // Check if the email is blacklisted
    if let Some(domain) = email.split('@').next_back() {
        if REVOLT_SOURCE_LIST.contains(&domain.to_string()) {
            return Err(create_error!(Blacklisted));
        }
    }

    Ok(())
}
