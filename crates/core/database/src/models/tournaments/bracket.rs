//! Brackets, as pure functions: making the matches of each format, moving
//! winners and losers on, byes, forfeits and standings. Nothing here reads
//! or writes the database, so every rule is tested on its own.
//!
//! A match slot is *waiting* while a match that is not decided yet feeds
//! it. A slot that is empty and not waiting stays empty for good (a bye):
//! the side in the other slot goes on without playing, and a match whose
//! two slots stay empty is closed without a result (void).

use std::collections::{HashMap, HashSet};

use iso8601_timestamp::Timestamp;
use revolt_models::v0::{
    TournamentBracket, TournamentDecision, TournamentMatch, TournamentMatchStatus, TournamentNext,
    TournamentReports, TournamentResult, TournamentSlot, TournamentStanding,
};

/// Makes new match ids
pub type Ids<'a> = &'a mut dyn FnMut() -> String;

/// Series lengths: every match, and the final
#[derive(Clone, Copy, Debug)]
pub struct BestOf {
    pub default: u32,
    pub last: u32,
}

/// Wins needed to take a series
pub fn wins_needed(best_of: u32) -> u32 {
    best_of / 2 + 1
}

/// The smallest power of two that holds `n`
pub fn bracket_size(n: usize) -> usize {
    n.max(2).next_power_of_two()
}

/// Standard seeding: the seed (0-based) at each place of the first round,
/// so that seed 1 meets seed `size` and the top seeds meet as late as they
/// can. `[0, 3, 1, 2]` for four.
pub fn seed_order(size: usize) -> Vec<usize> {
    let mut order = vec![0usize];
    while order.len() < size {
        let next = order.len() * 2;
        order = order
            .iter()
            .flat_map(|&seed| [seed, next - 1 - seed])
            .collect();
    }
    order
}

pub(crate) fn new_match(
    tournament: &str,
    id: String,
    bracket: TournamentBracket,
    round: u32,
    position: u32,
    best_of: u32,
    now: Timestamp,
) -> TournamentMatch {
    TournamentMatch {
        id,
        tournament: tournament.to_string(),
        bracket,
        round,
        position,
        best_of,
        a: None,
        b: None,
        next_win: None,
        next_lose: None,
        status: TournamentMatchStatus::Pending,
        reports: TournamentReports::default(),
        result: None,
        ready_at: None,
        ready_a: false,
        ready_b: false,
        reminded: false,
        called_at: None,
        text_channel: None,
        voice_channel: None,
        stream_url: None,
        veto: vec![],
        scheduled_at: None,
        proposal: None,
        schedule_reminded: false,
        updated_at: now,
    }
}

fn next(r#match: &TournamentMatch, slot: TournamentSlot) -> Option<TournamentNext> {
    Some(TournamentNext {
        r#match: r#match.id.clone(),
        slot,
    })
}

fn slot_of_index(i: usize) -> TournamentSlot {
    if i % 2 == 0 {
        TournamentSlot::A
    } else {
        TournamentSlot::B
    }
}

/// The rounds of a single elimination bracket for `seeds` (strongest
/// first), in `bracket`, rounds numbered from 1. Returns the rounds, each
/// a list of matches; the last holds the final.
fn elimination_rounds(
    tournament: &str,
    seeds: &[String],
    bracket: TournamentBracket,
    best_of: BestOf,
    ids: Ids,
    now: Timestamp,
) -> Vec<Vec<TournamentMatch>> {
    let size = bracket_size(seeds.len());
    let rounds = size.trailing_zeros() as usize;
    let mut all: Vec<Vec<TournamentMatch>> = Vec::with_capacity(rounds);
    for round in 0..rounds {
        let count = size >> (round + 1);
        let best = if round + 1 == rounds {
            best_of.last
        } else {
            best_of.default
        };
        all.push(
            (0..count)
                .map(|position| {
                    new_match(
                        tournament,
                        ids(),
                        bracket.clone(),
                        round as u32 + 1,
                        position as u32,
                        best,
                        now,
                    )
                })
                .collect(),
        );
    }
    // the first round, by standard seeding; seeds past the field are byes
    let order = seed_order(size);
    for (position, m) in all[0].iter_mut().enumerate() {
        m.a = seeds.get(order[position * 2]).cloned();
        m.b = seeds.get(order[position * 2 + 1]).cloned();
    }
    // winners go to the next round
    for round in 0..rounds.saturating_sub(1) {
        let (this, rest) = all.split_at_mut(round + 1);
        for (position, m) in this[round].iter_mut().enumerate() {
            m.next_win = next(&rest[0][position / 2], slot_of_index(position));
        }
    }
    all
}

