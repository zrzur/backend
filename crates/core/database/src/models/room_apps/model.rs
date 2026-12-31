use std::collections::HashSet;

use revolt_activity_ticket::{clean_prefix, clean_target, Target};
use revolt_models::v0::{
    AgeBand, DataRoomApp, RoomApp, RoomAppAge, RoomAppLook, RoomAppMapping, RoomAppPermission, RoomAppPermissionAsk, RoomAppPlace,
    RoomAppState, RoomAppTag,
};
use revolt_result::{create_error, Result};

use crate::{Bot, User};

pub const ROOM_APP_MAX_MAPPINGS: usize = 10;
pub const ROOM_APP_MAX_TESTERS: usize = 10;
pub const ROOM_APP_MAX_PEOPLE: i32 = 99;
pub const ROOM_APP_MAX_TAGS: usize = 4;
const DEVELOPER: usize = 64;
const DESCRIPTION: usize = 200;
const REASON: usize = 120;

auto_derived!(
    /// What one person allowed one activity (`room_app_consents`)
    pub struct RoomAppConsent {
        /// `{user}:{app}`, with `:test` behind it for the test version
        #[serde(rename = "_id")]
        pub id: String,
        pub user: String,
        pub app: String,
        /// For the version that is not reviewed yet: a yes to the published
        /// one is none to this one, nor the other way round
        #[serde(skip_serializing_if = "crate::if_false", default)]
        pub test: bool,
        /// What it may have
        pub allowed: Vec<RoomAppPermission>,
        /// What the person was asked for; only something new is asked again
        pub asked: Vec<RoomAppPermission>,
        /// Who the developer was then; another one is asked for again
        pub developer: String,
        /// OAuth2 scopes allowed inside a session. What the person allowed on
        /// the consent page of a website does not count here
        #[serde(skip_serializing_if = "Vec::is_empty", default)]
        pub signed_in: Vec<String>,
        /// Milliseconds since 1970
        pub at: i64,
    }
);

impl RoomAppConsent {
    pub fn key(user: &str, app: &str, test: bool) -> String {
        format!("{user}:{app}{}", if test { ":test" } else { "" })
    }
}

/// What the host allows an address to be
pub struct RoomAppRules<'a> {
    /// `localhost` as a target (development on one computer)
    pub local: bool,
    /// Hosts nothing may be forwarded to, with everything below them
    pub blocked: &'a [String],
}

pub(crate) fn wrong(what: &str) -> revolt_result::Error {
    room_app_refused(&[(what.to_owned(), None)])
}

/// Everything that is wrong at once: `error` is the first word, for programs;
/// each of `fields` says what to do. The second of each is for more than the
/// usual words.
pub fn room_app_refused(what: &[(String, Option<String>)]) -> revolt_result::Error {
    let mut error = create_error!(FailedValidation { error: what.first().map(|(word, _)| word.clone()).unwrap_or_default() });
    if let revolt_result::ErrorType::FailedValidation { fields, .. } = &mut error.error_type {
        *fields = what
            .iter()
            .map(|(word, more)| {
                let (field, help) = help(word);
                let help = more.clone().unwrap_or_else(|| help.to_owned());
                revolt_result::ValidationProblem { help: Some(help).filter(|h| !h.is_empty()), ..revolt_result::ValidationProblem::new(field, word.as_str()) }
            })
            .collect();
    }
    error
}

/// For every word an activity can be refused with: the field, and what its
/// developer does about it
fn help(word: &str) -> (&str, &'static str) {
    match word {
        "too_many_mappings" => ("mappings", "An activity has at most 10 mappings. Join those that lead to the same server under one prefix."),
        "prefix" => ("mappings.prefix", "A prefix is a path like /api: it starts with a slash, has at most 100 plain characters, does not start with a dot (/.zrzur and /.proxy are ours), and each one appears once."),
        "no_root_mapping" => ("mappings", "Add a mapping with the prefix / : it leads to the start page of your activity."),
        "target" => ("mappings.target", "A target is an address like https://game.example.com/folder: https on port 443, a name and no IP address, without ? # % @, and a folder and not a file."),
        "max_people" => ("max_people", "Between 1 and 99 people."),
        "min_people" => ("min_people", "At least 1, and not more than max_people."),
        "testers" => ("testers", "At most 10 testers, each of them once."),
        "platforms" => ("platforms", "Name at least one of desktop, phone and web, each of them once."),
        "places" => ("places", "Name at least one place where it can be opened, each of them once."),
        "permissions" => ("permissions", "Ask for each permission once."),
        "reason" => ("permissions.reason", "Say in 1 to 120 characters on one line why you need this permission. People read it before they allow it."),
        "developer" => ("developer", "Your name or your studio's, 1 to 64 characters on one line. It may not look like Zrzur's own."),
        "description" => ("description", "One line about the activity, at most 200 characters. It is needed to send it in."),
        "colour" => ("colour", "A colour is # and six digits, like #dc6b07."),
        "tags" => ("tags", "At most 4 tags, each of them once."),
        "kind" => ("kind", "Choose what kind of activity it is before you send it in."),
        "cover_size" => ("cover", "The cover has to be a picture of at least 1280 x 720 pixels."),
        "cover_gone" => ("cover", "There is no such upload of yours. Upload the picture again (tag banners) and send its new id: an upload nothing uses is deleted after a while."),
        "preview" => ("preview", "The preview has to be a picture of at least 1280 x 720 pixels, or a short video."),
        "preview_gone" => ("preview", "There is no such upload of yours. Upload it again (tag previews) and send its new id: an upload nothing uses is deleted after a while."),
        "link_title" => ("title", "A link has a title of 1 to 60 characters on one line."),
        "link_description" => ("description", "The words of a link have at most 160 characters on one line."),
        "link_picture" => ("picture", "The picture of a link has at least 640 x 360 pixels."),
        "too_many_links" => ("links", "Too many links. An activity has at most 50 that stay, and 5000 of the last 30 days made by its bot. Delete some."),
        "custom_id" => ("custom_id", "A custom_id has 1 to 64 characters of A-Z a-z 0-9 . _ ~ -"),
        "icon_gone" => ("icon", "There is no such upload of yours. Upload the picture again (tag icons) and send its new id."),
        "changed_meanwhile" => ("revision", "Somebody else, another window or the platform, changed it at the same moment. Load it again and repeat your change."),
        "unproved_hosts" => ("verified_hosts", "Prove first that every host is yours: put the line from `proof` into a TXT record at _zrzur-verification.<host> or into https://<host>/.well-known/zrzur-verification.txt, then call verify_host."),
        "host" => ("host", "Only a host of your saved mappings or of test_target can be proved, without https:// and without a path. Save the activity with it first."),
        "proof_not_found" => ("host", "The line from `proof` was not found at this host."),
        "terms_of_service_url" => ("terms_of_service_url", "Your bot needs the address of its terms of service (PATCH /bots/<bot>)."),
        "privacy_policy_url" => ("privacy_policy_url", "Your bot needs the address of its privacy policy (PATCH /bots/<bot>)."),
        "support_url" => ("support_url", "Your bot needs an address where people reach you (PATCH /bots/<bot>)."),
        "bot_off" => ("bot", "This bot is switched off or suspended, so its activity cannot be changed or sent in. The message from Zrzur says why; answer there or write to support."),
        "nothing_new" => ("state", "It is published as it is: there is nothing to review. Change something first, or the bot's name or picture."),
        "new_look" => ("new_look", "Its name and picture were never sent in: the owner has to send it in again."),
        "state" => ("state", "That does not go from the state it is in. You can set draft and testing yourself; submit needs testing, and pause needs one that is not a draft."),
        other => (other, ""),
    }
}

