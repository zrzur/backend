//! The game catalogue: games found by name, for tournaments and anything
//! else that names a game.
//!
//! - Searched on the server only: clients never call IGDB or Steam, so a
//!   person's address never reaches them.
//! - IGDB (with the server's Twitch app token) when `[api.games]` has its
//!   client id and secret; else, or when IGDB fails, the Steam store's
//!   public search (no key).
//! - Answers are cached in Redis for `cache_hours`; an id the source does
//!   not know for 10 minutes. This server asks the sources at most
//!   [MAX_CALLS_PER_MINUTE] times a minute (beyond: catalogue unavailable).
//! - Pictures are addresses on Zrzur's proxy (january), never the source's.
//!   Only names and picture ids are kept from an answer; Steam app ids in
//!   `no_picture_appids` get no picture.

use std::time::Duration;

use redis_kiss::{get_connection, AsyncCommands};
use revolt_config::{config, ApiGames};
use revolt_database::util::activity::Hosts;
use revolt_models::v0::{Game, GameSource};
use revolt_result::{create_error, Result};
use serde::Deserialize;

/// Longest game name kept
const MAX_NAME: usize = 128;
/// Most results of one search
pub const MAX_LIMIT: usize = 20;
/// Results of a search when no limit is given
pub const DEFAULT_LIMIT: usize = 10;
/// How long an id the source does not know is remembered as such
const MISSING_SECONDS: u64 = 600;
/// Searches and lookups sent to the sources per minute, by this process
pub const MAX_CALLS_PER_MINUTE: u32 = 120;

/// Take one of this minute's calls to the sources; false when none is left
fn take_call() -> bool {
    use std::sync::Mutex;
    use std::time::Instant;
    static WINDOW: Mutex<Option<(Instant, u32)>> = Mutex::new(None);
    let Ok(mut window) = WINDOW.lock() else {
        return false;
    };
    let now = Instant::now();
    match &mut *window {
        Some((start, count)) if now.duration_since(*start) < Duration::from_secs(60) => {
            if *count >= MAX_CALLS_PER_MINUTE {
                return false;
            }
            *count += 1;
        }
        _ => *window = Some((now, 1)),
    }
    true
}

/// What a source said about a game, before the pictures go through the proxy
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub id: String,
    pub name: String,
    pub source: GameSource,
    /// Source address of the cover and of the small picture
    pub cover: Option<String>,
    pub icon: Option<String>,
}

fn client() -> &'static reqwest::Client {
    static CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(8))
            .connect_timeout(Duration::from_secs(4))
            .user_agent("Zrzur-Games/1")
            .build()
            .expect("reqwest Client")
    })
}

/// A name as shown: one line, no hidden characters, at most 128 characters
pub fn clean_name(name: &str) -> String {
    name.chars()
        .filter(|c| !revolt_database::util::activity::hidden_char(*c))
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(MAX_NAME)
        .collect()
}

/// A search as asked: trimmed, 2 to 64 characters
pub fn clean_query(q: &str) -> Result<String> {
    let q = clean_name(q);
    let n = q.chars().count();
    if !(2..=64).contains(&n) {
        return Err(create_error!(FailedValidation {
            error: "q must be 2 to 64 characters".into(),
        }));
    }
    Ok(q)
}

/// `igdb:<n>` or `steam:<n>`: the source and the number
pub fn parse_id(id: &str) -> Option<(GameSource, u64)> {
    let (source, number) = id.split_once(':')?;
    let source = match source {
        "igdb" => GameSource::Igdb,
        "steam" => GameSource::Steam,
        _ => return None,
    };
    if number.is_empty() || number.len() > 12 || !number.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some((source, number.parse().ok()?))
}

/// The catalogue id of a game of a source
pub fn id_of(source: GameSource, number: u64) -> String {
    match source {
        GameSource::Igdb => format!("igdb:{number}"),
        GameSource::Steam => format!("steam:{number}"),
    }
}

/// An IGDB picture id: letters and digits only
fn image_id(value: &str) -> Option<&str> {
    (!value.is_empty() && value.len() <= 32 && value.bytes().all(|b| b.is_ascii_alphanumeric()))
        .then_some(value)
}

