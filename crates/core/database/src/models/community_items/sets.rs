//! Whole sets: designs of one creator that carry the same name and dress a
//! profile together (a decoration, a nameplate, an effect, a frame), and the
//! colour each set has. Nobody has to tag anything: both come from what is
//! published.

use std::collections::HashMap;

use crate::{CommunityCard, CommunityItemKind};

/// The colour a set is found by
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum CommunityTone {
    Pink,
    Red,
    Gold,
    Green,
    Blue,
    Purple,
    Light,
    Dark,
}

impl CommunityTone {
    pub const ALL: [CommunityTone; 8] = [
        CommunityTone::Pink,
        CommunityTone::Red,
        CommunityTone::Gold,
        CommunityTone::Green,
        CommunityTone::Blue,
        CommunityTone::Purple,
        CommunityTone::Light,
        CommunityTone::Dark,
    ];

    pub fn name(self) -> &'static str {
        match self {
            CommunityTone::Pink => "pink",
            CommunityTone::Red => "red",
            CommunityTone::Gold => "gold",
            CommunityTone::Green => "green",
            CommunityTone::Blue => "blue",
            CommunityTone::Purple => "purple",
            CommunityTone::Light => "light",
            CommunityTone::Dark => "dark",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|tone| tone.name() == name)
    }

    /// The tone of a picture, from the average colour its thumbhash carries
    pub fn of_thumbhash(hash: &[u8]) -> Option<Self> {
        let [a, b, c, ..] = hash else { return None };
        let bits = *a as u32 | (*b as u32) << 8 | (*c as u32) << 16;
        let l = (bits & 63) as f32 / 63.0;
        let p = ((bits >> 6) & 63) as f32 / 31.5 - 1.0;
        let q = ((bits >> 12) & 63) as f32 / 31.5 - 1.0;
        let blue = l - 2.0 / 3.0 * p;
        let red = (3.0 * l - blue + q) / 2.0;
        let green = red - q;
        let [r, g, b] = [red, green, blue].map(|x| x.clamp(0.0, 1.0));

        let most = r.max(g).max(b);
        let spread = most - r.min(g).min(b);
        let strength = if most > 0.0 { spread / most } else { 0.0 };
        // the hash keeps colour in steps of 0.03: a smaller spread is no colour
        if strength < 0.13 || spread < 0.05 {
            return Some(if most > 0.62 {
                CommunityTone::Light
            } else {
                CommunityTone::Dark
            });
        }
        let hue = 60.0
            * if most == r {
                ((g - b) / spread).rem_euclid(6.0)
            } else if most == g {
                (b - r) / spread + 2.0
            } else {
                (r - g) / spread + 4.0
            };
        Some(match hue {
            h if !(14.0..346.0).contains(&h) => {
                // a pale red is a pink
                if strength < 0.42 && most > 0.6 {
                    CommunityTone::Pink
                } else {
                    CommunityTone::Red
                }
            }
            h if h < 66.0 => CommunityTone::Gold,
            h if h < 165.0 => CommunityTone::Green,
            h if h < 250.0 => CommunityTone::Blue,
            h if h < 292.0 => CommunityTone::Purple,
            _ => CommunityTone::Pink,
        })
    }
}

/// How many kinds of design make a set
pub const COMMUNITY_SET_KINDS: usize = 3;

/// Designs that belong together
#[derive(Clone, Debug)]
pub struct CommunitySet {
    pub name: String,
    pub creator_id: String,
    /// One design of each kind: decoration, nameplate, effect, frame
    pub ids: Vec<String>,
    pub tags: Vec<String>,
    pub tone: Option<CommunityTone>,
    /// Uses of all its designs together
    pub popularity: i64,
}

impl CommunitySet {
    /// The newest design in it
    pub fn newest(&self) -> &str {
        self.ids.iter().map(String::as_str).max().unwrap_or("")
    }
}

fn place(kind: &CommunityItemKind) -> usize {
    match kind {
        CommunityItemKind::Decoration => 0,
        CommunityItemKind::Nameplate => 1,
        CommunityItemKind::Effect => 2,
        CommunityItemKind::Frame => 3,
    }
}