/// Why an address is no target, in words
fn not_a_target(raw: &str, local: bool, blocked: bool) -> String {
    let raw = raw.trim();
    let shown: String = raw.chars().filter(|c| !c.is_control()).take(100).collect();
    let rest = raw.split_once("://").map_or(raw, |(_, rest)| rest);
    let host = rest.split('/').next().unwrap_or_default();
    let name = host.split(':').next().unwrap_or_default();
    let ip = host.starts_with('[') || (!name.is_empty() && name.chars().all(|c| c.is_ascii_digit() || c == '.'));
    let last = rest.split_once('/').map_or("", |(_, path)| path).trim_end_matches('/').rsplit('/').next().unwrap_or_default();
    let why = if raw.is_empty() {
        "is empty. Write the address of your own server, like https://game.example.com."
    } else if blocked {
        "is an address of Zrzur itself. Write the address of your own server."
    } else if matches!(name, "localhost" | "127.0.0.1") || name.ends_with(".localhost") {
        if local {
            "is not a good local address. Write it like http://localhost:3000."
        } else {
            "is on your own computer, where nobody else reaches it. Use a host with https; a tunnel gives your computer one while you develop."
        }
    } else if raw.starts_with("http://") {
        "starts with http://. Your server needs https."
    } else if raw.contains("://") && !raw.to_ascii_lowercase().starts_with("https://") {
        "does not start with https://. For WebSockets write https:// too: they go the same way."
    } else if raw.contains(['?', '#', '%', '@', '\\']) {
        "contains one of ? # % @ \\. Leave out everything after the path."
    } else if ip {
        "is an IP address. Use a host name with a certificate."
    } else if host.contains(':') && !host.ends_with(":443") {
        "names a port. Only 443, the usual one of https, is reached."
    } else if last.contains('.') {
        "is a file. Write the folder it is in: the page is asked for as /."
    } else {
        "is not a public address. Write it like https://game.example.com/folder."
    };
    format!("\"{shown}\" {why}")
}

/// The files an activity keeps: whoever drops one deletes it
pub fn room_app_files(app: &RoomApp) -> Vec<String> {
    let looks = [&app.look, &app.new_look].into_iter().flatten().filter_map(|look| look.icon.as_ref());
    app.cover.iter().chain(&app.preview).chain(looks).map(|file| file.id.clone()).collect()
}

/// What a bot is called and looks like now, without a copy of the picture
pub fn look_of(user: &User) -> RoomAppLook {
    RoomAppLook {
        name: user.display_name.clone().unwrap_or_else(|| user.username.clone()),
        icon: None,
        avatar: user.avatar.as_ref().map(|avatar| avatar.id.clone()),
    }
}

fn same_look(one: &Option<RoomAppLook>, other: &RoomAppLook) -> bool {
    one.as_ref().is_some_and(|one| one.name == other.name && one.avatar == other.avatar)
}

/// Whether the bot looks different from what was sent in or approved
pub fn look_changed(app: &RoomApp, now: &RoomAppLook) -> bool {
    let last = if app.new_look.is_some() { &app.new_look } else { &app.look };
    last.is_some() && !same_look(last, now)
}

/// The name and the picture people see. `test`: a tester, who sees the ones
/// that wait, or those of the moment
pub fn seen_look(app: &RoomApp, user: &User, test: bool) -> (String, Option<revolt_models::v0::File>) {
    match if test { &app.new_look } else { &app.look } {
        Some(look) => (look.name.clone(), look.icon.clone()),
        None => (look_of(user).name, user.avatar.clone().map(Into::into)),
    }
}

/// One line of plain text: no control characters and none that turn the
/// direction of the text around it
pub(crate) fn line(text: &str, max: usize, what: &str) -> Result<String> {
    let text = text.trim();
    let hidden = |c: char| c.is_control() || matches!(c, '\u{200b}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{feff}');
    if text.chars().count() > max || text.chars().any(hidden) {
        return Err(wrong(what));
    }
    Ok(text.to_owned())
}

pub(crate) fn twice<T: std::hash::Hash + Eq>(items: impl IntoIterator<Item = T>) -> bool {
    let mut seen = HashSet::new();
    !items.into_iter().all(|item| seen.insert(item))
}

/// `#rrggbb`, or nothing
pub(crate) fn colour(text: Option<&str>) -> Result<Option<String>> {
    let Some(text) = text.map(str::trim).filter(|t| !t.is_empty()) else { return Ok(None) };
    let digits = text.strip_prefix('#').filter(|d| d.len() == 6 && d.bytes().all(|b| b.is_ascii_hexdigit()));
    digits.map(|_| Some(text.to_ascii_lowercase())).ok_or_else(|| wrong("colour"))
}

pub(crate) fn tags(tags: &[RoomAppTag]) -> Result<Vec<RoomAppTag>> {
    if tags.len() > ROOM_APP_MAX_TAGS || twice(tags) {
        return Err(wrong("tags"));
    }
    Ok(tags.to_vec())
}

impl RoomAppRules<'_> {
    fn target(&self, raw: &str) -> Result<Target> {
        let no = |blocked| room_app_refused(&[("target".to_owned(), Some(not_a_target(raw, self.local, blocked)))]);
        let target = clean_target(raw, self.local).ok_or_else(|| no(false))?;
        let ours = self.blocked.iter().any(|b| target.host == *b || target.host.ends_with(&format!(".{b}")));
        if ours {
            return Err(no(true));
        }
        Ok(target)
    }
}

