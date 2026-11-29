use std::sync::Arc;

use crate::utils::Consumer;

use anyhow::{anyhow, bail, Result};
use async_trait::async_trait;
use base64::{
    engine::{self},
    Engine as _,
};
use lapin::{message::Delivery, Channel as AMQPChannel, Connection};
use revolt_database::{
    events::rabbit::*, util::format_display_name, Database, WebPushSubscription,
};
use web_push::{
    ContentEncoding, IsahcWebPushClient, SubscriptionInfo, SubscriptionKeys, VapidSignatureBuilder,
    WebPushClient, WebPushError, WebPushMessageBuilder,
};

#[derive(Clone)]
#[allow(unused)]
pub struct VapidOutboundConsumer {
    db: Database,
    connection: Arc<Connection>,
    channel: Arc<AMQPChannel>,
    client: IsahcWebPushClient,
    pkey: Arc<Vec<u8>>,
}

#[async_trait]
impl Consumer for VapidOutboundConsumer {
    async fn create(
        db: Database,
        connection: Arc<Connection>,
        channel: Arc<AMQPChannel>,
    ) -> Self {
        let config = revolt_config::config().await;

        if config.pushd.vapid.private_key.is_empty() || config.pushd.vapid.public_key.is_empty() {
            panic!("no Vapid keys present");
        }

        let web_push_private_key = Arc::new(
            engine::general_purpose::URL_SAFE_NO_PAD
                .decode(config.pushd.vapid.private_key)
                .expect("valid `VAPID_PRIVATE_KEY`"),
        );

        Self {
            db,
            connection,
            channel,
            client: IsahcWebPushClient::new().unwrap(),
            pkey: web_push_private_key,
        }
    }

    fn channel(&self) -> &Arc<AMQPChannel> {
        &self.channel
    }

    async fn consume(&self, delivery: Delivery) -> Result<()> {
        let payload: PayloadToService = serde_json::from_slice(&delivery.data)?;

        let endpoint = payload
            .extras
            .get("endpoint")
            .ok_or_else(|| anyhow!("missing endpoint"))?
            .clone();

        // Saved before endpoints were checked: never send to it, and drop it
        if !WebPushSubscription::web_endpoint_is_allowed(&endpoint) {
            if let Err(err) = self
                .db
                .remove_push_subscription_by_session_id(&payload.session_id)
                .await
            {
                revolt_config::capture_error(&err);
            }
            return Ok(());
        }

        let subscription = SubscriptionInfo {
            endpoint,
            keys: SubscriptionKeys {
                auth: payload.token,
                p256dh: payload
                    .extras
                    .get("p256dh")
                    .ok_or_else(|| anyhow!("missing p256dh"))?
                    .clone(),
            },
        };

        let payload_body = match payload.notification {
            PayloadKind::FRReceived(alert) => {
                // before the name takes its display name out of the user
                let icon = avatar_url(&alert.from_user).await;
                let name = alert
                    .from_user
                    .display_name
                    .or(Some(revolt_models::v0::user_handle(&alert.from_user.username, &alert.from_user.discriminator)))
                    .clone()
                    .ok_or_else(|| anyhow!("missing name"))?;

                friend_push_payload(
                    &format!("{} sent you a friend request", name),
                    &alert.from_user.id,
                    Some(icon),
                )?
            }
            PayloadKind::FRAccepted(alert) => {
                // before the name takes its display name out of the user
                let icon = avatar_url(&alert.accepted_user).await;
                let name = alert
                    .accepted_user
                    .display_name
                    .or(Some(revolt_models::v0::user_handle(&alert.accepted_user.username, &alert.accepted_user.discriminator)))
                    .clone()
                    .ok_or_else(|| anyhow!("missing name"))?;

                friend_push_payload(
                    &format!("{} accepted your friend request", name),
                    &alert.accepted_user.id,
                    Some(icon),
                )?
            }
            PayloadKind::Generic(alert) => generic_push_payload(&alert)?,
            PayloadKind::MessageNotification(alert) => message_push_payload(&alert)?,
            PayloadKind::DmCallStartEnd(alert) => {
                let channel = self.db.fetch_channel(&alert.channel_id).await?;
                let initiator_name =
                    format_display_name(&self.db, &alert.initiator_id, channel.server()).await?;
                let group = match &channel {
                    revolt_database::Channel::DirectMessage { .. } => None,
                    revolt_database::Channel::Group { name, .. } => Some(name.clone()),
                    _ => bail!("Invalid DmCallStart/End channel type"),
                };

                call_push_payload(
                    &initiator_name,
                    group.as_deref(),
                    &alert.channel_id,
                    alert.ended,
                    alert.reason,
                )?
            }
            PayloadKind::BadgeUpdate(_) => {
                bail!("Vapid cannot handle badge updates and they should not be sent here.");
            }
        };

        // Apple's push service (Safari, iPhone home-screen apps) refuses a
        // signature without a contact ("sub"), and the refusal used to drop
        // the subscription as if it had expired (owner, 2026-11-29)
        let mut signature = VapidSignatureBuilder::from_pem(
            std::io::Cursor::new(self.pkey.as_ref()),
            &subscription,
        )?;
        signature.add_claim("sub", vapid_contact(&revolt_config::config().await.hosts.app));
        let signature = signature.build()?;

        let mut builder = WebPushMessageBuilder::new(&subscription);
        builder.set_vapid_signature(signature);

        // aes128gcm (RFC 8291): every push service reads it; Apple's reads
        // nothing else (the old draft encoding, aesgcm, was used)
        builder.set_payload(ContentEncoding::Aes128Gcm, payload_body.as_bytes());
        // a phone that is off for a while still gets it within a day
        builder.set_ttl(PUSH_TTL_SECS);

        let msg = builder.build()?;

        match self.client.send(msg).await {
            // the browser dropped the subscription (gone, or never valid):
            // it was kept and tried again for every message
            Err(
                WebPushError::Unauthorized
                | WebPushError::EndpointNotValid
                | WebPushError::EndpointNotFound,
            ) => {
                if let Err(err) = self
                    .db
                    .remove_push_subscription_by_session_id(&payload.session_id)
                    .await
                {
                    revolt_config::capture_error(&err);
                }
            }
            res => {
                res?;
            }
        };

        Ok(())
    }
}

