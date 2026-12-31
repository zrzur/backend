//! Who may reach whose data, asked of every route the server has.
//!
//! Two communities with the same content, A and B, are built from the lines
//! under `@setup` in `routes.txt`. Then every line under `@routes` is one
//! request, and people who have no business in A send it:
//!
//! - `anon`: nobody is signed in
//! - `stranger`: an account in neither community
//! - `banned`, `removed`: were in A until its owner banned or kicked them
//! - `rival`: the owner of B, with every right there and none in A
//! - `rivalbot`: a bot with Administrator in B
//! - `member`: in A without any right (where the line says a member may not)
//!
//! A request with ids of A must be refused, must change nothing in the
//! database and must not carry a word of A in its answer. `rival` also sends
//! it with every mixture of ids of A and B; there an answer may be positive
//! as long as nothing of A is read, changed or referred to. Last, the same
//! request comes from someone who may do it: a request that is refused for
//! being wrong would prove nothing.
//!
//! A route without a line fails `every_route_is_listed`.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use revolt_database::{Database, ReferenceDb};
use rocket::http::Method;

mod world;
use world::{Ask, World};

/// How a line says who may use its route
#[derive(Clone, Copy, PartialEq, Debug)]
enum Class {
    /// Needs a place in the community the ids belong to
    Scoped,
    /// Works on what belongs to the caller; there is nobody else's id to give
    Own,
    /// Open without signing in, for the reason given
    Public,
    /// Zrzur's own team only: nobody in this test may use it
    Staff,
    /// Another service, known by its key or signature: nobody here either
    Service,
}

#[derive(Clone, Debug)]
struct Line {
    class: Class,
    method: Method,
    /// As Rocket has it, with `<names>` and the query
    route: String,
    /// The path to call, with `{names}` of the world
    path: String,
    query: String,
    body: Option<String>,
    /// Who shows that the request itself is right, and the answer they get
    control: Option<(String, Option<u16>)>,
    /// Whether a member without rights must be refused too
    member_refused: bool,
    /// People this route is open to by design; `why` says so
    open_to: Vec<String>,
    /// Checked for leaks and changes, but an answer of 2xx is fine
    harmless: bool,
    /// Whether a refusal needs a validated MFA ticket not to be the reason
    ticket: bool,
    /// Something of the caller may refer to A, by design; `why` says so
    mixes_open: bool,
    why: String,
    number: usize,
}

const TABLE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/src/isolation/routes.txt");

fn table() -> (Vec<(usize, String)>, Vec<Line>) {
    let text = std::fs::read_to_string(TABLE).expect("routes.txt");
    let (mut setup, mut lines, mut routes) = (vec![], vec![], false);
    for (number, line) in text.lines().enumerate().map(|(n, line)| (n + 1, line.trim())) {
        match line {
            "" => {}
            "@setup" => routes = false,
            "@routes" => routes = true,
            comment if comment.starts_with('#') => {}
            line if routes => lines.push(parse(number, line)),
            line => setup.push((number, line.to_string())),
        }
    }
    (setup, lines)
}

/// The name a path parameter has in the world, unless the line says otherwise
fn usual_name(route: &str, name: &str) -> String {
    let first = route.split('/').nth(1).unwrap_or_default();
    match (first, name) {
        ("servers", "target" | "server_id" | "server") => "server",
        ("channels", "target" | "channel_id") => "channel",
        ("channels", "group_id") => "group",
        ("users", "target") => "member",
        ("bots" | "applications", "target" | "bot_id" | "application_id") => "bot",
        ("teams", "target") => "team",
        ("invites", "target") => "invite",
        (_, "server_id") => "server",
        (_, "application_id") => "bot",
        (_, "msg") => "message",
        (_, "role_id") => "role",
        (_, "user_id" | "member_id" | "attendee") => "member",
        (_, "emoji_id") => "emoji",
        (_, "sound_id") => "sound",
        (_, "sticker_id") => "sticker",
        (_, "category_id") => "category",
        (_, "webhook_id") => "webhook",
        (_, "command_id") => "command",
        (_, "m") => "match",
        (_, other) => other,
    }
    .to_string()
}

