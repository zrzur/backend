//! The pure part of leagues (proposal 0030): where each entry of a finished
//! tournament placed, what a place is worth, and the league table

use std::collections::{HashMap, HashSet};

use iso8601_timestamp::Timestamp;
use revolt_models::v0::{
    LeaguePoints, LeagueResult, LeagueRow, LeagueSeason, LeagueState, LeagueTeam,
    TournamentBracket, TournamentFormat, TournamentMatch, TournamentRegion,
};

use crate::bracket;

/// Where each entry placed (1-based; entries put out in the same round
/// share a place). `entries` are the entries that played, in seed order.
///
/// Elimination: the champion first, then everyone by the match that put
/// them out: grand final, later losers rounds, later winners rounds. In
/// groups → knockout, the entries that never reached the knockout share
/// the place after everyone who did. Round robin: the standings.
pub fn placements(
    format: &TournamentFormat,
    champion: Option<&str>,
    entries: &[String],
    matches: &[TournamentMatch],
) -> HashMap<String, u32> {
    if *format == TournamentFormat::RoundRobin {
        let league: Vec<&TournamentMatch> = matches
            .iter()
            .filter(|m| m.bracket == TournamentBracket::League)
            .collect();
        return bracket::standings(&league, entries)
            .into_iter()
            .enumerate()
            .map(|(i, row)| (row.participant, i as u32 + 1))
            .collect();
    }

    let key = |entry: &String| -> (u32, u32) {
        if champion == Some(entry.as_str()) {
            return (u32::MAX, u32::MAX);
        }
        matches
            .iter()
            .filter(|m| m.a.as_ref() == Some(entry) || m.b.as_ref() == Some(entry))
            .filter(|m| {
                m.result.as_ref().is_some_and(|r| &r.winner != entry) && bracket::loss_eliminates(m)
            })
            .map(|m| (stage(&m.bracket), m.round))
            .max()
            .unwrap_or((0, 0))
    };
    let keys: Vec<(String, (u32, u32))> = entries.iter().map(|e| (e.clone(), key(e))).collect();
    keys.iter()
        .map(|(entry, mine)| {
            let above = keys.iter().filter(|(_, other)| other > mine).count();
            (entry.clone(), above as u32 + 1)
        })
        .collect()
}

/// Later stages place higher
fn stage(bracket: &TournamentBracket) -> u32 {
    match bracket {
        TournamentBracket::GrandFinal => 3,
        TournamentBracket::Losers => 2,
        TournamentBracket::Winners => 1,
        _ => 0,
    }
}

/// What a place is worth. Fewer than `full_entries` team entries: half,
/// rounded up.
pub fn points_for(placement: u32, entries: u32, points: &LeaguePoints, full_entries: u32) -> u32 {
    let full = match placement {
        1 => points.first,
        2 => points.second,
        3..=4 => points.top4,
        5..=8 => points.top8,
        _ => points.played,
    };
    if entries < full_entries {
        full.div_ceil(2)
    } else {
        full
    }
}

/// Whether a tournament of `tournament` region counts in a season of
/// `season` region. A global season counts everything; a regional one its
/// own region (`Mena` also the four older Arab regions); a tournament open
/// to all regions counts only in global seasons.
pub fn region_counts(season: &TournamentRegion, tournament: &TournamentRegion) -> bool {
    use TournamentRegion::*;
    match season {
        All => true,
        Mena => matches!(tournament, Mena | Gulf | Levant | Egypt | Maghreb),
        region => region == tournament,
    }
}

/// Where a season stands at `now`
pub fn season_state(season: &LeagueSeason, now: Timestamp) -> LeagueState {
    if season.closed_at.is_some() || now >= season.ends_at {
        LeagueState::Closed
    } else if now < season.starts_at {
        LeagueState::Upcoming
    } else {
        LeagueState::Active
    }
}

