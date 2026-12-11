//! Bluesky (P7-15). There is no sign-in page to send people to: a handle is
//! a domain name, so the person proves the handle is theirs the way the AT
//! Protocol itself does, with a DNS TXT record or a file on that domain (or,
//! for handles under a host such as `bsky.social`, with a code in their
//! profile description). No developer account is needed.
//!
//! 1. Start: we answer with a code, `zrzur-verify=<user id>`.
//! 2. The person puts it at `_zrzur.<handle>` (TXT), at
//!    `https://<handle>/.well-known/zrzur-verify`, or in their profile text.
//! 3. Finish: we resolve the handle to its DID (`_atproto.<handle>` TXT or
//!    `/.well-known/atproto-did`), check that the DID names the handle back
//!    (PLC directory or did:web), then look for the code.

use std::time::Duration;

use revolt_config::{config, ApiConnectionBluesky};
use revolt_database::{Database, LinkedAccount, User, LINKED_CONSENT_VERSION};
use revolt_models::v0;
use revolt_result::{create_error, Result};
use rocket::{serde::json::Json, State};
use rocket_empty::EmptyResponse;
use serde_json::Value;
use validator::Validate;

use super::connections_oauth::{now_ms, owner_view};
use crate::util::{linked_roles::unlink, ownership_probe};

const SERVICE: &str = "bluesky";

async fn enabled_config() -> Result<ApiConnectionBluesky> {
    let bluesky = config().await.api.connections.bluesky;
    if bluesky.enabled {
        Ok(bluesky)
    } else {
        Err(create_error!(FeatureDisabled {
            feature: SERVICE.to_string()
        }))
    }
}

pub async fn available() -> bool {
    config().await.api.connections.bluesky.enabled
}

fn no_bots(user: &User) -> Result<()> {
    if user.bot.is_some() {
        Err(create_error!(IsBot))
    } else {
        Ok(())
    }
}

/// A handle as the AT Protocol writes it: a domain name, lowercase, at
/// least two labels, no IP address.
pub fn normalize_handle(input: &str) -> Option<String> {
    let handle = input.trim().trim_start_matches('@').trim_end_matches('.').to_ascii_lowercase();
    if handle.len() < 3 || handle.len() > 253 {
        return None;
    }
    let labels: Vec<&str> = handle.split('.').collect();
    if labels.len() < 2 {
        return None;
    }
    for label in &labels {
        if label.is_empty()
            || label.len() > 63
            || label.starts_with('-')
            || label.ends_with('-')
            || !label.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        {
            return None;
        }
    }
    // the last label is a top-level domain: never all digits (no IPs)
    if labels.last()?.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some(handle)
}

/// `did:plc:<24 base32>` or `did:web:<the handle itself>`
fn valid_did(did: &str, handle: &str) -> bool {
    if let Some(id) = did.strip_prefix("did:plc:") {
        return id.len() == 24 && id.bytes().all(|b| b.is_ascii_lowercase() || (b'2'..=b'7').contains(&b));
    }
    did.strip_prefix("did:web:") == Some(handle)
}

fn code_for(user_id: &str) -> String {
    format!("zrzur-verify={user_id}")
}

/// JSON from the PLC directory or the AppView (addresses from the server's
/// config). Tests never reach the network: they get `json:<url>`.
async fn fetch_json(url: &str) -> Option<Value> {
    #[cfg(test)]
    return ownership_probe::test_answer(&format!("json:{url}"))
        .and_then(|lines| serde_json::from_str(&lines.join("\n")).ok());
    #[cfg(not(test))]
    return {
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(5))
            .user_agent("Zrzur-Verification/1")
            .build()
            .ok()?;
        let response = client.get(url).send().await.ok()?;
        if !response.status().is_success() {
            return None;
        }
        response.json().await.ok()
    };
}

/// The DID the handle points to, if it points to exactly one
async fn resolve_did(handle: &str) -> Option<String> {
    let mut found: Vec<String> = ownership_probe::lookup_txt(&format!("_atproto.{handle}"))
        .await
        .into_iter()
        .filter_map(|value| value.strip_prefix("did=").map(str::to_string))
        .collect();
    if found.is_empty() {
        found = ownership_probe::fetch_website_file(handle, "/.well-known/atproto-did")
            .await
            .into_iter()
            .take(1)
            .collect();
    }
    found.dedup();
    match found.as_slice() {
        [did] if valid_did(did, handle) => Some(did.clone()),
        _ => None,
    }
}

/// The DID names the handle back (the handle is not just borrowed)
async fn did_claims_handle(config: &ApiConnectionBluesky, did: &str, handle: &str) -> bool {
    if did.starts_with("did:web:") {
        // valid_did: did:web is the handle's own domain
        return true;
    }
    let Some(document) = fetch_json(&format!("{}/{did}", config.plc_base.trim_end_matches('/'))).await else {
        return false;
    };
    let wanted = format!("at://{handle}");
    document["alsoKnownAs"]
        .as_array()
        .is_some_and(|names| names.iter().any(|n| n.as_str() == Some(wanted.as_str())))
}

/// # Start Linking Bluesky
///
/// Returns the code to put up and where it may go.
#[openapi(tag = "User Information")]
#[post("/@me/connections/bluesky/start", data = "<data>")]
pub async fn bluesky_start(user: User, data: Json<v0::DataBlueskyStart>) -> Result<Json<v0::BlueskyChallenge>> {
    no_bots(&user)?;
    enabled_config().await?;
    let data = data.into_inner();
    data.validate()
        .map_err(|error| revolt_database::util::validation::validation_failed(&error))?;
    let handle = normalize_handle(&data.handle).ok_or_else(|| create_error!(InvalidOperation))?;
    Ok(Json(v0::BlueskyChallenge {
        code: code_for(&user.id),
        dns_name: format!("_zrzur.{handle}"),
        file_url: format!("https://{handle}/.well-known/zrzur-verify"),
        profile: true,
        handle,
    }))
}

