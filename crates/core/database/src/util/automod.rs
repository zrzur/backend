//! AutoMod: per-server rules checked before a message is saved.
//!
//! Rules are compiled once per server and kept until they change (the cache
//! key is a fingerprint of the rules), so a message costs a few string scans.

use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Instant;

use iso8601_timestamp::{Duration, Timestamp};
use redis_kiss::{get_connection, AsyncCommands};
use revolt_models::v0::{AutoModPreset, AutoModRule, AutoModTrigger};
use revolt_result::{create_error, Result};

use crate::{
    AuditLogEntryAction, Database, Member, PartialMember, Server, SystemMessage, User,
};

/// Longest timeout AutoMod gives (as for moderators)
const MAX_TIMEOUT_MINUTES: u32 = 28 * 24 * 60;

/// Lower case, Arabic letter variants folded, marks and invisible
/// characters removed, so «أهلاً» and «اهلا» compare equal
pub fn normalise(text: &str) -> String {
    text.chars()
        .filter_map(|c| match c {
            // tashkeel (harakat, tanwin, shadda, sukun, dagger alif), tatweel
            // and hamza on its own
            '\u{064B}'..='\u{065F}' | '\u{0670}' | '\u{0640}' | 'ء' => None,
            // invisible characters
            '\u{00AD}' | '\u{200B}'..='\u{200F}' | '\u{2060}'..='\u{2064}' | '\u{FEFF}' => None,
            // hamza forms of alif, waw and ya
            'أ' | 'إ' | 'آ' | 'ٱ' => Some('ا'),
            'ؤ' => Some('و'),
            'ئ' => Some('ي'),
            // ta marbuta and alif maqsura
            'ة' => Some('ه'),
            'ى' => Some('ي'),
            c => Some(c),
        })
        .flat_map(char::to_lowercase)
        .collect()
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn is_arabic_letter(c: char) -> bool {
    ('\u{0621}'..='\u{064A}').contains(&c)
}

/// Letters Arabizi can't tell apart become one, a final ة (already ه) goes,
/// and a doubled letter counts once
fn fold_skeleton(skeleton: &str) -> String {
    let mut letters: Vec<char> = skeleton
        .chars()
        .map(|c| match c {
            'ط' => 'ت',
            'ص' => 'س',
            'ض' => 'د',
            'ظ' => 'ز',
            c => c,
        })
        .collect();
    letters.dedup();
    if letters.len() > 1 && letters.last() == Some(&'ه') {
        letters.pop();
    }
    letters.into_iter().collect()
}

/// One word of an Arabic keyword as Arabizi writes it
#[derive(Clone)]
struct SkeletonWord {
    consonants: String,
    /// It starts with a long vowel, which Arabizi writes too: «امك» is
    /// "omak", and "mike" is something else
    starts_with_vowel: bool,
}

/// A keyword in Arabic letters without its long vowels and hamza, as Arabizi
/// usually writes it, word by word. Short skeletons would match too much.
fn skeleton_of(keyword: &str) -> Option<Vec<SkeletonWord>> {
    let words: Vec<SkeletonWord> = keyword
        .split_whitespace()
        .map(|word| {
            word.chars().all(is_arabic_letter).then(|| {
                let consonants: String = word
                    .chars()
                    .filter(|c| !matches!(c, 'ا' | 'و' | 'ي' | 'ء'))
                    .collect();
                SkeletonWord {
                    consonants: fold_skeleton(&consonants),
                    starts_with_vowel: word.starts_with(['ا', 'و', 'ي']),
                }
            })
        })
        .collect::<Option<_>>()?;
    let letters: usize = words.iter().map(|w| w.consonants.chars().count()).sum();
    (letters >= 3).then_some(words)
}

/// Whether Latin words spell an Arabic keyword: word by word, or written as
/// one word ("kosomak")
fn arabizi_matches(keyword: &[SkeletonWord], words: &[(&str, Option<String>)]) -> bool {
    let together: String = keyword.iter().map(|w| w.consonants.as_str()).collect();
    let as_one = words
        .iter()
        .any(|(_, skeleton)| skeleton.as_deref() == Some(together.as_str()));
    as_one
        || words.windows(keyword.len()).any(|window| {
            window.iter().zip(keyword).all(|((word, skeleton), wanted)| {
                skeleton.as_deref() == Some(wanted.consonants.as_str())
                    && (!wanted.starts_with_vowel || word.starts_with(['a', 'e', 'i', 'o', 'u', '2']))
            })
        })
}

/// The Arabic consonants of a word written in Latin letters and digits, such
/// as "kalb" or "7mar"; `None` for anything else
fn arabizi_skeleton(word: &str) -> Option<String> {
    if !word.is_ascii() || !word.chars().any(|c| c.is_ascii_alphabetic()) {
        return None;
    }
    let bytes = word.as_bytes();
    let mut out = String::new();
    let mut at = 0;
    while at < bytes.len() {
        let digraph = match bytes.get(at..at + 2) {
            Some(b"sh") | Some(b"ch") => Some('ش'),
            Some(b"kh") => Some('خ'),
            Some(b"gh") => Some('غ'),
            Some(b"th") => Some('ث'),
            Some(b"dh") => Some('ذ'),
            _ => None,
        };
        if let Some(letter) = digraph {
            out.push(letter);
            at += 2;
            continue;
        }
        let letter = match bytes[at] {
            // vowels and the hamza digit are not part of the skeleton
            b'a' | b'e' | b'i' | b'o' | b'u' | b'y' | b'w' | b'2' => None,
            b'3' => Some('ع'),
            b'5' => Some('خ'),
            b'6' => Some('ط'),
            b'7' => Some('ح'),
            b'8' => Some('ق'),
            b'9' => Some('ص'),
            b'b' | b'p' => Some('ب'),
            b't' => Some('ت'),
            b'j' | b'g' => Some('ج'),
            b'd' => Some('د'),
            b'r' => Some('ر'),
            b'z' => Some('ز'),
            b's' => Some('س'),
            b'f' | b'v' => Some('ف'),
            b'q' => Some('ق'),
            b'k' => Some('ك'),
            b'l' => Some('ل'),
            b'm' => Some('م'),
            b'n' => Some('ن'),
            b'h' => Some('ه'),
            _ => return None,
        };
        out.extend(letter);
        at += 1;
    }
    Some(out)
}

/// Letters split apart to get past a filter, as in "س ب ا م" or "s.p.a.m",
/// joined again. Runs of three or more single letters count.
fn join_split_letters(text: &str) -> String {
    let mut out: Vec<String> = vec![];
    let mut run: Vec<&str> = vec![];
    let flush = |out: &mut Vec<String>, run: &mut Vec<&str>| {
        if run.len() >= 3 {
            out.push(run.concat());
        } else {
            out.extend(run.iter().map(|letter| letter.to_string()));
        }
        run.clear();
    };
    for token in text.split(|c: char| !is_word_char(c)).filter(|t| !t.is_empty()) {
        if token.chars().count() == 1 {
            run.push(token);
        } else {
            flush(&mut out, &mut run);
            out.push(token.to_string());
        }
    }
    flush(&mut out, &mut run);
    out.join(" ")
}

/// Whether a keyword rule matches: the text itself, with split letters
/// joined, and Arabic keywords in their Arabizi spelling
fn keywords_match(text: &str, patterns: &[Pattern], allow: &HashSet<String>) -> bool {
    let text = words_to_judge(text);
    let text = text.as_str();
    if spelled_match(text, patterns, allow) {
        return true;
    }
    let words: Vec<(&str, Option<String>)> = text
        .split(|c: char| !is_word_char(c))
        .filter(|word| !word.is_empty())
        .map(|word| {
            let skeleton = (!allow.contains(word))
                .then(|| arabizi_skeleton(word))
                .flatten();
            (word, skeleton.map(|skeleton| fold_skeleton(&skeleton)))
        })
        .collect();
    patterns
        .iter()
        .filter_map(|pattern| pattern.skeleton.as_deref())
        .any(|keyword| arabizi_matches(keyword, &words))
}

/// Whether a pattern finds a word not on `allow`, in the text or with its
/// split letters joined
fn spelled_match(text: &str, patterns: &[Pattern], allow: &HashSet<String>) -> bool {
    let joined = join_split_letters(text);
    [text, joined.as_str()].into_iter().any(|view| {
        patterns
            .iter()
            .filter_map(|pattern| pattern.find(view))
            .any(|word| !allow.contains(&word))
    })
}

/// Digits and signs written for letters in Latin words ("b1tch", "a$$",
/// "sh!t") turned back into the letters, as the Haris bot's `plain()` does.
/// Only words that have a Latin letter change, so numbers stay numbers.
fn undo_leet(text: &str) -> String {
    text.split_inclusive(char::is_whitespace)
        .map(|token| {
            if !token.chars().any(|c| c.is_ascii_alphabetic()) {
                return token.to_string();
            }
            let letters: Vec<char> = token.chars().collect();
            letters
                .iter()
                .enumerate()
                .map(|(at, &c)| match c {
                    '0' => 'o',
                    '1' => 'i',
                    '3' => 'e',
                    '4' | '@' => 'a',
                    '5' | '$' => 's',
                    '7' => 't',
                    // a sign in the middle of a word, not the end of a sentence
                    '!' | '|' if letters.get(at + 1).is_some_and(|n| n.is_alphabetic()) => 'i',
                    c => c,
                })
                .collect()
        })
        .collect()
}

/// Whether a preset's list matches: as a keyword rule, and once more with
/// letter tricks undone
fn preset_match(text: &str, patterns: &[Pattern], allow: &HashSet<String>) -> bool {
    if patterns.is_empty() {
        return false;
    }
    if keywords_match(text, patterns, allow) {
        return true;
    }
    let plain = undo_leet(&words_to_judge(text));
    plain != text && spelled_match(&plain, patterns, allow)
}

/// The file name of a preset's lists, before the language
fn preset_file(preset: AutoModPreset) -> &'static str {
    match preset {
        AutoModPreset::InsultsAndSlurs => "insults",
        AutoModPreset::SexualContent => "sexual",
        AutoModPreset::SevereProfanity => "profanity",
    }
}

