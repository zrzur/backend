//! "Draw & Guess": one person draws, the others guess, in any of seven
//! languages. The game keeps everything in memory and knows players by a
//! number and a name only.
use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::atomic::{AtomicBool, Ordering}, time::{Duration, Instant}};
use tokio::sync::mpsc;

/// Messages that may wait for one player; whoever falls further behind is
/// let go (and comes back by itself)
pub const QUEUE: usize = 1024;

const LANGS: [&str; 7] = ["en", "ar", "de", "fr", "es", "ru", "zh-Hans"];
const DRAW: u64 = 80;
const CHOOSE: u64 = 12;
const REVEAL: u64 = 6;
const ROUNDS: usize = 2;
const KEEP: usize = 4000;

fn words() -> &'static Vec<Vec<&'static str>> {
    static W: std::sync::OnceLock<Vec<Vec<&'static str>>> = std::sync::OnceLock::new();
    W.get_or_init(|| include_str!("words.txt").lines().filter(|l| !l.is_empty()).map(|l| l.split('|').collect()).collect())
}
/// What two guesses are compared by: case, accents, Arabic letter forms and
/// the article do not matter.
fn plain(s: &str) -> String {
    let s: String = s.trim().to_lowercase().chars().filter_map(|c| Some(match c {
        'à' | 'á' | 'â' | 'ä' | 'ã' => 'a', 'é' | 'è' | 'ê' | 'ë' => 'e', 'í' | 'î' | 'ï' => 'i', 'ó' | 'ô' | 'ö' => 'o', 'ú' | 'û' | 'ü' | 'ù' => 'u', 'ñ' => 'n', 'ç' => 'c', 'ё' => 'е',
        'أ' | 'إ' | 'آ' => 'ا', 'ة' => 'ه', 'ى' => 'ي', '\u{64b}'..='\u{65f}' | '\u{640}' | '\u{200e}' | '\u{200f}' | ' ' | '-' => return None,
        c => c,
    })).collect();
    let s = s.replace('œ', "oe").replace('ß', "ss");
    match s.strip_prefix("ال") { Some(r) if r.chars().count() > 1 => r.to_owned(), _ => s }
}
fn right(word: usize, guess: &str) -> bool { let g = plain(guess); !g.is_empty() && words()[word].iter().any(|w| plain(w) == g) }

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Phase { Lobby, Choose, Draw, Reveal, End }
pub struct Player { name: String, lang: usize, score: u32, found: bool, conn: String, behind: AtomicBool, tx: mpsc::Sender<Value> }
impl Player {
    /// `conn` tells this connection from an older one of the same person
    pub fn new(name: String, conn: String, tx: mpsc::Sender<Value>) -> Self {
        Self { name, lang: 0, score: 0, found: false, conn, behind: AtomicBool::new(false), tx }
    }
    fn tell(&self, v: Value) {
        if self.tx.try_send(v).is_err() { self.behind.store(true, Ordering::Relaxed); }
    }
}
pub struct Game { pub people: BTreeMap<String, Player>, phase: Phase, until: Instant, order: Vec<String>, turn: usize, drawer: Option<String>, offer: Vec<usize>, word: Option<usize>, ink: Vec<Value>, used: Vec<usize> }
impl Game {
    pub fn new() -> Self { Self { people: BTreeMap::new(), phase: Phase::Lobby, until: Instant::now(), order: vec![], turn: 0, drawer: None, offer: vec![], word: None, ink: vec![], used: vec![] } }
    fn all(&self, v: &Value) { for p in self.people.values() { p.tell(v.clone()); } }
    pub fn state(&self) {
        let left = self.until.saturating_duration_since(Instant::now()).as_millis() as u64;
        for (id, p) in &self.people {
            let mine = self.drawer.as_deref() == Some(id);
            let w = self.word.map(|w| words()[w][p.lang]);
            let show = mine || p.found || matches!(self.phase, Phase::Reveal | Phase::End);
            p.tell(json!({"t": "state", "me": id, "phase": format!("{:?}", self.phase).to_lowercase(), "left": left, "drawer": self.drawer, "mine": mine,
                "round": if self.order.is_empty() { 0 } else { self.turn / self.order.len() + 1 }, "rounds": ROUNDS,
                "offer": if mine && self.phase == Phase::Choose { self.offer.iter().map(|w| words()[*w][p.lang]).collect::<Vec<_>>() } else { vec![] },
                "word": w.filter(|_| show), "hint": w.map(|w| w.split(' ').map(|x| x.chars().count()).collect::<Vec<_>>()),
                "people": self.people.iter().map(|(i, p)| json!({"id": i, "name": p.name, "score": p.score, "found": p.found})).collect::<Vec<_>>()}));
        }
    }
    fn go(&mut self, phase: Phase, secs: u64) { self.phase = phase; self.until = Instant::now() + Duration::from_secs(secs); }
    fn start(&mut self) {
        for p in self.people.values_mut() { p.score = 0; }
        self.order = self.people.keys().cloned().collect();
        self.turn = 0;
        self.next_turn();
    }
    /// The next person who is still here draws; after all rounds the end.
    fn next_turn(&mut self) {
        self.word = None; self.ink.clear();
        for p in self.people.values_mut() { p.found = false; }
        self.all(&json!({"t": "clear"}));
        while self.turn < self.order.len() * ROUNDS {
            let who = &self.order[self.turn % self.order.len()];
            if self.people.contains_key(who) && self.people.len() > 1 {
                self.drawer = Some(who.clone());
                self.offer.clear();
                while self.offer.len() < 3 {
                    let w = rand::random::<u32>() as usize % words().len();
                    if self.used.len() + 3 >= words().len() { self.used.clear(); }
                    if !self.used.contains(&w) && !self.offer.contains(&w) { self.offer.push(w); }
                }
                self.go(Phase::Choose, CHOOSE);
                return self.state();
            }
            self.turn += 1;
        }
        self.drawer = None;
        self.go(if self.people.len() > 1 { Phase::End } else { Phase::Lobby }, 0);
        self.state();
    }
    fn choose(&mut self, ix: usize) {
        let Some(w) = self.offer.get(ix).copied() else { return };
        self.word = Some(w); self.used.push(w);
        self.go(Phase::Draw, DRAW); self.state();
    }
    fn reveal(&mut self) { self.go(Phase::Reveal, REVEAL); self.state(); }
    /// Sits down, or comes back over a new connection and keeps the points.
    pub fn enter(&mut self, id: &str, mut player: Player) {
        if let Some(old) = self.people.get(id) {
            (player.score, player.found, player.lang) = (old.score, old.found, old.lang);
        }
        player.tell(json!({"t": "all", "ink": self.ink}));
        self.people.insert(id.to_owned(), player);
        self.state();
    }
    /// This connection ended; a newer one of the same person stays.
    pub fn exit(&mut self, id: &str, conn: &str) {
        if self.people.get(id).is_some_and(|p| p.conn == conn) {
            self.people.remove(id);
            self.state();
        }
    }
    /// Time went on, or somebody left.
    pub fn tick(&mut self) {
        let before = self.people.len();
        self.people.retain(|_, p| !p.behind.load(Ordering::Relaxed));
        if self.people.len() != before { self.state(); }
        let over = Instant::now() >= self.until;
        let gone = self.drawer.as_ref().is_some_and(|d| !self.people.contains_key(d)) || (self.people.len() < 2 && !matches!(self.phase, Phase::Lobby));
        match self.phase {
            _ if gone => { self.turn += 1; self.next_turn(); }
            Phase::Choose if over => self.choose(0),
            Phase::Draw if over => self.reveal(),
            Phase::Reveal if over => { self.turn += 1; self.next_turn(); }
            _ => {}
        }
    }
    pub fn said(&mut self, id: &str, m: &Value) {
        let mine = self.drawer.as_deref() == Some(id);
        // alone, everybody may try the pencil
        let may_draw = (mine && self.phase == Phase::Draw) || (self.phase == Phase::Lobby && self.people.len() == 1);
        match m["t"].as_str() {
            Some("lang") => { if let Some(p) = self.people.get_mut(id) { p.lang = LANGS.iter().position(|l| Some(*l) == m["lang"].as_str()).unwrap_or(0); } self.state(); }
            Some("start") if matches!(self.phase, Phase::Lobby | Phase::End) && self.people.len() > 1 => self.start(),
            Some("choose") if mine && self.phase == Phase::Choose => self.choose(m["ix"].as_u64().unwrap_or(0) as usize),
            Some("ink") if may_draw => {
                let pts: Vec<i64> = m["p"].as_array().into_iter().flatten().filter_map(Value::as_i64).filter(|n| (-50..=10050).contains(n)).take(256).collect();
                if pts.len() < 2 || pts.len() % 2 != 0 || self.ink.len() >= KEEP { return; }
                let v = json!({"t": "ink", "s": m["s"].as_u64().unwrap_or(0) % 1_000_000, "c": m["c"].as_u64().unwrap_or(0).min(15), "w": m["w"].as_u64().unwrap_or(1).min(4), "p": pts});
                for (i, p) in &self.people { if i != id { p.tell(v.clone()); } }
                self.ink.push(v);
            }
            Some("undo") if may_draw => {
                if let Some(s) = self.ink.last().map(|v| v["s"].clone()) { self.ink.retain(|v| v["s"] != s); }
                self.all(&json!({"t": "all", "ink": self.ink}));
            }
            Some("wipe") if may_draw => { self.ink.clear(); self.all(&json!({"t": "clear"})); }
            Some("guess") if self.phase == Phase::Draw && !mine => {
                let text: String = m["text"].as_str().unwrap_or("").chars().filter(|c| !c.is_control()).take(40).collect();
                let Some(w) = self.word else { return };
                let first = self.people.values().filter(|p| p.found).count();
                let left = self.until.saturating_duration_since(Instant::now()).as_secs() as u32;
                let Some(p) = self.people.get_mut(id) else { return };
                if p.found || text.trim().is_empty() { return; }
                if right(w, &text) {
                    p.found = true; p.score += 50 + left + if first == 0 { 20 } else { 0 };
                    if let Some(d) = self.drawer.clone().and_then(|d| self.people.get_mut(&d)) { d.score += 30; }
                    self.all(&json!({"t": "found", "id": id}));
                    if self.people.iter().all(|(i, p)| p.found || self.drawer.as_ref() == Some(i)) { self.reveal(); } else { self.state(); }
                } else { self.all(&json!({"t": "say", "id": id, "text": text})); }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn seven_languages_and_no_double_words() {
        for w in words() { assert_eq!(w.len(), 7, "{w:?}"); assert!(w.iter().all(|x| !x.is_empty())); }
        for l in 0..7 { let mut all: Vec<_> = words().iter().map(|w| plain(w[l])).collect(); all.sort(); let n = all.len(); all.dedup(); assert_eq!(n, all.len(), "{}", LANGS[l]); }
    }
    #[test] fn guesses() {
        let at = |w: &str| words().iter().position(|x| x[0] == w).unwrap();
        for g in ["Cat", " قطه ", "القطة", "KATZE", "gato", "猫"] { assert!(right(at("cat"), g), "{g}"); }
        for g in ["arbol", "Árbol", "الشجرة"] { assert!(right(at("tree"), g), "{g}"); }
        assert!(right(at("fire"), "النار") && right(at("ice cream"), "icecream"));
        for g in ["", " ", "ca", "dog"] { assert!(!right(at("cat"), g), "{g}"); }
    }
    fn join(g: &mut Game, id: &str) -> mpsc::Receiver<Value> { let (tx, rx) = mpsc::channel(QUEUE); g.enter(id, Player::new(id.into(), id.into(), tx)); rx }
    #[test] fn a_whole_game() {
        let mut g = Game::new();
        let mut a = join(&mut g, "a"); let _b = join(&mut g, "b"); let mut c = join(&mut g, "c");
        g.said("a", &json!({"t": "start"}));
        for _ in 0..6 {
            let d = g.drawer.clone().unwrap();
            let other: Vec<String> = g.people.keys().filter(|k| **k != d).cloned().collect();
            g.said(&other[0], &json!({"t": "choose", "ix": 1})); assert_eq!(g.phase, Phase::Choose, "only the drawer chooses");
            g.said(&d, &json!({"t": "choose", "ix": 1})); assert_eq!(g.phase, Phase::Draw);
            let word = words()[g.word.unwrap()][2];
            g.said(&other[0], &json!({"t": "ink", "s": 1, "p": [1, 2, 3, 4]})); assert!(g.ink.is_empty(), "only the drawer draws");
            g.said(&d, &json!({"t": "ink", "s": 1, "p": [1, 2, 3, 4]})); assert_eq!(g.ink.len(), 1);
            g.said(&d, &json!({"t": "guess", "text": word})); assert!(!g.people[&d].found, "the drawer does not guess");
            for o in &other { g.said(o, &json!({"t": "guess", "text": word})); }
            assert_eq!(g.phase, Phase::Reveal); g.until = Instant::now(); g.tick();
        }
        assert_eq!(g.phase, Phase::End);
        assert!(g.people.values().all(|p| p.score > 0));
        // the word never goes to somebody who has not found it
        while let Ok(v) = c.try_recv() { if v["t"] == "state" && v["phase"] == "draw" && v["mine"] == false && !v["people"][2]["found"].as_bool().unwrap() { assert!(v["word"].is_null()); } }
        while a.try_recv().is_ok() {}
    }
    #[test] fn a_newer_connection_stays_and_a_slow_one_goes() {
        let mut g = Game::new(); let _a = join(&mut g, "a");
        let (tx, mut rx) = mpsc::channel(QUEUE);
        g.people.get_mut("a").unwrap().score = 5;
        g.enter("a", Player::new("a".into(), "new".into(), tx));
        g.exit("a", "a"); assert_eq!(g.people["a"].score, 5);
        for _ in 0..=QUEUE { g.state(); }
        g.tick(); assert!(g.people.is_empty());
        while rx.try_recv().is_ok() {}
    }
    #[test] fn the_drawer_leaves() {
        let mut g = Game::new(); let _r = (join(&mut g, "a"), join(&mut g, "b"), join(&mut g, "c"));
        g.said("a", &json!({"t": "start"})); let d = g.drawer.clone().unwrap(); g.people.remove(&d); g.tick();
        assert_eq!(g.phase, Phase::Choose); assert_ne!(g.drawer.as_ref(), Some(&d));
        let d = g.drawer.clone().unwrap(); g.people.remove(&d); g.tick(); assert_eq!(g.phase, Phase::Lobby);
    }
}
