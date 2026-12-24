//! What a team may be called and say. Names, tags and descriptions go
//! through the same checks as other public names on Zrzur: the platform word
//! list (as profile text), the rule that nothing may pass for Zrzur (as
//! user, bot and webhook names), and the names kept for the project (as
//! custom invite links, `servers::vanity_reserved`).

use revolt_database::{Database, passes_for_official};
use revolt_models::v0;
use revolt_result::{Result, create_error};

use crate::routes::servers::vanity_reserved::is_reserved;

/// Characters a team name may hold besides letters, digits and spaces
const NAME_MARKS: &[char] = &['-', '_', '.', '\'', '&', '!', '#', '+', ':', '|'];

/// Tags that would look official (tags are short, so the invite-link list,
/// which keeps ordinary words like "pro", would be too strict for them)
const RESERVED_TAGS: &[&str] = &[
    "ZR", "ZRZ", "ZRZR", "ZRZU", "STAF", "STF", "ADM", "ADMN", "MOD", "MODS", "SYS", "OFFL",
    "OFCL", "TEAM", "زرز", "زرزو",
];

pub fn invalid(field: &str, reason: &str) -> revolt_result::Error {
    create_error!(TeamInvalid {
        field: field.to_string(),
        reason: reason.to_string(),
    })
}

/// Stop a text the platform word list matches
async fn refuse_words(db: &Database, field: &str, text: &str) -> Result<()> {
    if revolt_database::check_platform_words(db, text).await?.is_some() {
        return Err(invalid(field, "filtered"));
    }
    Ok(())
}

/// A name as stored: spaces trimmed and collapsed; 2 to 32 characters of
/// letters, digits, spaces and a few marks
pub fn clean_name(name: &str) -> Result<String> {
    let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
    let count = name.chars().count();
    if !(2..=32).contains(&count) {
        return Err(invalid("name", "length"));
    }
    if !name
        .chars()
        .all(|c| c.is_alphanumeric() || c == ' ' || NAME_MARKS.contains(&c))
        || !name.chars().any(char::is_alphanumeric)
    {
        return Err(invalid("name", "characters"));
    }
    Ok(name)
}

/// Whether a name is kept for Zrzur
pub fn name_is_reserved(name: &str) -> bool {
    if passes_for_official(name) {
        return true;
    }
    let slug = name
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    is_reserved(&slug)
}

/// A team name, cleaned and checked (not yet for being taken). `owner`: the
/// platform's owner, who may take the names kept for Zrzur
/// ([`revolt_database::is_platform_owner`]).
pub async fn check_name(db: &Database, name: &str, owner: bool) -> Result<String> {
    let name = clean_name(name)?;
    if !owner && name_is_reserved(&name) {
        return Err(invalid("name", "reserved"));
    }
    refuse_words(db, "name", &name).await?;
    Ok(name)
}

/// A tag as stored: 2 to 4 letters (A-Z, Arabic) or digits, Latin letters
/// in capitals
pub fn clean_tag(tag: &str) -> Result<String> {
    let tag: String = tag.trim().to_uppercase();
    let count = tag.chars().count();
    if !(2..=4).contains(&count) {
        return Err(invalid("tag", "length"));
    }
    let allowed = |c: char| {
        c.is_ascii_uppercase()
            || c.is_ascii_digit()
            // Arabic letters
            || ('\u{0621}'..='\u{064A}').contains(&c)
            || ('\u{0671}'..='\u{06D3}').contains(&c)
            // Arabic-Indic digits
            || ('\u{0660}'..='\u{0669}').contains(&c)
    };
    if !tag.chars().all(allowed) {
        return Err(invalid("tag", "characters"));
    }
    Ok(tag)
}

pub fn tag_is_reserved(tag: &str) -> bool {
    RESERVED_TAGS.contains(&tag) || passes_for_official(tag)
}

/// A team tag, cleaned and checked. Tags may repeat across teams. `owner`:
/// as for [`check_name`].
pub async fn check_tag(db: &Database, tag: &str, owner: bool) -> Result<String> {
    let tag = clean_tag(tag)?;
    if !owner && tag_is_reserved(&tag) {
        return Err(invalid("tag", "reserved"));
    }
    refuse_words(db, "tag", &tag).await?;
    Ok(tag)
}

/// A free text others read: trimmed, at most `max` characters, through the
/// word list. Empty means none.
pub async fn check_text(db: &Database, field: &str, text: &str, max: usize) -> Result<Option<String>> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(None);
    }
    if text.chars().count() > max {
        return Err(invalid(field, "length"));
    }
    refuse_words(db, field, text).await?;
    Ok(Some(text.to_string()))
}