/// How long a push service keeps a push for a device that is off (seconds)
const PUSH_TTL_SECS: u32 = 24 * 60 * 60;

/// The longest message text a push carries (characters)
const BODY_CHARS: usize = 280;

/// Who runs this push sender, in its signature: the app's address, or an
/// address to write to when the app has no https address (development)
fn vapid_contact(app_host: &str) -> String {
    if app_host.starts_with("https://") {
        app_host.trim_end_matches('/').to_string()
    } else {
        "mailto:support@zrzur.com".to_string()
    }
}

/// A text cut to `max` characters (never inside a character), with "…"
fn shorten(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut short: String = text.chars().take(max).collect();
    short.push('…');
    short
}

/// The page of a full app link (`https://app…/channel/…`): the service
/// worker opens it on its own origin, so a host written another way
/// (www, a trailing slash) no longer makes the click do nothing
fn app_path(url: &str) -> String {
    match url.find("/channel/") {
        Some(start) => url[start..].to_string(),
        None => url.to_string(),
    }
}

/// The web push for a message: only what the notification shows. It
/// carried the whole message and channel objects (the text up to three
/// times): a long message, or one with a link preview, went over the push
/// size limit (about 4 KB) and never arrived (owner, 2026-11-29).
fn message_push_payload(alert: &revolt_models::v0::PushNotification) -> Result<String> {
    use revolt_models::v0::Channel;

    let author = &alert.author;
    let title = match &alert.channel {
        Channel::DirectMessage { .. } | Channel::SavedMessages { .. } => author.clone(),
        Channel::Group { name, .. } => format!("{author} in {name}"),
        Channel::TextChannel { name, .. } => format!("{author} in #{name}"),
    };

    let mut payload = serde_json::Map::new();
    payload.insert("title".into(), title.into());
    payload.insert("body".into(), shorten(&alert.body, BODY_CHARS).into());
    payload.insert("icon".into(), alert.icon.clone().into());
    payload.insert("tag".into(), alert.tag.clone().into());
    payload.insert("url".into(), app_path(&alert.url).into());
    payload.insert("timestamp".into(), (alert.timestamp * 1000).into());
    if let Some(image) = &alert.image {
        payload.insert("image".into(), image.clone().into());
    }
    Ok(serde_json::to_string(&payload)?)
}

