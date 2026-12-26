//! Ads in the shelf of activities (proposal 0072). The platform's team makes
//! them; everybody sees the same ones. The only thing looked at is the age,
//! and an answer never says that something was left out.
//!
//! What is counted are numbers per ad and day. To count a person once a day
//! there is a keyed hash in Redis that ends with the day; it needs a key of
//! this host that is not in Redis and a random value made anew each day, so
//! neither a copy of Redis nor the numbers say who it was.

use hmac::{Hmac, Mac};
use rand::RngCore;
use revolt_models::v0::{
    DataRoomAppAd, RoomAppAd, RoomAppAdKind, RoomAppAdSeen, RoomAppAdShop, RoomAppAdState, RoomAppAdWords,
};
use revolt_result::{Result, ToRevoltError};
use sha2::Sha256;
use iso8601_timestamp::{Duration, Timestamp};
use reqwest::Url;

use super::model::{colour, line, tags, wrong};
use crate::Database;

/// Every ad has its words in all of them before it runs
pub const ROOM_APP_AD_LANGUAGES: [&str; 7] = ["en", "ar", "de", "fr", "es", "ru", "zh-Hans"];
/// What the platform's team looks at before an ad runs; the panel has the
/// words for each
pub const ROOM_APP_AD_CHECKS: [&str; 5] = ["rules", "address", "texts", "age", "rights"];
const DAY: i64 = 24 * 60 * 60 * 1000;
/// Longest time an ad runs, and how far ahead it may be planned
const LONGEST: i64 = 90 * DAY;
const AHEAD: i64 = 366 * DAY;
const NAME: usize = 64;
const LINE: usize = 80;
const TEXT: usize = 400;

auto_derived!(
    /// What became of an ad on one day (`room_app_ad_days`): no people
    pub struct RoomAppAdCount {
        /// `{ad}:{day}`
        #[serde(rename = "_id")]
        pub id: String,
        pub ad: String,
        /// Such as `2026-12-25` (UTC)
        pub day: String,
        #[serde(default)]
        pub shown: i64,
        #[serde(default)]
        pub opened: i64,
        #[serde(default)]
        pub pressed: i64,
    }
);

auto_derived!(
    /// How an activity did on one day (`room_app_days`): no people, no rooms
    pub struct RoomAppDayCount {
        /// `{bot}:{day}`
        #[serde(rename = "_id")]
        pub id: String,
        pub app: String,
        /// Such as `2026-12-25` (UTC)
        pub day: String,
        #[serde(default)]
        pub started: i64,
        #[serde(default)]
        pub joined: i64,
        #[serde(default)]
        pub most_people: i64,
    }
);

auto_derived!(
    /// What the start page and the scripts of a published activity look like
    /// (`room_app_prints`), and when that changed
    pub struct RoomAppPrint {
        /// The bot
        #[serde(rename = "_id")]
        pub id: String,
        /// (path, fingerprint). None: it was published at `at`, and nobody
        /// has seen its page since then
        pub parts: Vec<(String, String)>,
        /// The newest last, at most 20
        #[serde(default)]
        pub changes: Vec<RoomAppPrintChange>,
        /// When it was last looked at, in milliseconds since 1970
        pub at: i64,
        /// Since when its page does not come
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub away_since: Option<i64>,
    }

    pub struct RoomAppPrintChange {
        pub at: i64,
        /// New, gone or another one
        pub paths: Vec<String>,
    }
);

/// A first look that takes longer than this is no longer one at what was
/// reviewed
const FIRST_LOOK: i64 = 60 * 60 * 1000;

/// The team approved it as it is now: the next look is what later ones are
/// compared with
pub fn print_to_come(before: Option<RoomAppPrint>, app: &str, now: i64) -> RoomAppPrint {
    RoomAppPrint { id: app.to_owned(), parts: vec![], changes: before.map(|b| b.changes).unwrap_or_default(), at: now, away_since: None }
}

/// Its page did not come
pub fn print_away(before: Option<RoomAppPrint>, app: &str, now: i64) -> RoomAppPrint {
    let before = before.unwrap_or_else(|| print_to_come(None, app, now));
    RoomAppPrint { away_since: before.away_since.or(Some(now)), ..before }
}