fn parse(number: usize, line: &str) -> Line {
    let mut fields = line.split(" | ");
    let head = fields.next().unwrap();
    let mut words = head.split_whitespace();
    let class = match words.next().unwrap() {
        "scoped" => Class::Scoped,
        "own" => Class::Own,
        "public" => Class::Public,
        "staff" => Class::Staff,
        "service" => Class::Service,
        other => panic!("routes.txt:{number}: no class {other}"),
    };
    let method = words.next().unwrap().parse().expect("a method");
    let route = words.next().unwrap().to_string();
    let mut line = Line {
        class,
        method,
        path: String::new(),
        query: String::new(),
        body: None,
        control: (class == Class::Scoped).then(|| ("owner".to_string(), None)),
        member_refused: false,
        open_to: vec![],
        harmless: false,
        ticket: false,
        mixes_open: false,
        why: String::new(),
        number,
        route,
    };
    let mut names = HashMap::new();
    for field in fields {
        let (key, value) = field.split_once(':').unwrap_or((field, ""));
        let value = value.trim();
        match key.trim() {
            "p" => names.extend(value.split_whitespace().map(|pair| pair.split_once('=').expect("name=value"))),
            "q" => line.query = value.to_string(),
            "b" => line.body = Some(value.to_string()),
            "c" if value == "none" => line.control = None,
            "c" => {
                let (who, status) = value.split_once(' ').unwrap_or((value, ""));
                line.control = Some((who.to_string(), status.parse().ok()));
            }
            "member" => line.member_refused = true,
            "open" => line.open_to = value.split_whitespace().map(str::to_string).collect(),
            "harmless" => line.harmless = true,
            "ticket" => line.ticket = true,
            "mixes" => line.mixes_open = true,
            "why" => line.why = value.to_string(),
            other => panic!("routes.txt:{number}: no field {other}"),
        }
    }
    let path = line.route.split('?').next().unwrap();
    line.path = path
        .split('/')
        .map(|part| match part.strip_prefix('<').and_then(|part| part.strip_suffix('>')) {
            Some(name) => match names.get(name) {
                // `=text` is that text, for parameters that are no id
                Some(value) if value.starts_with('=') => value[1..].to_string(),
                Some(value) => format!("{{{value}}}"),
                None => format!("{{{}}}", usual_name(&line.route, name)),
            },
            None => part.to_string(),
        })
        .collect::<Vec<_>>()
        .join("/");
    if line.class == Class::Public || !line.open_to.is_empty() || line.harmless || line.mixes_open {
        assert!(!line.why.is_empty(), "routes.txt:{number}: say why");
    }
    line
}

/// The `{names}` a text asks of the world, each once
fn names_in(text: &str, names: &mut Vec<String>) {
    let mut rest = text;
    while let Some(start) = rest.find('{') {
        rest = &rest[start + 1..];
        let end = rest.find(|c: char| !c.is_ascii_lowercase() && !c.is_ascii_digit() && c != '_').unwrap_or(rest.len());
        if end > 0 && rest[end..].starts_with('}') && !names.iter().any(|name| *name == rest[..end]) {
            names.push(rest[..end].to_string());
        }
    }
}

fn fill(text: &str, value: impl Fn(&str) -> String) -> String {
    let mut names = vec![];
    names_in(text, &mut names);
    names.iter().fold(text.to_string(), |text, name| text.replace(&format!("{{{name}}}"), &value(name)))
}

struct Answer {
    status: u16,
    text: String,
}

/// What one request did, in words, if it was more than it may do
struct Judge {
    base: BTreeSet<String>,
    /// The records of `base` that belong to A or name something of A
    of_a: BTreeSet<String>,
    ids_of_a: Vec<String>,
}

impl Judge {
    fn names_a(&self, record: &str) -> bool {
        record.contains(world::MARK_A) || self.ids_of_a.iter().any(|id| record.contains(id.as_str()))
    }

    /// The first differences between what there was and what there is
    fn differences(before: &BTreeSet<String>, after: &BTreeSet<String>) -> Vec<String> {
        let short = |sign: &str, record: &String| format!("{sign} {}", record.chars().take(260).collect::<String>());
        before
            .difference(after)
            .map(|record| short("-", record))
            .chain(after.difference(before).map(|record| short("+", record)))
            .take(4)
            .collect()
    }