/// A list of short names (games): trimmed, empty ones and repeats dropped,
/// at most `max_items` of at most `max_len` characters
pub async fn check_list(
    db: &Database,
    field: &str,
    items: &[String],
    max_items: usize,
    max_len: usize,
) -> Result<Vec<String>> {
    let mut list: Vec<String> = Vec::new();
    for item in items {
        let item = item.split_whitespace().collect::<Vec<_>>().join(" ");
        if item.is_empty() {
            continue;
        }
        if item.chars().count() > max_len {
            return Err(invalid(field, "length"));
        }
        if !list.iter().any(|known| known.to_lowercase() == item.to_lowercase()) {
            refuse_words(db, field, &item).await?;
            list.push(item);
        }
    }
    if list.len() > max_items {
        return Err(invalid(field, "too_many"));
    }
    Ok(list)
}

/// Language codes such as `ar`, `en`, `de`, `ar-SY` (at most 10)
pub fn check_languages(items: &[String]) -> Result<Vec<String>> {
    let mut list: Vec<String> = Vec::new();
    for item in items {
        let code = item.trim();
        let ok = (2..=8).contains(&code.len())
            && code.chars().all(|c| c.is_ascii_alphabetic() || c == '-')
            && code.chars().next().is_some_and(|c| c.is_ascii_alphabetic());
        if !ok {
            return Err(invalid("languages", "characters"));
        }
        if !list.iter().any(|known| known.eq_ignore_ascii_case(code)) {
            list.push(code.to_string());
        }
    }
    if list.len() > 10 {
        return Err(invalid("languages", "too_many"));
    }
    Ok(list)
}

/// A region name (1 to 32 letters, digits or spaces)
pub fn check_region(region: &str) -> Result<Option<String>> {
    let region = region.split_whitespace().collect::<Vec<_>>().join(" ");
    if region.is_empty() {
        return Ok(None);
    }
    if region.chars().count() > 32
        || !region
            .chars()
            .all(|c| c.is_alphanumeric() || c == ' ' || c == '-')
    {
        return Err(invalid("region", "characters"));
    }
    Ok(Some(region))
}

/// A tag colour: `#rrggbb`
pub fn check_colour(colour: &str) -> Result<String> {
    let colour = colour.trim();
    let ok = colour.len() == 7
        && colour.starts_with('#')
        && colour[1..].chars().all(|c| c.is_ascii_hexdigit());
    if !ok {
        return Err(invalid("tag_colour", "characters"));
    }
    Ok(colour.to_lowercase())
}

/// The symbol without its writing: `name-de.fr` is `name-de`. Only names have one.
fn crest_name(symbol: &str) -> &str {
    match symbol.split_once('.') {
        Some((base, writing))
            if (base.starts_with("name-") || base.starts_with("word-"))
                && v0::TEAM_CREST_WRITINGS.contains(&writing) =>
        {
            base
        }
        _ => symbol,
    }
}