fn igdb_pictures(image: Option<&str>) -> (Option<String>, Option<String>) {
    match image.and_then(image_id) {
        Some(id) => (
            Some(format!("https://images.igdb.com/igdb/image/upload/t_cover_big/{id}.jpg")),
            Some(format!("https://images.igdb.com/igdb/image/upload/t_thumb/{id}.jpg")),
        ),
        None => (None, None),
    }
}

async fn steam_pictures(appid: u64) -> (Option<String>, Option<String>) {
    let hidden = config()
        .await
        .api
        .connections
        .steam
        .no_picture_appids
        .iter()
        .any(|id| u64::from(*id) == appid);
    if hidden {
        return (None, None);
    }
    (
        Some(format!("https://cdn.cloudflare.steamstatic.com/steam/apps/{appid}/header.jpg")),
        Some(format!("https://cdn.cloudflare.steamstatic.com/steam/apps/{appid}/capsule_sm_120.jpg")),
    )
}

/// A picture as clients get it: through the proxy, or none when this
/// server has no proxy
pub fn proxied(url: Option<String>, hosts: &Hosts) -> Option<String> {
    revolt_database::proxied_picture(&url?, hosts)
}

fn shown(found: Found, hosts: &Hosts) -> Game {
    Game {
        id: found.id,
        name: found.name,
        cover: proxied(found.cover, hosts),
        icon: proxied(found.icon, hosts),
        source: found.source,
    }
}

// --- IGDB -----------------------------------------------------------------

#[derive(Deserialize)]
struct IgdbToken {
    access_token: String,
    #[serde(default)]
    expires_in: u64,
}

#[derive(Deserialize, Default)]
struct IgdbGame {
    id: u64,
    #[serde(default)]
    name: String,
    #[serde(default)]
    cover: Option<IgdbCover>,
}

#[derive(Deserialize, Default)]
struct IgdbCover {
    #[serde(default)]
    image_id: String,
}

fn igdb_found(games: Vec<IgdbGame>) -> Vec<Found> {
    games
        .into_iter()
        .filter_map(|g| {
            let name = clean_name(&g.name);
            if name.is_empty() {
                return None;
            }
            let (cover, icon) = igdb_pictures(g.cover.as_ref().map(|c| c.image_id.as_str()));
            Some(Found {
                id: id_of(GameSource::Igdb, g.id),
                name,
                source: GameSource::Igdb,
                cover,
                icon,
            })
        })
        .collect()
}

/// The server's Twitch app token for IGDB, fetched again before it runs out
async fn igdb_token(games: &ApiGames) -> Result<String> {
    use std::time::Instant;
    use tokio::sync::Mutex;

    static TOKEN: std::sync::OnceLock<Mutex<Option<(String, Instant, String)>>> =
        std::sync::OnceLock::new();
    let mut cached = TOKEN.get_or_init(|| Mutex::new(None)).lock().await;
    if let Some((token, until, client_id)) = cached.as_ref() {
        if *client_id == games.igdb_client_id && Instant::now() < *until {
            return Ok(token.clone());
        }
    }
    let answer: IgdbToken = client()
        .post(format!("{}/oauth2/token", games.igdb_auth_base.trim_end_matches('/')))
        .form(&[
            ("client_id", games.igdb_client_id.as_str()),
            ("client_secret", games.igdb_client_secret.as_str()),
            ("grant_type", "client_credentials"),
        ])
        .send()
        .await
        .map_err(|_| create_error!(GameCatalogueUnavailable))?
        .error_for_status()
        .map_err(|_| create_error!(GameCatalogueUnavailable))?
        .json()
        .await
        .map_err(|_| create_error!(GameCatalogueUnavailable))?;
    let lifetime = Duration::from_secs(answer.expires_in.max(120) - 60);
    *cached = Some((
        answer.access_token.clone(),
        Instant::now() + lifetime,
        games.igdb_client_id.clone(),
    ));
    Ok(answer.access_token)
}