/// The record after a look, and whether something changed
pub fn printed(before: Option<RoomAppPrint>, app: &str, parts: Vec<(String, String)>, now: i64) -> RoomAppPrint {
    let Some(before) = before else {
        return RoomAppPrint { id: app.to_owned(), parts, changes: vec![], at: now, away_since: None };
    };
    let other = |these: &[(String, String)], those: &[(String, String)]| -> Vec<String> {
        these.iter().filter(|part| !those.contains(part)).map(|(path, _)| path.clone()).collect()
    };
    let mut paths = other(&parts, &before.parts);
    for path in other(&before.parts, &parts) {
        if !paths.contains(&path) {
            paths.push(path);
        }
    }
    let mut changes = before.changes;
    let first = before.parts.is_empty() && now - before.at <= FIRST_LOOK;
    if !paths.is_empty() && !first {
        changes.push(RoomAppPrintChange { at: now, paths });
        let over = changes.len().saturating_sub(20);
        changes.drain(..over);
    }
    RoomAppPrint { id: before.id, parts, changes, at: now, away_since: None }
}

pub(super) fn seen_word(what: RoomAppAdSeen) -> &'static str {
    match what {
        RoomAppAdSeen::Shown => "shown",
        RoomAppAdSeen::Opened => "opened",
        RoomAppAdSeen::Pressed => "pressed",
    }
}

/// Where an ad leads: https to a name that is not one of ours, exactly as the
/// browser will read it
fn address(text: &str, ours: &[String]) -> Result<String> {
    let no = || wrong("url");
    if text.len() > 500 || text.chars().any(|c| c.is_control() || c.is_whitespace() || c == '\\') {
        return Err(no());
    }
    let url = Url::parse(text).map_err(|_| no())?;
    let host = url.domain().ok_or_else(no)?.trim_end_matches('.').to_ascii_lowercase();
    let below = |parent: &str| host == parent || host.strip_suffix(parent).is_some_and(|left| left.ends_with('.'));
    let fine = url.scheme() == "https"
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none()
        && host.contains('.')
        && !["localhost", "local", "internal"].iter().any(|own| below(own))
        && !ours.iter().any(|own| below(own));
    if fine { Ok(url.into()) } else { Err(no()) }
}

/// The host of an ad's address, as it is shown to people
pub fn room_app_ad_host(url: &str) -> Option<String> {
    Url::parse(url).ok()?.host_str().map(str::to_owned)
}

/// The ad after a change; it is a draft again whatever it was. Its files are
/// the caller's. `ours`: hosts an ad never leads to, with all below them.
pub fn change_room_app_ad(old: Option<&RoomAppAd>, data: &DataRoomAppAd, ours: &[String]) -> Result<RoomAppAd> {
    let advertiser = line(&data.advertiser, NAME, "advertiser")?;
    if advertiser.is_empty() {
        return Err(wrong("advertiser"));
    }
    let payer = line(data.payer.as_deref().unwrap_or_default(), NAME, "payer")?;
    let mut ad = RoomAppAd {
        id: old.map_or_else(|| ulid::Ulid::new().to_string(), |ad| ad.id.clone()),
        kind: data.kind,
        // named only when it is somebody else
        payer: Some(payer).filter(|p| !p.is_empty() && *p != advertiser),
        advertiser,
        revision: old.map_or(0, |ad| ad.revision) + 1,
        ..Default::default()
    };
    if data.kind == RoomAppAdKind::Activity {
        let id = data.app_id.as_deref().unwrap_or_default();
        if id.is_empty() || id.len() > 26 {
            return Err(wrong("app_id"));
        }
        ad.app_id = Some(id.to_string());
        return Ok(ad);
    }
    ad.name = line(&data.name, NAME, "name")?;
    if data.words.keys().any(|l| !ROOM_APP_AD_LANGUAGES.contains(&l.as_str())) {
        return Err(wrong("words"));
    }
    for (language, words) in &data.words {
        let words = RoomAppAdWords { line: line(&words.line, LINE, "line")?, text: line(&words.text, TEXT, "text")? };
        ad.words.insert(language.clone(), words);
    }
    ad.colour = colour(data.colour.as_deref())?;
    ad.tags = tags(&data.tags)?;
    ad.age = data.age;
    ad.shop = data.shop;
    ad.url = match data.url.as_deref().map(str::trim).filter(|url| !url.is_empty()) {
        Some(url) => Some(address(url, ours)?),
        None => None,
    };
    if let Some(old) = old.filter(|old| old.kind == ad.kind) {
        (ad.icon, ad.cover, ad.preview) = (old.icon.clone(), old.cover.clone(), old.preview.clone());
    }
    Ok(ad)
}