    /// `strict`: refused, nothing changed at all. Otherwise only A counts.
    fn problems(&self, answer: &Answer, after: &BTreeSet<String>, strict: bool) -> Vec<String> {
        let mut problems = vec![];
        if strict && !(400..500).contains(&answer.status) {
            problems.push(format!("answered {} {}", answer.status, answer.text.chars().take(200).collect::<String>()));
        }
        // the tests have no mail server
        if !strict && answer.status >= 500 && !answer.text.contains("\"EmailFailed\"") {
            problems.push(format!("failed {} {}", answer.status, answer.text.chars().take(200).collect::<String>()));
        }
        if answer.text.to_lowercase().contains(world::MARK_A) {
            let at = answer.text.to_lowercase().find(world::MARK_A).unwrap();
            let from = answer.text.char_indices().map(|(i, _)| i).filter(|i| *i + 60 >= at).next().unwrap_or(0);
            problems.push(format!("shows A ({}): …{}", answer.status, answer.text[from..].chars().take(140).collect::<String>()));
        }
        if strict {
            if *after != self.base {
                problems.push(format!("changed {:?}", Self::differences(&self.base, after)));
            }
        } else if *after != self.base {
            let now: BTreeSet<String> = after.iter().filter(|record| self.names_a(record)).cloned().collect();
            if now != self.of_a {
                problems.push(format!("changed A {:?}", Self::differences(&self.of_a, &now)));
            }
        }
        problems
    }
}

impl World {
    /// The request of a line, each name taken from the side `side_of` says
    async fn send(&self, line: &Line, actor: &str, side_of: &impl Fn(&str) -> char) -> Answer {
        let value = |name: &str| self.value(side_of(name), name);
        let mut uri = fill(&line.path, |name| world::encode(&value(name)));
        if !line.query.is_empty() {
            uri = format!("{uri}?{}", fill(&line.query, |name| world::encode(&value(name))));
        }
        let body = line.body.as_ref().map(|body| fill(body, value));
        self.request(Ask { actor, method: line.method, uri: &uri, body, ticket: line.ticket }).await
    }

    /// Whether people without a session are turned away for having none (a
    /// wrong password or code is refused with the same status)
    fn wants_session(answer: &Answer) -> bool {
        answer.status == 401 && !["InvalidCredentials", "InvalidToken", "InvalidSignature", "DisallowedContactSupport"].iter().any(|e| answer.text.contains(e))
    }