/// The hosts this activity forwards to that are not proved yet
pub fn unproved_hosts(app: &RoomApp) -> Vec<String> {
    let mut hosts: Vec<String> = vec![];
    let targets = app.mappings.iter().map(|m| &m.target).chain(&app.test_target);
    for target in targets.filter_map(|t| clean_target(t, true)).filter(|t| !t.is_local()) {
        if !hosts.contains(&target.host) && !app.verified_hosts.iter().any(|v| v.host == target.host) {
            hosts.push(target.host);
        }
    }
    hosts
}

/// What everybody opens leads only to proved hosts. The address of its test
/// version does not count: it is closed until its host is proved
fn ways_proved(app: &RoomApp) -> bool {
    unproved_hosts(&RoomApp { test_target: None, ..app.clone() }).is_empty()
}

/// Whether its proofs are enough for this state
fn proved_for(app: &RoomApp, state: RoomAppState) -> bool {
    if state == RoomAppState::Published { ways_proved(app) } else { unproved_hosts(app).is_empty() }
}

/// Whether this person may open the test version beside the published
/// activity: its owner and testers, while its address is set and proved
pub fn room_app_test_open_to(bot: &Bot, user: &str) -> bool {
    bot.room_app.as_ref().is_some_and(|app| {
        app.state == RoomAppState::Published
            && app.test_target.is_some()
            && (bot.owner == user || app.testers.iter().any(|id| id == user))
            && unproved_hosts(app).is_empty()
    })
}

/// How long a proof may be away before its host counts as not proved
pub const PROOF_AWAY: i64 = 7 * 24 * 60 * 60 * 1000;

/// What came out of looking for the proofs of a published activity again
#[derive(Debug, PartialEq, Eq)]
pub enum ProofsSeen {
    /// Hosts whose proof is away since now: the owner has seven days
    Away(Vec<String>),
    /// Hosts whose seven days are over: they need a new proof
    Over(Vec<String>),
    /// Nothing the owner has to hear about
    Quiet,
}

/// The activity after a look at its proofs (`there`: is the one of this host
/// still there?), and what to tell the owner; `None` if nothing changed.
/// Hosts it does not use any more are left alone.
pub fn proofs_seen(app: &RoomApp, there: impl Fn(&str) -> Option<bool>, now: i64) -> Option<(RoomApp, ProofsSeen)> {
    let (mut away, mut over) = (vec![], vec![]);
    let mut next = app.clone();
    // the host of nothing but the test version beside a published activity:
    // without its proof only that is closed, and the public one goes on
    let ways: Vec<String> = app.mappings.iter().filter_map(|m| clean_target(&m.target, true)).map(|t| t.host).collect();
    let aside = |host: &String| app.state == RoomAppState::Published && !ways.contains(host);
    next.verified_hosts.retain_mut(|host| {
        match (there(&host.host), host.lost_at) {
            (Some(true), _) => host.lost_at = None,
            (Some(false), None) => {
                host.lost_at = Some(now);
                if !aside(&host.host) {
                    away.push(host.host.clone());
                }
            }
            (Some(false), Some(since)) if now - since >= PROOF_AWAY => {
                if !aside(&host.host) {
                    over.push(host.host.clone());
                }
                return false;
            }
            _ => {}
        }
        true
    });
    if next.verified_hosts == app.verified_hosts {
        return None;
    }
    next.revision += 1;
    if over.is_empty() {
        let seen = if away.is_empty() { ProofsSeen::Quiet } else { ProofsSeen::Away(away) };
        return Some((next, seen));
    }
    next.note = Some(format!("The proof for {} is gone. Prove it again, then switch the activity on.", over.join(", ")));
    next.paused_from = Some(app.state);
    next.state = RoomAppState::Paused;
    Some((next, ProofsSeen::Over(over)))
}

/// The activity after its owner's change. `before` is what is stored; the
/// cover and the testers' accounts are looked up by the caller.
pub fn change_room_app(before: Option<&RoomApp>, data: &DataRoomApp, rules: &RoomAppRules<'_>) -> Result<RoomApp> {
    let old = before.cloned().unwrap_or_default();

    if data.mappings.len() > ROOM_APP_MAX_MAPPINGS {
        return Err(wrong("too_many_mappings"));
    }
    let mut mappings = vec![];
    for mapping in &data.mappings {
        mappings.push(RoomAppMapping {
            prefix: clean_prefix(&mapping.prefix).ok_or_else(|| wrong("prefix"))?,
            target: rules.target(&mapping.target)?.address(),
        });
    }
    if twice(mappings.iter().map(|m| &m.prefix)) {
        return Err(wrong("prefix"));
    }
    if !mappings.iter().any(|m| m.prefix == "/") {
        return Err(wrong("no_root_mapping"));
    }
    let test_target = match data.test_target.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
        Some(raw) => Some(rules.target(raw)?.address()),
        None => None,
    };
    if !(1..=ROOM_APP_MAX_PEOPLE).contains(&data.max_people) {
        return Err(wrong("max_people"));
    }
    let min_people = data.min_people.unwrap_or(1);
    if !(1..=data.max_people).contains(&min_people) {
        return Err(wrong("min_people"));
    }
    if data.testers.len() > ROOM_APP_MAX_TESTERS || twice(&data.testers) {
        return Err(wrong("testers"));
    }
    if data.platforms.is_empty() || twice(&data.platforms) {
        return Err(wrong("platforms"));
    }
    if data.places.is_empty() || twice(data.places.iter()) {
        return Err(wrong("places"));
    }
    if twice(data.permissions.iter().map(|p| p.id)) {
        return Err(wrong("permissions"));
    }
    let mut permissions = vec![];
    for ask in &data.permissions {
        let reason = line(&ask.reason, REASON, "reason")?;
        if reason.is_empty() {
            return Err(wrong("reason"));
        }
        permissions.push(RoomAppPermissionAsk { id: ask.id, reason });
    }
    let developer = line(&data.developer, DEVELOPER, "developer")?;
    if developer.is_empty() || crate::passes_for_official(&developer) {
        return Err(wrong("developer"));
    }

    let mut app = RoomApp {
        state: old.state,
        developer,
        description: line(&data.description, DESCRIPTION, "description")?,
        cover: old.cover.clone(),
        colour: colour(data.colour.as_deref())?,
        preview: old.preview.clone(),
        kind: data.kind,
        tags: tags(&data.tags)?,
        min_people,
        purchases: data.purchases,
        max_people: data.max_people,
        mappings,
        test_target,
        testers: data.testers.clone(),
        platforms: data.platforms.clone(),
        places: data.places.clone(),
        orientation: data.orientation,
        permissions,
        age: data.age,
        verified_hosts: old.verified_hosts.clone(),
        paused_from: old.paused_from,
        stopped: old.stopped,
        note: old.note.clone(),
        returned_for: old.returned_for.clone(),
        look: old.look.clone(),
        new_look: old.new_look.clone(),
        submitted_at: old.submitted_at,
        revision: old.revision + 1,
    };
    // a proof goes with the address it was made for
    let targets: Vec<String> = app.mappings.iter().map(|m| &m.target).chain(&app.test_target).filter_map(|t| clean_target(t, true)).map(|t| t.host).collect();
    app.verified_hosts.retain(|v| targets.contains(&v.host));

    // what a reviewer decided about is not what it is any more
    let other = app.mappings != old.mappings
        || app.permissions != old.permissions
        || app.age != old.age
        || app.developer != old.developer
        // what people read and see before they open it
        || app.description != old.description
        || app.colour != old.colour
        || app.kind != old.kind
        || app.tags != old.tags
        || app.min_people != old.min_people.max(1)
        || app.purchases != old.purchases
        || app.places != old.places
        || data.preview.as_deref() != old.preview.as_ref().map(|preview| preview.id.as_str())
        || data.cover.as_deref() != old.cover.as_ref().map(|cover| cover.id.as_str());
    if other && app.paused_from.is_some() {
        app.paused_from = Some(RoomAppState::Testing);
    }
    let proved = unproved_hosts(&app).is_empty();
    app.state = match (data.state, old.state) {
        // stopped by the platform: the owner may repair it, not start it
        (Some(_), RoomAppState::Paused) if old.stopped => return Err(create_error!(NotPrivileged)),
        (None, RoomAppState::Paused) => RoomAppState::Paused,
        (Some(RoomAppState::Draft), _) => RoomAppState::Draft,
        (Some(RoomAppState::Testing), _) if proved => RoomAppState::Testing,
        (Some(RoomAppState::Testing), _) => return Err(not_proved(&app)),
        (Some(_), _) => return Err(wrong("state")),
        (None, state) if other && matches!(state, RoomAppState::Review | RoomAppState::Published) => RoomAppState::Testing,
        (None, state) => state,
    };
    if app.state != RoomAppState::Paused {
        app.paused_from = None;
        if !proved_for(&app, app.state) {
            app.state = RoomAppState::Draft;
        }
    }
    // nothing waits for the platform any more
    let waits = |state| matches!(state, RoomAppState::Review | RoomAppState::Published);
    if !waits(app.state) && !app.paused_from.is_some_and(waits) {
        app.new_look = None;
    }
    Ok(app)
}