/// # Finish Linking Bluesky
///
/// Checks the handle and the code, then links it. Starts hidden, like every
/// new link.
#[openapi(tag = "User Information")]
#[post("/@me/connections/bluesky/finish", data = "<data>")]
pub async fn bluesky_finish(
    db: &State<Database>,
    user: User,
    data: Json<v0::DataBlueskyStart>,
) -> Result<Json<v0::ServiceAccount>> {
    no_bots(&user)?;
    let config = enabled_config().await?;
    let data = data.into_inner();
    data.validate()
        .map_err(|error| revolt_database::util::validation::validation_failed(&error))?;
    let handle = normalize_handle(&data.handle).ok_or_else(|| create_error!(InvalidOperation))?;

    let did = resolve_did(&handle).await.ok_or_else(|| create_error!(LinkedSignInFailed))?;
    if !did_claims_handle(&config, &did, &handle).await {
        return Err(create_error!(LinkedSignInFailed));
    }
    let profile = fetch_json(&format!(
        "{}/xrpc/app.bsky.actor.getProfile?actor={did}",
        config.appview_base.trim_end_matches('/')
    ))
    .await;

    let code = code_for(&user.id);
    let in_dns = ownership_probe::lookup_txt(&format!("_zrzur.{handle}"))
        .await
        .iter()
        .any(|value| value.trim() == code);
    let in_file = !in_dns
        && ownership_probe::fetch_website_file(&handle, "/.well-known/zrzur-verify")
            .await
            .iter()
            .any(|line| *line == code);
    let in_profile = profile
        .as_ref()
        .and_then(|p| p["description"].as_str())
        .is_some_and(|text| text.split_whitespace().any(|word| word == code));
    if !(in_dns || in_file || in_profile) {
        return Err(create_error!(LinkedSignInFailed));
    }

    if let Some(other) = db.fetch_linked_account_owner(SERVICE, &did).await? {
        if other != user.id {
            return Err(create_error!(LinkedAccountTaken));
        }
    }
    let now = now_ms();
    let previous = db.fetch_linked_account(&user.id, SERVICE).await?;
    let same = previous.as_ref().filter(|p| p.external_id == did);
    let display_name = profile
        .as_ref()
        .and_then(|p| p["displayName"].as_str())
        .map(|name| name.chars().take(64).collect::<String>())
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| handle.clone());
    let avatar_url = profile
        .as_ref()
        .and_then(|p| p["avatar"].as_str())
        .filter(|url| url.starts_with("https://cdn.bsky.app/"))
        .map(str::to_string);
    let account = LinkedAccount {
        id: LinkedAccount::key(&user.id, SERVICE),
        user_id: user.id.clone(),
        service: SERVICE.into(),
        external_id: did,
        display_name,
        profile_url: format!("https://bsky.app/profile/{handle}"),
        shown: same.is_some_and(|p| p.shown),
        linked_at: same.map_or(now, |p| p.linked_at),
        refreshed_at: now,
        consent: LINKED_CONSENT_VERSION,
        avatar_url,
        ..Default::default()
    };
    db.save_linked_account(&account).await?;
    Ok(Json(owner_view(account)))
}

/// # Edit Bluesky Link
///
/// Show or hide it on your profile.
#[openapi(tag = "User Information")]
#[patch("/@me/connections/bluesky", data = "<data>")]
pub async fn bluesky_edit(
    db: &State<Database>,
    user: User,
    data: Json<v0::DataEditServiceAccount>,
) -> Result<Json<v0::ServiceAccount>> {
    no_bots(&user)?;
    let data = data.into_inner();
    if data.shown_repos.is_some() {
        return Err(create_error!(InvalidOperation));
    }
    let mut account = db
        .fetch_linked_account(&user.id, SERVICE)
        .await?
        .ok_or_else(|| create_error!(NotFound))?;
    if let Some(shown) = data.shown {
        account.shown = shown;
    }
    db.save_linked_account(&account).await?;
    Ok(Json(owner_view(account)))
}

/// # Disconnect Bluesky
///
/// Removes the link, and every linked role it gave.
#[openapi(tag = "User Information")]
#[delete("/@me/connections/bluesky")]
pub async fn bluesky_disconnect(db: &State<Database>, user: User) -> Result<EmptyResponse> {
    no_bots(&user)?;
    unlink(db, &user.id, SERVICE).await?;
    Ok(EmptyResponse)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handles_are_domain_names() {
        assert_eq!(normalize_handle("@Maher.bsky.social").as_deref(), Some("maher.bsky.social"));
        assert_eq!(normalize_handle("example.com.").as_deref(), Some("example.com"));
        for bad in ["localhost", "1.2.3.4", "-a.com", "a..com", "a_b.com", "a.com/x", ""] {
            assert!(normalize_handle(bad).is_none(), "{bad}");
        }
        assert!(valid_did("did:plc:abcdefghijklmnopqrstuvwx", "a.com"));
        assert!(!valid_did("did:plc:short", "a.com"));
        assert!(valid_did("did:web:a.com", "a.com"));
        assert!(!valid_did("did:web:other.com", "a.com"));
    }
}