/// Single elimination
pub fn single_elimination(
    tournament: &str,
    seeds: &[String],
    best_of: BestOf,
    ids: Ids,
    now: Timestamp,
) -> Vec<TournamentMatch> {
    elimination_rounds(
        tournament,
        seeds,
        TournamentBracket::Winners,
        best_of,
        ids,
        now,
    )
    .into_iter()
    .flatten()
    .collect()
}

/// Double elimination: the winners bracket, the losers bracket and one
/// grand final (no reset). With `size = 2^k` the losers bracket has
/// `2(k-1)` rounds: odd rounds pair the survivors of the round before (the
/// first: the losers of the winners' first round), even rounds meet the
/// losers coming down from the winners' next round.
pub fn double_elimination(
    tournament: &str,
    seeds: &[String],
    best_of: BestOf,
    ids: Ids,
    now: Timestamp,
) -> Vec<TournamentMatch> {
    let size = bracket_size(seeds.len());
    let k = size.trailing_zeros() as usize;
    let mut winners = elimination_rounds(
        tournament,
        seeds,
        TournamentBracket::Winners,
        BestOf {
            default: best_of.default,
            last: best_of.default,
        },
        ids,
        now,
    );
    let mut grand = new_match(
        tournament,
        ids(),
        TournamentBracket::GrandFinal,
        1,
        0,
        best_of.last,
        now,
    );

    let losers_rounds = 2 * (k - 1);
    let mut losers: Vec<Vec<TournamentMatch>> = Vec::with_capacity(losers_rounds);
    for r in 1..=losers_rounds {
        // L(2j-1) and L(2j) both have size / 2^(j+1) matches
        let j = r.div_ceil(2);
        let count = size >> (j + 1);
        losers.push(
            (0..count)
                .map(|position| {
                    new_match(
                        tournament,
                        ids(),
                        TournamentBracket::Losers,
                        r as u32,
                        position as u32,
                        best_of.default,
                        now,
                    )
                })
                .collect(),
        );
    }

    // the winners' final goes to the grand final
    let final_round = winners.len() - 1;
    winners[final_round][0].next_win = next(&grand, TournamentSlot::A);
    if losers.is_empty() {
        // two participants: the loser of the only match plays the final again
        winners[final_round][0].next_lose = next(&grand, TournamentSlot::B);
    } else {
        // losers of the winners' first round pair up
        for (position, m) in winners[0].iter_mut().enumerate() {
            m.next_lose = next(&losers[0][position / 2], slot_of_index(position));
        }
        for r in 1..=losers_rounds {
            let index = r - 1;
            if r % 2 == 0 {
                // even: survivors of the round before (same place) meet the
                // losers of winners' round j + 1 (order reversed every other
                // time, so the same people meet again as late as possible)
                let j = r / 2;
                let count = losers[index].len();
                {
                    let (before, this) = losers.split_at_mut(index);
                    for (position, m) in before[index - 1].iter_mut().enumerate() {
                        m.next_win = next(&this[0][position], TournamentSlot::A);
                    }
                }
                for (position, m) in winners[j].iter_mut().enumerate() {
                    let place = if j % 2 == 1 {
                        count - 1 - position
                    } else {
                        position
                    };
                    m.next_lose = next(&losers[index][place], TournamentSlot::B);
                }
            } else if r > 1 {
                // odd (not the first): survivors of the round before pair up
                let (before, this) = losers.split_at_mut(index);
                for (position, m) in before[index - 1].iter_mut().enumerate() {
                    m.next_win = next(&this[0][position / 2], slot_of_index(position));
                }
            }
        }
        let last = losers.len() - 1;
        losers[last][0].next_win = next(&grand, TournamentSlot::B);
    }
    grand.updated_at = now;

    winners
        .into_iter()
        .flatten()
        .chain(losers.into_iter().flatten())
        .chain(std::iter::once(grand))
        .collect()
}

/// Round robin by the circle method: everyone meets everyone once; with an
/// odd number one rests each round. Rounds are played in order: a round
/// becomes ready when the one before is decided.
pub fn round_robin(
    tournament: &str,
    seeds: &[String],
    bracket: TournamentBracket,
    best_of: u32,
    ids: Ids,
    now: Timestamp,
) -> Vec<TournamentMatch> {
    let mut circle: Vec<Option<&String>> = seeds.iter().map(Some).collect();
    if circle.len() % 2 == 1 {
        circle.push(None);
    }
    let n = circle.len();
    let mut matches = vec![];
    if n < 2 {
        return matches;
    }
    for round in 0..n - 1 {
        let mut position = 0;
        for i in 0..n / 2 {
            let (x, y) = (circle[i], circle[n - 1 - i]);
            if let (Some(x), Some(y)) = (x, y) {
                let mut m = new_match(
                    tournament,
                    ids(),
                    bracket.clone(),
                    round as u32 + 1,
                    position,
                    best_of,
                    now,
                );
                // sides change round by round, so nobody is always "A"
                if round % 2 == 0 {
                    m.a = Some(x.clone());
                    m.b = Some(y.clone());
                } else {
                    m.a = Some(y.clone());
                    m.b = Some(x.clone());
                }
                matches.push(m);
                position += 1;
            }
        }
        // the first stays, the others turn one place
        let last = circle.pop().expect("at least two");
        circle.insert(1, last);
    }
    matches
}