/// The sets among `cards` (newest first): same creator, same name, at least
/// [`COMMUNITY_SET_KINDS`] kinds. Of two designs of one kind the newer counts.
pub fn community_sets(cards: &[CommunityCard]) -> Vec<CommunitySet> {
    let mut groups: HashMap<(&str, String), [Option<&CommunityCard>; 4]> = HashMap::new();
    for card in cards {
        let key = (card.creator_id.as_str(), card.name.trim().to_lowercase());
        let slot = &mut groups.entry(key).or_default()[place(&card.kind)];
        if slot.is_none_or(|known| known.id < card.id) {
            *slot = Some(card);
        }
    }
    let mut sets: Vec<CommunitySet> = groups
        .into_values()
        .filter(|parts| parts.iter().flatten().count() >= COMMUNITY_SET_KINDS)
        .filter_map(|parts| {
            let first = parts.iter().flatten().next()?;
            let mut tags: Vec<String> = vec![];
            for tag in parts.iter().flatten().flat_map(|card| &card.tags) {
                if !tags.contains(tag) {
                    tags.push(tag.clone());
                }
            }
            // an effect starts empty, so its picture says nothing
            let tone = [0, 3, 1]
                .into_iter()
                .filter_map(|i| parts[i]?.thumbhash.as_deref())
                .find_map(CommunityTone::of_thumbhash);
            Some(CommunitySet {
                name: first.name.clone(),
                creator_id: first.creator_id.clone(),
                ids: parts.iter().flatten().map(|card| card.id.clone()).collect(),
                tags,
                tone,
                popularity: parts.iter().flatten().map(|card| card.popularity).sum(),
            })
        })
        .collect();
    sets.sort_by(|a, b| b.newest().cmp(a.newest()));
    sets
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card(id: &str, kind: CommunityItemKind, name: &str, creator: &str) -> CommunityCard {
        CommunityCard {
            id: id.into(),
            kind,
            name: name.into(),
            creator_id: creator.into(),
            tags: vec!["night".into()],
            popularity: 2,
            thumbhash: None,
        }
    }

    #[test]
    fn same_name_same_creator_three_kinds() {
        use CommunityItemKind::*;
        let cards = [
            card("9", Decoration, "Other", "a"),
            card("8", Nameplate, "Other", "b"),
            card("7", Effect, "Other", "a"),
            card("6", Decoration, "Koi pond", "a"),
            card("5", Frame, "koi pond ", "a"),
            card("4", Effect, "Koi Pond", "a"),
            card("3", Decoration, "Koi pond", "a"),
        ];
        let sets = community_sets(&cards);
        assert_eq!(sets.len(), 1);
        // the newer decoration, and the kinds in their order
        assert_eq!(sets[0].ids, ["6", "4", "5"]);
        assert_eq!(sets[0].name, "Koi pond");
        assert_eq!(sets[0].tags, ["night"]);
        assert_eq!(sets[0].popularity, 6);
        assert_eq!(sets[0].newest(), "6");
    }

    /// A thumbhash of one flat colour
    fn flat(r: f32, g: f32, b: f32) -> [u8; 3] {
        let l = (r + g + b) / 3.0;
        let p = (r + g) / 2.0 - b;
        let q = r - g;
        let bits = (l * 63.0).round() as u32
            | (((p + 1.0) * 31.5).round() as u32) << 6
            | (((q + 1.0) * 31.5).round() as u32) << 12;
        [bits as u8, (bits >> 8) as u8, (bits >> 16) as u8]
    }

    #[test]
    fn colours_have_the_names_people_give_them() {
        for (colour, tone) in [
            ((1.0, 0.1, 0.1), CommunityTone::Red),
            ((1.0, 0.75, 0.78), CommunityTone::Pink),
            ((0.95, 0.3, 0.65), CommunityTone::Pink),
            ((0.95, 0.7, 0.2), CommunityTone::Gold),
            ((0.1, 0.6, 0.25), CommunityTone::Green),
            ((0.1, 0.35, 0.9), CommunityTone::Blue),
            ((0.55, 0.3, 0.9), CommunityTone::Purple),
            ((0.95, 0.95, 0.95), CommunityTone::Light),
            ((0.1, 0.1, 0.1), CommunityTone::Dark),
        ] {
            let (r, g, b) = colour;
            assert_eq!(CommunityTone::of_thumbhash(&flat(r, g, b)), Some(tone), "{colour:?}");
        }
        assert_eq!(CommunityTone::of_thumbhash(&[1]), None);
        for tone in CommunityTone::ALL {
            assert_eq!(CommunityTone::from_name(tone.name()), Some(tone));
        }
    }
}