/// A notification from Zrzur itself (a test from Settings): small, its own
/// tag, and a click opens the page it names
fn generic_push_payload(alert: &GenericPayload) -> Result<String> {
    let mut payload = serde_json::Map::new();
    payload.insert("title".into(), alert.title.clone().into());
    payload.insert("body".into(), shorten(&alert.body, BODY_CHARS).into());
    payload.insert("tag".into(), "zrzur".into());
    // shown even over the open page it was asked from (the service worker
    // leaves other pushes to a visible page)
    payload.insert("always".into(), true.into());
    payload.insert(
        "url".into(),
        alert.url.clone().unwrap_or_else(|| "/".to_string()).into(),
    );
    if let Some(icon) = &alert.icon {
        payload.insert("icon".into(), icon.clone().into());
    }
    Ok(serde_json::to_string(&payload)?)
}

/// The link a friend-request notification opens: the Friends page, which
/// opens this person's profile. Relative: the service worker resolves it
/// against its own origin and opens nothing outside it.
pub(crate) fn friend_profile_url(user_id: &str) -> String {
    format!("/friends?profile={user_id}")
}

/// The same link in full, for Apple pushes, which have no origin to resolve
/// it against (message pushes send `{app}/channel/...` the same way)
pub(crate) fn friend_profile_app_url(app_host: &str, user_id: &str) -> String {
    format!("{}{}", app_host.trim_end_matches('/'), friend_profile_url(user_id))
}

/// The picture of a person in a push, as message pushes have it
async fn avatar_url(user: &revolt_database::User) -> String {
    let config = revolt_config::config().await;
    match &user.avatar {
        Some(avatar) => format!("{}/avatars/{}", config.hosts.autumn, avatar.id),
        None => format!("{}/users/{}/default_avatar", config.hosts.api, user.id),
    }
}

/// The web push for a friend request, received or accepted. It used to carry
/// only `body`, so a click opened the app's front page; now it opens the
/// person's profile. One notification per person: a newer one replaces it.
fn friend_push_payload(body: &str, user_id: &str, icon: Option<String>) -> Result<String> {
    let mut payload = serde_json::Map::new();
    payload.insert("title".into(), "Zrzur".into());
    payload.insert("body".into(), body.into());
    payload.insert("url".into(), friend_profile_url(user_id).into());
    payload.insert("tag".into(), format!("friend-{user_id}").into());
    if let Some(icon) = icon {
        payload.insert("icon".into(), icon.into());
    }
    Ok(serde_json::to_string(&payload)?)
}

/// The web push for a DM or group call. Ringing and its end share a tag, so
/// the end replaces the "is calling you" notification instead of adding a
/// second one (it used to repeat "is calling you" when the call ended).
fn call_push_payload(
    initiator_name: &str,
    group: Option<&str>,
    channel_id: &str,
    ended: bool,
    reason: Option<revolt_database::events::client::RingEndReason>,
) -> Result<String> {
    use revolt_database::events::client::RingEndReason;

    let body = match (ended, reason, group) {
        (false, _, None) => format!("{initiator_name} is calling you"),
        (false, _, Some(group)) => format!("{initiator_name} is calling your group, {group}"),
        (true, Some(RingEndReason::Missed), _) => format!("Missed call from {initiator_name}"),
        (true, Some(RingEndReason::Declined), _) => {
            format!("You declined the call from {initiator_name}")
        }
        (true, Some(RingEndReason::Answered), _) => {
            format!("Call with {initiator_name} answered on another device")
        }
        (true, _, _) => format!("The call from {initiator_name} ended"),
    };

    let mut payload = serde_json::Map::new();
    payload.insert("title".into(), group.unwrap_or(initiator_name).into());
    payload.insert("body".into(), body.into());
    payload.insert("tag".into(), format!("call-{channel_id}").into());
    payload.insert("url".into(), format!("/channel/{channel_id}").into());
    payload.insert(
        "call".into(),
        if ended { "ended" } else { "ringing" }.into(),
    );
    Ok(serde_json::to_string(&payload)?)
}

#[cfg(test)]
mod friend_tests {
    use super::{friend_profile_app_url, friend_push_payload};

    const ID: &str = "01HZX5Q2N7V3K8M4P6R9T0W1YA";