/// Ask IGDB's `games` endpoint (Apicalypse query)
async fn igdb_query(games: &ApiGames, body: String) -> Result<Vec<Found>> {
    #[cfg(test)]
    {
        let _ = games;
        return Ok(test_games::igdb(&body));
    }

    #[allow(unreachable_code)]
    {
        let token = igdb_token(games).await?;
        let answer: Vec<IgdbGame> = client()
            .post(format!("{}/games", games.igdb_api_base.trim_end_matches('/')))
            .header("client-id", &games.igdb_client_id)
            .bearer_auth(token)
            .header("content-type", "text/plain")
            .body(body)
            .send()
            .await
            .map_err(|_| create_error!(GameCatalogueUnavailable))?
            .error_for_status()
            .map_err(|_| create_error!(GameCatalogueUnavailable))?
            .json()
            .await
            .map_err(|_| create_error!(GameCatalogueUnavailable))?;
        Ok(igdb_found(answer))
    }
}

/// A search text inside an Apicalypse string: no quotes or backslashes
fn apicalypse_text(q: &str) -> String {
    q.chars().filter(|c| *c != '"' && *c != '\\').collect()
}

async fn igdb_search(games: &ApiGames, q: &str, limit: usize) -> Result<Vec<Found>> {
    igdb_query(
        games,
        format!(
            "search \"{}\"; fields name,cover.image_id; where version_parent = null; limit {limit};",
            apicalypse_text(q)
        ),
    )
    .await
}

async fn igdb_get(games: &ApiGames, number: u64) -> Result<Option<Found>> {
    Ok(igdb_query(
        games,
        format!("fields name,cover.image_id; where id = {number}; limit 1;"),
    )
    .await?
    .into_iter()
    .next())
}

// --- Steam store ----------------------------------------------------------

#[derive(Deserialize, Default)]
#[cfg_attr(test, allow(dead_code))]
struct StoreSearch {
    #[serde(default)]
    items: Vec<StoreItem>,
}

#[derive(Deserialize, Default)]
struct StoreItem {
    #[serde(default)]
    id: u64,
    #[serde(default)]
    name: String,
    #[serde(default, rename = "type")]
    kind: String,
}

#[derive(Deserialize, Default)]
struct AppDetails {
    #[serde(default)]
    success: bool,
    #[serde(default)]
    data: Option<AppData>,
}

#[derive(Deserialize, Default)]
struct AppData {
    #[serde(default)]
    name: String,
    #[serde(default, rename = "type")]
    kind: String,
}

async fn steam_found(items: Vec<(u64, String)>) -> Vec<Found> {
    let mut found = vec![];
    for (appid, name) in items {
        let name = clean_name(&name);
        if appid == 0 || name.is_empty() {
            continue;
        }
        let (cover, icon) = steam_pictures(appid).await;
        found.push(Found {
            id: id_of(GameSource::Steam, appid),
            name,
            source: GameSource::Steam,
            cover,
            icon,
        });
    }
    found
}

async fn steam_search(games: &ApiGames, q: &str, limit: usize) -> Result<Vec<Found>> {
    #[cfg(test)]
    let items = {
        let _ = games;
        test_games::steam_search(q)
    };
    #[cfg(not(test))]
    let items = {
        let answer: StoreSearch = client()
            .get(format!("{}/api/storesearch/", games.steam_store_base.trim_end_matches('/')))
            .query(&[("term", q), ("l", "english"), ("cc", "US")])
            .send()
            .await
            .map_err(|_| create_error!(GameCatalogueUnavailable))?
            .error_for_status()
            .map_err(|_| create_error!(GameCatalogueUnavailable))?
            .json()
            .await
            .map_err(|_| create_error!(GameCatalogueUnavailable))?;
        answer.items
    };
    let items = items
        .into_iter()
        .filter(|item| item.kind.is_empty() || item.kind == "app")
        .take(limit)
        .map(|item| (item.id, item.name))
        .collect();
    Ok(steam_found(items).await)
}

