use std::collections::HashSet;

use revolt_activity_ticket::{clean_prefix, clean_target, Target};
use revolt_models::v0::{
    AgeBand, DataRoomApp, RoomApp, RoomAppAge, RoomAppMapping, RoomAppPermission, RoomAppPermissionAsk, RoomAppPlace,
    RoomAppState, RoomAppTag,
};
use revolt_result::{create_error, Result};

use crate::Bot;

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
        /// `{user}:{app}`
        #[serde(rename = "_id")]
        pub id: String,
        pub user: String,
        pub app: String,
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
    pub fn key(user: &str, app: &str) -> String {
        format!("{user}:{app}")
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
    create_error!(FailedValidation {
        error: what.to_string()
    })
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
        let target = clean_target(raw, self.local).ok_or_else(|| wrong("target"))?;
        let ours = self.blocked.iter().any(|b| target.host == *b || target.host.ends_with(&format!(".{b}")));
        if ours {
            return Err(wrong("target"));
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
    // chats and private chats come later
    if data.places != [RoomAppPlace::Voice] {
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
        (Some(RoomAppState::Testing), _) => return Err(wrong("unproved_hosts")),
        (Some(_), _) => return Err(wrong("state")),
        (None, state) if other && matches!(state, RoomAppState::Review | RoomAppState::Published) => RoomAppState::Testing,
        (None, state) => state,
    };
    if app.state != RoomAppState::Paused {
        app.paused_from = None;
        if !proved {
            app.state = RoomAppState::Draft;
        }
    }
    Ok(app)
}

/// The next revision, with another state
fn moved(app: &RoomApp, state: RoomAppState) -> RoomApp {
    RoomApp { state, revision: app.revision + 1, ..app.clone() }
}

/// Send the activity in for review. `local`: this host is one computer, where
/// an activity may point at it. The addresses of its rules and of a contact
/// are the bot's own and checked by the caller.
pub fn submit_room_app(app: &RoomApp, local: bool, now: i64) -> Result<RoomApp> {
    match app.state {
        RoomAppState::Review => return Ok(app.clone()),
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
    Ok(RoomApp { note: None, submitted_at: Some(now), ..moved(app, RoomAppState::Review) })
}

/// Its addresses are good enough for everybody
fn ready_for_all(app: &RoomApp, local: bool) -> Result<()> {
    if !unproved_hosts(app).is_empty() {
        return Err(wrong("unproved_hosts"));
    }
    if !local && app.mappings.iter().any(|m| clean_target(&m.target, true).is_none_or(|t| t.is_local())) {
        return Err(wrong("target"));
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
    let state = if unproved_hosts(app).is_empty() { before } else { RoomAppState::Draft };
    RoomApp { paused_from: None, ..moved(app, state) }
}

/// A reviewer's word: published, or back to the owner with a note
pub fn decide_room_app(app: &RoomApp, approve: bool, note: Option<String>, local: bool) -> Result<RoomApp> {
    if app.state != RoomAppState::Review {
        return Err(wrong("state"));
    }
    if approve {
        ready_for_all(app, local)?;
    }
    let state = if approve { RoomAppState::Published } else { RoomAppState::Testing };
    Ok(RoomApp { note, ..moved(app, state) })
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
            app.verified_hosts.push(RoomAppVerifiedHost { host, method: RoomAppProof::Dns, at: 1 });
        }
        app.state = state;
        app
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
        assert_eq!(refused(|d| d.places = vec![RoomAppPlace::Voice, RoomAppPlace::Chat]), "places");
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
        let sent = submit_room_app(&app, false, 5).unwrap();
        assert_eq!((sent.state, sent.submitted_at, sent.revision), (RoomAppState::Review, Some(5), app.revision + 1));
        assert_eq!(submit_room_app(&sent, false, 9).unwrap(), sent, "twice is once");
        for state in [RoomAppState::Draft, RoomAppState::Published, RoomAppState::Paused] {
            assert_eq!(error(submit_room_app(&proved(state), false, 5)), "state");
        }
        assert_eq!(error(submit_room_app(&RoomApp { verified_hosts: vec![], ..app.clone() }, false, 5)), "unproved_hosts");
        assert_eq!(error(submit_room_app(&RoomApp { description: "".into(), ..app.clone() }, false, 5)), "description");
        assert_eq!(error(submit_room_app(&RoomApp { kind: None, ..app.clone() }, false, 5)), "kind");
        let mut home = app.clone();
        home.mappings[0].target = "http://localhost:3000".into();
        assert_eq!(error(submit_room_app(&home, false, 5)), "target");
        assert!(submit_room_app(&home, true, 5).is_ok(), "all on one computer");

        // the reviewer
        let live = decide_room_app(&sent, true, None, false).unwrap();
        assert_eq!(live.state, RoomAppState::Published);
        let back = decide_room_app(&sent, false, Some("no sound".into()), false).unwrap();
        assert_eq!((back.state, back.note.as_deref()), (RoomAppState::Testing, Some("no sound")));
        assert_eq!(submit_room_app(&back, false, 6).unwrap().note, None);
        assert_eq!(error(decide_room_app(&live, true, None, false)), "state");
        assert_eq!(error(decide_room_app(&app, true, None, false)), "state", "never without being sent in");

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
            assert_eq!(error(submit_room_app(&stopped, false, 5)), "NotPrivileged");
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