const PRESETS: [AutoModPreset; 3] = [
    AutoModPreset::InsultsAndSlurs,
    AutoModPreset::SexualContent,
    AutoModPreset::SevereProfanity,
];

/// The word lists of the presets (Zrzur Shield), compiled. The lists are
/// not part of the source: they are read from the server's
/// `features.automod.presets_dir`.
#[derive(Default)]
pub struct PresetLists {
    lists: HashMap<AutoModPreset, Vec<Pattern>>,
}

/// One list: an entry on each line, `#` starts a note. Arabic entries also
/// match their Arabizi spelling, but only with four consonants or more: a
/// long list of short skeletons would catch everyday Latin words.
fn parse_list(text: &str) -> Vec<Pattern> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .filter_map(Pattern::parse)
        .map(|mut pattern| {
            let letters: usize = pattern
                .skeleton
                .iter()
                .flatten()
                .map(|word| word.consonants.chars().count())
                .sum();
            if letters < 4 {
                pattern.skeleton = None;
            }
            pattern
        })
        .collect()
}

/// Files already reported missing, so the log says it once
static MISSING: LazyLock<Mutex<HashSet<PathBuf>>> = LazyLock::new(|| Mutex::new(HashSet::new()));

impl PresetLists {
    /// The lists in `dir`, `{insults,sexual,profanity}.en.txt`, and the
    /// `.ar.txt` ones when `arabic`. A missing file matches nothing.
    pub fn load(dir: &Path, arabic: bool) -> PresetLists {
        let languages: &[&str] = if arabic { &["en", "ar"] } else { &["en"] };
        let mut lists = HashMap::new();
        for preset in PRESETS {
            let mut patterns = vec![];
            for language in languages {
                let path = dir.join(format!("{}.{language}.txt", preset_file(preset)));
                match std::fs::read_to_string(&path) {
                    Ok(text) => {
                        MISSING.lock().unwrap().remove(&path);
                        patterns.extend(parse_list(&text));
                    }
                    Err(error) => {
                        if MISSING.lock().unwrap().insert(path.clone()) {
                            log::warn!(
                                "AutoMod preset list {} can't be read ({error}); it matches nothing",
                                path.display()
                            );
                        }
                    }
                }
            }
            lists.insert(preset, patterns);
        }
        PresetLists { lists }
    }

