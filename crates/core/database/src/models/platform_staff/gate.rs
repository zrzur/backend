//! The panel gate: who may open a staff session (the admin panel and
//! Haris's desk) at all. It sits in front of every permission: a grant
//! with the right roles is still refused while the gate is closed to its
//! ranks. Owners and the founder always pass, so the owner can never lock
//! himself out. Checked when a session opens and again on every request,
//! so closing the gate ends the sessions it no longer admits.

use revolt_result::Result;

use crate::{team_rank, Database, StaffGrant, StaffPanelGate};

/// `_id` of the gate row in `staff_settings`
pub const PANEL_GATE_ID: &str = "panel_gate";
/// Lowest rank level there is (Trial)
pub const PANEL_GATE_MAX_LEVEL: u8 = 5;

impl StaffPanelGate {
    /// The gate as it is with no row: owners and the founder only
    pub fn closed() -> Self {
        StaffPanelGate {
            id: PANEL_GATE_ID.to_string(),
            open_level: 0,
            departments: vec![],
            each_change_needs_code: true,
            version: 0,
            updated_at: 0,
            updated_by: String::new(),
        }
    }
}

/// Does the gate let someone holding `ranks` in? (Owners and the founder
/// are decided before this.) Unknown rank keys count for nothing. A grant
/// with no rank at all (roles given on the command line or the console)
/// counts as the lowest level in no department: only a gate open to every
/// level and every department lets it in.
pub fn gate_admits_ranks(gate: &StaffPanelGate, ranks: &[String]) -> bool {
    if gate.open_level == 0 {
        return false;
    }
    let known: Vec<_> = ranks.iter().filter_map(|key| team_rank(key)).collect();
    if known.is_empty() {
        return gate.open_level >= PANEL_GATE_MAX_LEVEL && gate.departments.is_empty();
    }
    known.into_iter().any(|rank| {
        rank.level <= gate.open_level
            && (rank.level == 1
                || gate.departments.is_empty()
                || rank.depts.iter().any(|d| gate.departments.iter().any(|g| g == d)))
    })
}

/// May the holder of `grant` open (or keep) a staff session? An inactive
/// grant never passes. `founder` is
/// `[api.users] founder_id`. Fails closed: a read error is an error, never
/// a yes.
pub async fn panel_admits(
    db: &Database,
    grant: &StaffGrant,
    founder: Option<&str>,
    now: i64,
) -> Result<bool> {
    if !grant.is_active(now) {
        return Ok(false);
    }
    if grant.is_owner(now) || founder.is_some_and(|f| f == grant.id) {
        return Ok(true);
    }
    let Some(gate) = db.fetch_staff_panel_gate().await? else {
        return Ok(false);
    };
    if gate.open_level == 0 {
        return Ok(false);
    }
    let ranks = db
        .fetch_staff_ranks(&grant.id)
        .await?
        .map(|r| r.ranks)
        .unwrap_or_default();
    Ok(gate_admits_ranks(&gate, &ranks))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(list: &[&str]) -> Vec<String> {
        list.iter().map(|k| k.to_string()).collect()
    }

    fn gate(level: u8, departments: &[&str]) -> StaffPanelGate {
        StaffPanelGate {
            open_level: level,
            departments: keys(departments),
            ..StaffPanelGate::closed()
        }
    }

    #[test]
    fn closed_gate_admits_no_rank() {
        let closed = StaffPanelGate::closed();
        for rank in crate::TEAM_RANKS {
            assert!(!gate_admits_ranks(&closed, &keys(&[rank.key])), "{}", rank.key);
        }
        assert!(!gate_admits_ranks(&closed, &[]));
    }

    #[test]
    fn open_level_is_a_ceiling() {
        let leadership_only = gate(1, &[]);
        assert!(gate_admits_ranks(&leadership_only, &keys(&["leadership"])));
        assert!(!gate_admits_ranks(&leadership_only, &keys(&["head_support"])));
        assert!(!gate_admits_ranks(&leadership_only, &keys(&["trial"])));

        let heads = gate(2, &[]);
        assert!(gate_admits_ranks(&heads, &keys(&["head_support"])));
        assert!(!gate_admits_ranks(&heads, &keys(&["support"])));

        let everyone = gate(PANEL_GATE_MAX_LEVEL, &[]);
        assert!(gate_admits_ranks(&everyone, &keys(&["trial"])));
    }

    #[test]
    fn departments_filter_but_never_leadership() {
        let support_only = gate(PANEL_GATE_MAX_LEVEL, &["support"]);
        assert!(gate_admits_ranks(&support_only, &keys(&["support"])));
        assert!(!gate_admits_ranks(&support_only, &keys(&["moderator"])));
        assert!(gate_admits_ranks(&support_only, &keys(&["leadership"])));
        // Trial is in "all" departments but not Leadership: filtered
        assert!(!gate_admits_ranks(&support_only, &keys(&["trial"])));
    }

    #[test]
    fn no_rank_is_the_lowest_rank_in_no_department() {
        let unknown = keys(&["zrzur_team", "owner", ""]);
        // unknown keys are no rank: only a gate open to all lets them in
        assert!(gate_admits_ranks(&gate(PANEL_GATE_MAX_LEVEL, &[]), &unknown));
        assert!(gate_admits_ranks(&gate(PANEL_GATE_MAX_LEVEL, &[]), &[]));
        assert!(!gate_admits_ranks(&gate(PANEL_GATE_MAX_LEVEL - 1, &[]), &unknown));
        assert!(!gate_admits_ranks(&gate(1, &[]), &[]));
        assert!(!gate_admits_ranks(&gate(PANEL_GATE_MAX_LEVEL, &["support"]), &[]));
        // "owner" as a rank key gives nothing: Owner is a role, not a rank
        assert!(!gate_admits_ranks(&gate(1, &[]), &keys(&["owner"])));
    }
}