    fn payload(icon: Option<&str>) -> serde_json::Value {
        serde_json::from_str(
            &friend_push_payload("Lina sent you a friend request", ID, icon.map(String::from))
                .unwrap(),
        )
        .unwrap()
    }

    #[test]
    fn a_friend_request_opens_the_profile() {
        let push = payload(None);
        assert_eq!(push["url"], format!("/friends?profile={ID}"));
        // relative: the service worker keeps it on its own origin
        assert!(push["url"].as_str().unwrap().starts_with('/'));
    }

    #[test]
    fn the_old_body_stays_and_a_title_and_tag_come_with_it() {
        let push = payload(None);
        assert_eq!(push["body"], "Lina sent you a friend request");
        assert_eq!(push["title"], "Zrzur");
        assert_eq!(push["tag"], format!("friend-{ID}"));
        assert!(push.get("icon").is_none());
    }

    #[test]
    fn the_apple_push_link_is_whole() {
        let url = format!("https://app.zrzur.com/friends?profile={ID}");
        assert_eq!(friend_profile_app_url("https://app.zrzur.com", ID), url);
        // a host written with a closing slash gives no double slash
        assert_eq!(friend_profile_app_url("https://app.zrzur.com/", ID), url);
    }

    #[test]
    fn the_icon_is_the_persons_picture_when_given() {
        let push = payload(Some("https://cdn.example/avatars/A1"));
        assert_eq!(push["icon"], "https://cdn.example/avatars/A1");
    }
}

#[cfg(test)]
mod tests {
    use super::call_push_payload;
    use revolt_database::events::client::RingEndReason;

    fn payload(ended: bool, reason: Option<RingEndReason>, group: Option<&str>) -> serde_json::Value {
        serde_json::from_str(&call_push_payload("Lina", group, "C1", ended, reason).unwrap())
            .unwrap()
    }

    #[test]
    fn ringing_and_its_end_share_one_notification() {
        let ringing = payload(false, None, None);
        assert_eq!(ringing["body"], "Lina is calling you");
        assert_eq!(ringing["call"], "ringing");
        let ended = payload(true, Some(RingEndReason::Missed), None);
        assert_eq!(ended["tag"], ringing["tag"]);
        assert_eq!(ended["url"], "/channel/C1");
        assert_eq!(ended["call"], "ended");
    }

    #[test]
    fn the_end_never_says_calling_again() {
        for reason in [
            None,
            Some(RingEndReason::Missed),
            Some(RingEndReason::Declined),
            Some(RingEndReason::Answered),
            Some(RingEndReason::Stopped),
            Some(RingEndReason::Ended),
        ] {
            let body = payload(true, reason, Some("Team"))["body"].to_string();
            assert!(!body.contains("calling"), "{reason:?}: {body}");
        }
        assert_eq!(payload(true, Some(RingEndReason::Missed), None)["body"], "Missed call from Lina");
    }

    #[test]
    fn a_group_call_names_the_group() {
        let ringing = payload(false, None, Some("Team"));
        assert_eq!(ringing["title"], "Team");
        assert_eq!(ringing["body"], "Lina is calling your group, Team");
    }
}

#[cfg(test)]
mod payload_tests {
    use super::{app_path, shorten, vapid_contact, BODY_CHARS};

    #[test]
    fn a_long_message_is_cut_so_the_push_fits() {
        let long = "س".repeat(5000);
        let short = shorten(&long, BODY_CHARS);
        assert_eq!(short.chars().count(), BODY_CHARS + 1);
        assert!(short.ends_with('…'));
        // well under the push size limit (about 4 KB), Arabic included
        assert!(short.len() < 1200);
        assert_eq!(shorten("hi", BODY_CHARS), "hi");
    }

    #[test]
    fn a_click_opens_the_page_on_the_apps_own_origin() {
        assert_eq!(
            app_path("https://app.zrzur.com/channel/C1/M1"),
            "/channel/C1/M1"
        );
        assert_eq!(app_path("https://www.zrzur.com//channel/C1"), "/channel/C1");
        assert_eq!(app_path("/friends"), "/friends");
    }

    #[test]
    fn the_signature_names_who_sends() {
        assert_eq!(vapid_contact("https://app.zrzur.com/"), "https://app.zrzur.com");
        assert_eq!(
            vapid_contact("http://localhost:5173"),
            "mailto:support@zrzur.com"
        );
    }
}
