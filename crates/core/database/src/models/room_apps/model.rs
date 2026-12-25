use std::collections::HashSet;

use revolt_activity_ticket::{clean_prefix, clean_target, Target};
use revolt_models::v0::{
    AgeBand, DataRoomApp, RoomApp, RoomAppAge, RoomAppMapping, RoomAppPermission, RoomAppPermissionAsk, RoomAppPlace,
    RoomAppState,
};
use revolt_result::{create_error, Result};

use crate::Bot;

pub const ROOM_APP_MAX_MAPPINGS: usize = 10;
pub const ROOM_APP_MAX_TESTERS: usize = 10;
pub const ROOM_APP_MAX_PEOPLE: i32 = 99;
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

fn wrong(what: &str) -> revolt_result::Error {
    create_error!(FailedValidation {
        error: what.to_string()
    })
}

/// One line of plain text: no control characters and none that turn the
/// direction of the text around it
fn line(text: &str, max: usize, what: &str) -> Result<String> {
    let text = text.trim();
    let hidden = |c: char| c.is_control() || matches!(c, '\u{200b}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{feff}');
    if text.chars().count() > max || text.chars().any(hidden) {
        return Err(wrong(what));
    }
    Ok(text.to_owned())
}

fn twice<T: std::hash::Hash + Eq>(items: impl IntoIterator<Item = T>) -> bool {
    let mut seen = HashSet::new();
    !items.into_iter().all(|item| seen.insert(item))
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
        revision: old.revision + 1,
    };
    // a proof goes with the address it was made for
    let targets: Vec<String> = app.mappings.iter().map(|m| &m.target).chain(&app.test_target).filter_map(|t| clean_target(t, true)).map(|t| t.host).collect();
    app.verified_hosts.retain(|v| targets.contains(&v.host));

    // what a reviewer decided about is not what it is any more
    let other = app.mappings != old.mappings || app.permissions != old.permissions || app.age != old.age || app.developer != old.developer;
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
    use revolt_models::v0::{RoomAppPlatform, RoomAppProof, RoomAppVerifiedHost};
    use revolt_result::ErrorType;

    fn data() -> DataRoomApp {
        DataRoomApp {
            state: None,
            developer: "Bird Games".into(),
            description: "Draw together".into(),
            cover: None,
            max_people: 8,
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
            age: Default::default(),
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
    fn a_new_address_after_the_review_needs_a_new_review() {
        let app = proved(RoomAppState::Published);
        // words may change
        let mut d = data();
        d.description = "New words".into();
        assert_eq!(change(Some(&app), &d).unwrap().state, RoomAppState::Published);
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