    /// Lists made from text, for tests: (preset, list) pairs
    pub fn from_texts(texts: &[(AutoModPreset, &str)]) -> PresetLists {
        let mut lists: HashMap<AutoModPreset, Vec<Pattern>> = HashMap::new();
        for (preset, text) in texts {
            lists.entry(*preset).or_default().extend(parse_list(text));
        }
        PresetLists { lists }
    }

    /// Whether one of `presets` matches `text` (normalised), leaving out
    /// words on `allow` (normalised)
    fn matches(&self, presets: &[AutoModPreset], text: &str, allow: &HashSet<String>) -> bool {
        presets.iter().any(|preset| {
            self.lists
                .get(preset)
                .is_some_and(|patterns| preset_match(text, patterns, allow))
        })
    }

    /// [`Self::matches`] on raw text and a raw allow list
    pub fn matches_text(&self, presets: &[AutoModPreset], text: &str, allow: &[String]) -> bool {
        let allow: HashSet<String> = allow.iter().map(|word| normalise(word.trim())).collect();
        self.matches(presets, &normalise(text), &allow)
    }
}

/// How long the preset lists are used before they are read again
const PRESET_RELOAD: std::time::Duration = std::time::Duration::from_secs(5 * 60);

struct LoadedPresets {
    dir: String,
    arabic: bool,
    at: Instant,
    lists: Arc<PresetLists>,
}

static LOADED_PRESETS: LazyLock<Mutex<Option<LoadedPresets>>> = LazyLock::new(|| Mutex::new(None));

/// The preset lists of `features.automod`, read again every five minutes
/// and when the setting changes
async fn preset_lists() -> Arc<PresetLists> {
    let settings = revolt_config::config().await.features.automod;
    let mut loaded = LOADED_PRESETS.lock().unwrap();
    if let Some(current) = loaded.as_ref() {
        if current.dir == settings.presets_dir
            && current.arabic == settings.arabic_presets
            && current.at.elapsed() < PRESET_RELOAD
        {
            return current.lists.clone();
        }
    }
    let lists = Arc::new(PresetLists::load(
        Path::new(&settings.presets_dir),
        settings.arabic_presets,
    ));
    *loaded = Some(LoadedPresets {
        dir: settings.presets_dir.clone(),
        arabic: settings.arabic_presets,
        at: Instant::now(),
        lists: lists.clone(),
    });
    lists
}

/// First entry of a word list that matches a text, with the same matching
/// as server AutoMod: folded letters, split letters, Arabizi. Words on
/// `allow` never count.
pub fn word_list_match<T: Copy>(text: &str, list: &[(String, T)], allow: &[String]) -> Option<T> {
    let text = normalise(text);
    let allow: HashSet<String> = allow.iter().map(|word| normalise(word.trim_matches('*'))).collect();
    list.iter().find_map(|(raw, tag)| {
        let pattern = Pattern::parse(raw)?;
        keywords_match(&text, std::slice::from_ref(&pattern), &allow).then_some(*tag)
    })
}

/// One keyword: `*` at the start or end lets it match part of a word
#[derive(Clone)]
struct Pattern {
    prefix_open: bool,
    suffix_open: bool,
    /// The letters of `text` with how often each comes in a row
    runs: Vec<(char, usize)>,
    /// Consonants of a whole Arabic keyword, to match its Arabizi spelling
    skeleton: Option<Vec<SkeletonWord>>,
}

/// `text` cut into runs of one letter
fn runs_of(text: &str) -> Vec<(char, usize)> {
    let mut runs: Vec<(char, usize)> = vec![];
    for letter in text.chars() {
        match runs.last_mut() {
            Some((last, count)) if *last == letter => *count += 1,
            _ => runs.push((letter, 1)),
        }
    }
    runs
}

/// How many bytes at the start of `text` spell `runs`, letting a letter be
/// repeated to get past a filter. In Arabic a doubled letter already counts,
/// because a written word uses shadda. Elsewhere three in a row do, so "as"
/// never finds "ass" and "god" never finds "good".
fn repeated_match(text: &str, runs: &[(char, usize)], open_end: bool) -> Option<usize> {
    let mut used = 0;
    for (index, &(letter, wanted)) in runs.iter().enumerate() {
        let found = text[used..].chars().take_while(|c| *c == letter).count();
        let stretched = found > wanted && (is_arabic_letter(letter) || found >= 3);
        let word_goes_on = open_end && index + 1 == runs.len() && found >= wanted;
        if found != wanted && !stretched && !word_goes_on {
            return None;
        }
        used += found * letter.len_utf8();
    }
    Some(used)
}