/// The next revision, with another state
fn moved(app: &RoomApp, state: RoomAppState) -> RoomApp {
    RoomApp { state, revision: app.revision + 1, ..app.clone() }
}

/// Send the activity in for review. `local`: this host is one computer, where
/// an activity may point at it. The addresses of its rules and of a contact
/// are the bot's own and checked by the caller. `look`: what the bot is called
/// and looks like now; where the answer has another `new_look` than before, the
/// caller makes the copy of the picture.
///
/// One that is published stays so while a new name or picture waits; sent in
/// with the approved ones again, nothing waits any more.
pub fn submit_room_app(app: &RoomApp, local: bool, now: i64, look: &RoomAppLook) -> Result<RoomApp> {
    let new_look = Some(look.clone());
    match app.state {
        RoomAppState::Review | RoomAppState::Published if same_look(&app.new_look, look) => return Ok(app.clone()),
        RoomAppState::Review => return Ok(RoomApp { new_look, submitted_at: Some(now), ..moved(app, app.state) }),
        RoomAppState::Published if same_look(&app.look, look) && app.new_look.is_none() => return Err(wrong("nothing_new")),
        RoomAppState::Published if same_look(&app.look, look) => return Ok(RoomApp { new_look: None, ..moved(app, app.state) }),
        RoomAppState::Published => {
            return Ok(RoomApp { new_look, note: None, returned_for: vec![], submitted_at: Some(now), ..moved(app, app.state) });
        }
        RoomAppState::Testing => {}
        _ if app.stopped => return Err(create_error!(NotPrivileged)),
        _ => return Err(wrong("state")),
    }
    ready_for_all(app, local)?;
    if app.description.is_empty() {
        return Err(wrong("description"));
    }
    if app.kind.is_none() {
        return Err(wrong("kind"));
    }
    Ok(RoomApp { new_look, note: None, returned_for: vec![], submitted_at: Some(now), ..moved(app, RoomAppState::Review) })
}

/// Which hosts still need a proof
fn not_proved(app: &RoomApp) -> revolt_result::Error {
    let hosts = unproved_hosts(app).join(", ");
    room_app_refused(&[("unproved_hosts".to_owned(), Some(format!("{} Still open: {hosts}.", help("unproved_hosts").1)))])
}

/// Everything that is missing before it can be sent in, so that nobody finds
/// out one by one
pub fn missing_in_room_app(app: &RoomApp, bot: &Bot) -> Vec<(String, Option<String>)> {
    [
        ("description", app.description.is_empty()),
        ("kind", app.kind.is_none()),
        ("terms_of_service_url", bot.terms_of_service_url.is_empty()),
        ("privacy_policy_url", bot.privacy_policy_url.is_empty()),
        ("support_url", bot.support_url.is_empty()),
    ]
    .into_iter()
    .filter(|(_, missing)| *missing)
    .map(|(word, _)| (word.to_owned(), None))
    .collect()
}

/// Its addresses are good enough for everybody
fn ready_for_all(app: &RoomApp, local: bool) -> Result<()> {
    if !unproved_hosts(app).is_empty() {
        return Err(not_proved(app));
    }
    let here = app.mappings.iter().find(|m| clean_target(&m.target, true).is_none_or(|t| t.is_local()));
    if let Some(here) = here.filter(|_| !local) {
        return Err(room_app_refused(&[("target".to_owned(), Some(not_a_target(&here.target, false, false)))]));
    }
    Ok(())
}

/// The owner switches it off for everybody, or on again
pub fn pause_room_app(app: &RoomApp, paused: bool) -> Result<RoomApp> {
    match (app.state, paused) {
        (RoomAppState::Paused, true) => Ok(app.clone()),
        (RoomAppState::Paused, false) if app.stopped => Err(create_error!(NotPrivileged)),
        (RoomAppState::Paused, false) => Ok(back_on(app)),
        (RoomAppState::Draft, _) => Err(wrong("state")),
        (_, false) => Ok(app.clone()),
        (state, true) => Ok(RoomApp { paused_from: Some(state), ..moved(app, RoomAppState::Paused) }),
    }
}