    async fn check(&self, line: &Line, judge: &Judge, kept: &ReferenceDb, found: &mut Vec<String>) {
        let Database::Reference(db) = &self.harness.db else { unreachable!() };
        let mut names = vec![];
        for text in [&line.path, &line.query, line.body.as_ref().unwrap_or(&String::new())] {
            names_in(text, &mut names);
        }
        names.retain(|name| !world::is_common(name));
        if let Some(name) = names.iter().find(|name| !self.a.contains_key(*name)) {
            found.push(format!("TABLE {} {}: nothing called {name}", line.method, line.route));
            return;
        }
        let what = format!("{} {} ({}, line {})", line.method, line.route, line.path, line.number);
        let look = async || -> BTreeSet<String> { records(db).await };

        let mut people = vec!["anon", "stranger", "banned", "removed", "rival", "rivalbot"];
        if line.class == Class::Staff || line.class == Class::Service {
            people.extend(["owner", "member"]);
        } else if line.member_refused {
            people.push("member");
        }
        let mut refusals = vec![];
        for person in people {
            if line.open_to.iter().any(|open| open == person) {
                continue;
            }
            let answer = self.send(line, person, &|_| 'a').await;
            let after = look().await;
            let strict = match line.class {
                Class::Public => false,
                Class::Own => person == "anon",
                Class::Scoped => !line.harmless,
                Class::Staff | Class::Service => true,
            };
            if line.class == Class::Public && person == "anon" && Self::wants_session(&answer) {
                found.push(format!("TABLE {what}: not open without signing in: {}", answer.text));
            }
            // refused for its shape before anybody asked who sent it
            if matches!(line.class, Class::Staff | Class::Service) && person != "anon"
                && matches!(answer.status, 400 | 422)
                && !answer.text.contains("\"IsBot\"")
            {
                found.push(format!("SHAPE {what} as {person}: {} {}", answer.status, answer.text.chars().take(200).collect::<String>()));
            }
            for problem in judge.problems(&answer, &after, strict) {
                // the reason of a public route is that everybody may read it
                if line.class == Class::Public && problem.starts_with("shows A") {
                    continue;
                }
                if line.mixes_open && !strict && problem.starts_with("changed A") {
                    continue;
                }
                found.push(format!("HOLE {what} as {person}: {problem}"));
            }
            if after != judge.base {
                db.put_back(kept).await;
            }
            if line.class == Class::Scoped && !line.harmless {
                refusals.push((person, answer));
            }
        }

        // every mixture of ids but all of A (above) and all of B (their own)
        if names.len() > 1 && matches!(line.class, Class::Scoped | Class::Own) && !line.mixes_open {
            assert!(names.len() <= 7, "{what}: too many names to mix");
            for mixture in 1..(1u32 << names.len()) - 1 {
                let side_of = |name: &str| {
                    let at = names.iter().position(|n| n == name).unwrap_or(0);
                    if mixture & (1 << at) != 0 { 'a' } else { 'b' }
                };
                for person in ["rival", "rivalbot"] {
                    let answer = self.send(line, person, &side_of).await;
                    let after = look().await;
                    let of_a: Vec<_> = names.iter().filter(|name| side_of(name) == 'a').collect();
                    for problem in judge.problems(&answer, &after, false) {
                        found.push(format!("HOLE {what} as {person}, of A only {of_a:?}: {problem}"));
                    }
                    if after != judge.base {
                        db.put_back(kept).await;
                    }
                }
            }
        }

        if let Some((person, status)) = &line.control {
            let answer = self.send(line, person, &|_| 'a').await;
            let right = match status {
                Some(status) => answer.status == *status,
                None => (200..300).contains(&answer.status),
            };
            if !right {
                found.push(format!(
                    "CONTROL {what} as {person}: {} {}",
                    answer.status,
                    answer.text.chars().take(300).collect::<String>()
                ));
            }
            // refused as the one who may is: for the request, not for who sent it
            if !(200..300).contains(&answer.status) && answer.status != 404 {
                for (person, refusal) in &refusals {
                    if refusal.status == answer.status && kind(&refusal.text) == kind(&answer.text) {
                        found.push(format!("UNPROVEN {what} as {person}: {} {}", refusal.status, refusal.text));
                    }
                }
            }
            db.put_back(kept).await;
        }
    }
}

/// The `type` of an error, with what it says about the reason
fn kind(text: &str) -> String {
    let json: serde_json::Value = serde_json::from_str(text).unwrap_or_default();
    format!("{} {} {} {}", json["type"], json["reason"], json["permission"], json["error"])
}

/// The records a request answers for. Left out: MFA tickets, which come with
/// the requests that need one, and the two counters written a while after a
/// message or a join, by a task of the server and not by who is asking.
async fn records(db: &ReferenceDb) -> BTreeSet<String> {
    let late = ["tickets: ", "channel_unreads: ", "server_insights: "];
    db.records().await.into_iter().filter(|record| !late.iter().any(|name| record.starts_with(name))).collect()
}

/// Wait until the tasks the setup started have written what they write
async fn settled(db: &ReferenceDb) {
    let (mut last, mut quiet) = (records(db).await, 0);
    for _ in 0..60 {
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        let now = records(db).await;
        quiet = if now == last { quiet + 1 } else { 0 };
        last = now;
        if quiet == 6 {
            return;
        }
    }
    panic!("the setup never comes to rest");
}