/// Which of one team's results count: the best by points (the earlier
/// first when equal), at most `per_server` from one server, at most
/// `best_results` in all
pub fn counted(season: &LeagueSeason, results: &[&LeagueResult]) -> HashSet<String> {
    let mut sorted: Vec<&&LeagueResult> = results.iter().collect();
    sorted.sort_by(|a, b| {
        b.points
            .cmp(&a.points)
            .then(a.at.cmp(&b.at))
            .then(a.id.cmp(&b.id))
    });
    let mut per_server: HashMap<&str, u32> = HashMap::new();
    let mut picked = HashSet::new();
    for result in sorted {
        if picked.len() as u32 >= season.best_results {
            break;
        }
        let from_server = per_server.entry(result.server.as_str()).or_default();
        if *from_server >= season.per_server {
            continue;
        }
        *from_server += 1;
        picked.insert(result.id.clone());
    }
    picked
}

/// The league table: teams by points, then titles, then top-4 places, then
/// name. Teams level on all three share a rank. Results of teams not in
/// `teams` (disbanded) are left out.
pub fn table(
    season: &LeagueSeason,
    results: &[LeagueResult],
    teams: &HashMap<String, LeagueTeam>,
) -> Vec<LeagueRow> {
    let mut by_team: HashMap<&str, Vec<&LeagueResult>> = HashMap::new();
    for result in results.iter().filter(|r| r.season == season.id) {
        by_team
            .entry(result.team.as_str())
            .or_default()
            .push(result);
    }
    let mut rows: Vec<LeagueRow> = by_team
        .into_iter()
        .filter_map(|(team, results)| {
            let team = teams.get(team)?.clone();
            let picked = counted(season, &results);
            Some(LeagueRow {
                rank: 0,
                team,
                points: results
                    .iter()
                    .filter(|r| picked.contains(&r.id))
                    .map(|r| r.points)
                    .sum(),
                counted: picked.len() as u32,
                played: results.len() as u32,
                titles: results.iter().filter(|r| r.placement == 1).count() as u32,
                top4: results.iter().filter(|r| r.placement <= 4).count() as u32,
            })
        })
        .collect();
    rows.sort_by(|a, b| {
        b.points
            .cmp(&a.points)
            .then(b.titles.cmp(&a.titles))
            .then(b.top4.cmp(&a.top4))
            .then(a.team.name.to_lowercase().cmp(&b.team.name.to_lowercase()))
            .then(a.team.id.cmp(&b.team.id))
    });
    let mut previous: Option<(u32, u32, u32, u32)> = None;
    for (i, row) in rows.iter_mut().enumerate() {
        let level = (row.points, row.titles, row.top4);
        row.rank = match previous {
            Some((points, titles, top4, rank)) if (points, titles, top4) == level => rank,
            _ => i as u32 + 1,
        };
        previous = Some((row.points, row.titles, row.top4, row.rank));
    }
    rows
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use iso8601_timestamp::{Duration, Timestamp};
    use revolt_models::v0::{
        LeagueGame, LeagueResult, LeagueSeason, LeagueTeam, TournamentDecision, TournamentFormat,
        TournamentMatch, TournamentMatchStatus, TournamentRegion, TournamentResult,
    };

    use super::*;
    use crate::bracket::{self, BestOf};

    fn people(n: usize) -> Vec<String> {
        (1..=n).map(|i| format!("p{i:03}")).collect()
    }

    /// Builds and plays a bracket: the better seed always wins
    fn played(format: TournamentFormat, n: usize) -> (Vec<String>, Vec<TournamentMatch>) {
        let seeds = people(n);
        let mut next = 0;
        let mut ids = move || {
            next += 1;
            format!("m{next:05}")
        };
        let now = Timestamp::now_utc();
        let best_of = BestOf {
            default: 1,
            last: 1,
        };
        let mut matches = match format {
            TournamentFormat::SingleElimination => {
                bracket::single_elimination("t", &seeds, best_of, &mut ids, now)
            }
            TournamentFormat::DoubleElimination => {
                bracket::double_elimination("t", &seeds, best_of, &mut ids, now)
            }
            TournamentFormat::RoundRobin => bracket::round_robin(
                "t",
                &seeds,
                revolt_models::v0::TournamentBracket::League,
                1,
                &mut ids,
                now,
            ),
            _ => unreachable!(),
        };
        let out = HashSet::new();
        bracket::settle(&mut matches, &out, now);
        let mut guard = 0;
        while let Some(i) = matches
            .iter()
            .position(|m| m.status == TournamentMatchStatus::Ready)
        {
            guard += 1;
            assert!(guard < 10_000);
            let (a, b) = (matches[i].a.clone().unwrap(), matches[i].b.clone().unwrap());
            let winner = if a < b { a.clone() } else { b.clone() };
            let a_wins = winner == a;
            let result = TournamentResult {
                score_a: a_wins as u32,
                score_b: (!a_wins) as u32,
                winner,
                decided: TournamentDecision::Agreed,
            };
            bracket::decide(&mut matches, i, Some(result), now);
            bracket::settle(&mut matches, &out, now);
        }
        (seeds, matches)
    }

    #[test]
    fn single_elimination_places_by_round() {
        let (seeds, matches) = played(TournamentFormat::SingleElimination, 8);
        let champion = bracket::elimination_champion(&matches);
        assert_eq!(champion.as_deref(), Some("p001"));
        let places = placements(
            &TournamentFormat::SingleElimination,
            champion.as_deref(),
            &seeds,
            &matches,
        );
        assert_eq!(places["p001"], 1);
        assert_eq!(places["p002"], 2);
        assert_eq!(places["p003"], 3);
        assert_eq!(places["p004"], 3);
        for p in ["p005", "p006", "p007", "p008"] {
            assert_eq!(places[p], 5, "{p}");
        }
    }

    #[test]
    fn double_elimination_places_the_grand_final_loser_second() {
        let (seeds, matches) = played(TournamentFormat::DoubleElimination, 8);
        let champion = bracket::elimination_champion(&matches);
        let places = placements(
            &TournamentFormat::DoubleElimination,
            champion.as_deref(),
            &seeds,
            &matches,
        );
        assert_eq!(places["p001"], 1);
        assert_eq!(places["p002"], 2);
        assert_eq!(places["p003"], 3, "lost the losers final");
        // everyone has a place, and places only go down the seeds
        let mut last = 0;
        for p in &seeds {
            assert!(places[p] >= last, "{p}: {places:?}");
            last = places[p];
        }
    }

    #[test]
    fn round_robin_places_by_standings() {
        let (seeds, matches) = played(TournamentFormat::RoundRobin, 5);
        let places = placements(&TournamentFormat::RoundRobin, None, &seeds, &matches);
        for (i, p) in seeds.iter().enumerate() {
            assert_eq!(places[p], i as u32 + 1);
        }
    }

    #[test]
    fn points_by_place_and_size() {
        let points = LeaguePoints {
            first: 100,
            second: 70,
            top4: 50,
            top8: 30,
            played: 10,
        };
        assert_eq!(points_for(1, 8, &points, 8), 100);
        assert_eq!(points_for(2, 8, &points, 8), 70);
        assert_eq!(points_for(4, 16, &points, 8), 50);
        assert_eq!(points_for(5, 16, &points, 8), 30);
        assert_eq!(points_for(9, 16, &points, 8), 10);
        assert_eq!(points_for(1, 4, &points, 8), 50, "small: half");
        assert_eq!(points_for(9, 7, &points, 8), 5);
    }

    #[test]
    fn regions() {
        use TournamentRegion::*;
        assert!(region_counts(&All, &Europe));
        assert!(region_counts(&All, &All));
        assert!(region_counts(&Mena, &Gulf));
        assert!(region_counts(&Mena, &Mena));
        assert!(!region_counts(&Mena, &All));
        assert!(!region_counts(&Mena, &Europe));
        assert!(region_counts(&Europe, &Europe));
        assert!(!region_counts(&Europe, &All));
    }

    fn season() -> LeagueSeason {
        let now = Timestamp::now_utc();
        LeagueSeason {
            id: "s".into(),
            name: "S1".into(),
            game: LeagueGame {
                id: "igdb:1".into(),
                name: "Game".into(),
                cover: None,
            },
            region: TournamentRegion::Mena,
            starts_at: now - Duration::days(1),
            ends_at: now + Duration::days(30),
            points: LeaguePoints {
                first: 100,
                second: 70,
                top4: 50,
                top8: 30,
                played: 10,
            },
            best_results: 2,
            per_server: 1,
            min_entries: 4,
            prizes: vec![],
            closed_at: None,
            final_table: None,
            prize_hooks: None,
            created_by: "staff".into(),
            created_at: now,
            updated_at: now,
        }
    }

    fn result(
        team: &str,
        tournament: &str,
        server: &str,
        placement: u32,
        points: u32,
    ) -> LeagueResult {
        LeagueResult {
            id: format!("s:{tournament}:{team}"),
            season: "s".into(),
            team: team.into(),
            tournament: tournament.into(),
            tournament_name: tournament.into(),
            server: server.into(),
            placement,
            entries: 8,
            points,
            at: Timestamp::now_utc(),
        }
    }

    fn team(id: &str, name: &str) -> (String, LeagueTeam) {
        (
            id.into(),
            LeagueTeam {
                id: id.into(),
                name: name.into(),
                tag: "T".into(),
                logo: None,
                crest: None,
            },
        )
    }

    #[test]
    fn the_table_counts_the_best_results_within_the_limits() {
        let season = season();
        let teams: HashMap<_, _> = [team("a", "Alpha"), team("b", "Bravo"), team("c", "Charlie")]
            .into_iter()
            .collect();
        let results = vec![
            // a: 100 and 70 on server x (only one counts), 50 on y → 150
            result("a", "t1", "x", 1, 100),
            result("a", "t2", "x", 2, 70),
            result("a", "t3", "y", 3, 50),
            // b: 100 on x, 50 on y, 30 on z (best two) → 150, one title,
            // three top-4 places as a
            result("b", "t1b", "x", 1, 100),
            result("b", "t4", "y", 3, 50),
            result("b", "t5", "z", 4, 30),
            // gone: a disbanded team
            result("gone", "t1", "x", 3, 50),
            // c: 10
            result("c", "t3", "y", 9, 10),
        ];
        let rows = table(&season, &results, &teams);
        assert_eq!(rows.len(), 3);
        // a and b: both 150, one title, three top-4 places
        assert_eq!(rows[0].points, 150);
        assert_eq!(rows[1].points, 150);
        assert_eq!(rows[0].rank, 1);
        assert_eq!(rows[1].rank, 1, "level teams share the rank");
        assert_eq!(rows[0].team.name, "Alpha", "then by name");
        assert_eq!(rows[0].counted, 2);
        assert_eq!(rows[0].played, 3);
        assert_eq!(rows[2].team.id, "c");
        assert_eq!(rows[2].rank, 3);

        // one more top-4 place breaks the tie
        let mut more = results.clone();
        more.push(result("b", "t6", "w", 4, 0));
        let rows = table(&season, &more, &teams);
        assert_eq!((rows[0].team.id.as_str(), rows[0].rank), ("b", 1));
        assert_eq!((rows[1].team.id.as_str(), rows[1].rank), ("a", 2));
    }

    #[test]
    fn states() {
        let mut s = season();
        let now = Timestamp::now_utc();
        assert_eq!(season_state(&s, now), LeagueState::Active);
        s.starts_at = now + Duration::days(1);
        assert_eq!(season_state(&s, now), LeagueState::Upcoming);
        s.starts_at = now - Duration::days(10);
        s.ends_at = now - Duration::days(1);
        assert_eq!(season_state(&s, now), LeagueState::Closed);
    }
}