/// Snake seeding into groups: 1..g, then g..1, and so on
pub fn snake_groups(seeds: &[String], count: usize) -> Vec<Vec<String>> {
    let mut groups = vec![vec![]; count];
    for (i, seed) in seeds.iter().enumerate() {
        let lap = i / count;
        let place = i % count;
        let group = if lap % 2 == 0 {
            place
        } else {
            count - 1 - place
        };
        groups[group].push(seed.clone());
    }
    groups
}

/// The group stage: a round robin in each snake-seeded group
pub fn group_stage(
    tournament: &str,
    seeds: &[String],
    count: usize,
    best_of: u32,
    ids: Ids,
    now: Timestamp,
) -> (Vec<Vec<String>>, Vec<TournamentMatch>) {
    let groups = snake_groups(seeds, count);
    let mut matches = vec![];
    for (index, group) in groups.iter().enumerate() {
        matches.extend(round_robin(
            tournament,
            group,
            TournamentBracket::Group {
                index: index as u32,
            },
            best_of,
            ids,
            now,
        ));
    }
    (groups, matches)
}

/// Who goes on to the knockout: every group's first, then every group's
/// second, and so on. The group winners are thus the top seeds and, with
/// standard seeding, meet each other as late as possible.
pub fn knockout_seeds(standings: &[Vec<TournamentStanding>], advance: usize) -> Vec<String> {
    let mut seeds = vec![];
    for rank in 0..advance {
        for group in standings {
            if let Some(row) = group.get(rank) {
                seeds.push(row.participant.clone());
            }
        }
    }
    seeds
}

/// Whether a match counts for standings
fn counted(m: &TournamentMatch) -> Option<(&String, &String, &TournamentResult)> {
    match (&m.a, &m.b, &m.result) {
        (Some(a), Some(b), Some(result)) if result.decided != TournamentDecision::Bye => {
            Some((a, b, result))
        }
        _ => None,
    }
}

/// Standings of a league or group: by wins, then score difference, then
/// head-to-head among those still level, then seed (`participants` order)
pub fn standings(matches: &[&TournamentMatch], participants: &[String]) -> Vec<TournamentStanding> {
    let mut rows: Vec<TournamentStanding> = participants
        .iter()
        .map(|p| TournamentStanding {
            participant: p.clone(),
            played: 0,
            wins: 0,
            losses: 0,
            score_for: 0,
            score_against: 0,
        })
        .collect();
    let place: HashMap<&String, usize> = participants
        .iter()
        .enumerate()
        .map(|(i, p)| (p, i))
        .collect();
    for m in matches {
        let Some((a, b, result)) = counted(m) else {
            continue;
        };
        for (side, score_for, score_against) in [
            (a, result.score_a, result.score_b),
            (b, result.score_b, result.score_a),
        ] {
            if let Some(&i) = place.get(side) {
                let row = &mut rows[i];
                row.played += 1;
                row.score_for += score_for;
                row.score_against += score_against;
                if &result.winner == side {
                    row.wins += 1;
                } else {
                    row.losses += 1;
                }
            }
        }
    }

    let diff = |row: &TournamentStanding| row.score_for as i64 - row.score_against as i64;
    let mut order: Vec<usize> = (0..rows.len()).collect();
    order.sort_by(|&x, &y| {
        rows[y]
            .wins
            .cmp(&rows[x].wins)
            .then(diff(&rows[y]).cmp(&diff(&rows[x])))
            .then(x.cmp(&y))
    });

    // head-to-head inside each block of equal wins and difference: wins
    // against the others of the block (a total order, also for three or more)
    let mut start = 0;
    while start < order.len() {
        let key = |i: usize| (rows[i].wins, diff(&rows[i]));
        let mut end = start + 1;
        while end < order.len() && key(order[end]) == key(order[start]) {
            end += 1;
        }
        if end - start > 1 {
            let block: HashSet<&String> = order[start..end]
                .iter()
                .map(|&i| &rows[i].participant)
                .collect();
            let mut h2h: HashMap<usize, u32> = HashMap::new();
            for m in matches {
                if let Some((a, b, result)) = counted(m) {
                    if block.contains(a) && block.contains(b) {
                        if let Some(&i) = place.get(&result.winner) {
                            *h2h.entry(i).or_default() += 1;
                        }
                    }
                }
            }
            order[start..end].sort_by(|&x, &y| {
                h2h.get(&y)
                    .copied()
                    .unwrap_or(0)
                    .cmp(&h2h.get(&x).copied().unwrap_or(0))
                    .then(x.cmp(&y))
            });
        }
        start = end;
    }
    order.into_iter().map(|i| rows[i].clone()).collect()
}