impl Pattern {
    fn parse(raw: &str) -> Option<Pattern> {
        let raw = raw.trim();
        let prefix_open = raw.starts_with('*');
        let suffix_open = raw.ends_with('*');
        let text = normalise(raw.trim_matches('*').trim());
        let skeleton = (!prefix_open && !suffix_open).then(|| skeleton_of(&text)).flatten();
        (!text.is_empty()).then_some(Pattern {
            runs: runs_of(&text),
            prefix_open,
            suffix_open,
            skeleton,
        })
    }

    /// The matched word (expanded to word boundaries), if any
    fn find(&self, haystack: &str) -> Option<String> {
        let first = self.runs[0].0;
        for (begin, letter) in haystack.char_indices() {
            if letter != first {
                continue;
            }
            let Some(length) = repeated_match(&haystack[begin..], &self.runs, self.suffix_open) else {
                continue;
            };
            let end = begin + length;
            let before_ok = self.prefix_open
                || haystack[..begin].chars().next_back().is_none_or(|c| !is_word_char(c));
            let after_ok =
                self.suffix_open || haystack[end..].chars().next().is_none_or(|c| !is_word_char(c));
            if before_ok && after_ok {
                // the whole word around the match, for the allow-list
                let word_start = haystack[..begin]
                    .char_indices()
                    .rev()
                    .find(|(_, c)| !is_word_char(*c))
                    .map(|(i, c)| i + c.len_utf8())
                    .unwrap_or(0);
                let word_end = haystack[end..]
                    .char_indices()
                    .find(|(_, c)| !is_word_char(*c))
                    .map(|(i, _)| end + i)
                    .unwrap_or(haystack.len());
                return Some(haystack[word_start..word_end].to_string());
            }
        }
        None
    }
}

enum Compiled {
    Keywords {
        patterns: Vec<Pattern>,
        allow: HashSet<String>,
    },
    Preset {
        presets: Vec<AutoModPreset>,
        allow: HashSet<String>,
    },
    Other,
}

struct CompiledRule {
    rule: AutoModRule,
    compiled: Compiled,
}

type Cache = HashMap<String, (u64, Arc<Vec<CompiledRule>>)>;
static CACHE: LazyLock<Mutex<Cache>> = LazyLock::new(|| Mutex::new(HashMap::new()));

fn fingerprint(rules: &[AutoModRule]) -> u64 {
    let mut hasher = DefaultHasher::new();
    serde_json::to_string(rules)
        .unwrap_or_default()
        .hash(&mut hasher);
    hasher.finish()
}

fn compile(rules: &[AutoModRule]) -> Vec<CompiledRule> {
    rules
        .iter()
        .filter(|rule| rule.enabled)
        .map(|rule| CompiledRule {
            compiled: match &rule.trigger {
                AutoModTrigger::Keywords { words, allow } => Compiled::Keywords {
                    patterns: words.iter().filter_map(|w| Pattern::parse(w)).collect(),
                    allow: allow.iter().map(|w| normalise(w.trim())).collect(),
                },
                AutoModTrigger::Preset { presets, allow } => Compiled::Preset {
                    presets: presets.clone(),
                    allow: allow.iter().map(|w| normalise(w.trim())).collect(),
                },
                _ => Compiled::Other,
            },
            rule: rule.clone(),
        })
        .collect()
}

/// The server's rules, compiled once and reused until they change
fn compiled_rules(server: &Server) -> Arc<Vec<CompiledRule>> {
    let rules = server.automod.as_deref().unwrap_or_default();
    let print = fingerprint(rules);
    let mut cache = CACHE.lock().unwrap();
    if let Some((cached, compiled)) = cache.get(&server.id) {
        if *cached == print {
            return compiled.clone();
        }
    }
    let compiled = Arc::new(compile(rules));
    cache.insert(server.id.clone(), (print, compiled.clone()));
    compiled
}

/// Different user and role mentions in a message
fn count_mentions(content: &str) -> usize {
    let mut seen = HashSet::new();
    let mut rest = content;
    while let Some(at) = rest.find("<@") {
        rest = &rest[at + 2..];
        let role = rest.starts_with('&');
        let body = if role { &rest[1..] } else { rest };
        let id: String = body
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric())
            .collect();
        if !id.is_empty() && body[id.len()..].starts_with('>') {
            seen.insert((role, id));
        }
    }
    seen.len()
        + content.contains("@everyone") as usize
        + (content.contains("@online") || content.contains("@here")) as usize
}

/// Hosts of the links in a message (http, https or www.), lower case
pub(crate) fn link_hosts(content: &str) -> Vec<String> {
    let lower = content.to_lowercase();
    let mut hosts = vec![];
    for (at, _) in lower.match_indices("http://").chain(lower.match_indices("https://")) {
        let rest = &lower[at..];
        let rest = &rest[rest.find("//").map(|i| i + 2).unwrap_or(0)..];
        hosts.push(host_of(rest));
    }
    // a full address is a link even when its host has no dot
    hosts.retain(|host| !host.is_empty());
    for (at, _) in lower.match_indices("www.") {
        // skip the www. inside a URL that was already counted
        if !lower[..at].ends_with("//") {
            let host = host_of(&lower[at..]);
            if host.contains('.') {
                hosts.push(host);
            }
        }
    }
    hosts
}

/// Where the GIFs of the app's own picker live (the gif service's
/// `klipy::MEDIA_HOST`). A GIF is sent as a message that holds its address.
const GIF_MEDIA_HOST: &str = "static.klipy.com";