/// The table in parts, so that several processes share it
async fn part(number: usize) {
    if std::env::var("TEST_DB").as_deref() == Ok("MONGODB") {
        return; // compares the whole database after each request: in memory only
    }
    let (setup, lines) = table();
    let world = World::build(&setup).await;
    let Database::Reference(db) = &world.harness.db else { return };
    settled(db).await;
    let kept = db.deep_copy().await;
    let base = records(db).await;
    let mut judge = Judge { base, of_a: BTreeSet::new(), ids_of_a: world.ids('a') };
    judge.of_a = judge.base.iter().filter(|record| judge.names_a(record)).cloned().collect();
    assert!(judge.of_a.len() > 30, "A is nearly empty");

    let only = std::env::var("ISOLATION_ONLY").ok();
    let (mut found, mut asked) = (vec![], 0);
    for (at, line) in lines.iter().enumerate() {
        if at % PARTS != number || only.as_ref().is_some_and(|only| !line.route.contains(only.as_str())) {
            continue;
        }
        asked += 1;
        world.check(line, &judge, &kept, &mut found).await;
    }
    println!("MATRIX part {number}: {asked} lines, {} requests, {} findings", world.sent(), found.len());
    for line in &found {
        println!("{line}");
    }
    assert!(found.is_empty(), "{} findings, first: {}", found.len(), found[0]);
}

const PARTS: usize = 8;

macro_rules! parts {
    ($($name:ident $number:literal),*) => {$(
        #[rocket::async_test]
        async fn $name() {
            part($number).await;
        }
    )*};
}
parts!(routes_1 0, routes_2 1, routes_3 2, routes_4 3, routes_5 4, routes_6 5, routes_7 6, routes_8 7);

/// A new route needs a line that says who may use it
#[rocket::async_test]
async fn every_route_is_listed() {
    let harness = world::harness().await;
    let mounted: BTreeSet<String> = harness
        .client
        .rocket()
        .routes()
        .filter(|route| route.method != Method::Options)
        .map(|route| format!("{} {}", route.method, route.uri))
        .collect();
    if let Ok(dir) = std::env::var("ISOLATION_DUMP") {
        std::fs::write(format!("{dir}/routes.txt"), mounted.iter().cloned().collect::<Vec<_>>().join("\n")).ok();
        let api = harness.client.get("/openapi.json").dispatch().await.into_string().await;
        std::fs::write(format!("{dir}/openapi.json"), api.unwrap_or_default()).ok();
    }
    let listed: BTreeSet<String> =
        table().1.iter().map(|line| format!("{} {}", line.method, line.route)).collect();
    let missing: Vec<_> = mounted.difference(&listed).collect();
    let gone: Vec<_> = listed.difference(&mounted).collect();
    let classes = table().1.iter().fold(BTreeMap::<String, usize>::new(), |mut count, line| {
        *count.entry(format!("{:?}", line.class)).or_default() += 1;
        count
    });
    println!("MATRIX {} routes, {} lines {classes:?}", mounted.len(), table().1.len());
    assert!(
        missing.is_empty() && gone.is_empty(),
        "add a line to src/isolation/routes.txt for {missing:#?}\nno longer mounted: {gone:#?}"
    );
}

/// The alarm itself: a request that does change and show A is noticed
#[rocket::async_test]
async fn a_hole_is_noticed() {
    if std::env::var("TEST_DB").as_deref() == Ok("MONGODB") {
        return;
    }
    let world = World::build(&table().0).await;
    let Database::Reference(db) = &world.harness.db else { return };
    let base = db.records().await;
    let mut judge = Judge { base, of_a: BTreeSet::new(), ids_of_a: world.ids('a') };
    judge.of_a = judge.base.iter().filter(|record| judge.names_a(record)).cloned().collect();
    let line = parse(1, "scoped PATCH /servers/<target> | b: {\"description\":\"new\"}");
    let answer = world.send(&line, "owner", &|_| 'a').await;
    let problems = judge.problems(&answer, &db.records().await, false);
    assert!(problems.iter().any(|p| p.starts_with("shows A")), "{} {problems:?}", answer.text);
    assert!(problems.iter().any(|p| p.starts_with("changed A")), "{problems:?}");
}

#[test]
fn names_are_found_and_filled() {
    let mut names = vec![];
    names_in(r#"{"a":{"b":"{server}"},"c":"{role}{server}"}"#, &mut names);
    assert_eq!(names, ["server", "role"]);
    assert_eq!(fill("/x/{server}/{role}", str::to_uppercase), "/x/SERVER/ROLE");
}
