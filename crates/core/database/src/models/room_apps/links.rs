//! Links to an activity with words and a picture of their own. The owner makes
//! some that stay; the activity's own server makes others while people play,
//! and those run out. The name and the look beside the words are always the
//! approved ones, so a link never passes for another activity.
use revolt_models::v0::{DataCreateRoomAppLink, RoomAppLink};
use revolt_result::Result;

use super::model::{line, wrong};

/// Links that stay, of one activity
pub const ROOM_APP_LINKS_STAY: u64 = 50;
/// Links that run out, of one activity at a time
pub const ROOM_APP_LINKS_SHORT: u64 = 5000;
/// How long those are good
pub const ROOM_APP_LINK_LASTS: i64 = 30 * 24 * 60 * 60 * 1000;
const TITLE: usize = 60;
const TEXT: usize = 160;

/// The word a page hears from a link: safe in an address as it is
pub fn is_custom_id(word: &str) -> bool {
    (1..=64).contains(&word.len()) && word.bytes().all(|b| b.is_ascii_alphanumeric() || b"._~-".contains(&b))
}

/// The link these words make, still without its picture
pub fn new_room_app_link(app: &str, data: &DataCreateRoomAppLink, stays: bool, now: i64) -> Result<RoomAppLink> {
    let title = line(&data.title, TITLE, "link_title")?;
    if title.is_empty() {
        return Err(wrong("link_title"));
    }
    if data.custom_id.as_deref().is_some_and(|word| !is_custom_id(word)) {
        return Err(wrong("custom_id"));
    }
    Ok(RoomAppLink {
        id: ulid::Ulid::new().to_string(),
        app: app.to_owned(),
        title,
        description: line(&data.description, TEXT, "link_description")?,
        picture: None,
        custom_id: data.custom_id.clone(),
        created_at: now,
        until: (!stays).then_some(now + ROOM_APP_LINK_LASTS),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_link_says_plain_words() {
        let data = |title: &str, description: &str, custom: Option<&str>| DataCreateRoomAppLink {
            title: title.into(),
            description: description.into(),
            picture: None,
            custom_id: custom.map(Into::into),
        };
        let link = new_room_app_link("B", &data(" Your turn ", "Move 12", Some("game-7.12")), false, 1000).unwrap();
        assert_eq!((link.title.as_str(), link.until), ("Your turn", Some(1000 + ROOM_APP_LINK_LASTS)));
        assert_eq!(new_room_app_link("B", &data("Win", "", None), true, 1000).unwrap().until, None);
        let long = "x".repeat(61);
        for (title, text, custom) in [("", "", None), ("  ", "", None), (long.as_str(), "", None), ("a\nb", "", None), ("a\u{202e}b", "", None), ("a", "b\nc", None), ("a", "", Some("")), ("a", "", Some("a b")), ("a", "", Some("a&t=1"))] {
            assert!(new_room_app_link("B", &data(title, text, custom), true, 0).is_err(), "{title:?} {text:?} {custom:?}");
        }
    }
}