/// The links a link rule judges: every link except a GIF from the picker.
/// A GIF is a picture a person chose in the app, not a link they posted; a
/// server that keeps links out (from new members, or to all but a few
/// domains) refused every GIF, and the app showed nothing (owner,
/// 2026-11-18).
fn judged_link_hosts(content: &str) -> Vec<String> {
    let mut hosts = link_hosts(content);
    hosts.retain(|host| host != GIF_MEDIA_HOST);
    hosts
}

/// The text a word rule reads: the message without the addresses of GIFs
/// from the picker. Such an address is not something a person wrote, and
/// its host name alone spells an Arabic word in Latin letters ("klipy" has
/// the consonants of «كلب»), so a server with that word on its list refused
/// every GIF (owner, 2026-11-18). Everything else in the message is read.
fn words_to_judge(text: &str) -> String {
    let prefix = format!("https://{GIF_MEDIA_HOST}/");
    text.split_inclusive(char::is_whitespace)
        .filter(|token| !token.starts_with(&prefix))
        .collect()
}

/// The host an address leads to, read the way browsers read it: a name
/// before "@" is not the host, characters nobody sees do not count and the
/// full stops of other scripts are dots. Marks after the address (an Arabic
/// comma stands right behind the word) belong to the sentence.
fn host_of(rest: &str) -> String {
    let end = rest
        .find(|c: char| c.is_whitespace() || "/\\?#>)'\"],;".contains(c))
        .unwrap_or(rest.len());
    let authority = &rest[..end];
    let host = authority.rsplit('@').next().unwrap_or(authority);
    let host = host.split(':').next().unwrap_or(host);
    host.chars()
        .filter(|c| !unseen(*c))
        .map(|c| if matches!(c, '\u{3002}' | '\u{ff0e}' | '\u{ff61}') { '.' } else { c })
        .collect::<String>()
        .trim_end_matches(|c: char| !c.is_alphanumeric())
        .to_string()
}

/// Characters without a picture of their own, which an address loses
fn unseen(c: char) -> bool {
    matches!(
        c,
        '\u{ad}' | '\u{34f}' | '\u{61c}' | '\u{180b}'..='\u{180f}' | '\u{200b}'..='\u{200f}'
            | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{fe00}'..='\u{fe0f}' | '\u{feff}'
    )
}

fn domain_allowed(host: &str, allowed: &[String]) -> bool {
    allowed.iter().any(|domain| {
        let domain = domain.trim().trim_start_matches("*.").to_lowercase();
        host == domain || host.ends_with(&format!(".{domain}"))
    })
}

/// Whether the same text was posted in `channels` channels within `seconds`
async fn repeated(server: &str, user: &str, channel: &str, text: &str, channels: u32, seconds: u32) -> bool {
    if text.trim().is_empty() || channels < 2 {
        return false;
    }
    let mut hasher = DefaultHasher::new();
    text.hash(&mut hasher);
    let key = format!("automod:repeat:{server}:{user}:{:x}", hasher.finish());
    let Ok(mut redis) = get_connection().await else {
        return false;
    };
    let _: std::result::Result<usize, _> = redis.sadd(&key, channel).await;
    let ttl = (seconds.max(1) as i64).try_into().unwrap_or(60);
    let _: std::result::Result<(), _> = redis.expire(&key, ttl).await;
    redis
        .scard::<_, usize>(&key)
        .await
        .is_ok_and(|count| count >= channels as usize)
}

/// What a message is checked for: a new message also counts towards the
/// repeated-messages rule, an edit doesn't
pub enum Check {
    Send,
    Edit,
}

/// Check a message against the server's rules and carry out the actions of
/// every rule it matches. Err(AutoModBlocked) when one of them blocks it.
pub async fn check_message(
    db: &Database,
    server: &Server,
    channel: &str,
    user: &User,
    member: Option<&Member>,
    content: &str,
    check: Check,
) -> Result<()> {
    // bots and the owner are not checked
    if server.automod.as_ref().is_none_or(Vec::is_empty) || user.bot.is_some() || user.id == server.owner {
        return Ok(());
    }
    let Some(member) = member else {
        return Ok(());
    };

    apply_rules(db, server, channel, &user.id, &user.id, Some(member), content, check).await
}

/// AutoMod for a webhook message (or edit). Same rules as for a member, and
/// nobody is exempt: a token can be in anyone's hands. A webhook can't be
/// timed out and has no roles; alerts and the audit log name its creator.
pub async fn check_webhook_message(
    db: &Database,
    server: &Server,
    channel: &str,
    webhook_id: &str,
    creator_id: &str,
    content: &str,
    check: Check,
) -> Result<()> {
    if server.automod.as_ref().is_none_or(Vec::is_empty) {
        return Ok(());
    }
    apply_rules(db, server, channel, webhook_id, creator_id, None, content, check).await
}