/// Whether this bracket plays its rounds one after another (no feeders)
fn is_league(bracket: &TournamentBracket) -> bool {
    matches!(
        bracket,
        TournamentBracket::League | TournamentBracket::Group { .. }
    )
}

/// What happened to one match in `settle` or `decide`
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decided {
    /// Index of the match
    pub index: usize,
    /// The side that lost (none for byes and void matches)
    pub loser: Option<String>,
}

/// Decide a match: write the result, and move the winner and the loser on.
/// `result: None` closes a match that had no sides (void).
pub fn decide(
    matches: &mut [TournamentMatch],
    index: usize,
    result: Option<TournamentResult>,
    now: Timestamp,
) -> Decided {
    let (winner, loser) = match &result {
        Some(result) => {
            let m = &matches[index];
            let loser = [&m.a, &m.b]
                .into_iter()
                .flatten()
                .find(|side| **side != result.winner)
                .cloned();
            (Some(result.winner.clone()), loser)
        }
        None => (None, None),
    };
    let m = &mut matches[index];
    m.status = TournamentMatchStatus::Done;
    m.result = result;
    m.updated_at = now;
    let next_win = m.next_win.clone();
    let next_lose = m.next_lose.clone();
    for (target, who) in [(next_win, winner), (next_lose, loser.clone())] {
        if let (Some(target), Some(who)) = (target, who) {
            if let Some(next) = matches.iter_mut().find(|m| m.id == target.r#match) {
                match target.slot {
                    TournamentSlot::A => next.a = Some(who),
                    TournamentSlot::B => next.b = Some(who),
                }
                next.updated_at = now;
            }
        }
    }
    Decided { index, loser }
}

/// A forfeit result: the winner takes the series without playing
pub fn forfeit(m: &TournamentMatch, winner: &str, decided: TournamentDecision) -> TournamentResult {
    let won = wins_needed(m.best_of);
    let (score_a, score_b) = if m.a.as_deref() == Some(winner) {
        (won, 0)
    } else {
        (0, won)
    };
    TournamentResult {
        score_a,
        score_b,
        winner: winner.to_string(),
        decided,
    }
}