/// Where it was before the pause, as far as that still holds
fn back_on(app: &RoomApp) -> RoomApp {
    let before = app.paused_from.unwrap_or_default();
    let state = if proved_for(app, before) { before } else { RoomAppState::Draft };
    RoomApp { paused_from: None, ..moved(app, state) }
}

/// Whether the team has something to decide about: all of it (`Review`), or
/// only the new name and picture of one that is published (`Published`). A
/// pause of the owner takes nothing out of the queue; one that the platform
/// stopped waits for nothing but that.
pub fn room_app_waits(app: &RoomApp) -> Option<RoomAppState> {
    let state = match app.state {
        RoomAppState::Paused if app.stopped => return None,
        RoomAppState::Paused => app.paused_from?,
        state => state,
    };
    (state == RoomAppState::Review || state == RoomAppState::Published && app.new_look.is_some()).then_some(state)
}

/// A reviewer's word: published with the name and the picture they saw, or
/// back to the owner with a note and the points it is about. One that is
/// published already stays so either way: only its new look was asked about.
/// One that its owner paused stays paused, and is that when it is on again.
pub fn decide_room_app(app: &RoomApp, approve: bool, note: Option<String>, points: Vec<String>, local: bool) -> Result<RoomApp> {
    let live = room_app_waits(app).ok_or_else(|| wrong("state"))? == RoomAppState::Published;
    if approve && app.new_look.is_none() {
        return Err(wrong("new_look"));
    }
    if approve {
        ready_for_all(app, local)?;
    }
    let state = if approve || live { RoomAppState::Published } else { RoomAppState::Testing };
    let look = if approve { app.new_look.clone() } else { app.look.clone() };
    let (state, paused_from) = match app.state {
        RoomAppState::Paused => (RoomAppState::Paused, Some(state)),
        _ => (state, app.paused_from),
    };
    Ok(RoomApp { note, returned_for: points, look, new_look: None, paused_from, ..moved(app, state) })
}

/// The platform stops it (its owner cannot start it again), or lifts that
pub fn stop_room_app(app: &RoomApp, stop: bool, note: Option<String>) -> Result<RoomApp> {
    match (stop, app.stopped) {
        (true, true) | (false, false) => Err(wrong("state")),
        (true, false) => {
            let before = if app.state == RoomAppState::Paused { app.paused_from } else { Some(app.state) };
            Ok(RoomApp { stopped: true, note, paused_from: before, ..moved(app, RoomAppState::Paused) })
        }
        (false, true) => Ok(RoomApp { stopped: false, note: None, ..back_on(app) }),
    }
}

/// Whether this person may open the activity as far as its state goes, and
/// whether as a tester
pub fn room_app_open_to(bot: &Bot, user: &str) -> Option<bool> {
    let app = bot.room_app.as_ref()?;
    let tester = bot.owner == user || app.testers.iter().any(|id| id == user);
    match app.state {
        RoomAppState::Published => Some(false),
        RoomAppState::Testing | RoomAppState::Review if tester => Some(true),
        _ => None,
    }
}

