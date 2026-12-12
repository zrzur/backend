//! Rules for end-to-end encrypted messages (proposal 0023).
//!
//! The server cannot read an encrypted message. It checks only what it can
//! see: that encryption is on, that the chat is a direct message or a
//! private group, that nothing readable travels beside the ciphertext, and
//! that the ciphertext has a sane size.

use base64::Engine;
use revolt_models::v0::DataMessageSend;
use revolt_result::{create_error, Result};

use crate::Channel;

/// Largest MLS ciphertext of one message, once decoded
pub const MAX_CIPHERTEXT: usize = 64 * 1024;

/// Whether this message may be sent encrypted in this channel. A message
/// without `e2ee` passes untouched. `enabled` is `features.e2ee.enabled`
pub fn check_message(channel: &Channel, data: &DataMessageSend, enabled: bool) -> Result<()> {
    let Some(e2ee) = &data.e2ee else {
        return Ok(());
    };
    if !enabled {
        return Err(create_error!(FeatureDisabled {
            feature: "e2ee".to_string()
        }));
    }
    // server channels are never encrypted (K15)
    if !matches!(channel, Channel::DirectMessage { .. } | Channel::Group { .. }) {
        return Err(create_error!(InvalidOperation));
    }
    // nothing readable beside the ciphertext: the server would otherwise
    // store and show what the person thinks is private
    let readable = data.content.as_ref().is_some_and(|text| !text.is_empty())
        || data.embeds.as_ref().is_some_and(|embeds| !embeds.is_empty())
        || data.poll.is_some()
        || data.masquerade.is_some()
        || data.components.as_ref().is_some_and(|blocks| !blocks.is_empty())
        || data.interactions.is_some()
        // a sticker or an invite to play would travel readable too
        || data.sticker.is_some()
        || data.game_invite.is_some();
    if readable {
        return Err(create_error!(InvalidOperation));
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(&e2ee.data)
        .map_err(|_| create_error!(InvalidOperation))?;
    if bytes.is_empty() || bytes.len() > MAX_CIPHERTEXT || e2ee.device.is_empty() {
        return Err(create_error!(InvalidOperation));
    }
    Ok(())
}

/// `FeatureDisabled` unless `features.e2ee.enabled`
pub async fn assert_enabled() -> Result<()> {
    if revolt_config::config().await.features.e2ee.enabled {
        Ok(())
    } else {
        Err(create_error!(FeatureDisabled {
            feature: "e2ee".to_string()
        }))
    }
}

/// A locked blob the server keeps for the delivery service: standard
/// padded base64 of 1 to `max_bytes` bytes
pub fn check_blob(data: &str, max_bytes: usize) -> Result<()> {
    // refuse a huge string before decoding it
    if data.is_empty() || data.len() > max_bytes.div_ceil(3) * 4 {
        return Err(create_error!(InvalidOperation));
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data)
        .map_err(|_| create_error!(InvalidOperation))?;
    if bytes.is_empty() || bytes.len() > max_bytes {
        return Err(create_error!(InvalidOperation));
    }
    Ok(())
}

/// The people of an encrypted chat (a direct message or a private group);
/// any other channel is refused
pub fn chat_recipients(channel: &Channel) -> Result<&Vec<String>> {
    match channel {
        Channel::DirectMessage { recipients, .. } | Channel::Group { recipients, .. } => Ok(recipients),
        _ => Err(create_error!(InvalidOperation)),
    }
}

/// Unix milliseconds, as the delivery-service records keep them
pub fn now_millis() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as i64)
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use revolt_models::v0::{DataMessageE2ee, SendableEmbed};

    fn dm() -> Channel {
        Channel::DirectMessage {
            id: "01DM".into(),
            active: true,
            recipients: vec!["01A".into(), "01B".into()],
            last_message_id: None,
            started_by: vec![],
            stopped_by: vec![],
            request_for: None,
            request_spam: false,
        }
    }

    fn encrypted(data: &str) -> DataMessageSend {
        DataMessageSend {
            e2ee: Some(DataMessageE2ee { epoch: 3, device: "01SESSION".into(), data: data.into() }),
            ..Default::default()
        }
    }

    const CIPHERTEXT: &str = "AAECAwQFBgc="; // 8 bytes

    #[test]
    fn blobs_must_be_base64_within_the_limit() {
        assert!(check_blob(CIPHERTEXT, 8).is_ok());
        assert!(check_blob(CIPHERTEXT, 7).is_err());
        assert!(check_blob("", 8).is_err());
        assert!(check_blob("not base64!", 64).is_err());
    }

    #[test]
    fn only_direct_messages_and_groups_have_chat_recipients() {
        assert_eq!(chat_recipients(&dm()).unwrap().len(), 2);
    }

    #[test]
    fn plain_messages_are_untouched() {
        let plain = DataMessageSend { content: Some("hello".into()), ..Default::default() };
        assert!(check_message(&dm(), &plain, false).is_ok());
    }

    #[test]
    fn an_encrypted_message_passes_in_a_direct_message() {
        assert!(check_message(&dm(), &encrypted(CIPHERTEXT), true).is_ok());
    }

    #[test]
    fn refused_while_the_feature_is_off() {
        assert!(check_message(&dm(), &encrypted(CIPHERTEXT), false).is_err());
    }

    #[test]
    fn refused_with_anything_readable_beside_it() {
        let mut with_text = encrypted(CIPHERTEXT);
        with_text.content = Some("leak".into());
        assert!(check_message(&dm(), &with_text, true).is_err());
        let mut with_embed = encrypted(CIPHERTEXT);
        with_embed.embeds = Some(vec![SendableEmbed::default()]);
        assert!(check_message(&dm(), &with_embed, true).is_err());
        // an empty content string is not text
        let mut empty = encrypted(CIPHERTEXT);
        empty.content = Some(String::new());
        assert!(check_message(&dm(), &empty, true).is_ok());
    }

    #[test]
    fn refused_when_the_ciphertext_is_broken_empty_or_too_big() {
        assert!(check_message(&dm(), &encrypted("not base64!"), true).is_err());
        assert!(check_message(&dm(), &encrypted(""), true).is_err());
        let big = base64::engine::general_purpose::STANDARD.encode(vec![0u8; MAX_CIPHERTEXT + 1]);
        assert!(check_message(&dm(), &encrypted(&big), true).is_err());
        let most = base64::engine::general_purpose::STANDARD.encode(vec![0u8; MAX_CIPHERTEXT]);
        assert!(check_message(&dm(), &encrypted(&most), true).is_ok());
    }
}

/// Whether `device`, named as the sender of an encrypted message, is one of
/// this person's devices (or, from older apps, one of their sessions)
pub async fn senders_device(db: &crate::Database, user_id: &str, device: &str) -> Result<bool> {
    if let Some(found) = db.fetch_e2ee_device(device).await? {
        return Ok(found.user == user_id);
    }
    Ok(db.fetch_session(device).await.is_ok_and(|session| session.user_id == user_id))
}