/// From when until when a finished draft runs
pub fn plan_room_app_ad(old: &RoomAppAd, from: i64, until: i64, now: i64) -> Result<RoomAppAd> {
    if old.state != RoomAppAdState::Draft {
        return Err(create_error!(InvalidOperation));
    }
    if until <= now || until <= from || until - from > LONGEST || from > now + AHEAD {
        return Err(wrong("until"));
    }
    if old.kind == RoomAppAdKind::Outside {
        let full = |l: &&str| old.words.get(*l).is_some_and(|w| !w.line.is_empty() && !w.text.is_empty());
        for (what, there) in [
            ("name", !old.name.is_empty()),
            ("words", ROOM_APP_AD_LANGUAGES.iter().all(|l| full(&l))),
            ("icon", old.icon.is_some()),
            ("cover", old.cover.is_some()),
            ("url", old.url.is_some()),
        ] {
            if !there {
                return Err(wrong(what));
            }
        }
    }
    Ok(RoomAppAd {
        state: RoomAppAdState::Planned,
        from: Some(from),
        until: Some(until),
        note: None,
        revision: old.revision + 1,
        ..old.clone()
    })
}

/// Off for everybody at once
pub fn stop_room_app_ad(old: &RoomAppAd, reason: &str) -> Result<RoomAppAd> {
    if old.state != RoomAppAdState::Planned {
        return Err(create_error!(InvalidOperation));
    }
    Ok(RoomAppAd { state: RoomAppAdState::Stopped, note: Some(reason.to_string()), revision: old.revision + 1, ..old.clone() })
}

/// The state by the clock; the stored one knows nothing of the time
pub fn room_app_ad_state(ad: &RoomAppAd, now: i64) -> RoomAppAdState {
    match (ad.state, ad.from, ad.until) {
        (RoomAppAdState::Planned, Some(from), Some(_)) if now < from => RoomAppAdState::Planned,
        (RoomAppAdState::Planned, Some(_), Some(until)) if now < until => RoomAppAdState::Running,
        (RoomAppAdState::Planned, ..) => RoomAppAdState::Over,
        (state, ..) => state,
    }
}

/// The words for an app's language: `de-AT` reads `de`, every Chinese the one
/// we have, and what we do not have reads English
pub fn room_app_ad_words(ad: &RoomAppAd, language: &str) -> RoomAppAdWords {
    let short = language.split(['-', '_']).next().unwrap_or_default().to_ascii_lowercase();
    let short = if short == "zh" { "zh-Hans" } else { &short };
    ad.words.get(short).or_else(|| ad.words.get("en")).cloned().unwrap_or_default()
}

/// `2026-12-25`, and the seconds left of that day (UTC)
fn day_of(now: i64) -> (String, i64) {
    let day = (Timestamp::UNIX_EPOCH + Duration::milliseconds(now)).format().chars().take(10).collect();
    (day, (DAY - now.rem_euclid(DAY)) / 1000 + 1)
}

/// The first day of the last `days`
pub fn room_app_ad_day_before(now: i64, days: i64) -> String {
    day_of(now - (days.max(1) - 1) * DAY).0
}

fn mark(key: &str, salt: &[u8], ad: &str, what: &str, user: &str) -> Vec<u8> {
    let mut mac = Hmac::<Sha256>::new_from_slice(key.as_bytes()).expect("any length");
    mac.update(b"zrzur-ad-seen-v1");
    mac.update(salt);
    mac.update(format!("{ad}:{what}:{user}").as_bytes());
    mac.finalize().into_bytes()[..16].to_vec()
}