/// A crest: a shape, a symbol (a badge or a drawn figure), a colour and an
/// optional second colour, each from its fixed list (`TeamInvalid` with
/// `crest.shape`, `crest.symbol`, `crest.colour` or `crest.accent` and
/// `unknown`)
pub fn check_crest(crest: &v0::TeamCrest) -> Result<v0::TeamCrest> {
    let pick = |field: &str, value: &str, list: &[&str]| -> Result<String> {
        let value = value.trim();
        if list.contains(&value) {
            Ok(value.to_string())
        } else {
            Err(invalid(field, "unknown"))
        }
    };
    Ok(v0::TeamCrest {
        shape: pick("crest.shape", &crest.shape, v0::TEAM_CREST_SHAPES)?,
        symbol: if v0::TEAM_CREST_FIGURES.contains(&crest_name(crest.symbol.trim())) {
            crest.symbol.trim().to_string()
        } else {
            pick("crest.symbol", &crest.symbol, v0::TEAM_BADGES)?
        },
        colour: pick("crest.colour", &crest.colour, v0::TEAM_CREST_COLOURS)?,
        accent: match &crest.accent {
            Some(accent) => Some(pick("crest.accent", accent, v0::TEAM_CREST_COLOURS)?),
            None => None,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_cleaned_and_checked() {
        assert_eq!(clean_name("  Desert   Falcons ").unwrap(), "Desert Falcons");
        assert_eq!(clean_name("صقور الصحراء").unwrap(), "صقور الصحراء");
        assert!(clean_name("A").is_err());
        assert!(clean_name(&"x".repeat(33)).is_err());
        assert!(clean_name("bad<script>").is_err());
        assert!(clean_name("--").is_err());
        assert!(clean_name("Team #1 | EU").is_ok());
    }

    #[test]
    fn names_kept_for_zrzur_are_refused() {
        for name in ["Zrzur Esports", "Official Team", "zrzur", "Staff", "زرزور", "Admin Squad"] {
            assert!(name_is_reserved(name), "{name} should be reserved");
        }
        for name in ["Desert Falcons", "صقور الصحراء", "Night Owls"] {
            assert!(!name_is_reserved(name), "{name} should be free");
        }
    }

    #[test]
    fn tags_are_short_letters_or_digits() {
        assert_eq!(clean_tag("zrq").unwrap(), "ZRQ");
        assert_eq!(clean_tag("صقر").unwrap(), "صقر");
        assert_eq!(clean_tag("A1").unwrap(), "A1");
        assert!(clean_tag("A").is_err());
        assert!(clean_tag("ABCDE").is_err());
        assert!(clean_tag("A-B").is_err());
        assert!(clean_tag("ÄÖ").is_err());
        assert!(tag_is_reserved("ZRZ"));
        assert!(tag_is_reserved("MOD"));
        assert!(!tag_is_reserved("FAL"));
    }

    #[test]
    fn colours_and_languages() {
        assert_eq!(check_colour("#AABBCC").unwrap(), "#aabbcc");
        assert!(check_colour("red").is_err());
        assert!(check_colour("url(x)").is_err());
        assert_eq!(check_languages(&["ar".into(), "AR".into(), "en".into()]).unwrap(), vec!["ar", "en"]);
        assert!(check_languages(&["a".into()]).is_err());
        assert!(check_languages(&["ar;drop".into()]).is_err());
    }

    #[test]
    fn crests_come_from_the_fixed_lists() {
        let crest = |shape: &str, symbol: &str, colour: &str| v0::TeamCrest {
            shape: shape.into(),
            symbol: symbol.into(),
            colour: colour.into(),
            accent: None,
        };
        assert!(check_crest(&crest("shield", "wolf", "raspberry")).is_ok());
        assert!(check_crest(&crest("blade", "khatam", "obsidian")).is_ok());
        assert!(check_crest(&crest("roundel", "crossed-swords", "aurum")).is_ok());
        // the larger library
        assert!(check_crest(&crest("arch", "zenobia", "raspberry")).is_ok());
        assert!(check_crest(&crest("heater", "flag-sy", "obsidian")).is_ok());
        assert!(check_crest(&crest("blade", "word-douma", "obsidian")).is_ok());
        assert!(check_crest(&crest("blade", "name-ps", "obsidian")).is_ok());
        // a name in another writing is kept as it was sent
        for name in ["name-de.en", "name-de.own", "word-douma.ru"] {
            assert_eq!(check_crest(&crest("blade", name, "obsidian")).unwrap().symbol, name);
        }
        for unknown in [
            "word-unknown", "word-asad", "flag-il", "name-il", "name-il.en", "name-de.xx", "name-de.", "name-de.en.en",
            "flag-de.en", "wolf.en",
        ] {
            assert!(check_crest(&crest("blade", unknown, "obsidian")).is_err());
        }
        // a symbol has one meaning: no id twice, none shared with a badge
        let mut ids: Vec<_> = v0::TEAM_CREST_FIGURES.iter().chain(v0::TEAM_BADGES).collect();
        let all = ids.len();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), all);
        // the first drawn figures are gone
        assert!(check_crest(&crest("blade", "samurai", "obsidian")).is_err());
        let with_accent = |accent: &str| v0::TeamCrest {
            accent: Some(accent.into()),
            ..crest("royal", "lion-head", "crimson")
        };
        assert!(check_crest(&with_accent("gold")).is_ok());
        assert!(check_crest(&with_accent("#ffffff")).is_err());
        assert!(check_crest(&crest("pennant", "controller", "night")).is_ok());
        assert!(check_crest(&crest("circle", "wolf", "raspberry")).is_err());
        assert!(check_crest(&crest("shield", "cat", "raspberry")).is_err());
        assert!(check_crest(&crest("shield", "wolf", "#ff0000")).is_err());
    }
}