/// Run the server's rules. `sender` tells repeats apart, `shown` is who
/// alerts and the audit log name.
#[allow(clippy::too_many_arguments)]
async fn apply_rules(
    db: &Database,
    server: &Server,
    channel: &str,
    sender: &str,
    shown: &str,
    member: Option<&Member>,
    content: &str,
    check: Check,
) -> Result<()> {
    let rules = compiled_rules(server);
    let text = normalise(content);
    let mut blocked: Option<String> = None;
    // read when a preset rule is met, once for the message
    let mut preset_lists_now: Option<Arc<PresetLists>> = None;

    for CompiledRule { rule, compiled } in rules.iter() {
        if rule.exempt_channels.iter().any(|id| id == channel)
            || member.is_some_and(|member| {
                rule.exempt_roles.iter().any(|role| member.roles.contains(role))
            })
        {
            continue;
        }

        let matched = match (&rule.trigger, compiled) {
            (AutoModTrigger::Keywords { .. }, Compiled::Keywords { patterns, allow }) => {
                keywords_match(&text, patterns, allow)
            }
            (AutoModTrigger::Preset { .. }, Compiled::Preset { presets, allow }) => {
                let lists = match &preset_lists_now {
                    Some(lists) => lists.clone(),
                    None => {
                        let lists = preset_lists().await;
                        preset_lists_now = Some(lists.clone());
                        lists
                    }
                };
                lists.matches(presets, &text, allow)
            }
            (AutoModTrigger::MentionSpam { max }, _) => count_mentions(content) > *max as usize,
            (
                AutoModTrigger::LinkSpam {
                    new_member_minutes,
                    allowed_domains,
                },
                _,
            ) => {
                let hosts = judged_link_hosts(content);
                !hosts.is_empty()
                    && ((!allowed_domains.is_empty()
                        && hosts.iter().any(|host| !domain_allowed(host, allowed_domains)))
                        || new_member_minutes.zip(member).is_some_and(|(minutes, member)| {
                            member.joined_at + Duration::minutes(minutes as i64)
                                > Timestamp::now_utc()
                        }))
            }
            (AutoModTrigger::RepeatedMessages { channels, seconds }, _) => {
                matches!(check, Check::Send)
                    && repeated(&server.id, sender, channel, &text, *channels, *seconds).await
            }
            _ => false,
        };
        if !matched {
            continue;
        }

        let mut done = vec![];

        if let Some(alert) = &rule.actions.alert_channel {
            SystemMessage::AutoModAlert {
                user: shown.to_string(),
                rule: rule.name.clone(),
                channel: channel.to_string(),
                content: content.chars().take(300).collect(),
            }
            .into_message(alert.clone())
            .send_without_notifications(db, None, None, false, false, false)
            .await
            .ok();
            done.push("alert".to_string());
        }

        if let Some((minutes, member)) = rule.actions.timeout_minutes.zip(member) {
            let until = Timestamp::now_utc()
                + Duration::minutes(minutes.clamp(1, MAX_TIMEOUT_MINUTES) as i64);
            let mut member = member.clone();
            if member
                .update(
                    db,
                    PartialMember {
                        timeout: Some(until),
                        ..Default::default()
                    },
                    vec![],
                )
                .await
                .is_ok()
            {
                done.push("timeout".to_string());
            }
        }

        if rule.actions.block {
            done.push("block".to_string());
            blocked.get_or_insert(rule.name.clone());
        }

        AuditLogEntryAction::AutoModAction {
            rule: rule.name.clone(),
            user: shown.to_string(),
            channel: channel.to_string(),
            actions: done,
        }
        .insert(db, server.id.clone(), None, shown.to_string(), Some(shown.to_string()))
        .await;
    }

    match blocked {
        Some(rule) => Err(create_error!(AutoModBlocked { rule })),
        None => Ok(()),
    }
}