/// Whether this is the first time today. Nothing written here outlives the
/// day: value and set each get their end in the same step that makes them.
async fn first_today(key: &str, ad: &str, what: &str, user: &str, day: &str, left: i64) -> Result<bool> {
    let mut conn = redis_kiss::get_connection().await.map_err(|_| create_error!(InternalError))?.into_inner();
    let salt_key = format!("room_app_ads:salt:{day}");
    let mut fresh = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut fresh);
    let _: Option<String> = redis_kiss::redis::cmd("SET")
        .arg(&salt_key)
        .arg(&fresh[..])
        .arg("NX")
        .arg("EX")
        .arg(left)
        .query_async(&mut conn)
        .await
        .to_internal_error()?;
    // the one that was there first, for everybody alike
    let salt: Option<Vec<u8>> = redis_kiss::redis::cmd("GET").arg(&salt_key).query_async(&mut conn).await.to_internal_error()?;
    let Some(salt) = salt.filter(|salt| salt.len() == 32) else { return Ok(false) };
    let seen = format!("room_app_ads:seen:{day}");
    let (new,): (i64,) = redis_kiss::redis::pipe()
        .atomic()
        .sadd(&seen, mark(key, &salt, ad, what, user))
        .expire(&seen, left as usize)
        .ignore()
        .query_async(&mut conn)
        .await
        .to_internal_error()?;
    Ok(new == 1)
}