/// Whether a declared age is enough for the activity. No declared age does
/// not count. `mature_room`: the room is age-restricted; `mature_person`:
/// this person may open such rooms here.
pub fn room_app_age_ok(age: RoomAppAge, band: AgeBand, mature_room: bool, mature_person: bool) -> bool {
    match age {
        RoomAppAge::All => true,
        RoomAppAge::Sixteen => crate::util::age::meets_feature_age(band),
        RoomAppAge::Adult => band == AgeBand::AdultDeclared && mature_room && mature_person,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use revolt_models::v0::{RoomAppKind, RoomAppPlatform, RoomAppProof, RoomAppVerifiedHost};
    use revolt_result::ErrorType;

    fn data() -> DataRoomApp {
        DataRoomApp {
            state: None,
            developer: "Bird Games".into(),
            description: "Draw together".into(),
            cover: None,
            max_people: 8,
            kind: Some(RoomAppKind::Drawing),
            mappings: vec![
                RoomAppMapping { prefix: "/".into(), target: "draw.birds.org".into() },
                RoomAppMapping { prefix: "/api/".into(), target: "https://api.birds.org/v1/".into() },
            ],
            test_target: None,
            testers: vec![],
            platforms: vec![RoomAppPlatform::Desktop],
            places: vec![RoomAppPlace::Voice],
            orientation: Default::default(),
            permissions: vec![],
            ..Default::default()
        }
    }
    fn change(before: Option<&RoomApp>, data: &DataRoomApp) -> Result<RoomApp> {
        change_room_app(before, data, &RoomAppRules { local: false, blocked: &["zrzur.com".into()] })
    }
    fn refused(f: impl FnOnce(&mut DataRoomApp)) -> String {
        let mut d = data();
        f(&mut d);
        match change(None, &d).unwrap_err().error_type {
            ErrorType::FailedValidation { error, .. } => error,
            other => panic!("{other:?}"),
        }
    }
    fn proved(state: RoomAppState) -> RoomApp {
        let mut app = change(None, &data()).unwrap();
        for host in unproved_hosts(&app) {
            app.verified_hosts.push(RoomAppVerifiedHost { host, method: RoomAppProof::Dns, at: 1, lost_at: None });
        }
        app.state = state;
        app
    }

    fn look() -> RoomAppLook {
        RoomAppLook { name: "Birds".into(), icon: None, avatar: Some("one".into()) }
    }

    /// A new version beside the published one: setting it up changes nothing
    /// for everybody else
    #[test]
    fn a_test_version_beside_the_published_one() {
        let mut live = proved(RoomAppState::Published);
        let mut d = data();
        d.testers = vec!["tester".into()];
        live.testers = d.testers.clone();
        let bot = |app: &RoomApp| Bot { id: "bot".into(), owner: "owner".into(), room_app: Some(app.clone()), ..Default::default() };
        assert!(!room_app_test_open_to(&bot(&live), "owner"), "no address yet");
        d.test_target = Some("https://try.birds.org".into());
        let next = change(Some(&live), &d).unwrap();
        // published as before; the new address waits for its proof
        assert_eq!((next.state, unproved_hosts(&next)), (RoomAppState::Published, vec!["try.birds.org".to_string()]));
        assert!(!room_app_test_open_to(&bot(&next), "owner"), "not proved");
        assert_eq!(room_app_open_to(&bot(&next), "anyone"), Some(false));
        let mut good = next.clone();
        good.verified_hosts.push(RoomAppVerifiedHost { host: "try.birds.org".into(), method: RoomAppProof::Dns, at: 1, lost_at: None });
        let open = |app: &RoomApp| ["owner", "tester", "anyone"].map(|id| room_app_test_open_to(&bot(app), id));
        assert_eq!(open(&good), [true, true, false]);
        for state in [RoomAppState::Draft, RoomAppState::Testing, RoomAppState::Review, RoomAppState::Paused] {
            assert_eq!(open(&RoomApp { state, ..good.clone() }), [false; 3], "{state:?}");
        }
        // paused and on again with an address that is not proved: still published
        let paused = pause_room_app(&next, true).unwrap();
        assert_eq!(pause_room_app(&paused, false).unwrap().state, RoomAppState::Published);
        // without the proof of a public address it is not
        let bare = RoomApp { verified_hosts: vec![], ..paused };
        assert_eq!(pause_room_app(&bare, false).unwrap().state, RoomAppState::Draft);
        // its proof goes: only the test version closes, and nobody is told
        let gone = |host: &str| Some(host != "try.birds.org");
        let (away, seen) = proofs_seen(&good, gone, 1).unwrap();
        assert_eq!((away.state, seen), (RoomAppState::Published, ProofsSeen::Quiet));
        let (over, seen) = proofs_seen(&away, gone, 1 + PROOF_AWAY).unwrap();
        assert_eq!((over.state, seen, open(&over)), (RoomAppState::Published, ProofsSeen::Quiet, [false; 3]));
        // while it is no more than tried, its address counts like any other
        let (_, seen) = proofs_seen(&RoomApp { state: RoomAppState::Testing, ..good }, gone, 1).unwrap();
        assert_eq!(seen, ProofsSeen::Away(vec!["try.birds.org".into()]));
    }

    /// The approved name and picture stay until somebody looked at the new ones
    #[test]
    fn another_name_is_looked_at_first() {
        let sent = submit_room_app(&proved(RoomAppState::Testing), false, 5, &look()).unwrap();
        assert_eq!((sent.new_look.clone(), sent.look.clone()), (Some(look()), None));
        // renamed while it waits: another revision, so the reviewer looks again
        let zrzur = RoomAppLook { name: "Zrzur Login".into(), ..look() };
        let again = submit_room_app(&sent, false, 6, &zrzur).unwrap();
        assert_eq!((again.new_look.as_ref(), again.revision, again.state), (Some(&zrzur), sent.revision + 1, RoomAppState::Review));
        let live = decide_room_app(&sent, true, None, vec![], false).unwrap();
        assert_eq!((live.look.clone(), live.new_look.clone(), live.state), (Some(look()), None, RoomAppState::Published));
        assert!(look_changed(&live, &zrzur) && !look_changed(&live, &look()));

        let waits = submit_room_app(&live, false, 7, &zrzur).unwrap();
        assert_eq!((waits.state, waits.look.clone(), waits.new_look.clone()), (RoomAppState::Published, Some(look()), Some(zrzur.clone())));
        assert_eq!(submit_room_app(&waits, false, 8, &zrzur).unwrap(), waits, "twice is once");
        let no = decide_room_app(&waits, false, Some("not yours".into()), vec!["description".into()], false).unwrap();
        assert_eq!((no.state, no.look.clone(), no.new_look, no.returned_for), (RoomAppState::Published, Some(look()), None, vec!["description".to_owned()]));
        let yes = decide_room_app(&waits, true, None, vec![], false).unwrap();
        assert_eq!((yes.state, yes.look, yes.new_look), (RoomAppState::Published, Some(zrzur), None));
        // back to the old name: nothing waits
        let back = submit_room_app(&waits, false, 9, &look()).unwrap();
        assert_eq!((back.new_look, back.look, back.state), (None, Some(look()), RoomAppState::Published));
        // another address takes it back to testing, and what waited with it
        let mut d = data();
        d.mappings[0].target = "https://draw.birds.org/new".into();
        let changed = change(Some(&waits), &d).unwrap();
        assert_eq!((changed.state, changed.new_look), (RoomAppState::Testing, None));
        // paused and on again it still waits
        let on = pause_room_app(&pause_room_app(&waits, true).unwrap(), false).unwrap();
        assert_eq!((on.state, on.new_look), (RoomAppState::Published, waits.new_look));
    }

    /// Words only the platform's own team can meet, about ads
    const ADS: [&str; 5] = ["url", "advertiser", "app_id", "words", "until"];

    /// Nobody is refused with a word alone
    #[test]
    fn every_refusal_says_what_to_do() {
        let source = include_str!("model.rs").split("#[cfg(test)]").next().unwrap().to_owned() + include_str!("ads.rs").split("mod tests").next().unwrap();
        for word in source.split("wrong(\"").skip(1).map(|rest| rest.split('"').next().unwrap()) {
            let ErrorType::FailedValidation { error, fields } = wrong(word).error_type else { panic!() };
            assert_eq!((error.as_str(), fields.len(), fields[0].rule.as_str()), (word, 1, word));
            assert!(ADS.contains(&word) || fields[0].help.as_ref().is_some_and(|help| help.len() > 20), "{word}");
        }
        for (raw, says) in [
            ("", "is empty"),
            ("http://birds.org", "needs https"),
            ("wss://birds.org", "WebSockets"),
            ("https://10.0.0.1", "IP address"),
            ("https://[::1]", "IP address"),
            ("https://birds.org:8443", "a port"),
            ("https://birds.org/index.html", "is a file"),
            ("https://birds.org/?a=1", "one of"),
            ("http://localhost:3000", "your own computer"),
            ("https://birds", "not a public address"),
            ("https://api.zrzur.com", "Zrzur itself"),
        ] {
            let mut d = data();
            d.mappings[0].target = raw.into();
            let ErrorType::FailedValidation { error, fields } = change(None, &d).unwrap_err().error_type else { panic!() };
            let help = fields[0].help.clone().unwrap();
            assert!(error == "target" && help.contains(says), "{raw}: {help}");
        }
        // which hosts are still open
        let mut d = data();
        d.state = Some(RoomAppState::Testing);
        let ErrorType::FailedValidation { fields, .. } = change(None, &d).unwrap_err().error_type else { panic!() };
        assert!(fields[0].help.as_ref().unwrap().ends_with("Still open: draw.birds.org, api.birds.org."), "{fields:?}");
    }

    #[test]
    fn what_is_saved_is_clean() {
        let app = change(None, &data()).unwrap();
        assert_eq!(app.state, RoomAppState::Draft);
        assert_eq!(app.mappings[1], RoomAppMapping { prefix: "/api".into(), target: "https://api.birds.org/v1".into() });
        assert_eq!(unproved_hosts(&app), ["draw.birds.org", "api.birds.org"]);
        assert_eq!(app.revision, 1);
    }

    #[test]
    fn what_is_refused() {
        assert_eq!(refused(|d| d.mappings.remove(0).prefix.clear()), "no_root_mapping");
        assert_eq!(refused(|d| d.mappings[1].prefix = "/".into()), "prefix");
        assert_eq!(refused(|d| d.mappings[1].prefix = "/.zrzur".into()), "prefix");
        for bad in ["http://birds.org", "https://10.0.0.1", "https://api.zrzur.com", "https://zrzur.com", "http://localhost:3000"] {
            assert_eq!(refused(|d| d.mappings[0].target = bad.into()), "target", "{bad}");
            assert_eq!(refused(|d| d.test_target = Some(bad.into())), "target", "{bad}");
        }
        assert_eq!(refused(|d| d.mappings = (0..11).map(|i| RoomAppMapping { prefix: format!("/{i}"), target: "a.org".into() }).collect()), "too_many_mappings");
        for people in [0, 100, -1] {
            assert_eq!(refused(|d| d.max_people = people), "max_people");
        }
        for (min, max) in [(0, 8), (9, 8), (-1, 8)] {
            assert_eq!(refused(|d| (d.min_people, d.max_people) = (Some(min), max)), "min_people");
        }
        for bad in ["red", "#12345", "#1234567", "#12345g", "123456"] {
            assert_eq!(refused(|d| d.colour = Some(bad.into())), "colour", "{bad}");
        }
        use RoomAppTag::*;
        assert_eq!(refused(|d| d.tags = vec![Party, Party]), "tags");
        assert_eq!(refused(|d| d.tags = vec![Party, Quick, Solo, Long, Story]), "tags");
        assert_eq!(refused(|d| d.testers = vec!["a".into(), "a".into()]), "testers");
        assert_eq!(refused(|d| d.testers = (0..11).map(|i| i.to_string()).collect()), "testers");
        assert_eq!(refused(|d| d.platforms.clear()), "platforms");
        assert_eq!(refused(|d| d.places = vec![RoomAppPlace::Voice, RoomAppPlace::Voice]), "places");
        assert_eq!(refused(|d| d.places.clear()), "places");
        assert_eq!(refused(|d| d.developer = " ".into()), "developer");
        assert_eq!(refused(|d| d.developer = "Zrzur".into()), "developer");
        assert_eq!(refused(|d| d.developer = "Bird\u{202e}Games".into()), "developer");
        assert_eq!(refused(|d| d.description = "x".repeat(201)), "description");
        assert_eq!(refused(|d| d.permissions = vec![RoomAppPermissionAsk { id: RoomAppPermission::VoiceRead, reason: "".into() }]), "reason");
        for state in [RoomAppState::Published, RoomAppState::Review, RoomAppState::Paused] {
            assert_eq!(refused(|d| d.state = Some(state)), "state");
        }
        assert_eq!(refused(|d| d.state = Some(RoomAppState::Testing)), "unproved_hosts");
    }

    #[test]
    fn from_testing_to_everybody_and_back() {
        let error = |result: Result<RoomApp>| match result.unwrap_err().error_type {
            ErrorType::FailedValidation { error, .. } => error,
            other => format!("{other:?}"),
        };
        let app = proved(RoomAppState::Testing);
        let sent = submit_room_app(&app, false, 5, &look()).unwrap();
        assert_eq!((sent.state, sent.submitted_at, sent.revision), (RoomAppState::Review, Some(5), app.revision + 1));
        assert_eq!(submit_room_app(&sent, false, 9, &look()).unwrap(), sent, "twice is once");
        for state in [RoomAppState::Draft, RoomAppState::Paused] {
            assert_eq!(error(submit_room_app(&proved(state), false, 5, &look())), "state");
        }
        assert_eq!(error(submit_room_app(&RoomApp { verified_hosts: vec![], ..app.clone() }, false, 5, &look())), "unproved_hosts");
        assert_eq!(error(submit_room_app(&RoomApp { description: "".into(), ..app.clone() }, false, 5, &look())), "description");
        assert_eq!(error(submit_room_app(&RoomApp { kind: None, ..app.clone() }, false, 5, &look())), "kind");
        let mut home = app.clone();
        home.mappings[0].target = "http://localhost:3000".into();
        assert_eq!(error(submit_room_app(&home, false, 5, &look())), "target");
        assert!(submit_room_app(&home, true, 5, &look()).is_ok(), "all on one computer");

        // the reviewer
        let live = decide_room_app(&sent, true, None, vec![], false).unwrap();
        assert_eq!(live.state, RoomAppState::Published);
        let back = decide_room_app(&sent, false, Some("no sound".into()), vec![], false).unwrap();
        assert_eq!((back.state, back.note.as_deref()), (RoomAppState::Testing, Some("no sound")));
        assert_eq!(submit_room_app(&back, false, 6, &look()).unwrap().note, None);
        assert_eq!(error(decide_room_app(&live, true, None, vec![], false)), "state");
        assert_eq!(error(decide_room_app(&app, true, None, vec![], false)), "state", "never without being sent in");
        // sent in before names and pictures were kept with it
        let bare = RoomApp { new_look: None, ..sent.clone() };
        assert_eq!(error(decide_room_app(&bare, true, None, vec![], false)), "new_look");
        assert!(decide_room_app(&bare, false, Some("send it again".into()), vec![], false).is_ok());

        // paused while it waits: it still does, and stays off after the word
        let waits = pause_room_app(&sent, true).unwrap();
        assert_eq!(room_app_waits(&waits), Some(RoomAppState::Review));
        for (approve, then) in [(true, RoomAppState::Published), (false, RoomAppState::Testing)] {
            let decided = decide_room_app(&waits, approve, None, vec![], false).unwrap();
            assert_eq!((decided.state, room_app_waits(&decided)), (RoomAppState::Paused, None));
            assert_eq!(pause_room_app(&decided, false).unwrap().state, then);
        }
        let stopped = stop_room_app(&waits, true, Some("asks for passwords".into())).unwrap();
        assert_eq!((room_app_waits(&stopped), error(decide_room_app(&stopped, true, None, vec![], false))), (None, "state".into()));

        // the owner's pause keeps where it was
        let off = pause_room_app(&live, true).unwrap();
        assert_eq!((off.state, off.paused_from), (RoomAppState::Paused, Some(RoomAppState::Published)));
        assert_eq!(pause_room_app(&off, true).unwrap(), off);
        assert_eq!(pause_room_app(&off, false).unwrap().state, RoomAppState::Published);
        assert_eq!(pause_room_app(&live, false).unwrap(), live);
        assert_eq!(error(pause_room_app(&proved(RoomAppState::Draft), true)), "state");
        // another address while it is paused: not back to everybody
        let mut d = data();
        d.mappings[0].target = "https://draw.birds.org/new".into();
        assert_eq!(pause_room_app(&change(Some(&off), &d).unwrap(), false).unwrap().state, RoomAppState::Testing);

        // the platform's stop: over every other state, and not the owner's to lift
        for (state, then) in [(&live, RoomAppState::Published), (&off, RoomAppState::Published), (&sent, RoomAppState::Review), (&app, RoomAppState::Testing)] {
            let stopped = stop_room_app(state, true, Some("asks for passwords".into())).unwrap();
            assert_eq!((stopped.state, stopped.stopped), (RoomAppState::Paused, true));
            assert_eq!(error(pause_room_app(&stopped, false)), "NotPrivileged");
            assert_eq!(error(submit_room_app(&stopped, false, 5, &look())), "NotPrivileged");
            assert_eq!(error(stop_room_app(&stopped, true, None)), "state");
            let again = stop_room_app(&stopped, false, None).unwrap();
            assert_eq!((again.state, again.stopped, again.note, again.paused_from), (then, false, None, None));
        }
        assert_eq!(error(stop_room_app(&live, false, None)), "state");
    }

    #[test]
    fn a_new_address_after_the_review_needs_a_new_review() {
        let app = proved(RoomAppState::Published);
        assert_eq!(change(Some(&app), &data()).unwrap().state, RoomAppState::Published);
        // everything on its card is looked at
        let card: [fn(&mut DataRoomApp); 6] = [
            |d| d.colour = Some("#DC6B07".into()),
            |d| d.preview = Some("a file".into()),
            |d| d.kind = Some(RoomAppKind::Puzzle),
            |d| d.tags = vec![RoomAppTag::Party],
            |d| d.min_people = Some(2),
            |d| d.purchases = true,
        ];
        for (n, other) in card.into_iter().enumerate() {
            let mut d = data();
            other(&mut d);
            assert_eq!(change(Some(&app), &d).unwrap().state, RoomAppState::Testing, "{n}");
        }
        // one that was stored before there was a smallest number
        assert_eq!(change(Some(&RoomApp { min_people: 0, ..app.clone() }), &data()).unwrap().state, RoomAppState::Published);
        // how many may play is the owner's own matter
        let mut d = data();
        d.max_people = 4;
        assert_eq!(change(Some(&app), &d).unwrap().state, RoomAppState::Published);
        // what people read and see before they open it is not
        let mut d = data();
        d.description = "New words".into();
        assert_eq!(change(Some(&app), &d).unwrap().state, RoomAppState::Testing);
        let mut d = data();
        d.cover = Some("another".into());
        assert_eq!(change(Some(&app), &d).unwrap().state, RoomAppState::Testing);
        let mut d = data();
        // another folder of the same host
        d.mappings[0].target = "https://draw.birds.org/new".into();
        assert_eq!(change(Some(&app), &d).unwrap().state, RoomAppState::Testing);
        // another host: not even for testers before it is proved
        d.mappings[0].target = "https://other.birds.org".into();
        let changed = change(Some(&app), &d).unwrap();
        assert_eq!(changed.state, RoomAppState::Draft);
        assert_eq!(changed.verified_hosts.len(), 1, "the old host's proof is gone");
        let mut d = data();
        d.permissions = vec![RoomAppPermissionAsk { id: RoomAppPermission::VoiceRead, reason: "Shows who talks".into() }];
        assert_eq!(change(Some(&app), &d).unwrap().state, RoomAppState::Testing);
        let mut d = data();
        d.developer = "Someone Else".into();
        assert_eq!(change(Some(&proved(RoomAppState::Review)), &d).unwrap().state, RoomAppState::Testing);
    }

    #[test]
    fn a_pause_is_no_way_round_the_review() {
        let mut app = proved(RoomAppState::Paused);
        app.paused_from = Some(RoomAppState::Published);
        let mut d = data();
        assert_eq!(change(Some(&app), &d).unwrap().paused_from, Some(RoomAppState::Published));
        d.mappings[0].target = "https://draw.birds.org/new".into();
        let changed = change(Some(&app), &d).unwrap();
        assert_eq!((changed.state, changed.paused_from), (RoomAppState::Paused, Some(RoomAppState::Testing)));
        let mut d2 = data();
        d2.cover = Some("another".into());
        assert_eq!(change(Some(&app), &d2).unwrap().paused_from, Some(RoomAppState::Testing));
        // stopped by the platform: the owner can not start it again
        app.stopped = true;
        d.state = Some(RoomAppState::Testing);
        assert!(matches!(change(Some(&app), &d).unwrap_err().error_type, ErrorType::NotPrivileged));
        d.state = None;
        assert_eq!(change(Some(&app), &d).unwrap().state, RoomAppState::Paused);
    }

    #[test]
    fn who_may_open_it() {
        let mut bot = Bot { owner: "o".into(), room_app: Some(proved(RoomAppState::Draft)), ..Default::default() };
        bot.room_app.as_mut().unwrap().testers = vec!["t".into()];
        for (state, owner, tester, others) in [
            (RoomAppState::Draft, None, None, None),
            (RoomAppState::Testing, Some(true), Some(true), None),
            (RoomAppState::Review, Some(true), Some(true), None),
            (RoomAppState::Published, Some(false), Some(false), Some(false)),
            (RoomAppState::Paused, None, None, None),
        ] {
            bot.room_app.as_mut().unwrap().state = state;
            assert_eq!([room_app_open_to(&bot, "o"), room_app_open_to(&bot, "t"), room_app_open_to(&bot, "x")], [owner, tester, others], "{state:?}");
        }
    }

    #[test]
    fn age() {
        use AgeBand::*;
        for band in [Unknown, UnderMinimum, Teen, AdultDeclared] {
            assert!(room_app_age_ok(RoomAppAge::All, band, false, false));
            assert_eq!(room_app_age_ok(RoomAppAge::Sixteen, band, false, false), matches!(band, Teen | AdultDeclared));
            assert_eq!(room_app_age_ok(RoomAppAge::Adult, band, true, true), band == AdultDeclared);
            assert!(!room_app_age_ok(RoomAppAge::Adult, band, false, true), "not in an ordinary room");
            assert!(!room_app_age_ok(RoomAppAge::Adult, band, true, false));
        }
    }
}