async fn steam_get(games: &ApiGames, appid: u64) -> Result<Option<Found>> {
    #[cfg(test)]
    let details = {
        let _ = games;
        test_games::steam_details(appid)
    };
    #[cfg(not(test))]
    let details = {
        let mut answer: std::collections::HashMap<String, AppDetails> = client()
            .get(format!("{}/api/appdetails", games.steam_store_base.trim_end_matches('/')))
            .query(&[("appids", appid.to_string().as_str()), ("filters", "basic")])
            .send()
            .await
            .map_err(|_| create_error!(GameCatalogueUnavailable))?
            .error_for_status()
            .map_err(|_| create_error!(GameCatalogueUnavailable))?
            .json()
            .await
            .map_err(|_| create_error!(GameCatalogueUnavailable))?;
        answer.remove(&appid.to_string()).unwrap_or_default()
    };
    let Some(data) = details.data.filter(|d| details.success && (d.kind.is_empty() || d.kind == "game")) else {
        return Ok(None);
    };
    Ok(steam_found(vec![(appid, data.name)]).await.into_iter().next())
}

// --- cache and entry points ------------------------------------------------

fn search_key(q: &str, limit: usize) -> String {
    format!("games:search:{}:{limit}", q.to_lowercase())
}

fn id_key(id: &str) -> String {
    format!("games:id:{id}")
}

fn missing_key(id: &str) -> String {
    format!("games:missing:{id}")
}

async fn cached<T: for<'de> Deserialize<'de>>(key: &str) -> Option<T> {
    let mut conn = get_connection().await.ok()?;
    let text: Option<String> = conn.get(key).await.ok()?;
    serde_json::from_str(&text?).ok()
}

async fn keep<T: serde::Serialize>(key: &str, value: &T, hours: u64) {
    keep_for(key, value, hours.max(1) * 3_600).await
}

async fn keep_for<T: serde::Serialize>(key: &str, value: &T, seconds: u64) {
    let Ok(text) = serde_json::to_string(value) else { return };
    if let Ok(mut conn) = get_connection().await {
        let _: std::result::Result<(), _> = conn.set_ex(key, text, seconds as usize).await;
    }
}

/// Forget what the cache holds for a search and for ids (tests)
pub async fn forget(q: &str, limit: usize, ids: &[&str]) {
    if let Ok(mut conn) = get_connection().await {
        let mut keys = vec![search_key(q, limit)];
        keys.extend(ids.iter().map(|id| id_key(id)));
        keys.extend(ids.iter().map(|id| missing_key(id)));
        let _: std::result::Result<(), _> = conn.del(keys).await;
    }
}

#[derive(serde::Serialize, Deserialize)]
struct Stored {
    id: String,
    name: String,
    source: GameSource,
    cover: Option<String>,
    icon: Option<String>,
}

impl From<Found> for Stored {
    fn from(f: Found) -> Self {
        Stored { id: f.id, name: f.name, source: f.source, cover: f.cover, icon: f.icon }
    }
}

impl From<Stored> for Found {
    fn from(s: Stored) -> Self {
        Found { id: s.id, name: s.name, source: s.source, cover: s.cover, icon: s.icon }
    }
}

/// The best match first: the name itself (case-blind), then names that
/// start with what was asked, then the rest in the source's order
pub fn rank(mut found: Vec<Found>, q: &str) -> Vec<Found> {
    let q = q.trim().to_lowercase();
    found.sort_by_key(|f| {
        let name = f.name.to_lowercase();
        if name == q {
            0
        } else if name.starts_with(&q) {
            1
        } else {
            2
        }
    });
    found
}

/// Games found by name: IGDB first when it is set, the Steam store
/// otherwise or when IGDB fails
pub async fn search(q: &str, limit: Option<usize>) -> Result<Vec<Game>> {
    let q = clean_query(q)?;
    let limit = limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT);
    let settings = config().await;
    let games = &settings.api.games;
    if !games.igdb() && !games.steam {
        return Err(create_error!(GameCatalogueUnavailable));
    }
    let hosts = Hosts::from_config().await;
    let key = search_key(&q, limit);
    if let Some(stored) = cached::<Vec<Stored>>(&key).await {
        let found = rank(stored.into_iter().map(Found::from).collect(), &q);
        return Ok(found.into_iter().map(|f| shown(f, &hosts)).collect());
    }
    if !take_call() {
        return Err(create_error!(GameCatalogueUnavailable));
    }
    if !take_call() {
        return Err(create_error!(GameCatalogueUnavailable));
    }
    let mut found = None;
    if games.igdb() {
        match igdb_search(games, &q, limit).await {
            Ok(list) => found = Some(list),
            Err(error) => log::warn!("IGDB search: {error:?}"),
        }
    }
    if found.is_none() && games.steam {
        found = Some(steam_search(games, &q, limit).await?);
    }
    let found = rank(found.ok_or_else(|| create_error!(GameCatalogueUnavailable))?, &q);
    let stored: Vec<Stored> = found.iter().cloned().map(Stored::from).collect();
    keep(&key, &stored, games.cache_hours).await;
    Ok(found.into_iter().map(|f| shown(f, &hosts)).collect())
}