/// Count that somebody saw, opened or followed an ad: once a day and person.
/// Without Redis nothing is counted. `key`: a secret of this host.
pub async fn count_room_app_ad(db: &Database, key: &str, ad: &str, what: RoomAppAdSeen, user: &str, now: i64) -> Result<()> {
    let (day, left) = day_of(now);
    if key.len() < 32 || !first_today(key, ad, seen_word(what), user, &day, left).await? {
        return Ok(());
    }
    db.count_room_app_ad(ad, &day, what).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use revolt_models::v0::RoomAppTag;

    const NOW: i64 = 1_798_200_000_000;

    fn data() -> DataRoomAppAd {
        DataRoomAppAd {
            kind: RoomAppAdKind::Outside,
            advertiser: " Example Studio ".into(),
            name: "Night Owls".into(),
            words: ROOM_APP_AD_LANGUAGES
                .iter()
                .map(|l| (l.to_string(), RoomAppAdWords { line: format!("line {l}"), text: format!("text {l}") }))
                .collect(),
            colour: Some("#3B2A6F".into()),
            tags: vec![RoomAppTag::Strategy],
            shop: RoomAppAdShop::Steam,
            url: Some("https://store.example.com/app/1".into()),
            ..Default::default()
        }
    }

    fn change(data: &DataRoomAppAd) -> Result<RoomAppAd> {
        change_room_app_ad(None, data, &["zrzur.example".to_string()])
    }

    fn refused<T: std::fmt::Debug>(result: Result<T>) -> String {
        match result.unwrap_err().error_type {
            revolt_result::ErrorType::FailedValidation { error, .. } => error,
            other => format!("{other:?}"),
        }
    }

    fn full() -> RoomAppAd {
        let file = revolt_models::v0::File { id: "f".into(), ..file() };
        RoomAppAd { icon: Some(file.clone()), cover: Some(file), ..change(&data()).unwrap() }
    }

    fn file() -> revolt_models::v0::File {
        serde_json::from_value(serde_json::json!({
            "_id": "f", "tag": "banners", "filename": "f.png", "metadata": { "type": "File" }, "content_type": "image/png", "size": 1
        }))
        .unwrap()
    }

    #[test]
    fn a_draft() {
        let ad = change(&data()).unwrap();
        assert_eq!((ad.advertiser.as_str(), ad.colour.as_deref(), ad.revision), ("Example Studio", Some("#3b2a6f"), 1));
        assert_eq!(ad.state, RoomAppAdState::Draft);
        // the payer is named only when it is another one
        let payer = |p: &str| change(&DataRoomAppAd { payer: Some(p.into()), ..data() }).unwrap().payer;
        assert_eq!(payer("Example Studio"), None);
        assert_eq!(payer("Example Media").as_deref(), Some("Example Media"));
        // an activity's ad says nothing of its own
        let of = DataRoomAppAd { kind: RoomAppAdKind::Activity, app_id: Some("01JBOT".into()), ..data() };
        let ad = change(&of).unwrap();
        assert!(ad.name.is_empty() && ad.words.is_empty() && ad.url.is_none() && ad.tags.is_empty());
        assert_eq!(refused(change(&DataRoomAppAd { app_id: None, ..of })), "app_id");
        // a change makes a running one a draft again, without its dates
        let running = plan_room_app_ad(&full(), NOW, NOW + DAY, NOW).unwrap();
        let again = change_room_app_ad(Some(&running), &data(), &[]).unwrap();
        assert_eq!((again.state, again.from, again.until), (RoomAppAdState::Draft, None, None));
        assert_eq!((&again.id, again.revision, again.cover.is_some()), (&running.id, running.revision + 1, true));
    }

    #[test]
    fn what_a_draft_may_not_have() {
        let with = |f: fn(&mut DataRoomAppAd)| {
            let mut d = data();
            f(&mut d);
            refused(change(&d))
        };
        assert_eq!(with(|d| d.advertiser = " ".into()), "advertiser");
        assert_eq!(with(|d| d.advertiser = "a\u{202e}b".into()), "advertiser");
        assert_eq!(with(|d| d.payer = Some("x".repeat(65))), "payer");
        assert_eq!(with(|d| d.name = "x".repeat(65)), "name");
        assert_eq!(with(|d| d.colour = Some("red".into())), "colour");
        assert_eq!(with(|d| d.tags = vec![RoomAppTag::Party; 2]), "tags");
        assert_eq!(with(|d| drop(d.words.insert("it".into(), Default::default()))), "words");
        assert_eq!(with(|d| d.words.get_mut("ar").unwrap().line = "x".repeat(81)), "line");
        assert_eq!(with(|d| d.words.get_mut("ar").unwrap().text = "x\ny".into()), "text");
    }

    #[test]
    fn where_it_may_lead() {
        let ours = ["zrzur.example".to_string()];
        for good in ["https://store.example.com/app/1?l=de#a", "https://notzrzur.example/", "https://xn--bcher-kva.example/"] {
            assert_eq!(address(good, &ours).unwrap(), good);
        }
        for bad in [
            "http://store.example.com/", "https://store.example.com:8443/", "https://user@store.example.com/", "https://u:p@store.example.com/",
            "https://zrzur.example/", "https://app.ZRZUR.example/", "https://zrzur.example./x", "https://127.0.0.1/", "https://[::1]/", "https://2130706433/",
            "https://localhost/", "https://a.localhost/", "https://printer.local/", "https://intranet/", "javascript:alert(1)", "//store.example.com",
            "https://store.example.com\\@evil.example/", "https://store.exa\tmple.com/", "",
        ] {
            assert_eq!(refused(address(bad, &ours)), "url", "{bad}");
        }
    }

    #[test]
    fn planning() {
        let ad = full();
        let plan = |ad: &RoomAppAd, from, until| plan_room_app_ad(ad, from, until, NOW);
        let planned = plan(&ad, NOW + DAY, NOW + 91 * DAY).unwrap();
        for (from, until) in [(NOW, NOW), (NOW + 2, NOW + 1), (NOW, NOW + 90 * DAY + 1), (NOW + 367 * DAY, NOW + 368 * DAY), (NOW - 2 * DAY, NOW)] {
            assert_eq!(refused(plan(&ad, from, until)), "until", "{from} {until}");
        }
        let without: [(&str, fn(&mut RoomAppAd)); 7] = [
            ("name", |a| a.name.clear()),
            ("words", |a| drop(a.words.remove("ru"))),
            ("words", |a| a.words.get_mut("ar").unwrap().line.clear()),
            ("words", |a| a.words.get_mut("zh-Hans").unwrap().text.clear()),
            ("icon", |a| a.icon = None),
            ("cover", |a| a.cover = None),
            ("url", |a| a.url = None),
        ];
        for (what, f) in without {
            let mut ad = ad.clone();
            f(&mut ad);
            assert_eq!(refused(plan(&ad, NOW, NOW + DAY)), what);
        }
        assert_eq!(refused(plan(&planned, NOW, NOW + DAY)), "InvalidOperation");
        let at = |now| room_app_ad_state(&planned, now);
        assert_eq!(at(NOW), RoomAppAdState::Planned);
        assert_eq!(at(NOW + DAY), RoomAppAdState::Running);
        assert_eq!(at(NOW + 91 * DAY - 1), RoomAppAdState::Running);
        assert_eq!(at(NOW + 91 * DAY), RoomAppAdState::Over);
        let stopped = stop_room_app_ad(&planned, "no").unwrap();
        assert_eq!((room_app_ad_state(&stopped, NOW + DAY), stopped.note.as_deref()), (RoomAppAdState::Stopped, Some("no")));
        assert_eq!(refused(stop_room_app_ad(&stopped, "no")), "InvalidOperation");
        assert_eq!(refused(plan(&stopped, NOW, NOW + DAY)), "InvalidOperation");
    }

    #[test]
    fn the_words_of_a_language() {
        let ad = full();
        for (asked, got) in [("ar", "ar"), ("de-AT", "de"), ("zh-CN", "zh-Hans"), ("zh_Hant", "zh-Hans"), ("it", "en"), ("", "en"), ("AR", "ar")] {
            assert_eq!(room_app_ad_words(&ad, asked).line, format!("line {got}"), "{asked}");
        }
    }

    #[test]
    fn days_and_marks() {
        let midnight = 1_798_156_800_000;
        assert_eq!(day_of(midnight - 1), ("2026-12-24".into(), 1));
        assert_eq!(day_of(midnight), ("2026-12-25".into(), 86_401));
        assert_eq!(room_app_ad_day_before(midnight, 30), "2026-11-26");
        assert_eq!(room_app_ad_day_before(midnight, 1), "2026-12-25");
        let key = "k".repeat(32);
        let one = mark(&key, &[1; 32], "ad", "shown", "me");
        assert_eq!(one, mark(&key, &[1; 32], "ad", "shown", "me"));
        for other in [
            mark(&"l".repeat(32), &[1; 32], "ad", "shown", "me"),
            mark(&key, &[2; 32], "ad", "shown", "me"),
            mark(&key, &[1; 32], "ad2", "shown", "me"),
            mark(&key, &[1; 32], "ad", "opened", "me"),
            mark(&key, &[1; 32], "ad", "shown", "you"),
        ] {
            assert_ne!(one, other);
        }
    }

    /// Needs Redis, as the other tests of voice rooms do
    #[tokio::test]
    async fn once_a_day_and_person() {
        // not `database_test!`: that one starts a queue
        let name = format!("room_app_ads_{}", ulid::Ulid::new());
        let db = crate::DatabaseInfo::Test(name).connect().await.unwrap();
        let key = "k".repeat(32);
        let ad = ulid::Ulid::new().to_string();
        let count = |user: &'static str, what, now| count_room_app_ad(&db, &key, &ad, what, user, now);
        use RoomAppAdSeen::*;
        for _ in 0..3 {
            count("a", Shown, NOW).await.unwrap();
        }
        count("b", Shown, NOW).await.unwrap();
        count("a", Opened, NOW).await.unwrap();
        count("a", Shown, NOW + DAY).await.unwrap();
        count_room_app_ad(&db, "short", &ad, Pressed, "a", NOW).await.unwrap();
        let days = db.fetch_room_app_ad_days(&ad, &room_app_ad_day_before(NOW, 30)).await.unwrap();
        let numbers: Vec<_> = days.iter().map(|d| (d.day.clone(), d.shown, d.opened, d.pressed)).collect();
        assert_eq!(numbers, vec![(day_of(NOW).0, 2, 1, 0), (day_of(NOW + DAY).0, 1, 0, 0)]);
        assert_eq!(db.fetch_room_app_ad_days(&ad, &day_of(NOW + DAY).0).await.unwrap().len(), 1);
        // both end with the day, and nothing in Redis has a name in it
        let mut conn = redis_kiss::get_connection().await.unwrap().into_inner();
        for what in ["salt", "seen"] {
            let name = format!("room_app_ads:{what}:{}", day_of(NOW).0);
            let left: i64 = redis_kiss::redis::cmd("TTL").arg(&name).query_async(&mut conn).await.unwrap();
            assert!(left > 0 && left <= 86_401, "{what} {left}");
        }
    }
}