/// Check new rules before they are saved
pub fn validate_rules(server: &Server, rules: &[AutoModRule]) -> Result<()> {
    let invalid = || Err(create_error!(InvalidProperty));
    if rules.len() > 10 {
        return invalid();
    }
    let mut ids = HashSet::new();
    for rule in rules {
        if rule.id.is_empty()
            || rule.id.len() > 32
            || !ids.insert(&rule.id)
            || rule.name.trim().is_empty()
            || rule.name.len() > 64
        {
            return invalid();
        }
        match &rule.trigger {
            AutoModTrigger::Keywords { words, allow } => {
                if words.is_empty()
                    || words.len() > 1000
                    || allow.len() > 1000
                    || words.iter().chain(allow).any(|w| w.len() > 60)
                {
                    return invalid();
                }
            }
            AutoModTrigger::MentionSpam { max } => {
                if *max == 0 || *max > 50 {
                    return invalid();
                }
            }
            AutoModTrigger::LinkSpam {
                new_member_minutes,
                allowed_domains,
            } => {
                if new_member_minutes.is_none() && allowed_domains.is_empty()
                    || new_member_minutes.is_some_and(|m| m == 0 || m > 7 * 24 * 60)
                    || allowed_domains.len() > 100
                {
                    return invalid();
                }
            }
            AutoModTrigger::RepeatedMessages { channels, seconds } => {
                if *channels < 2 || *channels > 20 || *seconds == 0 || *seconds > 3600 {
                    return invalid();
                }
            }
            AutoModTrigger::Preset { presets, allow } => {
                let chosen: HashSet<_> = presets.iter().collect();
                if presets.is_empty()
                    || chosen.len() != presets.len()
                    || allow.len() > 100
                    || allow.iter().any(|w| w.trim().is_empty() || w.len() > 60)
                {
                    return invalid();
                }
            }
        }
        let actions = &rule.actions;
        if !actions.block && actions.alert_channel.is_none() && actions.timeout_minutes.is_none()
        {
            return invalid();
        }
        if actions
            .timeout_minutes
            .is_some_and(|m| m == 0 || m > MAX_TIMEOUT_MINUTES)
        {
            return invalid();
        }
        let channels = actions.alert_channel.iter().chain(&rule.exempt_channels);
        if channels.into_iter().any(|id| !server.channels.contains(id))
            || rule.exempt_roles.iter().any(|id| !server.roles.contains_key(id))
        {
            return Err(create_error!(NotFound));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::{count_mentions, normalise, Pattern};
    use super::word_list_match;

    #[test]
    fn a_word_list_reports_the_entry_that_matched() {
        let list = vec![("spamword".to_string(), 1), ("كلمة".to_string(), 2)];
        assert_eq!(word_list_match("this is S P A M W O R D", &list, &[]), Some(1));
        assert_eq!(word_list_match("هذه كلمه", &list, &[]), Some(2));
        assert_eq!(word_list_match("harmless", &list, &[]), None);
        let open = vec![("*ass*".to_string(), 1)];
        assert_eq!(word_list_match("class", &open, &[]), Some(1));
        assert_eq!(word_list_match("class", &open, &["class".to_string()]), None);
    }

    #[test]
    fn arabic_letters_are_folded() {
        assert_eq!(normalise("أهلاً"), normalise("اهلا"));
        assert_eq!(normalise("إسلام"), normalise("اسلام"));
        assert_eq!(normalise("مدرسة"), normalise("مدرسه"));
        assert_eq!(normalise("على"), normalise("علي"));
        assert_eq!(normalise("كـــلام"), normalise("كلام"));
        assert_eq!(normalise("مُحَمَّد"), normalise("محمد"));
        assert_eq!(normalise("SPAM"), "spam");
    }

    #[test]
    fn split_letters_are_joined() {
        assert_eq!(super::join_split_letters("هذا ك ل ب حقا"), "هذا كلب حقا");
        assert_eq!(super::join_split_letters("s.p.a.m"), "spam");
        assert_eq!(super::join_split_letters("a b is fine"), "a b is fine");
    }

    fn matches(word: &str, text: &str) -> bool {
        let patterns = vec![Pattern::parse(word).unwrap()];
        super::keywords_match(&normalise(text), &patterns, &Default::default())
    }

    #[test]
    fn spacing_tricks_do_not_hide_a_word() {
        assert!(matches("كلب", "انت ك ل ب"));
        assert!(matches("كلب", "انت ك.ل.ب"));
        assert!(matches("spam", "s p a m"));
        assert!(!matches("spam", "s pam"));
    }

    #[test]
    fn arabizi_spells_arabic_words() {
        assert!(matches("كلب", "you are kalb"));
        assert!(matches("حمار", "ya 7mar"));
        assert!(!matches("كلب", "a club meeting"));
        // words of two letters are too short to tell apart
        assert!(!matches("أب", "ab"));
    }

    #[test]
    fn the_allow_list_covers_arabizi() {
        let patterns = vec![Pattern::parse("كلب").unwrap()];
        let allow = HashSet::from(["kalb".to_string()]);
        assert!(!super::keywords_match("kalb", &patterns, &allow));
    }

    #[test]
    fn whole_words_unless_a_star_opens_them() {
        let word = Pattern::parse("spam").unwrap();
        assert!(word.find("this is spam!").is_some());
        assert!(word.find("spammer").is_none());
        let prefix = Pattern::parse("spam*").unwrap();
        assert_eq!(prefix.find("a spammer").as_deref(), Some("spammer"));
        let inner = Pattern::parse("*oo*").unwrap();
        assert!(inner.find("food").is_some());
        let phrase = Pattern::parse("free nitro").unwrap();
        assert!(phrase.find("get free nitro now").is_some());
    }

    #[test]
    fn link_hosts_are_found() {
        assert_eq!(
            super::link_hosts("see https://Example.com/x and www.spam.io, http://a.b:80"),
            vec!["a.b", "example.com", "www.spam.io"]
        );
        assert!(super::link_hosts("no links here.").is_empty());
        assert!(super::link_hosts("https:// and www.").is_empty());
        // Arabic punctuation right behind the address
        assert_eq!(super::link_hosts("شوف https://app.zrzur.com، وwww.zrzur.com؟"), vec!["app.zrzur.com", "www.zrzur.com"]);
        // the host a browser opens
        assert_eq!(super::link_hosts("https://zrzur.com:pass@other.example/x"), vec!["other.example"]);
        assert_eq!(super::link_hosts("https://zrzur.com\u{200b}.other.example"), vec!["zrzur.com.other.example"]);
        assert_eq!(super::link_hosts("https://other\u{3002}example/x"), vec!["other.example"]);
        assert!(super::domain_allowed("cdn.zrzur.com", &["zrzur.com".to_string()]));
        assert!(!super::domain_allowed("zrzur.com.evil.io", &["zrzur.com".to_string()]));
    }

    #[test]
    fn a_gif_from_the_picker_is_not_a_link_to_judge() {
        // what the picker sends: the GIF's address and nothing else
        assert!(super::judged_link_hosts("https://static.klipy.com/ii/a/b/c.gif").is_empty());
        // a real link beside it is still judged
        assert_eq!(
            super::judged_link_hosts("https://static.klipy.com/ii/a.gif https://spam.io/x"),
            vec!["spam.io"]
        );
        // a look-alike host is a link like any other
        assert_eq!(
            super::judged_link_hosts("https://static.klipy.com.evil.io/a.gif"),
            vec!["static.klipy.com.evil.io"]
        );
        assert_eq!(
            super::judged_link_hosts("https://evil.io/static.klipy.com/a.gif"),
            vec!["evil.io"]
        );
        assert_eq!(super::judged_link_hosts("https://klipy.com/gifs/x"), vec!["klipy.com"]);
    }

    #[test]
    fn a_gif_address_is_not_read_as_words() {
        // «كلب» is on many word lists, and "klipy" has its consonants
        let list = vec![("كلب".to_string(), 1)];
        let gif = "https://static.klipy.com/ii/935d7ab9d8c6202580a668421940ec81/5b/2d/GCm2stK8.gif";
        assert_eq!(super::word_list_match(gif, &list, &[]), None);
        // the word itself, in either script, is still found, beside a GIF too
        assert_eq!(super::word_list_match("ya kalb", &list, &[]), Some(1));
        assert_eq!(super::word_list_match(&format!("{gif} يا كلب"), &list, &[]), Some(1));
        assert_eq!(super::word_list_match(&format!("kalb {gif}"), &list, &[]), Some(1));
        // only the picker's own host is left out
        assert_eq!(super::word_list_match("https://klipy.com/gifs/x", &list, &[]), Some(1));
        assert_eq!(super::word_list_match("https://static.klipy.com.evil.io/kalb", &list, &[]), Some(1));
    }

    // The preset tests use made-up or everyday words: the real lists are
    // not part of the source.
    use super::PresetLists;
    use revolt_models::v0::AutoModPreset::{InsultsAndSlurs, SevereProfanity, SexualContent};

    fn fixture() -> PresetLists {
        PresetLists::from_texts(&[
            (InsultsAndSlurs, "# a note\n\nfooslur\nbarcurse*\n"),
            (SexualContent, "zapword\n"),
            (SevereProfanity, "قطة\nأرنب\nمستشفى\nمكتب\nقلم\n"),
        ])
    }

    #[test]
    fn a_preset_matches_whole_words_in_any_case() {
        let lists = fixture();
        assert!(lists.matches_text(&[InsultsAndSlurs], "you FOOSLUR!", &[]));
        assert!(lists.matches_text(&[InsultsAndSlurs], "barcursed", &[]));
        assert!(lists.matches_text(&[InsultsAndSlurs], "f o o s l u r", &[]));
        assert!(lists.matches_text(&[SexualContent], "zapword", &[]));
        // only the chosen presets count
        assert!(!lists.matches_text(&[SexualContent], "fooslur", &[]));
    }

    #[test]
    fn a_preset_sees_through_letter_tricks() {
        let lists = fixture();
        assert!(lists.matches_text(&[InsultsAndSlurs], "f00slur", &[]));
        assert!(lists.matches_text(&[InsultsAndSlurs], "b4rcur$e", &[]));
        assert!(lists.matches_text(&[SexualContent], "z@pw0rd", &[]));
        assert!(lists.matches_text(&[InsultsAndSlurs], "fooooslur", &[]));
        // numbers stay numbers, and a sentence may end with "!"
        assert_eq!(super::undo_leet("call 911 now!"), "call 911 now!");
        assert_eq!(super::undo_leet("sh!t 4ever"), "shit aever");
    }

    #[test]
    fn a_preset_folds_arabic_letters() {
        let lists = fixture();
        // harakat, shadda and tatweel
        assert!(lists.matches_text(&[SevereProfanity], "يا قِطّـــة", &[]));
        // alef forms, ta marbuta and alif maqsura
        assert!(lists.matches_text(&[SevereProfanity], "ارنب", &[]));
        assert!(lists.matches_text(&[SevereProfanity], "إرنب", &[]));
        assert!(lists.matches_text(&[SevereProfanity], "قطه", &[]));
        assert!(lists.matches_text(&[SevereProfanity], "مستشفي", &[]));
        // Arabizi only for words of four consonants or more
        assert!(lists.matches_text(&[SevereProfanity], "ya maktab", &[]));
        assert!(!lists.matches_text(&[SevereProfanity], "qalam", &[]));
    }

    #[test]
    fn a_preset_leaves_out_the_allow_list_and_everyday_words() {
        let lists = fixture();
        let allow = vec!["barcursed".to_string(), "قطة".to_string()];
        assert!(!lists.matches_text(&[InsultsAndSlurs], "barcursed", &allow));
        assert!(lists.matches_text(&[InsultsAndSlurs], "barcurses", &allow));
        assert!(!lists.matches_text(&[SevereProfanity], "قطه", &allow));
        // parts of other words, and everyday text, are not hits
        for text in ["myfooslurs", "zapwords", "قطار سريع", "مكتبة", "the class is at 5", "hello there"] {
            assert!(
                !lists.matches_text(&[InsultsAndSlurs, SexualContent, SevereProfanity], text, &[]),
                "{text}"
            );
        }
        // an empty list matches nothing
        assert!(!PresetLists::default().matches_text(&[InsultsAndSlurs], "fooslur", &[]));
    }

    #[test]
    fn preset_lists_are_read_from_a_directory_and_arabic_waits_for_its_switch() {
        let dir = std::env::temp_dir().join(format!("automod-presets-{}", ulid::Ulid::new()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("insults.en.txt"), "fooslur\n").unwrap();
        std::fs::write(dir.join("insults.ar.txt"), "# DRAFT\nقطة\n").unwrap();

        let english = PresetLists::load(&dir, false);
        assert!(english.matches_text(&[InsultsAndSlurs], "fooslur", &[]));
        assert!(!english.matches_text(&[InsultsAndSlurs], "قطة", &[]));
        // a list without a file matches nothing
        assert!(!english.matches_text(&[SexualContent], "fooslur", &[]));

        let both = PresetLists::load(&dir, true);
        assert!(both.matches_text(&[InsultsAndSlurs], "قطة", &[]));
        assert!(both.matches_text(&[InsultsAndSlurs], "fooslur", &[]));

        // no directory at all: nothing matches, nothing fails
        let missing = PresetLists::load(&dir.join("nowhere"), true);
        assert!(!missing.matches_text(&[InsultsAndSlurs], "fooslur", &[]));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn mentions_are_counted_once_each() {
        assert_eq!(count_mentions("<@A> <@A> <@B> <@&R>"), 3);
        assert_eq!(count_mentions("hi @everyone @everyone"), 1);
        assert_eq!(count_mentions("no mentions"), 0);
    }
}