/// Fed slots follow their sources: a slot fed by an open match is empty,
/// one fed by a decided match holds its winner (or loser). A write lost
/// halfway is mended this way, and a result a referee changed moves its
/// sides again. A match whose side changes starts over (not ready, no
/// reports, no veto); a decided match is never changed.
pub fn refeed(matches: &mut [TournamentMatch], now: Timestamp) {
    let mut wanted: Vec<(String, TournamentSlot, Option<String>)> = vec![];
    for m in matches.iter() {
        let done = !m.is_open();
        let winner = m.result.as_ref().map(|r| r.winner.clone()).filter(|_| done);
        let loser = m
            .result
            .as_ref()
            .and_then(|r| {
                [&m.a, &m.b]
                    .into_iter()
                    .flatten()
                    .find(|side| **side != r.winner)
                    .cloned()
            })
            .filter(|_| done);
        if let Some(target) = &m.next_win {
            wanted.push((target.r#match.clone(), target.slot, winner));
        }
        if let Some(target) = &m.next_lose {
            wanted.push((target.r#match.clone(), target.slot, loser));
        }
    }
    for (target, slot, who) in wanted {
        let Some(next) = matches.iter_mut().find(|m| m.id == target) else {
            continue;
        };
        if !next.is_open() {
            continue;
        }
        let current = match slot {
            TournamentSlot::A => &mut next.a,
            TournamentSlot::B => &mut next.b,
        };
        if *current == who {
            continue;
        }
        *current = who;
        next.status = TournamentMatchStatus::Pending;
        next.ready_at = None;
        next.ready_a = false;
        next.ready_b = false;
        next.reminded = false;
        next.called_at = None;
        next.reports = Default::default();
        next.veto = vec![];
        next.updated_at = now;
    }
}

/// Move everything on that can move without anyone playing: byes, void
/// matches, forfeits of entries that are out (`out`: disqualified or
/// withdrawn), and matches whose two sides are known become ready (league
/// rounds once the round before is decided). Returns what was decided and
/// the indices that became ready.
pub fn settle(
    matches: &mut [TournamentMatch],
    out: &HashSet<String>,
    now: Timestamp,
) -> (Vec<Decided>, Vec<usize>) {
    let mut decided = vec![];
    let mut ready = vec![];
    refeed(matches, now);
    loop {
        let mut waiting: HashSet<(String, TournamentSlot)> = HashSet::new();
        for m in matches.iter().filter(|m| m.is_open()) {
            for target in [&m.next_win, &m.next_lose].into_iter().flatten() {
                waiting.insert((target.r#match.clone(), target.slot));
            }
        }
        // the earliest round of each league bracket that is still open
        let mut open_round: HashMap<TournamentBracket, u32> = HashMap::new();
        for m in matches
            .iter()
            .filter(|m| m.is_open() && is_league(&m.bracket))
        {
            let round = open_round.entry(m.bracket.clone()).or_insert(m.round);
            *round = (*round).min(m.round);
        }

        let mut step: Option<(usize, Option<TournamentResult>)> = None;
        for (i, m) in matches.iter().enumerate() {
            if !m.is_open() {
                continue;
            }
            let wait_a = waiting.contains(&(m.id.clone(), TournamentSlot::A));
            let wait_b = waiting.contains(&(m.id.clone(), TournamentSlot::B));
            if wait_a || wait_b {
                continue;
            }
            let a_in = m.a.as_ref().filter(|p| !out.contains(*p));
            let b_in = m.b.as_ref().filter(|p| !out.contains(*p));
            let someone_out = m.a.as_ref().is_some_and(|p| out.contains(p))
                || m.b.as_ref().is_some_and(|p| out.contains(p));
            match (a_in, b_in) {
                (Some(_), Some(_)) => {
                    if m.status == TournamentMatchStatus::Pending
                        && (!is_league(&m.bracket) || open_round.get(&m.bracket) == Some(&m.round))
                    {
                        ready.push(i);
                    }
                }
                (Some(winner), None) | (None, Some(winner)) => {
                    let decision = if someone_out {
                        TournamentDecision::Disqualified
                    } else {
                        TournamentDecision::Bye
                    };
                    let result = if decision == TournamentDecision::Bye {
                        TournamentResult {
                            score_a: 0,
                            score_b: 0,
                            winner: winner.clone(),
                            decided: decision,
                        }
                    } else {
                        forfeit(m, winner, decision)
                    };
                    step = Some((i, Some(result)));
                    break;
                }
                (None, None) => {
                    step = Some((i, None));
                    break;
                }
            }
        }
        // ready matches are marked after the loop (they move nothing on)
        for &i in &ready {
            let m = &mut matches[i];
            if m.status == TournamentMatchStatus::Pending {
                m.status = TournamentMatchStatus::Ready;
                m.ready_at = Some(now);
                m.updated_at = now;
            }
        }
        match step {
            Some((i, result)) => {
                // a forfeit against someone out: they lost this match
                let mut d = decide(matches, i, result, now);
                if d.loser.is_none() {
                    // the side that is out still "lost" (for their status)
                    let m = &matches[i];
                    d.loser = [&m.a, &m.b]
                        .into_iter()
                        .flatten()
                        .find(|p| out.contains(*p))
                        .cloned();
                }
                decided.push(d);
            }
            None => break,
        }
    }
    ready.sort_unstable();
    ready.dedup();
    (decided, ready)
}

/// Every match is decided
pub fn all_done(matches: &[TournamentMatch]) -> bool {
    matches.iter().all(|m| !m.is_open())
}

/// The winner of a finished elimination bracket: the final's winner
pub fn elimination_champion(matches: &[TournamentMatch]) -> Option<String> {
    let last = matches
        .iter()
        .find(|m| m.bracket == TournamentBracket::GrandFinal)
        .or_else(|| {
            matches
                .iter()
                .filter(|m| m.bracket == TournamentBracket::Winners && m.next_win.is_none())
                .max_by_key(|m| m.round)
        })?;
    last.result.as_ref().map(|result| result.winner.clone())
}

/// Whether losing this match puts a side out of the tournament
pub fn loss_eliminates(m: &TournamentMatch) -> bool {
    !is_league(&m.bracket) && m.next_lose.is_none()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids() -> impl FnMut() -> String {
        let mut n = 0;
        move || {
            n += 1;
            format!("m{n:05}")
        }
    }

    fn people(n: usize) -> Vec<String> {
        (1..=n).map(|i| format!("p{i:03}")).collect()
    }

    const BO: BestOf = BestOf {
        default: 1,
        last: 3,
    };

    /// Every next link points to a match that exists, no slot is fed
    /// twice, and a fed slot starts empty
    fn check_links(matches: &[TournamentMatch]) {
        let by_id: HashMap<&String, &TournamentMatch> =
            matches.iter().map(|m| (&m.id, m)).collect();
        assert_eq!(by_id.len(), matches.len(), "ids are unique");
        let mut fed = HashSet::new();
        for m in matches {
            for target in [&m.next_win, &m.next_lose].into_iter().flatten() {
                let next = by_id.get(&target.r#match).expect("link to a match");
                assert!(
                    next.round > m.round || next.bracket != m.bracket,
                    "links go forward"
                );
                assert!(
                    fed.insert((target.r#match.clone(), target.slot)),
                    "slot fed twice: {target:?}"
                );
            }
        }
    }

    /// Plays everything out: the better seed (lower number) wins, unless
    /// `upset` says the other way for a match
    fn play_out(
        matches: &mut Vec<TournamentMatch>,
        out: &HashSet<String>,
        upset: impl Fn(&TournamentMatch) -> bool,
    ) -> HashMap<String, u32> {
        let now = Timestamp::now_utc();
        let mut losses: HashMap<String, u32> = HashMap::new();
        let note = |losses: &mut HashMap<String, u32>, d: &[Decided]| {
            for d in d {
                if let Some(loser) = &d.loser {
                    *losses.entry(loser.clone()).or_default() += 1;
                }
            }
        };
        let (d, _) = settle(matches, out, now);
        note(&mut losses, &d);
        let mut guard = 0;
        while let Some(i) = matches
            .iter()
            .position(|m| m.status == TournamentMatchStatus::Ready)
        {
            guard += 1;
            assert!(guard < 10_000, "no end");
            let m = &matches[i];
            let (a, b) = (m.a.clone().unwrap(), m.b.clone().unwrap());
            let better_is_a = a < b;
            let a_wins = better_is_a != upset(m);
            let winner = if a_wins { a } else { b };
            let need = wins_needed(m.best_of);
            let result = TournamentResult {
                score_a: if a_wins { need } else { need - 1 },
                score_b: if a_wins { need - 1 } else { need },
                winner,
                decided: TournamentDecision::Agreed,
            };
            let d = decide(matches, i, Some(result), now);
            note(&mut losses, std::slice::from_ref(&d));
            let (d, _) = settle(matches, out, now);
            note(&mut losses, &d);
        }
        losses
    }

    #[test]
    fn seed_order_puts_one_against_the_last() {
        assert_eq!(seed_order(2), vec![0, 1]);
        assert_eq!(seed_order(4), vec![0, 3, 1, 2]);
        assert_eq!(seed_order(8), vec![0, 7, 3, 4, 1, 6, 2, 5]);
        for size in [2, 4, 8, 16, 32, 64, 128] {
            let order = seed_order(size);
            let mut sorted = order.clone();
            sorted.sort();
            assert_eq!(sorted, (0..size).collect::<Vec<_>>());
            for pair in order.chunks(2) {
                assert_eq!(pair[0] + pair[1], size - 1, "pairs add up");
            }
        }
    }

    #[test]
    fn single_elimination_from_2_to_64() {
        for n in 2..=64 {
            let seeds = people(n);
            let mut next_id = ids();
            let mut matches =
                single_elimination("t", &seeds, BO, &mut next_id, Timestamp::now_utc());
            let size = bracket_size(n);
            assert_eq!(matches.len(), size - 1, "n = {n}");
            check_links(&matches);

            // everyone is in the first round once; byes only for top seeds
            let first: Vec<&TournamentMatch> = matches.iter().filter(|m| m.round == 1).collect();
            let mut seen = HashSet::new();
            for m in &first {
                for p in [&m.a, &m.b].into_iter().flatten() {
                    assert!(seen.insert(p.clone()), "{p} twice");
                }
                assert!(m.a.is_some() || m.b.is_some(), "no empty first-round match");
            }
            assert_eq!(seen.len(), n);
            let byes = size - n;
            for m in &first {
                if m.b.is_none() {
                    let a: usize = m.a.as_ref().unwrap()[1..].parse().unwrap();
                    assert!(a <= byes, "bye for seed {a} of {n}");
                }
            }

            // byes advance at once
            let (decided, ready) = settle(&mut matches, &HashSet::new(), Timestamp::now_utc());
            assert_eq!(decided.len(), byes, "n = {n}");
            assert!(decided.iter().all(|d| d.loser.is_none()));
            assert!(!ready.is_empty());

            let losses = play_out(&mut matches, &HashSet::new(), |_| false);
            assert!(all_done(&matches));
            assert_eq!(elimination_champion(&matches).as_deref(), Some("p001"));
            assert_eq!(losses.len(), n - 1, "everyone else lost once");
            assert!(losses.values().all(|&l| l == 1));
            let last = matches.iter().max_by_key(|m| m.round).unwrap();
            assert_eq!(last.best_of, 3, "the final has its own length");
        }
    }

    #[test]
    fn top_seeds_meet_in_the_final() {
        let seeds = people(16);
        let mut next_id = ids();
        let mut matches = single_elimination("t", &seeds, BO, &mut next_id, Timestamp::now_utc());
        play_out(&mut matches, &HashSet::new(), |_| false);
        let last = matches.iter().max_by_key(|m| m.round).unwrap();
        assert_eq!(last.a.as_deref(), Some("p001"));
        assert_eq!(last.b.as_deref(), Some("p002"));
    }

    #[test]
    fn double_elimination_from_2_to_64() {
        for n in 2..=64 {
            let seeds = people(n);
            let mut next_id = ids();
            let mut matches =
                double_elimination("t", &seeds, BO, &mut next_id, Timestamp::now_utc());
            check_links(&matches);
            let size = bracket_size(n);
            let k = size.trailing_zeros() as usize;
            let losers = matches
                .iter()
                .filter(|m| m.bracket == TournamentBracket::Losers)
                .count();
            assert_eq!(losers, if k == 1 { 0 } else { size - 2 }, "n = {n}");
            assert_eq!(
                matches
                    .iter()
                    .filter(|m| m.bracket == TournamentBracket::GrandFinal)
                    .count(),
                1
            );
            // every match except the grand final leads somewhere
            for m in &matches {
                if m.bracket != TournamentBracket::GrandFinal {
                    assert!(m.next_win.is_some(), "{m:?}");
                }
                if m.bracket == TournamentBracket::Winners {
                    assert!(m.next_lose.is_some(), "a winners' loser drops down");
                }
            }

            let losses = play_out(&mut matches, &HashSet::new(), |_| false);
            assert!(all_done(&matches), "n = {n}");
            assert_eq!(elimination_champion(&matches).as_deref(), Some("p001"));
            // everyone but the champion lost twice (at most), the champion never
            assert!(!losses.contains_key("p001"));
            for p in &seeds[1..] {
                let l = losses.get(p).copied().unwrap_or(0);
                assert_eq!(l, 2, "{p} of {n} lost {l} times");
            }
        }
    }

    #[test]
    fn double_elimination_lets_a_losers_bracket_side_win() {
        for n in [2, 3, 5, 8, 13] {
            let seeds = people(n);
            let mut next_id = ids();
            let mut matches =
                double_elimination("t", &seeds, BO, &mut next_id, Timestamp::now_utc());
            // p001 loses its first winners' match only
            let mut first_loss = true;
            let _ = &mut first_loss;
            let losses = play_out(&mut matches, &HashSet::new(), |m| {
                m.bracket == TournamentBracket::Winners
                    && m.round == 1
                    && m.a.as_deref() == Some("p001")
                    && m.b.is_some()
            });
            assert!(all_done(&matches));
            let champion = elimination_champion(&matches).unwrap();
            assert!(losses.get(&champion).copied().unwrap_or(0) <= 1);
        }
    }

    #[test]
    fn round_robin_everyone_meets_everyone_once() {
        for n in 2..=24 {
            let seeds = people(n);
            let mut next_id = ids();
            let mut matches = round_robin(
                "t",
                &seeds,
                TournamentBracket::League,
                1,
                &mut next_id,
                Timestamp::now_utc(),
            );
            assert_eq!(matches.len(), n * (n - 1) / 2, "n = {n}");
            let mut pairs = HashSet::new();
            let mut per_round: HashMap<u32, HashSet<String>> = HashMap::new();
            for m in &matches {
                let (a, b) = (m.a.clone().unwrap(), m.b.clone().unwrap());
                assert_ne!(a, b);
                let key = if a < b {
                    (a.clone(), b.clone())
                } else {
                    (b.clone(), a.clone())
                };
                assert!(pairs.insert(key), "pair twice");
                let round = per_round.entry(m.round).or_default();
                assert!(round.insert(a), "twice in a round");
                assert!(round.insert(b), "twice in a round");
            }
            let rounds = if n % 2 == 0 { n - 1 } else { n };
            assert_eq!(per_round.len(), rounds);

            // only the first round is ready at first
            let (_, ready) = settle(&mut matches, &HashSet::new(), Timestamp::now_utc());
            assert!(ready.iter().all(|&i| matches[i].round == 1));
            play_out(&mut matches, &HashSet::new(), |_| false);
            assert!(all_done(&matches));
            let refs: Vec<&TournamentMatch> = matches.iter().collect();
            let table = standings(&refs, &seeds);
            assert_eq!(table[0].participant, "p001");
            assert_eq!(table[0].wins as usize, n - 1);
            assert_eq!(table.last().unwrap().wins, 0);
        }
    }

    #[test]
    fn standings_break_ties_by_difference_then_head_to_head() {
        let now = Timestamp::now_utc();
        let seeds = people(3);
        let result = |m: &mut TournamentMatch, winner: &str, a: u32, b: u32| {
            m.result = Some(TournamentResult {
                score_a: a,
                score_b: b,
                winner: winner.to_string(),
                decided: TournamentDecision::Agreed,
            });
            m.status = TournamentMatchStatus::Done;
        };
        let mut make = |a: &str, b: &str| {
            let mut m = new_match(
                "t",
                format!("{a}{b}"),
                TournamentBracket::League,
                1,
                0,
                1,
                now,
            );
            m.a = Some(a.into());
            m.b = Some(b.into());
            m
        };
        // a cycle: each wins once; p003 wins by most
        let mut ab = make("p001", "p002");
        result(&mut ab, "p001", 1, 0);
        let mut bc = make("p002", "p003");
        result(&mut bc, "p002", 1, 0);
        let mut ca = make("p003", "p001");
        result(&mut ca, "p003", 5, 0);
        let table = standings(&[&ab, &bc, &ca], &seeds);
        assert_eq!(table[0].participant, "p003");

        // two level on wins and difference: the one who won their match
        let mut ab = make("p001", "p002");
        result(&mut ab, "p002", 0, 1);
        let mut bc = make("p002", "p003");
        result(&mut bc, "p003", 0, 1);
        let mut ca = make("p003", "p001");
        result(&mut ca, "p001", 0, 1);
        let table = standings(&[&ab, &bc, &ca], &seeds);
        // all level: seed order stays
        assert_eq!(table[0].participant, "p001");
        let table = standings(&[&ab], &seeds[..2]);
        assert_eq!(table[0].participant, "p002", "head-to-head");
    }

    #[test]
    fn snake_groups_are_even_and_snake() {
        let groups = snake_groups(&people(8), 2);
        assert_eq!(groups[0], vec!["p001", "p004", "p005", "p008"]);
        assert_eq!(groups[1], vec!["p002", "p003", "p006", "p007"]);
        for n in 4..=64 {
            for count in 2..=(n / 2).min(32) {
                let groups = snake_groups(&people(n), count);
                let sizes: Vec<usize> = groups.iter().map(Vec::len).collect();
                assert!(sizes.iter().max().unwrap() - sizes.iter().min().unwrap() <= 1);
                assert_eq!(sizes.iter().sum::<usize>(), n);
            }
        }
    }

    #[test]
    fn groups_then_knockout_to_a_champion() {
        for (n, count, advance) in [
            (4, 2, 1),
            (8, 2, 2),
            (10, 3, 2),
            (16, 4, 2),
            (12, 4, 1),
            (32, 8, 2),
            (9, 2, 4),
        ] {
            let seeds = people(n);
            let mut next_id = ids();
            let now = Timestamp::now_utc();
            let (groups, mut matches) = group_stage("t", &seeds, count, 1, &mut next_id, now);
            play_out(&mut matches, &HashSet::new(), |_| false);
            assert!(all_done(&matches));
            let tables: Vec<Vec<TournamentStanding>> = groups
                .iter()
                .enumerate()
                .map(|(index, group)| {
                    let in_group: Vec<&TournamentMatch> = matches
                        .iter()
                        .filter(|m| {
                            m.bracket
                                == TournamentBracket::Group {
                                    index: index as u32,
                                }
                        })
                        .collect();
                    standings(&in_group, group)
                })
                .collect();
            let ko = knockout_seeds(&tables, advance);
            assert_eq!(ko.len(), (count * advance).min(n));
            // group winners first
            for (i, table) in tables.iter().enumerate() {
                assert_eq!(ko[i], table[0].participant);
            }
            let mut knockout = single_elimination("t", &ko, BO, &mut next_id, now);
            play_out(&mut knockout, &HashSet::new(), |_| false);
            assert_eq!(elimination_champion(&knockout).as_deref(), Some("p001"));
        }
    }

    #[test]
    fn a_disqualified_side_forfeits_and_the_other_goes_on() {
        let seeds = people(4);
        let mut next_id = ids();
        let mut matches = single_elimination("t", &seeds, BO, &mut next_id, Timestamp::now_utc());
        let out: HashSet<String> = ["p001".to_string()].into();
        let (decided, _) = settle(&mut matches, &out, Timestamp::now_utc());
        assert_eq!(decided.len(), 1);
        assert_eq!(decided[0].loser.as_deref(), Some("p001"));
        let m = &matches[decided[0].index];
        let result = m.result.as_ref().unwrap();
        assert_eq!(result.winner, "p004");
        assert_eq!(result.decided, TournamentDecision::Disqualified);
        play_out(&mut matches, &out, |_| false);
        assert_eq!(elimination_champion(&matches).as_deref(), Some("p002"));
    }

    #[test]
    fn two_byes_meeting_close_the_match_without_a_result() {
        // double elimination of 3: the losers' first match has one side
        // at most; of 5 in 8: some losers' matches have none
        let seeds = people(5);
        let mut next_id = ids();
        let mut matches = double_elimination("t", &seeds, BO, &mut next_id, Timestamp::now_utc());
        play_out(&mut matches, &HashSet::new(), |_| false);
        assert!(all_done(&matches));
        assert!(matches
            .iter()
            .any(|m| m.bracket == TournamentBracket::Losers && m.result.is_none()));
    }
}