/// One game by its catalogue id
pub async fn get(id: &str) -> Result<Game> {
    let found = get_found(id).await?;
    let hosts = Hosts::from_config().await;
    Ok(shown(found, &hosts))
}

/// One game by its catalogue id, with the source's picture addresses
pub async fn get_found(id: &str) -> Result<Found> {
    let (source, number) = parse_id(id).ok_or_else(|| create_error!(GameNotFound))?;
    let settings = config().await;
    let games = &settings.api.games;
    let key = id_key(id);
    if let Some(stored) = cached::<Stored>(&key).await {
        return Ok(stored.into());
    }
    // an id the source did not know a little while ago is not asked again
    if cached::<bool>(&missing_key(id)).await.is_some() {
        return Err(create_error!(GameNotFound));
    }
    let available = match source {
        GameSource::Igdb => games.igdb(),
        GameSource::Steam => games.steam,
    };
    if !available || !take_call() {
        return Err(create_error!(GameCatalogueUnavailable));
    }
    let found = match source {
        GameSource::Igdb => igdb_get(games, number).await?,
        GameSource::Steam => steam_get(games, number).await?,
    };
    let Some(found) = found else {
        keep_for(&missing_key(id), &true, MISSING_SECONDS).await;
        return Err(create_error!(GameNotFound));
    };
    keep(&key, &Stored::from(found.clone()), games.cache_hours).await;
    Ok(found)
}

/// A game picked for a tournament, copied with its name and pictures. The
/// pictures are kept as the source's addresses: they go through the proxy
/// when the tournament is sent (`present_tournament`)
pub async fn snapshot(data: &revolt_models::v0::DataGameRef) -> Result<revolt_models::v0::TournamentGameRef> {
    match parse_id(&data.id) {
        Some((source, _)) if source == data.source => {}
        _ => return Err(create_error!(GameNotFound)),
    }
    let game = get_found(&data.id).await?;
    Ok(revolt_models::v0::TournamentGameRef {
        id: game.id,
        source: game.source,
        name: game.name,
        cover: game.cover,
        icon: game.icon,
    })
}

/// The sources as the tests see them: no network, a few fixed games, and
/// a count of the calls made
#[cfg(test)]
pub mod test_games {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    static IGDB_CALLS: AtomicUsize = AtomicUsize::new(0);
    static STEAM_CALLS: AtomicUsize = AtomicUsize::new(0);

    /// Calls made to IGDB and to the Steam store in this process
    pub fn calls() -> (usize, usize) {
        (IGDB_CALLS.load(Ordering::SeqCst), STEAM_CALLS.load(Ordering::SeqCst))
    }

    const IGDB: &[(u64, &str, Option<&str>)] = &[
        (126459, "VALORANT", Some("co2mvt")),
        (1905, "Fortnite", Some("co2ekt")),
        (99999, "Valorant: \"Fan\" Edition\u{202e}", None),
    ];

    const STEAM: &[(u64, &str)] = &[(570, "Dota 2"), (730, "Counter-Strike 2"), (620, "Portal 2")];

