//! Map (or character) veto: before a match the captains ban in turn
//! (side a first), then pick in turn until the series has a map for every
//! game; when one map is left and a game still needs one, it is the
//! decider. Pure functions, unit-tested.

use revolt_models::v0::{
    TournamentMatch, TournamentSlot, TournamentVeto, TournamentVetoAction, TournamentVetoStep,
};

/// Whose turn it is and what they do; None when the veto is over
pub fn turn(
    veto: &TournamentVeto,
    m: &TournamentMatch,
) -> Option<(TournamentSlot, TournamentVetoAction)> {
    let picked = m
        .veto
        .iter()
        .filter(|s| s.action != TournamentVetoAction::Ban)
        .count();
    if picked >= m.best_of as usize || remaining(veto, m).is_empty() {
        return None;
    }
    let step = m.veto.len();
    let slot = if step % 2 == 0 {
        TournamentSlot::A
    } else {
        TournamentSlot::B
    };
    let action = if step < veto.bans as usize {
        TournamentVetoAction::Ban
    } else {
        TournamentVetoAction::Pick
    };
    Some((slot, action))
}

/// Maps not banned or picked yet, in the tournament's order
pub fn remaining(veto: &TournamentVeto, m: &TournamentMatch) -> Vec<String> {
    veto.maps
        .iter()
        .filter(|map| !m.veto.iter().any(|s| &s.map == *map))
        .cloned()
        .collect()
}

/// The maps of the series, in play order
pub fn maps(m: &TournamentMatch) -> Vec<String> {
    m.veto
        .iter()
        .filter(|s| s.action != TournamentVetoAction::Ban)
        .map(|s| s.map.clone())
        .collect()
}

/// Why a veto step is refused
#[derive(Debug, PartialEq, Eq)]
pub enum VetoRefusal {
    /// The veto is over
    Over,
    /// It is the other side's turn
    NotYourTurn,
    /// Not a map left
    UnknownMap,
}

/// A captain's step; the decider follows by itself
pub fn step(
    veto: &TournamentVeto,
    m: &mut TournamentMatch,
    slot: TournamentSlot,
    map: &str,
) -> Result<TournamentVetoAction, VetoRefusal> {
    let (turn_slot, action) = turn(veto, m).ok_or(VetoRefusal::Over)?;
    if turn_slot != slot {
        return Err(VetoRefusal::NotYourTurn);
    }
    if !remaining(veto, m).iter().any(|left| left == map) {
        return Err(VetoRefusal::UnknownMap);
    }
    m.veto.push(TournamentVetoStep {
        slot: Some(slot),
        action: action.clone(),
        map: map.to_string(),
    });
    // one map left and a game still without one: the decider
    let left = remaining(veto, m);
    let picked = maps(m).len();
    if left.len() == 1 && picked < m.best_of as usize && m.veto.len() >= veto.bans as usize {
        m.veto.push(TournamentVetoStep {
            slot: None,
            action: TournamentVetoAction::Decider,
            map: left[0].clone(),
        });
    }
    Ok(action)
}

/// Settings that can work: maps of their own, enough of them for the bans
/// and the longest series
pub fn fits(veto: &TournamentVeto, longest_series: u32) -> bool {
    let mut seen = std::collections::HashSet::new();
    veto.bans <= 6
        && (2..=15).contains(&veto.maps.len())
        && veto.maps.iter().all(|map| {
            let n = map.chars().count();
            (1..=32).contains(&n) && map.trim() == map && seen.insert(map.to_lowercase())
        })
        && veto.maps.len() >= veto.bans as usize + longest_series as usize
}

#[cfg(test)]
mod tests {
    use super::*;
    use iso8601_timestamp::Timestamp;
    use revolt_models::v0::TournamentBracket;

    fn veto(maps: &[&str], bans: u32) -> TournamentVeto {
        TournamentVeto {
            maps: maps.iter().map(|m| m.to_string()).collect(),
            bans,
        }
    }

    fn game(best_of: u32) -> TournamentMatch {
        crate::models::tournaments::bracket::new_match(
            "t",
            "m".into(),
            TournamentBracket::Winners,
            0,
            0,
            best_of,
            Timestamp::now_utc(),
        )
    }

    #[test]
    fn best_of_one_bans_down_to_the_decider() {
        let v = veto(&["Dust", "Mirage", "Inferno", "Nuke", "Train"], 4);
        let mut m = game(1);
        assert_eq!(
            step(&v, &mut m, TournamentSlot::B, "Dust"),
            Err(VetoRefusal::NotYourTurn)
        );
        for (slot, map) in [
            (TournamentSlot::A, "Dust"),
            (TournamentSlot::B, "Mirage"),
            (TournamentSlot::A, "Inferno"),
        ] {
            assert_eq!(step(&v, &mut m, slot, map), Ok(TournamentVetoAction::Ban));
        }
        assert_eq!(
            step(&v, &mut m, TournamentSlot::B, "Dust"),
            Err(VetoRefusal::UnknownMap)
        );
        assert_eq!(
            step(&v, &mut m, TournamentSlot::B, "Nuke"),
            Ok(TournamentVetoAction::Ban)
        );
        // Train is left: the decider
        assert_eq!(maps(&m), vec!["Train".to_string()]);
        assert_eq!(m.veto.last().unwrap().action, TournamentVetoAction::Decider);
        assert_eq!(turn(&v, &m), None);
        assert_eq!(
            step(&v, &mut m, TournamentSlot::A, "Train"),
            Err(VetoRefusal::Over)
        );
    }

    #[test]
    fn best_of_three_bans_then_picks_then_decider() {
        let v = veto(&["A", "B", "C", "D", "E", "F", "G"], 2);
        let mut m = game(3);
        step(&v, &mut m, TournamentSlot::A, "A").unwrap();
        step(&v, &mut m, TournamentSlot::B, "B").unwrap();
        assert_eq!(
            step(&v, &mut m, TournamentSlot::A, "C"),
            Ok(TournamentVetoAction::Pick)
        );
        assert_eq!(
            step(&v, &mut m, TournamentSlot::B, "D"),
            Ok(TournamentVetoAction::Pick)
        );
        assert_eq!(
            step(&v, &mut m, TournamentSlot::A, "E"),
            Ok(TournamentVetoAction::Pick)
        );
        assert_eq!(maps(&m), vec!["C", "D", "E"]);
        assert_eq!(turn(&v, &m), None);
    }

    #[test]
    fn no_bans_and_just_enough_maps() {
        let v = veto(&["X", "Y", "Z"], 0);
        let mut m = game(3);
        step(&v, &mut m, TournamentSlot::A, "Y").unwrap();
        step(&v, &mut m, TournamentSlot::B, "X").unwrap();
        // Z is the decider
        assert_eq!(maps(&m), vec!["Y", "X", "Z"]);
        assert_eq!(turn(&v, &m), None);
    }

    #[test]
    fn settings_need_enough_maps_of_their_own() {
        assert!(fits(&veto(&["A", "B", "C"], 2), 1));
        assert!(!fits(&veto(&["A", "B", "C"], 2), 3));
        assert!(!fits(&veto(&["A", "a"], 0), 1), "same map twice");
        assert!(!fits(&veto(&["A", " B"], 0), 1));
        assert!(!fits(
            &veto(&["A", "B", "C", "D", "E", "F", "G", "H"], 7),
            1
        ));
    }
}