    /// IGDB answers `search "<q>"` and `where id = <n>` from its list
    pub fn igdb(body: &str) -> Vec<Found> {
        IGDB_CALLS.fetch_add(1, Ordering::SeqCst);
        let games: Vec<IgdbGame> = if let Some(rest) = body.strip_prefix("search \"") {
            let q = rest.split('"').next().unwrap_or_default().to_lowercase();
            IGDB.iter()
                .filter(|(_, name, _)| name.to_lowercase().contains(&q))
                .map(game)
                .collect()
        } else {
            let id: u64 = body
                .split("where id = ")
                .nth(1)
                .and_then(|rest| rest.split(';').next())
                .and_then(|n| n.trim().parse().ok())
                .unwrap_or_default();
            IGDB.iter().filter(|(n, _, _)| *n == id).map(game).collect()
        };
        igdb_found(games)
    }

    fn game((id, name, image): &(u64, &str, Option<&str>)) -> IgdbGame {
        IgdbGame {
            id: *id,
            name: name.to_string(),
            cover: image.map(|image_id| IgdbCover { image_id: image_id.into() }),
        }
    }

    pub(super) fn steam_search(q: &str) -> Vec<StoreItem> {
        STEAM_CALLS.fetch_add(1, Ordering::SeqCst);
        let q = q.to_lowercase();
        STEAM
            .iter()
            .filter(|(_, name)| name.to_lowercase().contains(&q))
            .map(|(id, name)| StoreItem { id: *id, name: name.to_string(), kind: "app".into() })
            .collect()
    }

    pub(super) fn steam_details(appid: u64) -> AppDetails {
        STEAM_CALLS.fetch_add(1, Ordering::SeqCst);
        match STEAM.iter().find(|(id, _)| *id == appid) {
            Some((_, name)) => AppDetails {
                success: true,
                data: Some(AppData { name: name.to_string(), kind: "game".into() }),
            },
            None => AppDetails { success: false, data: None },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_name_their_source() {
        assert_eq!(parse_id("igdb:126459"), Some((GameSource::Igdb, 126459)));
        assert_eq!(parse_id("steam:570"), Some((GameSource::Steam, 570)));
        for bad in ["", "570", "epic:1", "steam:", "steam:5a", "steam:1234567890123", "igdb:-1"] {
            assert_eq!(parse_id(bad), None, "{bad}");
        }
    }

    #[test]
    fn names_are_one_clean_line() {
        assert_eq!(clean_name("  Dota\n 2\u{202e} "), "Dota 2");
        assert_eq!(clean_name(&"x".repeat(300)).chars().count(), MAX_NAME);
        assert!(clean_query("a").is_err());
        assert!(clean_query(&"a".repeat(65)).is_err());
        assert_eq!(clean_query("  valo  ").unwrap(), "valo");
    }

    #[test]
    fn pictures_only_go_through_the_proxy() {
        let hosts = Hosts { autumn: "https://cdn.example".into(), january: "https://proxy.example".into() };
        assert_eq!(
            proxied(Some("https://images.igdb.com/a b.jpg".into()), &hosts).unwrap(),
            "https://proxy.example/proxy?url=https%3A%2F%2Fimages.igdb.com%2Fa%20b.jpg"
        );
        let none = Hosts { autumn: String::new(), january: String::new() };
        assert_eq!(proxied(Some("https://images.igdb.com/a.jpg".into()), &none), None);
        assert_eq!(igdb_pictures(Some("../x")), (None, None));
    }

    #[test]
    fn the_name_asked_for_comes_first() {
        let game = |n: u64, name: &str| Found {
            id: id_of(GameSource::Igdb, n),
            name: name.into(),
            source: GameSource::Igdb,
            cover: None,
            icon: None,
        };
        let found = vec![
            game(1, "Grit & Valor: 1949"),
            game(2, "Valorant Fan Kit"),
            game(3, "VALORANT"),
            game(4, "Super Valorant"),
            game(5, "Valorant 2"),
        ];
        let names: Vec<String> = rank(found, " valorant ").into_iter().map(|f| f.name).collect();
        assert_eq!(
            names,
            ["VALORANT", "Valorant Fan Kit", "Valorant 2", "Grit & Valor: 1949", "Super Valorant"]
        );
    }

    #[test]
    fn search_text_cannot_break_the_query() {
        assert_eq!(apicalypse_text("a\"; fields *; \\"), "a; fields *; ");
    }
}
