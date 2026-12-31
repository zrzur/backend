//! Tournaments: switching them on, who may do what, registration and its
//! rules, waitlist, check-in, reports and disputes, no-shows, every format
//! played to a champion, Discover, profiles, Wings levels and the
//! commentary room. Runs on REFERENCE and MONGODB (TEST_DB).

use iso8601_timestamp::{Duration, Timestamp};
use revolt_config::overwrite_config;
use revolt_database::{Channel, Member, Server, Session, User};
use revolt_models::v0;
use revolt_permissions::{calculate_channel_permissions, ChannelPermission, OverrideField};
use rocket::http::{ContentType, Header, Method, Status};
use serde_json::{json, Value};

use crate::util::test::TestHarness;

struct T {
    harness: TestHarness,
    owner: User,
    owner_session: Session,
    server: Server,
}

struct Person {
    user: User,
    session: Session,
}

impl T {
    /// A server with tournaments switched on by its owner
    async fn new() -> T {
        T::with(|_| {}).await
    }

    async fn with(more: impl FnOnce(&mut revolt_config::Settings) + Send + 'static) -> T {
        overwrite_config(move |config| more(config)).await;
        let harness = TestHarness::new().await;
        let (_, owner_session, owner) = harness.new_user().await;
        let (server, _) = harness.new_server(&owner).await;
        Member::create(&harness.db, &server, &owner, None)
            .await
            .expect("owner");
        let t = T {
            harness,
            owner,
            owner_session,
            server,
        };
        let (status, body) = t
            .owner_call(
                Method::Patch,
                &format!("/servers/{}", t.server.id),
                Some(json!({ "tournaments": { "enabled": true } })),
            )
            .await;
        assert_eq!(status, Status::Ok, "{body}");
        t
    }

    async fn person(&self) -> Person {
        let (_, session, user) = self.harness.new_user().await;
        let server = self.harness.db.fetch_server(&self.server.id).await.unwrap();
        Member::create(&self.harness.db, &server, &user, None)
            .await
            .expect("member");
        Person { user, session }
    }

    async fn outsider(&self) -> Person {
        let (_, session, user) = self.harness.new_user().await;
        Person { user, session }
    }

    async fn call(
        &self,
        method: Method,
        path: &str,
        session: &Session,
        body: Option<Value>,
    ) -> (Status, Value) {
        let client = &self.harness.client;
        let request = match method {
            Method::Get => client.get(path.to_string()),
            Method::Post => client.post(path.to_string()),
            Method::Put => client.put(path.to_string()),
            Method::Patch => client.patch(path.to_string()),
            Method::Delete => client.delete(path.to_string()),
            other => panic!("unused method {other}"),
        }
        .header(Header::new("x-session-token", session.token.clone()))
        .header(ContentType::JSON);
        let request = match body {
            Some(body) => request.body(body.to_string()),
            None => request,
        };
        let response = request.dispatch().await;
        let status = response.status();
        let text = response.into_string().await.unwrap_or_default();
        (status, serde_json::from_str(&text).unwrap_or(Value::Null))
    }

    async fn owner_call(&self, method: Method, path: &str, body: Option<Value>) -> (Status, Value) {
        self.call(method, path, &self.owner_session, body).await
    }

    fn path(&self, rest: &str) -> String {
        format!("/servers/{}/tournaments{rest}", self.server.id)
    }

    /// A tournament (a draft); `extra` overrides the defaults
    async fn create(&self, extra: Value) -> String {
        let (status, body) = self
            .owner_call(Method::Post, &self.path(""), Some(body(extra)))
            .await;
        assert_eq!(status, Status::Ok, "{body}");
        assert_eq!(body["tournament"]["status"], "Draft");
        body["tournament"]["_id"].as_str().unwrap().to_string()
    }

    async fn step(&self, id: &str, to: &str) -> Value {
        let (status, body) = self
            .owner_call(
                Method::Post,
                &self.path(&format!("/{id}/state")),
                Some(json!({ "to": to })),
            )
            .await;
        assert_eq!(status, Status::Ok, "{to}: {body}");
        body
    }

    /// A tournament open for registration
    async fn open(&self, extra: Value) -> String {
        let id = self.create(extra).await;
        self.step(&id, "open").await;
        id
    }

    async fn register(&self, id: &str, p: &Person, body: Value) -> (Status, Value) {
        self.call(
            Method::Post,
            &self.path(&format!("/{id}/register")),
            &p.session,
            Some(body),
        )
        .await
    }

    async fn registered(&self, id: &str, p: &Person) -> Value {
        let (status, body) = self.register(id, p, json!({})).await;
        assert_eq!(status, Status::Ok, "{body}");
        body
    }

    /// The caller's own entry, as the tournament view shows it
    async fn registered_entry(&self, id: &str, p: &Person) -> Value {
        let (status, view) = self
            .call(Method::Get, &self.path(&format!("/{id}")), &p.session, None)
            .await;
        assert_eq!(status, Status::Ok, "{view}");
        view["entry"].clone()
    }

    async fn matches(&self, id: &str) -> Vec<Value> {
        let (status, body) = self
            .owner_call(Method::Get, &self.path(&format!("/{id}/matches")), None)
            .await;
        assert_eq!(status, Status::Ok, "{body}");
        body["matches"].as_array().unwrap().clone()
    }

    async fn tournament(&self, id: &str) -> Value {
        let (status, body) = self
            .owner_call(Method::Get, &self.path(&format!("/{id}")), None)
            .await;
        assert_eq!(status, Status::Ok, "{body}");
        body["tournament"].clone()
    }

    async fn grant(&self, user: &str, permissions: u64) {
        let role = self
            .harness
            .new_role(
                &self.server,
                1,
                Some(OverrideField {
                    a: permissions as i64,
                    d: 0,
                }),
            )
            .await;
        let mut member = self
            .harness
            .db
            .fetch_member(&self.server.id, user)
            .await
            .unwrap();
        member
            .update(
                &self.harness.db,
                revolt_database::PartialMember {
                    roles: Some(vec![role.id.clone()]),
                    ..Default::default()
                },
                vec![],
            )
            .await
            .unwrap();
    }

    /// Resolve every ready match for side A (or `pick`) until none is ready
    async fn play_out(&self, id: &str) {
        for _ in 0..200 {
            let ready: Vec<Value> = self
                .matches(id)
                .await
                .into_iter()
                .filter(|m| m["status"] == "Ready")
                .collect();
            if ready.is_empty() {
                return;
            }
            for m in ready {
                // the wins the series needs
                let need = m["best_of"].as_u64().unwrap_or(1) / 2 + 1;
                let (status, body) = self
                    .owner_call(
                        Method::Post,
                        &self.path(&format!(
                            "/{id}/matches/{}/resolve",
                            m["_id"].as_str().unwrap()
                        )),
                        Some(json!({
                            "score_a": need, "score_b": 0,
                            "winner": m["a"], "reason": "played"
                        })),
                    )
                    .await;
                assert_eq!(status, Status::Ok, "{body}");
            }
        }
        panic!("no end");
    }
}

/// Join a commentary room as the voice route does: checked, and once in, a
/// commentator's broadcast starts
async fn join_room(
    db: &revolt_database::Database,
    room: &str,
    user: &revolt_database::User,
    others: &[String],
    counts: Option<revolt_database::CommentaryCounts>,
) -> revolt_result::Result<revolt_database::CommentaryJoin> {
    let join = revolt_database::check_commentary_listener(db, room, user, others, counts).await?;
    revolt_database::commentary_joined(db, &join).await;
    Ok(join)
}

/// What is in every commentary room, for the instance caps
fn counts(listeners: usize, viewers: usize) -> Option<revolt_database::CommentaryCounts> {
    Some(revolt_database::CommentaryCounts { listeners, viewers })
}

fn at(minutes: i64) -> Value {
    serde_json::to_value(Timestamp::now_utc() + Duration::minutes(minutes)).unwrap()
}

fn body(extra: Value) -> Value {
    let mut base = json!({
        "name": "Spring Cup",
        "game_name": "Chess",
        "format": "SingleElimination",
        "max_participants": 8,
        "registration_opens_at": at(0),
        "registration_closes_at": at(60),
        "starts_at": at(120),
        "best_of": { "default": 1 },
    });
    if let (Some(base), Some(extra)) = (base.as_object_mut(), extra.as_object()) {
        for (key, value) in extra {
            base.insert(key.clone(), value.clone());
        }
    }
    base
}

#[rocket::async_test]
async fn off_until_switched_on_and_switching_needs_manage_server() {
    overwrite_config(|_| {}).await;
    let harness = TestHarness::new().await;
    let (_, session, owner) = harness.new_user().await;
    let (server, _) = harness.new_server(&owner).await;
    Member::create(&harness.db, &server, &owner, None)
        .await
        .expect("owner");
    let t = T {
        harness,
        owner,
        owner_session: session,
        server,
    };
    let (status, error) = t.owner_call(Method::Get, &t.path(""), None).await;
    assert_eq!(status, Status::Forbidden, "{error}");
    assert_eq!(error["type"], "TournamentsDisabled");

    let p = t.person().await;
    let (status, _) = t
        .call(
            Method::Patch,
            &format!("/servers/{}", t.server.id),
            &p.session,
            Some(json!({ "tournaments": { "enabled": true } })),
        )
        .await;
    assert_eq!(status, Status::Forbidden);

    let (status, server) = t
        .owner_call(
            Method::Patch,
            &format!("/servers/{}", t.server.id),
            Some(json!({ "tournaments": { "enabled": true, "public_by_default": true } })),
        )
        .await;
    assert_eq!(status, Status::Ok, "{server}");
    assert_eq!(server["tournaments"]["enabled"], true);
    let (status, list) = t.owner_call(Method::Get, &t.path(""), None).await;
    assert_eq!(status, Status::Ok);
    assert_eq!(list, json!([]));

    // a default the server does not have is refused
    let (status, error) = t
        .owner_call(
            Method::Patch,
            &format!("/servers/{}", t.server.id),
            Some(json!({ "tournaments": { "enabled": true, "announce_channel": "01NOPE" } })),
        )
        .await;
    assert_eq!(status, Status::BadRequest, "{error}");
}

#[rocket::async_test]
async fn the_instance_switch_turns_everything_off() {
    overwrite_config(|c| c.features.tournaments.enabled = false).await;
    let harness = TestHarness::new().await;
    let (_, owner_session, owner) = harness.new_user().await;
    let (server, _) = harness.new_server(&owner).await;
    Member::create(&harness.db, &server, &owner, None)
        .await
        .unwrap();
    // switched on in the server, off on the instance
    harness
        .db
        .update_server(
            &server.id,
            &revolt_database::PartialServer {
                tournaments: Some(v0::ServerTournaments {
                    enabled: true,
                    ..Default::default()
                }),
                ..Default::default()
            },
            vec![],
        )
        .await
        .unwrap();
    let t = T {
        harness,
        owner,
        owner_session,
        server,
    };
    let (status, error) = t.owner_call(Method::Get, &t.path(""), None).await;
    assert_eq!(status, Status::Forbidden);
    assert_eq!(error["type"], "TournamentsDisabled");
}

#[rocket::async_test]
async fn organisers_need_manage_tournaments_and_drafts_are_theirs() {
    let t = T::new().await;
    let p = t.person().await;
    let (status, error) = t
        .call(Method::Post, &t.path(""), &p.session, Some(body(json!({}))))
        .await;
    assert_eq!(status, Status::Forbidden);
    assert_eq!(error["permission"], "ManageTournaments");

    let id = t.create(json!({})).await;
    // a draft is not there for members
    let (status, _) = t
        .call(Method::Get, &t.path(&format!("/{id}")), &p.session, None)
        .await;
    assert_eq!(status, Status::NotFound);

    assert_eq!(ChannelPermission::ManageTournaments as u64, 1 << 51);
    assert_eq!(
        *revolt_permissions::DEFAULT_PERMISSION_SERVER
            & ChannelPermission::ManageTournaments as u64,
        0,
        "not a default"
    );
    t.grant(&p.user.id, ChannelPermission::ManageTournaments as u64)
        .await;
    let (status, view) = t
        .call(Method::Get, &t.path(&format!("/{id}")), &p.session, None)
        .await;
    assert_eq!(status, Status::Ok, "{view}");
    assert_eq!(view["organiser"], true);

    // the log has the creation
    let (status, log) = t
        .owner_call(Method::Get, &t.path(&format!("/{id}/log")), None)
        .await;
    assert_eq!(status, Status::Ok);
    assert_eq!(log[0]["action"], "Create");
}

#[rocket::async_test]
async fn texts_times_and_enums_are_checked() {
    let t = T::new().await;
    for (extra, field) in [
        (json!({ "name": "" }), "name"),
        (json!({ "name": "x".repeat(65) }), "name"),
        (json!({ "rules": "x".repeat(4001) }), "rules"),
        (json!({ "prize": "x".repeat(201) }), "prize"),
        (json!({ "registration_closes_at": at(500) }), "order"),
        (json!({ "checkin_minutes": 3 }), "checkin"),
        (json!({ "best_of": { "default": 2 } }), "best_of"),
        (json!({ "format": "GroupsKnockout" }), "groups"),
        (json!({ "max_participants": 1 }), "size"),
        (json!({ "team_size": 11 }), "team"),
        (json!({ "format": "Swiss" }), "format"),
        (json!({ "region": "Mars" }), "region"),
        (
            json!({ "starts_at": at(-60), "registration_closes_at": at(-70), "registration_opens_at": at(-80) }),
            "past",
        ),
    ] {
        let (status, error) = t
            .owner_call(Method::Post, &t.path(""), Some(body(extra)))
            .await;
        assert!(
            status == Status::BadRequest || status == Status::UnprocessableEntity,
            "{field}: {status} {error}"
        );
    }
}

#[rocket::async_test]
async fn solo_registration_fills_places_then_the_waitlist_moves_up() {
    let t = T::new().await;
    let id = t
        .open(json!({ "max_participants": 2, "participant_role": null }))
        .await;
    let (a, b, c) = (t.person().await, t.person().await, t.person().await);
    assert_eq!(t.registered(&id, &a).await["status"], "Registered");
    assert_eq!(t.registered(&id, &b).await["status"], "Registered");
    let waiting = t.registered(&id, &c).await;
    assert_eq!(waiting["status"], "Waitlisted");

    // one entry per person
    let (status, error) = t.register(&id, &a, json!({})).await;
    assert_eq!(status, Status::Conflict);
    assert_eq!(error["reason"], "already_registered");

    let (status, _) = t
        .call(
            Method::Delete,
            &t.path(&format!("/{id}/register")),
            &a.session,
            None,
        )
        .await;
    assert_eq!(status, Status::NoContent);
    let (_, view) = t
        .call(Method::Get, &t.path(&format!("/{id}")), &c.session, None)
        .await;
    assert_eq!(view["entry"]["status"], "Registered", "{view}");
    assert_eq!(view["registered"], 2);
    assert_eq!(view["waitlisted"], 0);
    let (_, log) = t
        .owner_call(Method::Get, &t.path(&format!("/{id}/log")), None)
        .await;
    assert!(log
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["action"] == "Promote"));
}

#[rocket::async_test]
async fn eligibility_rules_hold() {
    let t = T::new().await;
    // members only, on Discover: outsiders see it but may not enter
    let id = t
        .open(json!({ "public": true, "eligibility": { "members_only": true } }))
        .await;
    let outsider = t.outsider().await;
    let (status, error) = t.register(&id, &outsider, json!({})).await;
    assert_eq!(status, Status::Forbidden, "{error}");
    assert_eq!(error["reason"], "members_only");

    // open to all: an outsider registers
    let open = t.open(json!({ "public": true })).await;
    assert_eq!(t.registered(&open, &outsider).await["status"], "Registered");

    // a new account is too young
    let young = t
        .open(json!({ "eligibility": { "min_account_age_days": 30 } }))
        .await;
    let p = t.person().await;
    let (status, error) = t.register(&young, &p, json!({})).await;
    assert_eq!(status, Status::Forbidden);
    assert_eq!(error["reason"], "account_age");

    // approval: pending until an organiser approves
    let approval = t
        .open(json!({ "eligibility": { "approval_required": true } }))
        .await;
    let entry = t.registered(&approval, &p).await;
    assert_eq!(entry["status"], "Pending");
    let pid = entry["_id"].as_str().unwrap();
    let (status, _) = t
        .call(
            Method::Post,
            &t.path(&format!("/{approval}/participants/{pid}/approve")),
            &p.session,
            None,
        )
        .await;
    assert_eq!(status, Status::Forbidden, "only organisers approve");
    let (status, approved) = t
        .owner_call(
            Method::Post,
            &t.path(&format!("/{approval}/participants/{pid}/approve")),
            None,
        )
        .await;
    assert_eq!(status, Status::Ok, "{approved}");
    assert_eq!(approved["status"], "Registered");

    // a draft takes nobody
    let draft = t.create(json!({})).await;
    let (status, _) = t.register(&draft, &p, json!({})).await;
    assert_eq!(status, Status::NotFound);
}

/// A Zrzur team (proposal 0008) led by `captain`, at home on a server of
/// their own, with `others` put straight in under their roles;
/// its id
async fn zrzur_team(t: &T, captain: &Person, others: &[(&Person, v0::TeamRole)]) -> String {
    let code: String = TestHarness::rand_string()
        .to_uppercase()
        .chars()
        .filter(|c| c.is_ascii_uppercase())
        .take(4)
        .collect();
    // a team belongs to a server its captain owns (owner, 2026-12-10), one
    // team per server: the captain's own server, not the tournament's
    let (home, _) = t.harness.new_server(&captain.user).await;
    let (status, team) = t
        .call(
            Method::Post,
            "/teams",
            &captain.session,
            Some(json!({ "name": format!("Team {code}"), "tag": code, "server": home.id })),
        )
        .await;
    assert_eq!(status, Status::Ok, "{team}");
    let team = team["_id"].as_str().unwrap().to_string();
    for (person, role) in others {
        t.harness
            .db
            .save_team_membership(&revolt_database::TeamMembership::new(
                &team,
                &person.user.id,
                role.clone(),
            ))
            .await
            .unwrap();
    }
    t.harness.db.refresh_team_member_count(&team).await.unwrap();
    team
}

#[rocket::async_test]
async fn a_zrzur_team_registers_through_its_captain_or_a_co_captain() {
    let t = T::new().await;
    let id = t.open(json!({ "team_size": 2 })).await;
    let (captain, co, mate, sub, spare) = (
        t.person().await,
        t.person().await,
        t.person().await,
        t.person().await,
        t.person().await,
    );
    let stranger = t.person().await;
    let team = zrzur_team(
        &t,
        &captain,
        &[
            (&co, v0::TeamRole::CoCaptain),
            (&mate, v0::TeamRole::Member),
            (&sub, v0::TeamRole::Member),
            (&spare, v0::TeamRole::Member),
        ],
    )
    .await;

    // a plain member does not register the team
    let (status, error) = t
        .register(&id, &mate, json!({ "team": team, "roster": [mate.user.id, sub.user.id] }))
        .await;
    assert_eq!(status, Status::Forbidden, "{error}");
    assert_eq!(error["type"], "TeamRoleRequired");
    // a roster with someone outside the team
    let (status, error) = t
        .register(&id, &captain, json!({ "team": team, "roster": [captain.user.id, stranger.user.id] }))
        .await;
    assert_eq!(status, Status::Conflict, "{error}");
    assert_eq!(error["reason"], "not_member");
    // `team_size` players, the caller among them
    let (status, error) = t
        .register(&id, &captain, json!({ "team": team, "roster": [captain.user.id] }))
        .await;
    assert_eq!(status, Status::BadRequest, "{error}");
    assert_eq!(error["field"], "roster");
    let (status, error) = t
        .register(&id, &captain, json!({ "team": team, "roster": [mate.user.id, sub.user.id] }))
        .await;
    assert_eq!(status, Status::BadRequest, "{error}");
    assert_eq!(error["reason"], "without_you");
    // a roster needs a team
    let (status, _) = t
        .register(&id, &captain, json!({ "team_name": "X", "roster": [captain.user.id, mate.user.id] }))
        .await;
    assert_eq!(status, Status::BadRequest);

    // the captain registers: the entry carries the team, the others accept
    let (status, entry) = t
        .register(
            &id,
            &captain,
            json!({ "team": team, "roster": [captain.user.id, mate.user.id], "subs": [sub.user.id] }),
        )
        .await;
    assert_eq!(status, Status::Ok, "{entry}");
    let stored = t.harness.db.fetch_team(&team).await.unwrap();
    assert_eq!(entry["team"], team.as_str());
    assert_eq!(entry["name"], stored.name.as_str());
    assert_eq!(entry["team_tag"], stored.tag.as_str());
    assert_eq!(entry["status"], "Pending", "not complete until the mate accepts");
    assert_eq!(entry["invited"], json!([mate.user.id]));
    assert_eq!(entry["invited_substitutes"], json!([sub.user.id]));
    let pid = entry["_id"].as_str().unwrap().to_string();

    // one entry per team, whoever leads it
    let (status, error) = t
        .register(&id, &co, json!({ "team": team, "roster": [co.user.id, spare.user.id] }))
        .await;
    assert_eq!(status, Status::Conflict, "{error}");
    assert_eq!(error["reason"], "team_registered");

    for p in [&mate, &sub] {
        let (status, body) = t
            .call(
                Method::Post,
                &t.path(&format!("/{id}/teams/{pid}/accept")),
                &p.session,
                None,
            )
            .await;
        assert_eq!(status, Status::Ok, "{body}");
    }
    let view = t.registered_entry(&id, &captain).await;
    assert_eq!(view["status"], "Registered", "{view}");
    assert_eq!(view["substitutes"], json!([sub.user.id]));

    // a co-captain registers the team elsewhere
    let other = t.open(json!({ "team_size": 2 })).await;
    let (status, entry) = t
        .register(&other, &co, json!({ "team": team, "roster": [co.user.id, spare.user.id] }))
        .await;
    assert_eq!(status, Status::Ok, "{entry}");
    assert_eq!(entry["captain"], co.user.id.as_str());
    assert_eq!(entry["team"], team.as_str());
}

#[rocket::async_test]
async fn every_rostered_player_meets_the_rules() {
    let t = T::new().await;
    let id = t
        .open(json!({ "team_size": 2, "eligibility": { "members_only": true } }))
        .await;
    let captain = t.person().await;
    // in the team, not in the server
    let away = t.outsider().await;
    let team = zrzur_team(&t, &captain, &[(&away, v0::TeamRole::Member)]).await;
    let (status, error) = t
        .register(&id, &captain, json!({ "team": team, "roster": [captain.user.id, away.user.id] }))
        .await;
    assert_eq!(status, Status::Forbidden, "{error}");
    assert_eq!(error["type"], "TournamentIneligible");
    assert_eq!(error["reason"], "members_only");
    assert_eq!(error["user"], away.user.id.as_str());
    // as a substitute too
    let mate = t.person().await;
    let team = zrzur_team(
        &t,
        &mate,
        &[(&captain, v0::TeamRole::Member), (&away, v0::TeamRole::Member)],
    )
    .await;
    let (status, error) = t
        .register(
            &id,
            &mate,
            json!({ "team": team, "roster": [mate.user.id, captain.user.id], "subs": [away.user.id] }),
        )
        .await;
    assert_eq!(status, Status::Forbidden, "{error}");
    assert_eq!(error["user"], away.user.id.as_str());
    // nothing was made
    let (_, view) = t
        .call(Method::Get, &t.path(&format!("/{id}")), &mate.session, None)
        .await;
    assert!(view["entry"].is_null(), "{view}");
}

#[rocket::async_test]
async fn the_final_writes_the_team_records_and_the_champions_trophy() {
    let t = T::new().await;
    let id = t.open(json!({ "team_size": 2 })).await;
    let mut teams = vec![];
    for _ in 0..2 {
        let (captain, mate) = (t.person().await, t.person().await);
        let team = zrzur_team(&t, &captain, &[(&mate, v0::TeamRole::Member)]).await;
        let (status, entry) = t
            .register(&id, &captain, json!({ "team": team, "roster": [captain.user.id, mate.user.id] }))
            .await;
        assert_eq!(status, Status::Ok, "{entry}");
        let pid = entry["_id"].as_str().unwrap().to_string();
        let (status, body) = t
            .call(
                Method::Post,
                &t.path(&format!("/{id}/teams/{pid}/accept")),
                &mate.session,
                None,
            )
            .await;
        assert_eq!(status, Status::Ok, "{body}");
        teams.push((team, pid));
    }
    // a typed-name team plays alongside them and gets no record
    let (captain, mate) = (t.person().await, t.person().await);
    let (status, entry) = t
        .register(&id, &captain, json!({ "team_name": "Walk-ins" }))
        .await;
    assert_eq!(status, Status::Ok, "{entry}");
    assert!(entry["team"].is_null());
    let pid = entry["_id"].as_str().unwrap();
    t.call(Method::Post, &t.path(&format!("/{id}/teams/{pid}/invite")), &captain.session, Some(json!({ "user": mate.user.id }))).await;
    let (status, body) = t
        .call(Method::Post, &t.path(&format!("/{id}/teams/{pid}/accept")), &mate.session, None)
        .await;
    assert_eq!(status, Status::Ok, "{body}");

    t.step(&id, "start").await;
    t.play_out(&id).await;
    let tournament = t.tournament(&id).await;
    assert_eq!(tournament["status"], "Finished", "{tournament}");
    let champion = tournament["champion"].as_str().unwrap().to_string();
    let matches = t.matches(&id).await;

    for (team, pid) in &teams {
        let stored = t.harness.db.fetch_team(team).await.unwrap();
        assert_eq!(stored.record.tournaments, 1, "{team}");
        // what the bracket says this entry won and lost (byes left out)
        let (mut won, mut lost) = (0, 0);
        for m in &matches {
            let (Some(a), Some(b)) = (m["a"].as_str(), m["b"].as_str()) else { continue };
            if (a != pid && b != pid) || m["result"]["decided"] == "Bye" || m["result"].is_null() {
                continue;
            }
            if m["result"]["winner"] == pid.as_str() {
                won += 1;
            } else {
                lost += 1;
            }
        }
        assert_eq!((stored.record.matches_won, stored.record.matches_lost), (won, lost), "{team}");
        if pid == &champion {
            assert_eq!(stored.record.wins, 1);
            assert_eq!(stored.trophies.len(), 1);
            let trophy = &stored.trophies[0];
            assert_eq!(trophy.tournament, id);
            assert_eq!(trophy.tournament_name, "Spring Cup");
            assert_eq!(trophy.server, t.server.id);
            assert_eq!(trophy.placed, 1);
        } else {
            assert_eq!(stored.record.wins, 0);
            assert!(stored.trophies.is_empty());
        }
    }
}

#[rocket::async_test]
async fn a_team_takes_a_place_once_complete() {
    let t = T::new().await;
    let id = t.open(json!({ "team_size": 2 })).await;
    let (captain, mate, other) = (t.person().await, t.person().await, t.person().await);
    let (status, _) = t.register(&id, &captain, json!({})).await;
    assert_eq!(status, Status::BadRequest, "a team needs a name");
    // the first try made no entry
    let (status, team) = t
        .register(&id, &captain, json!({ "team_name": "Falcons" }))
        .await;
    assert_eq!(status, Status::Ok, "{team}");
    assert_eq!(team["status"], "Pending", "not complete yet");
    let pid = team["_id"].as_str().unwrap().to_string();

    // only the captain invites
    let (status, _) = t
        .call(
            Method::Post,
            &t.path(&format!("/{id}/teams/{pid}/invite")),
            &other.session,
            Some(json!({ "user": other.user.id })),
        )
        .await;
    assert_eq!(status, Status::Conflict);
    let (status, body) = t
        .call(
            Method::Post,
            &t.path(&format!("/{id}/teams/{pid}/invite")),
            &captain.session,
            Some(json!({ "user": mate.user.id })),
        )
        .await;
    assert_eq!(status, Status::Ok, "{body}");
    // someone not invited cannot join
    let (status, _) = t
        .call(
            Method::Post,
            &t.path(&format!("/{id}/teams/{pid}/accept")),
            &other.session,
            None,
        )
        .await;
    assert_eq!(status, Status::Conflict);
    let (status, body) = t
        .call(
            Method::Post,
            &t.path(&format!("/{id}/teams/{pid}/accept")),
            &mate.session,
            None,
        )
        .await;
    assert_eq!(status, Status::Ok, "{body}");
    assert_eq!(body["status"], "Registered");
    assert_eq!(body["members"].as_array().unwrap().len(), 2);

    // leaving makes it incomplete again
    let (status, _) = t
        .call(
            Method::Post,
            &t.path(&format!("/{id}/teams/{pid}/leave")),
            &mate.session,
            None,
        )
        .await;
    assert_eq!(status, Status::NoContent);
    let (_, view) = t
        .call(
            Method::Get,
            &t.path(&format!("/{id}")),
            &captain.session,
            None,
        )
        .await;
    assert_eq!(view["entry"]["status"], "Pending");
}

#[rocket::async_test]
async fn pending_invitations_are_capped_and_can_be_withdrawn() {
    let t = T::new().await;
    let id = t.open(json!({ "team_size": 2 })).await;
    let captain = t.person().await;
    let (status, team) = t
        .register(&id, &captain, json!({ "team_name": "Falcons" }))
        .await;
    assert_eq!(status, Status::Ok, "{team}");
    let pid = team["_id"].as_str().unwrap().to_string();
    let invite_path = t.path(&format!("/{id}/teams/{pid}/invite"));
    // one free place: three pending invitations at most
    let mut invited = vec![];
    for _ in 0..3 {
        let p = t.person().await;
        let (status, body) = t
            .call(
                Method::Post,
                &invite_path,
                &captain.session,
                Some(json!({ "user": p.user.id })),
            )
            .await;
        assert_eq!(status, Status::Ok, "{body}");
        invited.push(p);
    }
    let extra = t.person().await;
    let (status, error) = t
        .call(
            Method::Post,
            &invite_path,
            &captain.session,
            Some(json!({ "user": extra.user.id })),
        )
        .await;
    assert_eq!(status, Status::Conflict, "{error}");
    assert_eq!(error["reason"], "too_many_invites");

    let withdraw = |user: &str| t.path(&format!("/{id}/teams/{pid}/invites/{user}"));
    // someone else cannot withdraw an invitation
    let (status, _) = t
        .call(Method::Delete, &withdraw(&invited[0].user.id), &extra.session, None)
        .await;
    assert_eq!(status, Status::Conflict);
    // the captain withdraws one, the invited person declines another
    let (status, _) = t
        .call(Method::Delete, &withdraw(&invited[0].user.id), &captain.session, None)
        .await;
    assert_eq!(status, Status::NoContent);
    let (status, _) = t
        .call(
            Method::Delete,
            &withdraw(&invited[1].user.id),
            &invited[1].session,
            None,
        )
        .await;
    assert_eq!(status, Status::NoContent);
    let (status, _) = t
        .call(Method::Delete, &withdraw(&invited[1].user.id), &captain.session, None)
        .await;
    assert_eq!(status, Status::NotFound);
    // a withdrawn invitation cannot be accepted; the one left still can
    let accept = t.path(&format!("/{id}/teams/{pid}/accept"));
    let (status, _) = t
        .call(Method::Post, &accept, &invited[0].session, None)
        .await;
    assert_eq!(status, Status::Conflict);
    let (status, body) = t
        .call(Method::Post, &accept, &invited[2].session, None)
        .await;
    assert_eq!(status, Status::Ok, "{body}");
    assert_eq!(body["status"], "Registered");
    // and room for a new invitation again
    let (status, body) = t
        .call(
            Method::Post,
            &invite_path,
            &captain.session,
            Some(json!({ "user": extra.user.id })),
        )
        .await;
    assert_eq!(status, Status::Conflict, "the team is full: {body}");
    assert_eq!(body["reason"], "team_full");
}

#[rocket::async_test]
async fn check_in_drops_the_absent_and_promotes_the_waitlist() {
    let t = T::new().await;
    let id = t
        .open(json!({ "max_participants": 2, "checkin_minutes": 10 }))
        .await;
    let (a, b, c) = (t.person().await, t.person().await, t.person().await);
    t.registered(&id, &a).await;
    t.registered(&id, &b).await;
    assert_eq!(t.registered(&id, &c).await["status"], "Waitlisted");

    let (status, _) = t
        .call(
            Method::Post,
            &t.path(&format!("/{id}/checkin")),
            &a.session,
            None,
        )
        .await;
    assert_eq!(status, Status::Conflict, "not check-in time yet");
    t.step(&id, "checkin").await;
    for p in [&a, &c] {
        let (status, body) = t
            .call(
                Method::Post,
                &t.path(&format!("/{id}/checkin")),
                &p.session,
                None,
            )
            .await;
        assert_eq!(status, Status::Ok, "{body}");
    }
    let started = t.step(&id, "start").await;
    assert_eq!(started["tournament"]["status"], "Running");

    let (_, view) = t
        .call(Method::Get, &t.path(&format!("/{id}")), &b.session, None)
        .await;
    assert_eq!(view["entry"]["status"], "Withdrawn", "missed the check-in");
    let (_, view) = t
        .call(Method::Get, &t.path(&format!("/{id}")), &c.session, None)
        .await;
    assert_eq!(view["entry"]["status"], "Registered", "moved up");
    let matches = t.matches(&id).await;
    assert_eq!(matches.len(), 1);
    assert_eq!(matches[0]["status"], "Ready");
}

/// Two players, started; returns their entries
async fn duel(t: &T) -> (String, Person, Person, Value) {
    let id = t.open(json!({})).await;
    let (a, b) = (t.person().await, t.person().await);
    t.registered(&id, &a).await;
    t.registered(&id, &b).await;
    t.step(&id, "start").await;
    let m = t.matches(&id).await.remove(0);
    (id, a, b, m)
}

fn report_path(t: &T, id: &str, m: &Value) -> String {
    t.path(&format!(
        "/{id}/matches/{}/report",
        m["_id"].as_str().unwrap()
    ))
}

#[rocket::async_test]
async fn the_same_report_from_both_sides_decides_and_crowns() {
    let t = T::new().await;
    let (id, a, b, m) = duel(&t).await;
    let (status, error) = t
        .call(
            Method::Post,
            &report_path(&t, &id, &m),
            &a.session,
            Some(json!({ "score_a": 1, "score_b": 1 })),
        )
        .await;
    assert_eq!(status, Status::BadRequest, "no draw: {error}");
    for p in [&a, &b] {
        let (status, body) = t
            .call(
                Method::Post,
                &report_path(&t, &id, &m),
                &p.session,
                Some(json!({ "score_a": 0, "score_b": 1 })),
            )
            .await;
        assert_eq!(status, Status::Ok, "{body}");
    }
    let m = t.matches(&id).await.remove(0);
    assert_eq!(m["status"], "Done");
    assert_eq!(m["result"]["decided"], "Agreed");
    let tournament = t.tournament(&id).await;
    assert_eq!(tournament["status"], "Finished");
    assert_eq!(tournament["champion"], m["b"]);
}

#[rocket::async_test]
async fn different_reports_go_to_a_referee() {
    let t = T::new().await;
    let (id, a, b, m) = duel(&t).await;
    t.call(
        Method::Post,
        &report_path(&t, &id, &m),
        &a.session,
        Some(json!({ "score_a": 1, "score_b": 0 })),
    )
    .await;
    t.call(
        Method::Post,
        &report_path(&t, &id, &m),
        &b.session,
        Some(json!({ "score_a": 0, "score_b": 1 })),
    )
    .await;
    let m = t.matches(&id).await.remove(0);
    assert_eq!(m["status"], "Disputed");

    let resolve = t.path(&format!(
        "/{id}/matches/{}/resolve",
        m["_id"].as_str().unwrap()
    ));
    let decision = json!({ "score_a": 1, "score_b": 0, "winner": m["a"], "reason": "screenshot" });
    // a player is no referee
    let (status, _) = t
        .call(Method::Post, &resolve, &a.session, Some(decision.clone()))
        .await;
    assert_eq!(status, Status::Forbidden);
    // a named referee is
    let referee = t.person().await;
    let (status, body) = t
        .owner_call(
            Method::Put,
            &t.path(&format!("/{id}/referees")),
            Some(json!({ "referees": [referee.user.id] })),
        )
        .await;
    assert_eq!(status, Status::Ok, "{body}");
    let (status, body) = t
        .call(Method::Post, &resolve, &referee.session, Some(decision))
        .await;
    assert_eq!(status, Status::Ok, "{body}");
    assert_eq!(body["result"]["decided"], "Referee");
    let (_, log) = t
        .owner_call(Method::Get, &t.path(&format!("/{id}/log")), None)
        .await;
    let resolved = log
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["action"] == "Resolve")
        .unwrap();
    assert_eq!(resolved["reason"], "screenshot");
    assert_eq!(resolved["actor"], referee.user.id.as_str());
}

#[rocket::async_test]
async fn a_side_not_ready_in_time_loses() {
    let t = T::new().await;
    let (id, a, _b, m) = duel(&t).await;
    let mid = m["_id"].as_str().unwrap().to_string();
    let (status, body) = t
        .call(
            Method::Post,
            &t.path(&format!("/{id}/matches/{mid}/ready")),
            &a.session,
            None,
        )
        .await;
    assert_eq!(status, Status::Ok, "{body}");
    assert_eq!(
        body["ready_a"].as_bool().unwrap() || body["ready_b"].as_bool().unwrap(),
        true
    );

    // as crond sees it once the wait is over
    let later = Timestamp::now_utc() + Duration::minutes(11);
    let report = revolt_database::run_tournament_pass(&t.harness.db, later)
        .await
        .unwrap();
    assert_eq!(report.no_shows, 1, "{report:?}");
    let m = t.matches(&id).await.remove(0);
    assert_eq!(m["result"]["decided"], "NoShow");
    let tournament = t.tournament(&id).await;
    assert_eq!(tournament["status"], "Finished");
}

#[rocket::async_test]
async fn nobody_showing_up_goes_to_the_referees() {
    let t = T::new().await;
    let (id, _a, _b, _m) = duel(&t).await;
    let later = Timestamp::now_utc() + Duration::minutes(11);
    let report = revolt_database::run_tournament_pass(&t.harness.db, later)
        .await
        .unwrap();
    assert_eq!(report.disputed, 1, "{report:?}");
    assert_eq!(t.matches(&id).await[0]["status"], "Disputed");
}

#[rocket::async_test]
async fn a_match_played_with_no_result_goes_to_the_referees() {
    let t = T::new().await;
    let (id, a, b, m) = duel(&t).await;
    let mid = m["_id"].as_str().unwrap().to_string();
    for side in [&a, &b] {
        let (status, body) = t
            .call(
                Method::Post,
                &t.path(&format!("/{id}/matches/{mid}/ready")),
                &side.session,
                None,
            )
            .await;
        assert_eq!(status, Status::Ok, "{body}");
    }
    assert_eq!(t.matches(&id).await[0]["status"], "Running");

    // under the limit it is still being played
    let soon = Timestamp::now_utc() + Duration::hours(2);
    let report = revolt_database::run_tournament_pass(&t.harness.db, soon)
        .await
        .unwrap();
    assert_eq!(report.disputed, 0, "{report:?}");
    assert_eq!(t.matches(&id).await[0]["status"], "Running");

    // no result after three hours: a referee decides, nobody loses
    let later = Timestamp::now_utc() + Duration::hours(3) + Duration::minutes(1);
    let report = revolt_database::run_tournament_pass(&t.harness.db, later)
        .await
        .unwrap();
    assert_eq!(report.disputed, 1, "{report:?}");
    let m = t.matches(&id).await.remove(0);
    assert_eq!(m["status"], "Disputed");
    assert!(m["result"].is_null(), "{m}");
    let (_, log) = t
        .owner_call(Method::Get, &t.path(&format!("/{id}/log")), None)
        .await;
    assert!(log
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["action"] == "NoShow" && e["reason"] == "no_result"));
}

#[rocket::async_test]
async fn disqualifying_gives_the_match_to_the_other_side() {
    let t = T::new().await;
    let (id, a, _b, m) = duel(&t).await;
    let (_, view) = t
        .call(Method::Get, &t.path(&format!("/{id}")), &a.session, None)
        .await;
    let pid = view["entry"]["_id"].as_str().unwrap();
    let (status, _) = t
        .owner_call(
            Method::Post,
            &t.path(&format!("/{id}/participants/{pid}/disqualify")),
            Some(json!({ "reason": "" })),
        )
        .await;
    assert!(status == Status::BadRequest || status == Status::UnprocessableEntity);
    let (status, body) = t
        .owner_call(
            Method::Post,
            &t.path(&format!("/{id}/participants/{pid}/disqualify")),
            Some(json!({ "reason": "cheating" })),
        )
        .await;
    assert_eq!(status, Status::Ok, "{body}");
    assert_eq!(body["dq_reason"], "cheating");
    let done = t.matches(&id).await.remove(0);
    assert_eq!(done["_id"], m["_id"]);
    assert_eq!(done["result"]["decided"], "Disqualified");
    assert_ne!(done["result"]["winner"].as_str(), Some(pid));
}

async fn play_format(format: &str, players: usize, extra: Value) {
    let t = T::new().await;
    let mut settings = json!({ "format": format, "max_participants": 16 });
    for (k, v) in extra.as_object().unwrap() {
        settings[k] = v.clone();
    }
    let id = t.open(settings).await;
    for _ in 0..players {
        let p = t.person().await;
        t.registered(&id, &p).await;
    }
    t.step(&id, "start").await;
    t.play_out(&id).await;
    let tournament = t.tournament(&id).await;
    assert_eq!(tournament["status"], "Finished", "{format}: {tournament}");
    assert!(tournament["champion"].is_string());
    let (_, entries) = t
        .owner_call(
            Method::Get,
            &t.path(&format!("/{id}/participants?status=Eliminated")),
            None,
        )
        .await;
    assert_eq!(entries.as_array().unwrap().len(), players - 1, "{format}");
}

#[rocket::async_test]
async fn single_elimination_plays_to_a_champion() {
    play_format("SingleElimination", 5, json!({})).await;
}

#[rocket::async_test]
async fn double_elimination_plays_to_a_champion() {
    play_format(
        "DoubleElimination",
        6,
        json!({ "best_of": { "default": 1, "final": 3 } }),
    )
    .await;
}

#[rocket::async_test]
async fn round_robin_plays_to_a_champion() {
    play_format("RoundRobin", 5, json!({})).await;
}

#[rocket::async_test]
async fn groups_then_knockout_play_to_a_champion() {
    play_format(
        "GroupsKnockout",
        8,
        json!({ "groups": { "count": 2, "advance": 2 } }),
    )
    .await;
}

#[rocket::async_test]
async fn discover_lists_public_tournaments_and_counts_them() {
    let t = T::new().await;
    let (status, before) = t
        .owner_call(Method::Get, "/discover/tournaments/summary", None)
        .await;
    assert_eq!(status, Status::Ok, "{before}");
    let public = t.open(json!({ "public": true })).await;
    let _private = t.open(json!({ "public": false })).await;
    let (_, summary) = t
        .owner_call(Method::Get, "/discover/tournaments/summary", None)
        .await;
    assert_eq!(
        summary["open_registration"].as_u64().unwrap(),
        before["open_registration"].as_u64().unwrap() + 1
    );
    let (status, list) = t
        .owner_call(Method::Get, "/discover/tournaments?game=chess", None)
        .await;
    assert_eq!(status, Status::Ok, "{list}");
    let ids: Vec<&str> = list["tournaments"]
        .as_array()
        .unwrap()
        .iter()
        .map(|card| card["tournament"]["_id"].as_str().unwrap())
        .collect();
    assert!(ids.contains(&public.as_str()));
    assert_eq!(ids.len(), 1);
    assert!(list.get("next").is_none(), "one page: {list}");

    let (a, b) = (t.person().await, t.person().await);
    t.registered(&public, &a).await;
    t.registered(&public, &b).await;
    t.step(&public, "start").await;
    // running, but no match in play yet: not live
    let (_, started) = t
        .owner_call(Method::Get, "/discover/tournaments/summary", None)
        .await;
    assert_eq!(started["live_now"], before["live_now"]);
    let card_in_play = |list: &Value| {
        list["tournaments"]
            .as_array()
            .unwrap()
            .iter()
            .find(|card| card["tournament"]["_id"] == public.as_str())
            .map(|card| card["in_play"].as_bool().unwrap())
    };
    let (_, list) = t
        .owner_call(Method::Get, "/discover/tournaments?game=chess", None)
        .await;
    assert_eq!(card_in_play(&list), Some(false), "{list}");

    // both sides ready: the match is in play, the tournament is live
    let mid = t.matches(&public).await[0]["_id"]
        .as_str()
        .unwrap()
        .to_string();
    for side in [&a, &b] {
        let (status, body) = t
            .call(
                Method::Post,
                &t.path(&format!("/{public}/matches/{mid}/ready")),
                &side.session,
                None,
            )
            .await;
        assert_eq!(status, Status::Ok, "{body}");
    }
    let (_, live) = t
        .owner_call(Method::Get, "/discover/tournaments/summary", None)
        .await;
    assert_eq!(
        live["live_now"].as_u64().unwrap(),
        before["live_now"].as_u64().unwrap() + 1
    );
    let (_, list) = t
        .owner_call(Method::Get, "/discover/tournaments?game=chess", None)
        .await;
    assert_eq!(card_in_play(&list), Some(true), "{list}");

    // switched off: cancelled, gone from Discover
    let (status, _) = t
        .owner_call(
            Method::Patch,
            &format!("/servers/{}", t.server.id),
            Some(json!({ "tournaments": { "enabled": false } })),
        )
        .await;
    assert_eq!(status, Status::Ok);
    let (_, after) = t
        .owner_call(Method::Get, "/discover/tournaments/summary", None)
        .await;
    assert_eq!(after["live_now"], before["live_now"]);
    let found = t.harness.db.fetch_tournament(&public).await.unwrap();
    assert_eq!(found.status, v0::TournamentStatus::Cancelled);
    let log = t
        .harness
        .db
        .fetch_tournament_log(&public, None, 50)
        .await
        .unwrap();
    assert!(log
        .iter()
        .any(|e| e.action == v0::TournamentLogAction::Cancel
            && e.reason.as_deref() == Some("tournaments_turned_off")));
}

#[rocket::async_test]
async fn a_profile_shows_entries_and_trophies_as_its_privacy_allows() {
    let t = T::new().await;
    let (id, a, b, m) = duel(&t).await;
    for p in [&a, &b] {
        t.call(
            Method::Post,
            &report_path(&t, &id, &m),
            &p.session,
            Some(json!({ "score_a": 1, "score_b": 0 })),
        )
        .await;
    }
    let champion = t.tournament(&id).await["champion"]
        .as_str()
        .unwrap()
        .to_string();
    let entry = t
        .harness
        .db
        .fetch_tournament_participant(&champion)
        .await
        .unwrap();
    let winner = if entry.members.contains(&a.user.id) {
        &a
    } else {
        &b
    };
    let (status, profile) = t
        .call(
            Method::Get,
            &format!("/users/{}/tournaments", winner.user.id),
            &b.session,
            None,
        )
        .await;
    assert_eq!(status, Status::Ok, "{profile}");
    assert_eq!(profile["entries"].as_array().unwrap().len(), 1);
    assert_eq!(profile["trophies"].as_array().unwrap().len(), 1);

    // shown to friends only: others see nothing
    let (status, _) = t
        .call(
            Method::Patch,
            "/users/@me/privacy",
            &winner.session,
            Some(json!({ "profile": "Friends" })),
        )
        .await;
    if status == Status::Ok {
        let other = if winner.user.id == a.user.id { &b } else { &a };
        let (_, hidden) = t
            .call(
                Method::Get,
                &format!("/users/{}/tournaments", winner.user.id),
                &other.session,
                None,
            )
            .await;
        assert_eq!(hidden["entries"], json!([]));
    }
}

/// A server on the free level, with the store open
async fn free_server() -> T {
    T::with(|c| {
        c.features.billing.enabled = true;
        c.features.billing.test_mode = true;
        c.features.billing.provider.name = String::new();
    })
    .await
}

#[rocket::async_test]
async fn free_servers_are_held_to_the_free_limits() {
    let t = free_server().await;
    let (_, perks) = t
        .owner_call(
            Method::Get,
            &format!("/servers/{}/perks", t.server.id),
            None,
        )
        .await;
    assert_eq!(perks["level"], 0, "{perks}");
    assert_eq!(perks["limits"]["tournament_participants"], 16, "{perks}");

    for (extra, feature) in [
        (
            json!({ "format": "DoubleElimination" }),
            "tournament_formats",
        ),
        (json!({ "max_participants": 32 }), "tournament_participants"),
        (json!({ "team_size": 6 }), "tournament_team_size"),
    ] {
        let (status, error) = t
            .owner_call(Method::Post, &t.path(""), Some(body(extra)))
            .await;
        assert_eq!(status, Status::Forbidden, "{feature}: {error}");
        assert_eq!(error["type"], "LevelRequired");
        assert_eq!(error["level"], 3);
        assert_eq!(error["feature"], feature);
    }
    t.create(json!({})).await;
    let (status, error) = t
        .owner_call(Method::Post, &t.path(""), Some(body(json!({}))))
        .await;
    assert_eq!(status, Status::Forbidden, "one at a time: {error}");
    assert_eq!(error["feature"], "tournaments_active");

    // at level 3 the same are fine
    t.harness
        .db
        .update_server(
            &t.server.id,
            &revolt_database::PartialServer {
                supercharge: Some(v0::ServerSupercharge {
                    count: 14,
                    level: 3,
                    perks: vec![],
                }),
                ..Default::default()
            },
            vec![],
        )
        .await
        .unwrap();
    let (_, perks) = t
        .owner_call(
            Method::Get,
            &format!("/servers/{}/perks", t.server.id),
            None,
        )
        .await;
    assert_eq!(perks["level"], 3, "{perks}");
    t.create(json!({ "format": "DoubleElimination", "max_participants": 32, "team_size": 6 }))
        .await;
}

#[rocket::async_test]
async fn with_the_store_closed_everyone_has_level_three() {
    let t = T::new().await;
    let (_, perks) = t
        .owner_call(
            Method::Get,
            &format!("/servers/{}/perks", t.server.id),
            None,
        )
        .await;
    assert_eq!(perks["level"], 3, "{perks}");
    assert_eq!(perks["limits"]["tournament_match_rooms"], true, "{perks}");
    t.create(json!({ "format": "GroupsKnockout", "groups": { "count": 2, "advance": 1 }, "max_participants": 64 })).await;
}

#[rocket::async_test]
async fn match_rooms_are_private_to_the_sides() {
    let t = T::new().await;
    let (id, a, _b, _) = duel(&t).await;
    let m = t.matches(&id).await.remove(0);
    let room = m["text_channel"].as_str().expect("a room").to_string();
    let channel: Channel = t.harness.db.fetch_channel(&room).await.unwrap();
    let outsider = t.person().await;
    let mut query = revolt_database::util::permissions::DatabasePermissionQuery::new(
        &t.harness.db,
        &outsider.user,
    )
    .channel(&channel);
    assert!(!calculate_channel_permissions(&mut query)
        .await
        .has_channel_permission(ChannelPermission::ViewChannel));
    let mut query =
        revolt_database::util::permissions::DatabasePermissionQuery::new(&t.harness.db, &a.user)
            .channel(&channel);
    assert!(calculate_channel_permissions(&mut query)
        .await
        .has_channel_permission(ChannelPermission::SendMessage));
    assert!(m["voice_channel"].is_string());
}

#[rocket::async_test]
async fn the_commentary_room_lets_commentators_speak_and_listeners_listen() {
    let t = T::new().await;
    let (c1, c2, c3) = (t.person().await, t.person().await, t.person().await);
    let id = t.open(json!({})).await;
    // at most two commentators
    let (status, _) = t
        .owner_call(
            Method::Patch,
            &t.path(&format!("/{id}")),
            Some(json!({ "commentary": { "enabled": true, "commentators": [c1.user.id, c2.user.id, c3.user.id] } })),
        )
        .await;
    assert!(status == Status::BadRequest || status == Status::UnprocessableEntity);
    let (status, body) = t
        .owner_call(
            Method::Patch,
            &t.path(&format!("/{id}")),
            Some(json!({ "commentary": { "enabled": true, "commentators": [c1.user.id] } })),
        )
        .await;
    assert_eq!(status, Status::Ok, "{body}");
    let (a, b) = (t.person().await, t.person().await);
    t.registered(&id, &a).await;
    t.registered(&id, &b).await;
    t.step(&id, "start").await;

    let tournament = t.harness.db.fetch_tournament(&id).await.unwrap();
    let room = tournament
        .commentary_channel
        .clone()
        .expect("a commentary room");
    let channel = t.harness.db.fetch_channel(&room).await.unwrap();
    let rights = |user: User| {
        let db = t.harness.db.clone();
        let channel = channel.clone();
        async move {
            let mut query =
                revolt_database::util::permissions::DatabasePermissionQuery::new(&db, &user)
                    .channel(&channel);
            calculate_channel_permissions(&mut query).await
        }
    };
    let listener = rights(a.user.clone()).await;
    assert!(listener.has_channel_permission(ChannelPermission::Connect));
    assert!(listener.has_channel_permission(ChannelPermission::Listen));
    assert!(!listener.has_channel_permission(ChannelPermission::Speak));
    assert!(!listener.has_channel_permission(ChannelPermission::Video));
    let commentator = rights(c1.user.clone()).await;
    assert!(commentator.has_channel_permission(ChannelPermission::Speak));
    assert!(
        commentator.has_channel_permission(ChannelPermission::Video),
        "screen share"
    );
    if let Channel::TextChannel { slowmode, .. } = &channel {
        assert_eq!(*slowmode, Some(5));
    }

    // a commentator points it at a match; a player may not
    let m = t.matches(&id).await.remove(0);
    let path = t.path(&format!("/{id}/commentary/match"));
    let (status, _) = t
        .call(
            Method::Post,
            &path,
            &a.session,
            Some(json!({ "match": m["_id"] })),
        )
        .await;
    assert_eq!(status, Status::Forbidden);
    let (status, body) = t
        .call(
            Method::Post,
            &path,
            &c1.session,
            Some(json!({ "match": m["_id"] })),
        )
        .await;
    assert_eq!(status, Status::Ok, "{body}");
    assert_eq!(body["commentary"]["match"], m["_id"]);

    // a listener over the limit is refused; commentators always get in
    let others: Vec<String> = (0..1000).map(|i| format!("listener{i}")).collect();
    let error = join_room(&t.harness.db, &room, &b.user, &others, counts(0, 0))
        .await
        .unwrap_err();
    assert!(matches!(
        error.error_type,
        revolt_result::ErrorType::CommentaryRoomFull { max: 500, .. }
    ));
    join_room(&t.harness.db, &room, &c1.user, &others, counts(0, 0))
        .await
        .unwrap();

    // finished: the room goes an hour later
    t.play_out(&id).await;
    let report = revolt_database::run_tournament_pass(
        &t.harness.db,
        Timestamp::now_utc() + Duration::minutes(61),
    )
    .await
    .unwrap();
    assert!(report.rooms_removed >= 1);
    assert!(t.harness.db.fetch_channel(&room).await.is_err());
    assert!(t
        .harness
        .db
        .fetch_tournament(&id)
        .await
        .unwrap()
        .commentary_channel
        .is_none());
}

#[rocket::async_test]
async fn crond_opens_checks_in_and_starts_on_time() {
    let t = T::new().await;
    let id = t
        .create(
            json!({ "checkin_minutes": 10, "starts_at": at(30), "registration_closes_at": at(15) }),
        )
        .await;
    let db = &t.harness.db;
    let report =
        revolt_database::run_tournament_pass(db, Timestamp::now_utc() + Duration::seconds(5))
            .await
            .unwrap();
    assert_eq!(report.opened, 1);
    let (a, b) = (t.person().await, t.person().await);
    t.registered(&id, &a).await;
    t.registered(&id, &b).await;
    let report =
        revolt_database::run_tournament_pass(db, Timestamp::now_utc() + Duration::minutes(21))
            .await
            .unwrap();
    assert_eq!(report.checkin, 1);
    for p in [&a, &b] {
        t.call(
            Method::Post,
            &t.path(&format!("/{id}/checkin")),
            &p.session,
            None,
        )
        .await;
    }
    let report =
        revolt_database::run_tournament_pass(db, Timestamp::now_utc() + Duration::minutes(31))
            .await
            .unwrap();
    assert_eq!(report.started, 1);
    assert_eq!(t.tournament(&id).await["status"], "Running");

    // too few at the start: cancelled
    let lonely = t
        .create(json!({ "starts_at": at(30), "registration_closes_at": at(15) }))
        .await;
    t.step(&lonely, "open").await;
    let report =
        revolt_database::run_tournament_pass(db, Timestamp::now_utc() + Duration::minutes(31))
            .await
            .unwrap();
    assert_eq!(report.cancelled, 1);
    assert_eq!(t.tournament(&lonely).await["status"], "Cancelled");
}

#[rocket::async_test]
async fn registration_asks_its_questions_and_the_rules() {
    let t = T::new().await;
    // accepting rules needs rules; more than five questions are refused
    let six: Vec<Value> = (0..6)
        .map(|i| json!({ "id": format!("q{i}"), "label": "Q" }))
        .collect();
    let (status, _) = t
        .owner_call(
            Method::Post,
            &t.path(""),
            Some(body(json!({ "questions": six }))),
        )
        .await;
    assert!(status == Status::BadRequest || status == Status::UnprocessableEntity);
    let (status, error) = t
        .owner_call(
            Method::Post,
            &t.path(""),
            Some(body(json!({ "rules_acceptance": true }))),
        )
        .await;
    assert_eq!(status, Status::BadRequest, "{error}");

    let id = t
        .open(json!({
            "rules": "Be kind.",
            "rules_acceptance": true,
            "questions": [
                { "id": "ign", "label": "In-game ID", "required": true },
                { "id": "rank", "label": "Rank" },
            ],
        }))
        .await;
    let p = t.person().await;
    let answers = json!([{ "question": "ign", "value": " Falcon#1 " }]);
    let (status, error) = t.register(&id, &p, json!({ "answers": answers })).await;
    assert_eq!(status, Status::BadRequest, "rules not accepted: {error}");
    assert_eq!(error["field"], "accept_rules");
    let (status, error) = t.register(&id, &p, json!({ "accept_rules": true })).await;
    assert_eq!(
        status,
        Status::BadRequest,
        "required answer missing: {error}"
    );
    let (status, error) = t
        .register(
            &id,
            &p,
            json!({ "accept_rules": true, "answers": [{ "question": "nope", "value": "x" }] }),
        )
        .await;
    assert_eq!(status, Status::BadRequest, "{error}");
    let (status, entry) = t
        .register(&id, &p, json!({ "accept_rules": true, "answers": answers }))
        .await;
    assert_eq!(status, Status::Ok, "{entry}");
    assert_eq!(entry["answers"][0]["value"], "Falcon#1");
    assert!(entry["rules_accepted_at"].is_string());

    // the organiser sees the answers, another member does not
    let other = t.person().await;
    let path = t.path(&format!("/{id}/participants"));
    let (_, seen) = t.owner_call(Method::Get, &path, None).await;
    assert_eq!(seen[0]["answers"][0]["question"], "ign");
    let (_, hidden) = t.call(Method::Get, &path, &other.session, None).await;
    assert!(hidden[0].get("answers").is_none(), "{hidden}");
}

#[rocket::async_test]
async fn captains_ban_maps_in_turn_down_to_the_decider() {
    let t = T::new().await;
    // too few maps for the bans and a best of one
    let (status, error) = t
        .owner_call(
            Method::Post,
            &t.path(""),
            Some(body(
                json!({ "veto": { "maps": ["Dust", "Nuke"], "bans": 2 } }),
            )),
        )
        .await;
    assert_eq!(status, Status::BadRequest, "{error}");

    let id = t
        .open(json!({ "veto": { "maps": ["Dust", "Nuke", "Train"], "bans": 2 } }))
        .await;
    let (a, b) = (t.person().await, t.person().await);
    t.registered(&id, &a).await;
    t.registered(&id, &b).await;
    t.step(&id, "start").await;
    let m = t.matches(&id).await.remove(0);
    let path = t.path(&format!(
        "/{id}/matches/{}/veto",
        m["_id"].as_str().unwrap()
    ));
    // side a starts: find who that is
    let first_id = m["a"].as_str().unwrap();
    let entry = t
        .harness
        .db
        .fetch_tournament_participant(first_id)
        .await
        .unwrap();
    let (first, second) = if entry.captain == a.user.id {
        (&a, &b)
    } else {
        (&b, &a)
    };

    let (status, error) = t
        .call(
            Method::Post,
            &path,
            &second.session,
            Some(json!({ "map": "Dust" })),
        )
        .await;
    assert_eq!(status, Status::Conflict, "{error}");
    assert_eq!(error["reason"], "not_your_turn");
    let (status, error) = t
        .call(
            Method::Post,
            &path,
            &first.session,
            Some(json!({ "map": "Mirage" })),
        )
        .await;
    assert_eq!(status, Status::BadRequest, "{error}");
    let (status, body) = t
        .call(
            Method::Post,
            &path,
            &first.session,
            Some(json!({ "map": "Dust" })),
        )
        .await;
    assert_eq!(status, Status::Ok, "{body}");
    let (status, body) = t
        .call(
            Method::Post,
            &path,
            &second.session,
            Some(json!({ "map": "Train" })),
        )
        .await;
    assert_eq!(status, Status::Ok, "{body}");
    let steps = body["veto"].as_array().unwrap();
    assert_eq!(steps.len(), 3);
    assert_eq!(steps[2]["action"], "Decider");
    assert_eq!(steps[2]["map"], "Nuke");
    let (status, error) = t
        .call(
            Method::Post,
            &path,
            &first.session,
            Some(json!({ "map": "Nuke" })),
        )
        .await;
    assert_eq!(status, Status::Conflict);
    assert_eq!(error["reason"], "veto_over");
    let (_, log) = t
        .owner_call(Method::Get, &t.path(&format!("/{id}/log")), None)
        .await;
    assert_eq!(
        log.as_array()
            .unwrap()
            .iter()
            .filter(|e| e["action"] == "Veto")
            .count(),
        2
    );
}

#[rocket::async_test]
async fn league_captains_agree_a_time_inside_the_round() {
    let t = T::new().await;
    let id = t
        .open(json!({ "format": "RoundRobin", "round_days": 2, "starts_at": at(10), "registration_closes_at": at(5) }))
        .await;
    let (a, b) = (t.person().await, t.person().await);
    t.registered(&id, &a).await;
    t.registered(&id, &b).await;
    t.step(&id, "start").await;
    let m = t.matches(&id).await.remove(0);
    let path = t.path(&format!(
        "/{id}/matches/{}/schedule",
        m["_id"].as_str().unwrap()
    ));
    let time = at(60 * 24);
    // outside round 1 (two days from the start)
    let (status, error) = t
        .call(
            Method::Post,
            &path,
            &a.session,
            Some(json!({ "at": at(60 * 24 * 3) })),
        )
        .await;
    assert_eq!(status, Status::BadRequest, "{error}");
    assert_eq!(error["reason"], "out_of_round");
    let (status, body) = t
        .call(Method::Post, &path, &a.session, Some(json!({ "at": time })))
        .await;
    assert_eq!(status, Status::Ok, "{body}");
    assert!(body["proposal"].is_object());
    assert!(body.get("scheduled_at").is_none());
    // the same side again only changes its proposal
    let (_, body) = t
        .call(Method::Post, &path, &a.session, Some(json!({ "at": time })))
        .await;
    assert!(body.get("scheduled_at").is_none());
    let (status, body) = t
        .call(Method::Post, &path, &b.session, Some(json!({ "at": time })))
        .await;
    assert_eq!(status, Status::Ok, "{body}");
    assert_eq!(body["scheduled_at"], time);
    assert!(body.get("proposal").is_none());

    // no no-show before the agreed time; a reminder 10 minutes before it
    let db = &t.harness.db;
    let report =
        revolt_database::run_tournament_pass(db, Timestamp::now_utc() + Duration::minutes(30))
            .await
            .unwrap();
    assert_eq!(report.no_shows + report.disputed, 0, "{report:?}");
    let report = revolt_database::run_tournament_pass(
        db,
        Timestamp::now_utc() + Duration::minutes(60 * 24 - 5),
    )
    .await
    .unwrap();
    assert!(report.reminders >= 1, "{report:?}");
    let fresh = db
        .fetch_tournament_match(m["_id"].as_str().unwrap())
        .await
        .unwrap();
    assert!(fresh.schedule_reminded);

    // an organiser sets it directly
    let (status, body) = t
        .owner_call(Method::Post, &path, Some(json!({ "at": at(90) })))
        .await;
    assert_eq!(status, Status::Ok, "{body}");
    assert!(body["scheduled_at"].is_string());
    assert_eq!(body["schedule_reminded"], false);
}

#[rocket::async_test]
async fn run_again_copies_the_settings_a_week_later() {
    let t = T::new().await;
    let (id, a, b, m) = duel(&t).await;
    for p in [&a, &b] {
        t.call(
            Method::Post,
            &report_path(&t, &id, &m),
            &p.session,
            Some(json!({ "score_a": 1, "score_b": 0 })),
        )
        .await;
    }
    let original = t.harness.db.fetch_tournament(&id).await.unwrap();
    let (status, copy) = t
        .owner_call(Method::Post, &t.path(&format!("/{id}/clone")), None)
        .await;
    assert_eq!(status, Status::Ok, "{copy}");
    let copy = &copy["tournament"];
    assert_eq!(copy["status"], "Draft");
    assert_eq!(copy["name"], "Spring Cup");
    assert_eq!(copy["copied_from"], id.as_str());
    assert!(copy.get("champion").is_none());
    let copied = t
        .harness
        .db
        .fetch_tournament(copy["_id"].as_str().unwrap())
        .await
        .unwrap();
    assert_eq!(copied.starts_at, original.starts_at + Duration::days(7));
    assert_eq!(
        copied.registration_opens_at,
        original.registration_opens_at + Duration::days(7)
    );
    // no entries come along
    let entries = t
        .harness
        .db
        .fetch_tournament_participants(&copied.id, &[], None, 10)
        .await
        .unwrap();
    assert!(entries.is_empty());
    // members may not
    let (status, _) = t
        .call(
            Method::Post,
            &t.path(&format!("/{id}/clone")),
            &a.session,
            None,
        )
        .await;
    assert_eq!(status, Status::Forbidden);
}

#[rocket::async_test]
async fn a_weekly_tournament_makes_its_next_edition_once() {
    let t = T::new().await;
    let id = t.open(json!({ "repeat_weekly": true })).await;
    let (a, b) = (t.person().await, t.person().await);
    t.registered(&id, &a).await;
    t.registered(&id, &b).await;
    t.step(&id, "start").await;
    t.play_out(&id).await;
    let db = &t.harness.db;
    let report = revolt_database::run_tournament_pass(db, Timestamp::now_utc())
        .await
        .unwrap();
    assert_eq!(report.repeated, 1, "{report:?}");
    let report = revolt_database::run_tournament_pass(db, Timestamp::now_utc())
        .await
        .unwrap();
    assert_eq!(report.repeated, 0, "only once");
    let finished = db.fetch_tournament(&id).await.unwrap();
    let next = db
        .fetch_tournament(finished.next_edition.as_deref().unwrap())
        .await
        .unwrap();
    assert!(next.repeat_weekly);
    assert_eq!(next.copied_from.as_deref(), Some(id.as_str()));
    assert!(next.starts_at > Timestamp::now_utc());
}

#[rocket::async_test]
async fn repeating_weekly_needs_level_three() {
    let t = free_server().await;
    let (status, error) = t
        .owner_call(
            Method::Post,
            &t.path(""),
            Some(body(json!({ "repeat_weekly": true }))),
        )
        .await;
    assert_eq!(status, Status::Forbidden, "{error}");
    assert_eq!(error["feature"], "tournament_repeat");
}

#[rocket::async_test]
async fn the_public_bracket_page_needs_no_session_and_shows_names_only() {
    let t = T::new().await;
    let id = t.open(json!({ "public": true })).await;
    let private = t.open(json!({ "public": false })).await;
    let (a, b) = (t.person().await, t.person().await);
    t.registered(&id, &a).await;
    t.registered(&id, &b).await;
    t.step(&id, "start").await;

    let client = &t.harness.client;
    let response = client
        .get(format!("/discover/tournaments/{id}"))
        .dispatch()
        .await;
    assert_eq!(response.status(), Status::Ok);
    let page: Value = serde_json::from_str(&response.into_string().await.unwrap()).unwrap();
    assert_eq!(page["tournament"]["_id"], id.as_str());
    assert_eq!(page["entries"].as_array().unwrap().len(), 2);
    let text = page.to_string();
    assert!(
        !text.contains(&a.user.id),
        "no account ids on the public page"
    );
    assert!(page["matches"][0]
        .get("reports")
        .map_or(true, |r| r == &json!({})));
    assert!(page["matches"][0].get("text_channel").is_none());

    let response = client
        .get(format!("/discover/tournaments/{private}"))
        .dispatch()
        .await;
    assert_eq!(response.status(), Status::NotFound);

    // and as a calendar file
    let response = client
        .get(format!("/discover/tournaments/{id}/calendar.ics"))
        .dispatch()
        .await;
    assert_eq!(response.status(), Status::Ok);
    let kind = response.content_type().unwrap().to_string();
    assert!(kind.starts_with("text/calendar"), "{kind}");
    let file = response.into_string().await.unwrap();
    assert!(
        file.contains("BEGIN:VEVENT") && file.contains("SUMMARY:Spring Cup (Chess)"),
        "{file}"
    );
}

#[rocket::async_test]
async fn my_calendar_has_the_tournament_and_my_scheduled_matches() {
    let t = T::new().await;
    let id = t
        .open(
            json!({ "format": "RoundRobin", "starts_at": at(10), "registration_closes_at": at(5) }),
        )
        .await;
    let (a, b, c) = (t.person().await, t.person().await, t.person().await);
    for p in [&a, &b, &c] {
        t.registered(&id, p).await;
    }
    t.step(&id, "start").await;
    let mine = t
        .matches(&id)
        .await
        .into_iter()
        .find(|m| m["status"] == "Ready")
        .unwrap();
    let path = t.path(&format!(
        "/{id}/matches/{}/schedule",
        mine["_id"].as_str().unwrap()
    ));
    let (status, body) = t
        .owner_call(Method::Post, &path, Some(json!({ "at": at(120) })))
        .await;
    assert_eq!(status, Status::Ok, "{body}");
    let side = body["a"].as_str().unwrap();
    let entry = t
        .harness
        .db
        .fetch_tournament_participant(side)
        .await
        .unwrap();
    let player = [&a, &b, &c]
        .into_iter()
        .find(|p| entry.members.contains(&p.user.id))
        .unwrap();

    let response = t
        .harness
        .client
        .get(t.path(&format!("/{id}/calendar.ics")))
        .header(Header::new("x-session-token", player.session.token.clone()))
        .dispatch()
        .await;
    assert_eq!(response.status(), Status::Ok);
    let file = response.into_string().await.unwrap();
    assert_eq!(file.matches("BEGIN:VEVENT").count(), 2, "{file}");
    assert!(file.contains(&format!(
        "UID:match-{}@zrzur",
        mine["_id"].as_str().unwrap()
    )));
}

#[rocket::async_test]
async fn players_vote_an_mvp_who_gets_a_trophy() {
    let t = T::new().await;
    let (id, a, b, m) = duel(&t).await;
    let path = t.path(&format!("/{id}/mvp"));
    // not before the final
    let (status, _) = t
        .call(
            Method::Post,
            &path,
            &a.session,
            Some(json!({ "user": b.user.id })),
        )
        .await;
    assert_eq!(status, Status::Conflict);
    for p in [&a, &b] {
        t.call(
            Method::Post,
            &report_path(&t, &id, &m),
            &p.session,
            Some(json!({ "score_a": 1, "score_b": 0 })),
        )
        .await;
    }
    let (status, error) = t
        .call(
            Method::Post,
            &path,
            &b.session,
            Some(json!({ "user": b.user.id })),
        )
        .await;
    assert_eq!(status, Status::BadRequest, "not for yourself: {error}");
    let watcher = t.person().await;
    let (status, _) = t
        .call(
            Method::Post,
            &path,
            &watcher.session,
            Some(json!({ "user": b.user.id })),
        )
        .await;
    assert_eq!(status, Status::Forbidden, "only players vote");
    let (status, tally) = t
        .call(
            Method::Post,
            &path,
            &a.session,
            Some(json!({ "user": b.user.id })),
        )
        .await;
    assert_eq!(status, Status::Ok, "{tally}");
    assert_eq!(tally["counts"][0]["user"], b.user.id.as_str());
    assert_eq!(tally["counts"][0]["votes"], 1);
    assert_eq!(tally["mine"], b.user.id.as_str());
    let (status, error) = t
        .call(
            Method::Post,
            &path,
            &a.session,
            Some(json!({ "user": b.user.id })),
        )
        .await;
    assert_eq!(status, Status::Conflict, "{error}");
    assert_eq!(error["reason"], "already_voted");

    let later = Timestamp::now_utc() + Duration::days(3) + Duration::minutes(1);
    let report = revolt_database::run_tournament_pass(&t.harness.db, later)
        .await
        .unwrap();
    assert_eq!(report.mvps, 1, "{report:?}");
    let finished = t.harness.db.fetch_tournament(&id).await.unwrap();
    assert_eq!(finished.mvp.as_deref(), Some(b.user.id.as_str()));
    let (_, profile) = t
        .call(
            Method::Get,
            &format!("/users/{}/tournaments", b.user.id),
            &a.session,
            None,
        )
        .await;
    let trophies = profile["trophies"].as_array().unwrap();
    assert!(
        trophies.iter().any(|trophy| trophy["mvp"] == true),
        "{profile}"
    );
}

#[rocket::async_test]
async fn a_captain_swaps_in_a_substitute_between_matches() {
    let t = T::new().await;
    let id = t.open(json!({ "team_size": 2 })).await;
    let (captain, mate, sub, third) = (
        t.person().await,
        t.person().await,
        t.person().await,
        t.person().await,
    );
    let (_, team) = t
        .register(&id, &captain, json!({ "team_name": "Falcons" }))
        .await;
    let pid = team["_id"].as_str().unwrap().to_string();
    t.call(
        Method::Post,
        &t.path(&format!("/{id}/teams/{pid}/invite")),
        &captain.session,
        Some(json!({ "user": mate.user.id })),
    )
    .await;
    t.call(
        Method::Post,
        &t.path(&format!("/{id}/teams/{pid}/accept")),
        &mate.session,
        None,
    )
    .await;

    let subs = t.path(&format!("/{id}/teams/{pid}/substitutes"));
    let (status, _) = t
        .call(
            Method::Post,
            &subs,
            &mate.session,
            Some(json!({ "user": sub.user.id })),
        )
        .await;
    assert_eq!(status, Status::Conflict, "only the captain");
    let (status, body) = t
        .call(
            Method::Post,
            &subs,
            &captain.session,
            Some(json!({ "user": sub.user.id })),
        )
        .await;
    assert_eq!(status, Status::Ok, "{body}");
    assert_eq!(body["invited_substitutes"], json!([sub.user.id]));
    // the substitute accepts like a team invitation
    let (status, body) = t
        .call(
            Method::Post,
            &t.path(&format!("/{id}/teams/{pid}/accept")),
            &sub.session,
            None,
        )
        .await;
    assert_eq!(status, Status::Ok, "{body}");
    assert_eq!(body["substitutes"], json!([sub.user.id]));
    // a substitute may not also register
    let (status, error) = t.register(&id, &sub, json!({ "team_name": "Owls" })).await;
    assert_eq!(status, Status::Conflict, "{error}");
    // two at most
    let other = t.person().await;
    t.call(
        Method::Post,
        &subs,
        &captain.session,
        Some(json!({ "user": other.user.id })),
    )
    .await;
    let (status, _) = t
        .call(
            Method::Post,
            &subs,
            &captain.session,
            Some(json!({ "user": third.user.id })),
        )
        .await;
    assert_eq!(status, Status::Conflict);

    let swap = t.path(&format!("/{id}/teams/{pid}/swap"));
    let (status, _) = t
        .call(
            Method::Post,
            &swap,
            &captain.session,
            Some(json!({ "out": captain.user.id, "in": sub.user.id })),
        )
        .await;
    assert_eq!(status, Status::BadRequest, "the captain stays");
    let (status, body) = t
        .call(
            Method::Post,
            &swap,
            &captain.session,
            Some(json!({ "out": mate.user.id, "in": sub.user.id })),
        )
        .await;
    assert_eq!(status, Status::Ok, "{body}");
    let members: Vec<&str> = body["members"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m.as_str().unwrap())
        .collect();
    assert!(members.contains(&sub.user.id.as_str()) && !members.contains(&mate.user.id.as_str()));
    assert!(body["substitutes"]
        .as_array()
        .unwrap()
        .iter()
        .any(|s| s == mate.user.id.as_str()));
    let (_, log) = t
        .owner_call(Method::Get, &t.path(&format!("/{id}/log")), None)
        .await;
    assert!(log
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["action"] == "Substitute"));

    let (status, _) = t
        .call(
            Method::Delete,
            &format!("{subs}/{}", other.user.id),
            &captain.session,
            None,
        )
        .await;
    assert_eq!(status, Status::NoContent);
}

#[rocket::async_test]
async fn deleting_the_server_deletes_its_tournaments() {
    let t = T::new().await;
    let commentator = t.person().await;
    let id = t.open(json!({})).await;
    let (status, body) = t
        .owner_call(
            Method::Patch,
            &t.path(&format!("/{id}")),
            Some(json!({ "commentary": { "enabled": true, "commentators": [commentator.user.id] } })),
        )
        .await;
    assert_eq!(status, Status::Ok, "{body}");
    let (a, b) = (t.person().await, t.person().await);
    t.registered(&id, &a).await;
    t.registered(&id, &b).await;
    t.step(&id, "start").await;
    let m = t.matches(&id).await.remove(0);
    for p in [&a, &b] {
        t.call(
            Method::Post,
            &report_path(&t, &id, &m),
            &p.session,
            Some(json!({ "score_a": 1, "score_b": 0 })),
        )
        .await;
    }
    let (status, tally) = t
        .call(
            Method::Post,
            &t.path(&format!("/{id}/mvp")),
            &a.session,
            Some(json!({ "user": b.user.id })),
        )
        .await;
    assert_eq!(status, Status::Ok, "{tally}");
    // a second tournament, still a draft
    let draft = t.create(json!({ "name": "Autumn Cup" })).await;

    let db = &t.harness.db;
    let room = db
        .fetch_tournament(&id)
        .await
        .unwrap()
        .commentary_channel
        .expect("a commentary room");
    assert!(!db.fetch_tournament_log(&id, None, 10).await.unwrap().is_empty());

    let server = db.fetch_server(&t.server.id).await.unwrap();
    server.delete(db).await.expect("delete");

    for tournament in [&id, &draft] {
        assert!(db.fetch_tournament(tournament).await.is_err());
        assert!(db
            .fetch_tournament_participants(tournament, &[], None, 100)
            .await
            .unwrap()
            .is_empty());
        assert!(db.fetch_tournament_matches(tournament).await.unwrap().is_empty());
        assert!(db
            .fetch_tournament_log(tournament, None, 100)
            .await
            .unwrap()
            .is_empty());
        assert!(db.fetch_tournament_votes(tournament).await.unwrap().is_empty());
    }
    assert!(db.fetch_channel(&room).await.is_err(), "the commentary room");
    assert!(db
        .fetch_tournaments_of_server(&t.server.id, None, None, 10)
        .await
        .unwrap()
        .is_empty());
}

#[rocket::async_test]
async fn every_team_member_accepts_the_rules_for_themselves() {
    let t = T::new().await;
    let id = t
        .open(json!({ "team_size": 2, "rules": "Be kind.", "rules_acceptance": true }))
        .await;
    let (captain, mate) = (t.person().await, t.person().await);
    let (status, team) = t
        .register(
            &id,
            &captain,
            json!({ "team_name": "Falcons", "accept_rules": true }),
        )
        .await;
    assert_eq!(status, Status::Ok, "{team}");
    assert_eq!(team["rules_accepted_by"], json!([captain.user.id]));
    let pid = team["_id"].as_str().unwrap().to_string();
    let (status, body) = t
        .call(
            Method::Post,
            &t.path(&format!("/{id}/teams/{pid}/invite")),
            &captain.session,
            Some(json!({ "user": mate.user.id })),
        )
        .await;
    assert_eq!(status, Status::Ok, "{body}");

    let accept = t.path(&format!("/{id}/teams/{pid}/accept"));
    // the captain's acceptance does not cover the mate
    let (status, error) = t.call(Method::Post, &accept, &mate.session, None).await;
    assert_eq!(status, Status::BadRequest, "{error}");
    assert_eq!(error["field"], "accept_rules");
    let (status, error) = t
        .call(
            Method::Post,
            &accept,
            &mate.session,
            Some(json!({ "accept_rules": false })),
        )
        .await;
    assert_eq!(status, Status::BadRequest, "{error}");
    let still = t.harness.db.fetch_tournament_participant(&pid).await.unwrap();
    assert_eq!(still.members.len(), 1, "no member joined");
    assert!(still.invited.contains(&mate.user.id));

    let (status, body) = t
        .call(
            Method::Post,
            &accept,
            &mate.session,
            Some(json!({ "accept_rules": true })),
        )
        .await;
    assert_eq!(status, Status::Ok, "{body}");
    assert_eq!(body["status"], "Registered");
    assert_eq!(
        body["rules_accepted_by"],
        json!([captain.user.id, mate.user.id])
    );

    // without rules acceptance an invite is accepted with no body
    let plain = t.open(json!({ "team_size": 2, "name": "Open Cup" })).await;
    let (c2, m2) = (t.person().await, t.person().await);
    let (_, team) = t
        .register(&plain, &c2, json!({ "team_name": "Owls" }))
        .await;
    let pid = team["_id"].as_str().unwrap().to_string();
    t.call(
        Method::Post,
        &t.path(&format!("/{plain}/teams/{pid}/invite")),
        &c2.session,
        Some(json!({ "user": m2.user.id })),
    )
    .await;
    let (status, body) = t
        .call(
            Method::Post,
            &t.path(&format!("/{plain}/teams/{pid}/accept")),
            &m2.session,
            None,
        )
        .await;
    assert_eq!(status, Status::Ok, "{body}");
    assert!(body.get("rules_accepted_by").is_none(), "{body}");
}

/// A running tournament with a commentary room and one commentator
async fn on_air(t: &T) -> (String, String, Person) {
    let commentator = t.person().await;
    let id = t.open(json!({})).await;
    let (status, body) = t
        .owner_call(
            Method::Patch,
            &t.path(&format!("/{id}")),
            Some(json!({ "commentary": { "enabled": true, "commentators": [commentator.user.id] } })),
        )
        .await;
    assert_eq!(status, Status::Ok, "{body}");
    let (a, b) = (t.person().await, t.person().await);
    t.registered(&id, &a).await;
    t.registered(&id, &b).await;
    t.step(&id, "start").await;
    let room = t
        .harness
        .db
        .fetch_tournament(&id)
        .await
        .unwrap()
        .commentary_channel
        .expect("a commentary room");
    (id, room, commentator)
}

#[rocket::async_test]
async fn a_free_server_has_three_hours_on_air_a_day() {
    let t = free_server().await;
    let (id, room, commentator) = on_air(&t).await;
    let db = &t.harness.db;
    assert!(db.fetch_tournament(&id).await.unwrap().commentary.unwrap().on_air_since.is_none());

    // the commentator joining starts the broadcast and learns the quality
    let quality =
        join_room(db, &room, &commentator.user, &[], counts(0, 0))
            .await
            .unwrap();
    assert_eq!(quality.screen_quality, Some(720));
    assert_eq!(quality.screen_max_bitrate, Some(1_500_000));
    assert_eq!(
        revolt_database::commentary_video(db, &room, &commentator.user.id).await,
        Some([1280, 720])
    );
    let live = db.fetch_tournament(&id).await.unwrap().commentary.unwrap();
    assert!(live.on_air_since.is_some());
    assert!(live.closes_at.is_some(), "a limited server knows when it closes");

    // 25 listeners at most
    let listener = t.person().await;
    let others: Vec<String> = (0..25).map(|i| format!("listener{i}")).collect();
    let error =
        join_room(db, &room, &listener.user, &others, counts(0, 0))
            .await
            .unwrap_err();
    assert!(matches!(
        error.error_type,
        revolt_result::ErrorType::CommentaryRoomFull { max: 25, instance: false }
    ));

    // count from the start of today (UTC)
    let day = Timestamp::parse(&format!(
        "{}T00:00:00Z",
        revolt_database::utc_day(Timestamp::now_utc())
    ))
    .unwrap();
    revolt_database::change_tournament(db, &id, |t| {
        let c = t.commentary.as_mut().unwrap();
        c.on_air_since = Some(day);
        c.counted_until = None;
        Ok(())
    })
    .await
    .unwrap();

    // the notice goes out once, ten minutes before
    let report = revolt_database::run_tournament_pass(db, day + Duration::minutes(171))
        .await
        .unwrap();
    assert_eq!(report.commentary_notices, 1, "{report:?}");
    assert_eq!(report.commentary_closed, 0);
    let closes = db
        .fetch_tournament(&id)
        .await
        .unwrap()
        .commentary
        .unwrap()
        .closes_at
        .unwrap();
    assert_eq!(closes, day + Duration::minutes(180));
    let report = revolt_database::run_tournament_pass(db, day + Duration::minutes(172))
        .await
        .unwrap();
    assert_eq!(report.commentary_notices, 0, "{report:?}");

    // the day's three hours are used: closed, the commentator lost Speak
    let report = revolt_database::run_tournament_pass(db, day + Duration::minutes(181))
        .await
        .unwrap();
    assert_eq!(report.commentary_closed, 1, "{report:?}");
    let closed = db.fetch_tournament(&id).await.unwrap().commentary.unwrap();
    assert!(closed.on_air_since.is_none());
    assert!(closed.closed_at.is_some());
    assert_eq!(
        closed.closed_reason,
        Some(v0::TournamentCommentaryClosedReason::DailyLimit)
    );
    assert!(closed.closes_at.is_none());
    let speaks = |channel: Channel| {
        let db = db.clone();
        let user = commentator.user.clone();
        async move {
            let mut query =
                revolt_database::util::permissions::DatabasePermissionQuery::new(&db, &user)
                    .channel(&channel);
            calculate_channel_permissions(&mut query)
                .await
                .has_channel_permission(ChannelPermission::Speak)
        }
    };
    assert!(!speaks(db.fetch_channel(&room).await.unwrap()).await, "no Speak");
    // rejoining does not start a new broadcast
    let quality =
        join_room(db, &room, &commentator.user, &[], counts(0, 0))
            .await
            .unwrap();
    assert_eq!(quality.screen_quality, None);

    // a listener may not open it; today nothing is left
    let path = t.path(&format!("/{id}/commentary/open"));
    let (status, _) = t.call(Method::Post, &path, &listener.session, None).await;
    assert_eq!(status, Status::Forbidden);
    let (status, error) = t
        .call(Method::Post, &path, &commentator.session, None)
        .await;
    assert_eq!(status, Status::Conflict, "{error}");
    assert_eq!(error["reason"], "daily_limit");

    // the next UTC day it opens again, with Speak back
    let tomorrow = day + Duration::days(1) + Duration::minutes(1);
    let opened = revolt_database::open_commentary(db, &id, tomorrow)
        .await
        .unwrap();
    let c = opened.commentary.unwrap();
    assert_eq!(c.on_air_since, Some(tomorrow));
    assert!(c.closed_at.is_none());
    assert!(c.closed_reason.is_none());
    assert_eq!(c.closes_at, Some(tomorrow + Duration::hours(3)));
    assert!(speaks(db.fetch_channel(&room).await.unwrap()).await, "Speak is back");
}

#[rocket::async_test]
async fn the_instance_caps_broadcasts_and_listeners() {
    let t = T::with(|c| {
        c.features.tournaments.max_live_broadcasts = 1;
        c.features.tournaments.max_listeners_total = 3;
    })
    .await;
    let (first, room, commentator) = on_air(&t).await;
    let (second, other_room, other_commentator) = on_air(&t).await;
    let db = &t.harness.db;
    // the first broadcast takes the only place
    let quality =
        join_room(db, &room, &commentator.user, &[], counts(0, 0))
            .await
            .unwrap();
    assert_eq!(quality.screen_quality, Some(1080));
    assert_eq!(quality.screen_max_bitrate, Some(3_000_000));
    assert!(db.fetch_tournament(&first).await.unwrap().commentary.unwrap().on_air_since.is_some());
    // the second cannot go on air: its room stays closed
    join_room(
        db,
        &other_room,
        &other_commentator.user,
        &[],
        counts(0, 0),
    )
    .await
    .unwrap();
    let waiting = db.fetch_tournament(&second).await.unwrap().commentary.unwrap();
    assert!(waiting.on_air_since.is_none());
    assert!(waiting.closed_at.is_some());
    assert_eq!(
        waiting.closed_reason,
        Some(v0::TournamentCommentaryClosedReason::InstanceBusy)
    );
    let (status, error) = t
        .call(
            Method::Post,
            &t.path(&format!("/{second}/commentary/open")),
            &other_commentator.session,
            None,
        )
        .await;
    assert_eq!(status, Status::Conflict, "{error}");
    assert_eq!(error["reason"], "instance_busy");

    // listeners: three across the instance at most; staff always get in
    let listener = t.person().await;
    let error =
        join_room(db, &room, &listener.user, &[], counts(3, 0))
            .await
            .unwrap_err();
    assert!(matches!(
        error.error_type,
        revolt_result::ErrorType::CommentaryRoomFull { max: 3, instance: true }
    ));
    join_room(db, &room, &listener.user, &[], counts(2, 0))
        .await
        .unwrap();
    join_room(db, &room, &commentator.user, &[], counts(100, 0))
        .await
        .unwrap();
    let (status, _) = t
        .owner_call(
            Method::Get,
            &t.path(&format!("/{first}")),
            None,
        )
        .await;
    assert_eq!(status, Status::Ok);
}

#[rocket::async_test]
async fn a_closed_commentary_room_says_why() {
    let t = T::new().await;
    let db = &t.harness.db;
    // the organiser switches it off while on air
    let (id, room, commentator) = on_air(&t).await;
    join_room(db, &room, &commentator.user, &[], counts(0, 0))
        .await
        .unwrap();
    assert!(db.fetch_tournament(&id).await.unwrap().commentary.unwrap().on_air_since.is_some());
    let (status, body) = t
        .owner_call(
            Method::Patch,
            &t.path(&format!("/{id}")),
            Some(json!({ "commentary": { "enabled": false, "commentators": [] } })),
        )
        .await;
    assert_eq!(status, Status::Ok, "{body}");
    let c = db.fetch_tournament(&id).await.unwrap().commentary.unwrap();
    assert!(c.closed_at.is_some());
    assert_eq!(c.closed_reason, Some(v0::TournamentCommentaryClosedReason::Organiser));

    // a cancelled tournament ends its broadcast
    let (id, room, commentator) = on_air(&t).await;
    join_room(db, &room, &commentator.user, &[], counts(0, 0))
        .await
        .unwrap();
    t.step(&id, "cancel").await;
    let c = db.fetch_tournament(&id).await.unwrap().commentary.unwrap();
    assert!(c.on_air_since.is_none());
    assert_eq!(
        c.closed_reason,
        Some(v0::TournamentCommentaryClosedReason::TournamentOver)
    );
}

#[rocket::async_test]
async fn level_three_commentary_has_1080p_and_no_time_limit() {
    let t = T::new().await;
    let (id, room, commentator) = on_air(&t).await;
    let db = &t.harness.db;
    let quality = join_room(db, &room, &commentator.user, &[], counts(0, 0))
        .await
        .unwrap();
    assert_eq!(quality.screen_quality, Some(1080));
    assert_eq!(quality.screen_max_bitrate, Some(3_000_000));
    assert_eq!(
        revolt_database::commentary_video(db, &room, &commentator.user.id).await,
        Some([1920, 1080])
    );
    let report =
        revolt_database::run_tournament_pass(db, Timestamp::now_utc() + Duration::hours(10))
            .await
            .unwrap();
    assert_eq!(report.commentary_closed, 0, "{report:?}");
    assert_eq!(report.commentary_notices, 0);
    assert!(db
        .fetch_tournament(&id)
        .await
        .unwrap()
        .commentary
        .unwrap()
        .on_air_since
        .is_some());

    // the perks show the values of both levels
    let (_, perks) = t
        .owner_call(Method::Get, &format!("/servers/{}/perks", t.server.id), None)
        .await;
    assert_eq!(perks["limits"]["tournament_screen_quality"], 1080, "{perks}");
    assert_eq!(perks["top"]["tournament_commentary_hours"], 0, "{perks}");
}

#[rocket::async_test]
async fn a_free_tournament_keeps_its_summary_after_ninety_days() {
    let t = free_server().await;
    let id = t.open(json!({ "format": "RoundRobin", "public": true })).await;
    let mut players = vec![];
    for _ in 0..3 {
        let p = t.person().await;
        t.registered(&id, &p).await;
        players.push(p);
    }
    t.step(&id, "start").await;
    t.play_out(&id).await;
    let finished = t.tournament(&id).await;
    assert_eq!(finished["status"], "Finished", "{finished}");
    let champion = finished["champion"].as_str().unwrap().to_string();
    let path = t.path(&format!("/{id}/matches"));
    let (_, before) = t.owner_call(Method::Get, &path, None).await;
    let standings = before["standings"].clone();
    assert!(!standings[0].as_array().unwrap().is_empty(), "{before}");

    let db = &t.harness.db;
    let ended = db.fetch_tournament(&id).await.unwrap().ended_at.unwrap();
    let report = revolt_database::run_tournament_pass(db, ended + Duration::days(89))
        .await
        .unwrap();
    assert_eq!(report.archived, 0, "kept for 90 days");
    let report = revolt_database::run_tournament_pass(db, ended + Duration::days(91))
        .await
        .unwrap();
    assert_eq!(report.archived, 1, "{report:?}");

    let archived = t.tournament(&id).await;
    assert_eq!(archived["archived"], true, "{archived}");
    assert_eq!(archived["champion"], champion.as_str());
    assert!(db.fetch_tournament_matches(&id).await.unwrap().is_empty());
    assert!(db.fetch_tournament_log(&id, None, 10).await.unwrap().is_empty());
    let (status, after) = t.owner_call(Method::Get, &path, None).await;
    assert_eq!(status, Status::Ok, "{after}");
    assert_eq!(after["standings"], standings, "the final table stays");
    let (status, _) = t
        .owner_call(Method::Get, &t.path(&format!("/{id}/participants")), None)
        .await;
    assert_eq!(status, Status::Ok);
    let (status, log) = t
        .owner_call(Method::Get, &t.path(&format!("/{id}/log")), None)
        .await;
    assert_eq!(status, Status::Ok, "{log}");

    // the public page and the trophies stay
    let response = t
        .harness
        .client
        .get(format!("/discover/tournaments/{id}"))
        .dispatch()
        .await;
    assert_eq!(response.status(), Status::Ok);
    let page: Value = serde_json::from_str(&response.into_string().await.unwrap()).unwrap();
    assert_eq!(page["standings"], standings);
    let winner = db.fetch_tournament_participant(&champion).await.unwrap();
    let (_, profile) = t
        .call(
            Method::Get,
            &format!("/users/{}/tournaments", winner.captain),
            &players[0].session,
            None,
        )
        .await;
    assert!(
        !profile["trophies"].as_array().unwrap().is_empty(),
        "{profile}"
    );
}

#[rocket::async_test]
async fn the_public_bracket_page_may_be_cached_for_a_minute() {
    let t = T::new().await;
    let id = t.open(json!({ "public": true })).await;
    let response = t
        .harness
        .client
        .get(format!("/discover/tournaments/{id}"))
        .dispatch()
        .await;
    assert_eq!(response.status(), Status::Ok);
    assert_eq!(
        response.headers().get_one("Cache-Control"),
        Some("public, max-age=60")
    );
}

#[rocket::async_test]
async fn listeners_get_the_screen_share_while_the_instance_has_room() {
    let t = T::with(|c| {
        c.features.tournaments.max_screen_viewers_total = 2;
    })
    .await;
    let (_, room, commentator) = on_air(&t).await;
    let db = &t.harness.db;
    let listener = t.person().await;
    let join = join_room(db, &room, &listener.user, &[], counts(1, 1))
        .await
        .unwrap();
    assert_eq!(join.video, Some(true), "one viewer of two");
    assert_eq!(join.screen_quality, None);
    let join = join_room(db, &room, &listener.user, &[], counts(5, 2))
        .await
        .unwrap();
    assert_eq!(join.video, Some(false), "at the cap: audio only");
    // the commentator and the organiser always get video
    let join =
        join_room(db, &room, &commentator.user, &[], counts(5, 2))
            .await
            .unwrap();
    assert_eq!(join.video, Some(true));
    let join = join_room(db, &room, &t.owner, &[], counts(5, 2))
        .await
        .unwrap();
    assert_eq!(join.video, Some(true));
    // another voice channel says nothing about video
    let join = join_room(db, "elsewhere", &listener.user, &[], counts(5, 2))
        .await
        .unwrap();
    assert_eq!(join, revolt_database::CommentaryJoin::default());
}

#[rocket::async_test]
async fn discover_pages_follow_the_start_order() {
    let t = T::new().await;
    let mut made = vec![];
    for minutes in [120, 130, 140] {
        made.push(
            t.open(json!({ "public": true, "game_name": "Paging", "starts_at": at(minutes) }))
                .await,
        );
    }
    let (status, first) = t
        .owner_call(Method::Get, "/discover/tournaments?game=paging&limit=2", None)
        .await;
    assert_eq!(status, Status::Ok, "{first}");
    assert_eq!(first["tournaments"].as_array().unwrap().len(), 2, "{first}");
    let next = first["next"].as_str().expect("a next page").to_string();
    assert_eq!(next, made[1]);
    let (_, second) = t
        .owner_call(
            Method::Get,
            &format!("/discover/tournaments?game=paging&limit=2&after={next}"),
            None,
        )
        .await;
    let ids: Vec<&str> = second["tournaments"]
        .as_array()
        .unwrap()
        .iter()
        .map(|card| card["tournament"]["_id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, vec![made[2].as_str()], "{second}");
    assert!(second.get("next").is_none(), "{second}");
}

#[rocket::async_test]
async fn the_public_page_has_no_account_ids() {
    let t = T::new().await;
    let commentator = t.person().await;
    let id = t.open(json!({ "public": true })).await;
    t.owner_call(
        Method::Patch,
        &t.path(&format!("/{id}")),
        Some(json!({ "commentary": { "enabled": true, "commentators": [commentator.user.id] } })),
    )
    .await;
    let response = t
        .harness
        .client
        .get(format!("/discover/tournaments/{id}"))
        .dispatch()
        .await;
    assert_eq!(response.status(), Status::Ok);
    let text = response.into_string().await.unwrap();
    assert!(!text.contains(&commentator.user.id), "{text}");
    assert!(!text.contains(&t.owner.id), "{text}");
}

/// A match by its place in the list of `matches`
fn match_id(m: &Value) -> String {
    m["_id"].as_str().unwrap().to_string()
}

async fn resolve_as(t: &T, id: &str, m: &str, session: &Session, body: Value) -> (Status, Value) {
    t.call(
        Method::Post,
        &t.path(&format!("/{id}/matches/{m}/resolve")),
        session,
        Some(body),
    )
    .await
}

/// B1: a league round with days has those days to be played; nobody is
/// called a no-show before they end, and a referee may set any time
#[rocket::async_test]
async fn league_rounds_without_a_time_wait_for_their_days() {
    let t = T::new().await;
    let id = t
        .open(json!({ "format": "RoundRobin", "round_days": 2, "starts_at": at(10), "registration_closes_at": at(5) }))
        .await;
    let (a, b) = (t.person().await, t.person().await);
    t.registered(&id, &a).await;
    t.registered(&id, &b).await;
    t.step(&id, "start").await;
    let db = &t.harness.db;
    // half an hour, then a day: no time agreed, still inside the round
    for minutes in [30, 60 * 24] {
        let report =
            revolt_database::run_tournament_pass(db, Timestamp::now_utc() + Duration::minutes(minutes))
                .await
                .unwrap();
        assert_eq!(report.no_shows + report.disputed, 0, "{minutes}: {report:?}");
    }
    // the round's days are over: nobody came, a referee decides
    let report = revolt_database::run_tournament_pass(
        db,
        Timestamp::now_utc() + Duration::days(2) + Duration::minutes(30),
    )
    .await
    .unwrap();
    assert_eq!(report.disputed, 1, "{report:?}");

    // a referee sets a time outside the round's days; a captain may not
    let m = t.matches(&id).await.remove(0);
    let path = t.path(&format!("/{id}/matches/{}/schedule", match_id(&m)));
    let late = at(60 * 24 * 5);
    let (status, error) = t
        .call(Method::Post, &path, &a.session, Some(json!({ "at": late })))
        .await;
    assert_eq!(status, Status::BadRequest, "{error}");
    let (status, body) = t
        .owner_call(Method::Post, &path, Some(json!({ "at": late })))
        .await;
    assert_eq!(status, Status::Ok, "{body}");
    assert_eq!(body["scheduled_at"], late);
}

/// M1: changing the commentators gives every new one their rights (none is
/// lost to another's write) and takes them from who left the list
#[rocket::async_test]
async fn new_commentators_all_get_their_rights() {
    let t = T::new().await;
    let (c1, c2, c3) = (t.person().await, t.person().await, t.person().await);
    let id = t.open(json!({})).await;
    let path = t.path(&format!("/{id}"));
    let (status, body) = t
        .owner_call(
            Method::Patch,
            &path,
            Some(json!({ "commentary": { "enabled": true, "commentators": [c1.user.id] } })),
        )
        .await;
    assert_eq!(status, Status::Ok, "{body}");
    let (a, b) = (t.person().await, t.person().await);
    t.registered(&id, &a).await;
    t.registered(&id, &b).await;
    t.step(&id, "start").await;
    let (status, body) = t
        .owner_call(
            Method::Patch,
            &path,
            Some(json!({ "commentary": { "enabled": true, "commentators": [c2.user.id, c3.user.id] } })),
        )
        .await;
    assert_eq!(status, Status::Ok, "{body}");
    let room = t
        .harness
        .db
        .fetch_tournament(&id)
        .await
        .unwrap()
        .commentary_channel
        .expect("a commentary room");
    let channel = t.harness.db.fetch_channel(&room).await.unwrap();
    let Channel::TextChannel {
        member_permissions, ..
    } = &channel
    else {
        panic!("a server channel");
    };
    assert!(member_permissions.contains_key(&c2.user.id), "{member_permissions:?}");
    assert!(member_permissions.contains_key(&c3.user.id), "{member_permissions:?}");
    assert!(!member_permissions.contains_key(&c1.user.id), "{member_permissions:?}");
}

/// M2: a cancelled tournament closes its open matches, so crond has nothing
/// left to do with them
#[rocket::async_test]
async fn cancelling_closes_the_open_matches() {
    let t = T::new().await;
    let (id, _, _, _) = duel(&t).await;
    t.step(&id, "cancel").await;
    for m in t.matches(&id).await {
        assert_eq!(m["status"], "Done", "{m}");
        assert!(m["result"].is_null(), "{m}");
    }
    let report = revolt_database::run_tournament_pass(
        &t.harness.db,
        Timestamp::now_utc() + Duration::hours(2),
    )
    .await
    .unwrap();
    assert_eq!(report.no_shows + report.disputed + report.reminders, 0, "{report:?}");
}

/// M3: a start by hand before the check-in misses nobody; crond that missed
/// the check-in opens it late and moves the start
#[rocket::async_test]
async fn starting_before_the_check_in_misses_nobody() {
    let t = T::new().await;
    let id = t
        .open(json!({ "checkin_minutes": 10, "starts_at": at(30), "registration_closes_at": at(15) }))
        .await;
    let (a, b) = (t.person().await, t.person().await);
    t.registered(&id, &a).await;
    t.registered(&id, &b).await;
    t.step(&id, "start").await;
    let (_, view) = t
        .call(Method::Get, &t.path(&format!("/{id}")), &a.session, None)
        .await;
    assert_eq!(view["entry"]["status"], "Registered", "{view}");
    assert_eq!(t.matches(&id).await[0]["status"], "Ready");

    let late = t
        .open(json!({ "checkin_minutes": 10, "starts_at": at(30), "registration_closes_at": at(15) }))
        .await;
    let (c, d) = (t.person().await, t.person().await);
    t.registered(&late, &c).await;
    t.registered(&late, &d).await;
    let db = &t.harness.db;
    let when = Timestamp::now_utc() + Duration::minutes(31);
    let report = revolt_database::run_tournament_pass(db, when).await.unwrap();
    assert_eq!(report.checkin, 1, "{report:?}");
    assert_eq!(report.started, 0, "{report:?}");
    let fresh = db.fetch_tournament(&late).await.unwrap();
    assert_eq!(fresh.status, v0::TournamentStatus::CheckIn);
    assert!(fresh.starts_at >= when + Duration::minutes(9), "the start moved");
}

/// M4: who was disqualified is never the league's champion, however many
/// wins they had
#[rocket::async_test]
async fn a_disqualified_league_leader_is_not_the_champion() {
    let t = T::new().await;
    let id = t.open(json!({ "format": "RoundRobin" })).await;
    let players = [t.person().await, t.person().await, t.person().await];
    for p in &players {
        t.registered(&id, p).await;
    }
    t.step(&id, "start").await;
    let mut real: Vec<Value> = t
        .matches(&id)
        .await
        .into_iter()
        .filter(|m| m["a"].is_string() && m["b"].is_string())
        .collect();
    real.sort_by_key(|m| m["round"].as_u64());
    assert_eq!(real.len(), 3);
    // who plays both of the first two matches wins them
    let sides = |m: &Value| [m["a"].clone(), m["b"].clone()];
    let leader = sides(&real[0])
        .into_iter()
        .find(|p| sides(&real[1]).contains(p))
        .expect("a common player");
    for m in &real[..2] {
        let (score_a, score_b) = if m["a"] == leader { (1, 0) } else { (0, 1) };
        let (status, body) = resolve_as(
            &t,
            &id,
            &match_id(m),
            &t.owner_session,
            json!({ "score_a": score_a, "score_b": score_b, "winner": leader, "reason": "played" }),
        )
        .await;
        assert_eq!(status, Status::Ok, "{body}");
    }
    let (status, body) = t
        .owner_call(
            Method::Post,
            &t.path(&format!(
                "/{id}/participants/{}/disqualify",
                leader.as_str().unwrap()
            )),
            Some(json!({ "reason": "cheating" })),
        )
        .await;
    assert_eq!(status, Status::Ok, "{body}");
    t.play_out(&id).await;
    let done = t.tournament(&id).await;
    assert_eq!(done["status"], "Finished", "{done}");
    assert_ne!(done["champion"], leader, "{done}");
}

/// Four players, started: the two semi-finals and the final
async fn semis(t: &T) -> (String, Vec<Person>, Vec<Value>) {
    let id = t.open(json!({})).await;
    let mut people = vec![];
    for _ in 0..4 {
        let p = t.person().await;
        t.registered(&id, &p).await;
        people.push(p);
    }
    t.step(&id, "start").await;
    let matches = t.matches(&id).await;
    (id, people, matches)
}

/// M5: a referee corrects a result while the match it fed waits; the sides
/// move, who lost before is back in play; never once that match is under
/// way, and never with a score that does not favour the winner
#[rocket::async_test]
async fn a_referee_corrects_a_result_while_the_next_match_waits() {
    let t = T::new().await;
    let (id, people, matches) = semis(&t).await;
    let first = matches
        .iter()
        .find(|m| m["round"] == 1 && m["position"] == 0)
        .unwrap()
        .clone();
    let second = matches
        .iter()
        .find(|m| m["round"] == 1 && m["position"] == 1)
        .unwrap()
        .clone();
    let (a, b) = (first["a"].clone(), first["b"].clone());

    // the score must favour the winner
    let (status, error) = resolve_as(
        &t,
        &id,
        &match_id(&first),
        &t.owner_session,
        json!({ "score_a": 0, "score_b": 1, "winner": a, "reason": "x" }),
    )
    .await;
    assert_eq!(status, Status::BadRequest, "{error}");
    let (status, body) = resolve_as(
        &t,
        &id,
        &match_id(&first),
        &t.owner_session,
        json!({ "score_a": 1, "score_b": 0, "winner": a, "reason": "played" }),
    )
    .await;
    assert_eq!(status, Status::Ok, "{body}");
    // corrected: b goes on, a is back... out
    let (status, body) = resolve_as(
        &t,
        &id,
        &match_id(&first),
        &t.owner_session,
        json!({ "score_a": 0, "score_b": 1, "winner": b, "reason": "wrong screenshot" }),
    )
    .await;
    assert_eq!(status, Status::Ok, "{body}");
    assert_eq!(body["result"]["winner"], b);
    let db = &t.harness.db;
    let final_match = t
        .matches(&id)
        .await
        .into_iter()
        .find(|m| m["round"] == 2)
        .unwrap();
    assert_eq!(final_match["a"], b, "{final_match}");
    let entry_a = db.fetch_tournament_participant(a.as_str().unwrap()).await.unwrap();
    assert_eq!(entry_a.status, v0::TournamentParticipantStatus::Eliminated);
    let entry_b = db.fetch_tournament_participant(b.as_str().unwrap()).await.unwrap();
    assert!(entry_b.status.has_place());

    // the final under way (a report in): no more corrections
    let (status, body) = resolve_as(
        &t,
        &id,
        &match_id(&second),
        &t.owner_session,
        json!({ "score_a": 1, "score_b": 0, "winner": second["a"], "reason": "played" }),
    )
    .await;
    assert_eq!(status, Status::Ok, "{body}");
    let b_entry = db.fetch_tournament_participant(b.as_str().unwrap()).await.unwrap();
    let captain = people
        .iter()
        .find(|p| b_entry.members.contains(&p.user.id))
        .unwrap();
    let (status, body) = t
        .call(
            Method::Post,
            &report_path(&t, &id, &final_match),
            &captain.session,
            Some(json!({ "score_a": 1, "score_b": 0 })),
        )
        .await;
    assert_eq!(status, Status::Ok, "{body}");
    let (status, error) = resolve_as(
        &t,
        &id,
        &match_id(&first),
        &t.owner_session,
        json!({ "score_a": 1, "score_b": 0, "winner": a, "reason": "again" }),
    )
    .await;
    assert_eq!(status, Status::Conflict, "{error}");
    assert_eq!(error["reason"], "decided");
}

/// M5: a referee never decides a match they play in
#[rocket::async_test]
async fn nobody_resolves_their_own_match() {
    let t = T::new().await;
    let id = t.open(json!({})).await;
    let owner = Person {
        user: t.owner.clone(),
        session: t.owner_session.clone(),
    };
    let other = t.person().await;
    t.registered(&id, &owner).await;
    t.registered(&id, &other).await;
    t.step(&id, "start").await;
    let m = t.matches(&id).await.remove(0);
    let (status, error) = resolve_as(
        &t,
        &id,
        &match_id(&m),
        &t.owner_session,
        json!({ "score_a": 1, "score_b": 0, "winner": m["a"], "reason": "mine" }),
    )
    .await;
    assert_eq!(status, Status::Conflict, "{error}");
    assert_eq!(error["reason"], "own_match");
}

/// M6: the sides of a fed match follow the results feeding it, so a write
/// lost halfway is mended by the next change
#[rocket::async_test]
async fn a_lost_fed_write_is_mended_by_the_next_change() {
    let t = T::new().await;
    let (id, _, matches) = semis(&t).await;
    let first = matches
        .iter()
        .find(|m| m["round"] == 1 && m["position"] == 0)
        .unwrap()
        .clone();
    let (status, body) = resolve_as(
        &t,
        &id,
        &match_id(&first),
        &t.owner_session,
        json!({ "score_a": 1, "score_b": 0, "winner": first["a"], "reason": "played" }),
    )
    .await;
    assert_eq!(status, Status::Ok, "{body}");
    let db = &t.harness.db;
    let final_id = t
        .matches(&id)
        .await
        .into_iter()
        .find(|m| m["round"] == 2)
        .map(|m| match_id(&m))
        .unwrap();
    // as if the write placing the winner was lost
    let mut lost = db.fetch_tournament_match(&final_id).await.unwrap();
    let previous = lost.updated_at;
    lost.a = None;
    lost.updated_at = revolt_database::next_stamp(previous);
    assert!(db.update_tournament_match(&lost, previous).await.unwrap());
    let tournament = db.fetch_tournament(&id).await.unwrap();
    revolt_database::progress(db, &tournament, |_| Ok(()))
        .await
        .unwrap();
    let mended = db.fetch_tournament_match(&final_id).await.unwrap();
    assert_eq!(mended.a.as_deref(), first["a"].as_str());
}

/// M8: a substitute accepts the rules for themselves, and a swap hands
/// them the participant role
#[rocket::async_test]
async fn a_substitute_accepts_the_rules_and_takes_over_the_role() {
    let t = T::new().await;
    let role = t.harness.new_role(&t.server, 5, None).await;
    let id = t
        .open(json!({ "team_size": 2, "rules": "Be fair", "rules_acceptance": true, "participant_role": role.id }))
        .await;
    let (captain, mate, sub) = (t.person().await, t.person().await, t.person().await);
    let (_, team) = t
        .register(&id, &captain, json!({ "team_name": "Falcons", "accept_rules": true }))
        .await;
    let pid = team["_id"].as_str().unwrap().to_string();
    t.call(
        Method::Post,
        &t.path(&format!("/{id}/teams/{pid}/invite")),
        &captain.session,
        Some(json!({ "user": mate.user.id })),
    )
    .await;
    let accept = t.path(&format!("/{id}/teams/{pid}/accept"));
    let (status, body) = t
        .call(Method::Post, &accept, &mate.session, Some(json!({ "accept_rules": true })))
        .await;
    assert_eq!(status, Status::Ok, "{body}");
    let (status, body) = t
        .call(
            Method::Post,
            &t.path(&format!("/{id}/teams/{pid}/substitutes")),
            &captain.session,
            Some(json!({ "user": sub.user.id })),
        )
        .await;
    assert_eq!(status, Status::Ok, "{body}");
    let (status, error) = t.call(Method::Post, &accept, &sub.session, None).await;
    assert_eq!(status, Status::BadRequest, "the rules first: {error}");
    let (status, body) = t
        .call(Method::Post, &accept, &sub.session, Some(json!({ "accept_rules": true })))
        .await;
    assert_eq!(status, Status::Ok, "{body}");
    let (status, body) = t
        .call(
            Method::Post,
            &t.path(&format!("/{id}/teams/{pid}/swap")),
            &captain.session,
            Some(json!({ "out": mate.user.id, "in": sub.user.id })),
        )
        .await;
    assert_eq!(status, Status::Ok, "{body}");
    let db = &t.harness.db;
    let entry = db.fetch_tournament_participant(&pid).await.unwrap();
    assert!(entry.rules_accepted_by.contains(&sub.user.id));
    let sub_roles = db.fetch_member(&t.server.id, &sub.user.id).await.unwrap().roles;
    let mate_roles = db.fetch_member(&t.server.id, &mate.user.id).await.unwrap().roles;
    assert!(sub_roles.contains(&role.id), "{sub_roles:?}");
    assert!(!mate_roles.contains(&role.id), "{mate_roles:?}");
}

/// M9: a tournament made under a level lost since keeps what it has; only
/// what changes is held to today's limits, and it still starts
#[rocket::async_test]
async fn a_level_lost_keeps_what_the_tournament_has() {
    let t = free_server().await;
    let id = t.open(json!({ "max_participants": 8 })).await;
    let db = &t.harness.db;
    // as if made at level 3
    revolt_database::change_tournament(db, &id, |x| {
        x.format = v0::TournamentFormat::DoubleElimination;
        x.max_participants = 64;
        Ok(())
    })
    .await
    .unwrap();
    let path = t.path(&format!("/{id}"));
    let (status, body) = t
        .owner_call(Method::Patch, &path, Some(json!({ "name": "Autumn Cup" })))
        .await;
    assert_eq!(status, Status::Ok, "{body}");
    let (status, _) = t
        .owner_call(Method::Patch, &path, Some(json!({ "max_participants": 65 })))
        .await;
    assert_ne!(status, Status::Ok, "a change is held to the limits");
    let (a, b) = (t.person().await, t.person().await);
    t.registered(&id, &a).await;
    t.registered(&id, &b).await;
    let started = t.step(&id, "start").await;
    assert_eq!(started["tournament"]["status"], "Running");
}

/// M10: match rooms must fit in the server's channel list
#[rocket::async_test]
async fn match_rooms_must_fit_in_the_channel_list() {
    let t = T::with(|c| {
        c.features.limits.global.server_channels = 12;
    })
    .await;
    let (status, error) = t
        .owner_call(Method::Post, &t.path(""), Some(body(json!({ "max_participants": 32 }))))
        .await;
    assert_eq!(status, Status::BadRequest, "{error}");
    assert_eq!(error["reason"], "channel_budget");
    t.create(json!({ "max_participants": 4 })).await;
}

/// M11: rooms made at once share one category, and every room is in the
/// server's channel list and its category
#[rocket::async_test]
async fn rooms_made_at_once_share_one_category() {
    let t = T::new().await;
    let (id, _, matches) = semis(&t).await;
    let db = &t.harness.db;
    let ready: Vec<String> = matches
        .iter()
        .filter(|m| m["status"] == "Ready")
        .map(match_id)
        .collect();
    assert_eq!(ready.len(), 2);
    // the category is made again by two rooms at once
    revolt_database::change_tournament(db, &id, |x| {
        x.room_category = None;
        Ok(())
    })
    .await
    .unwrap();
    for m in &ready {
        let found = db.fetch_tournament_match(m).await.unwrap();
        revolt_database::remove_rooms(db, &t.server.id, found).await;
    }
    let tournament = db.fetch_tournament(&id).await.unwrap();
    futures::join!(
        revolt_database::reopen_rooms(db, &tournament, &ready[0]),
        revolt_database::reopen_rooms(db, &tournament, &ready[1]),
    );
    let tournament = db.fetch_tournament(&id).await.unwrap();
    let category = tournament.room_category.clone().expect("a category");
    let server = db.fetch_server(&t.server.id).await.unwrap();
    let categories = server.categories.clone().unwrap_or_default();
    let trophies = categories.iter().filter(|c| c.title.starts_with('🏆')).count();
    assert_eq!(trophies, 2, "the first and one new: {categories:?}");
    let ours = categories.iter().find(|c| c.id == category).unwrap();
    for m in &ready {
        let found = db.fetch_tournament_match(m).await.unwrap();
        for room in [found.text_channel, found.voice_channel].into_iter().flatten() {
            assert!(server.channels.contains(&room), "{room} in the server");
            assert!(ours.channels.contains(&room), "{room} in the category");
        }
    }
}


/// A game from the catalogue: copied onto the tournament with its name and
/// proxied pictures, shown on Discover and the public page, the free-text
/// name kept as the fallback
#[rocket::async_test]
async fn a_tournament_shows_the_game_from_the_catalogue() {
    let t = T::with(|c| {
        c.api.games.igdb_client_id = String::new();
        c.api.games.steam = true;
        c.hosts.january_public = "https://proxy.example".into();
    })
    .await;
    crate::util::games::forget("dota", 10, &["steam:570", "steam:730", "steam:1"]).await;
    let id = t
        .open(json!({
            "public": true,
            "game_name": "Dota 2",
            "game_ref": { "id": "steam:570", "source": "Steam" },
        }))
        .await;
    let tournament = t.tournament(&id).await;
    let game = &tournament["game_ref"];
    assert_eq!(game["id"], "steam:570", "{tournament}");
    assert_eq!(game["name"], "Dota 2");
    assert_eq!(game["source"], "Steam");
    assert!(game["cover"]
        .as_str()
        .unwrap()
        .starts_with("https://proxy.example/proxy?url="));
    assert_eq!(tournament["game"]["name"], "Dota 2");

    // on Discover and the public page
    let (status, list) = t
        .owner_call(Method::Get, "/discover/tournaments?game=dota%202", None)
        .await;
    assert_eq!(status, Status::Ok, "{list}");
    assert_eq!(list["tournaments"][0]["tournament"]["game_ref"]["id"], "steam:570", "{list}");
    let (status, page) = t
        .owner_call(Method::Get, &format!("/discover/tournaments/{id}"), None)
        .await;
    assert_eq!(status, Status::Ok, "{page}");
    assert_eq!(page["tournament"]["game_ref"]["name"], "Dota 2");

    // an unknown game or a source that does not match is refused
    for game_ref in [
        json!({ "id": "steam:1", "source": "Steam" }),
        json!({ "id": "steam:570", "source": "Igdb" }),
    ] {
        let (status, error) = t
            .owner_call(
                Method::Patch,
                &t.path(&format!("/{id}")),
                Some(json!({ "game_ref": game_ref })),
            )
            .await;
        assert_eq!(status, Status::NotFound, "{error}");
        assert_eq!(error["type"], "GameNotFound");
    }
    // another game, then none: the free-text name stays
    let (status, body) = t
        .owner_call(
            Method::Patch,
            &t.path(&format!("/{id}")),
            Some(json!({ "game_ref": { "id": "steam:730", "source": "Steam" } })),
        )
        .await;
    assert_eq!(status, Status::Ok, "{body}");
    assert_eq!(t.tournament(&id).await["game_ref"]["name"], "Counter-Strike 2");
    let (status, body) = t
        .owner_call(
            Method::Patch,
            &t.path(&format!("/{id}")),
            Some(json!({ "remove": ["GameRef"] })),
        )
        .await;
    assert_eq!(status, Status::Ok, "{body}");
    let tournament = t.tournament(&id).await;
    assert!(tournament.get("game_ref").is_none(), "{tournament}");
    assert_eq!(tournament["game"]["name"], "Dota 2");
}

/// E2E E and F: switching the commentary off keeps the object with the
/// reason; the room's name has no words of one language
#[rocket::async_test]
async fn switching_the_commentary_off_says_so() {
    let t = T::new().await;
    let db = &t.harness.db;
    let (id, room, _) = on_air(&t).await;
    let channel = serde_json::to_value(db.fetch_channel(&room).await.unwrap()).unwrap();
    assert_eq!(channel["name"], "🎙️ Spring Cup", "{channel}");

    let (status, body) = t
        .owner_call(
            Method::Patch,
            &t.path(&format!("/{id}")),
            Some(json!({ "remove": ["Commentary"] })),
        )
        .await;
    assert_eq!(status, Status::Ok, "{body}");
    let tournament = t.tournament(&id).await;
    let c = &tournament["commentary"];
    assert_eq!(c["enabled"], false, "{tournament}");
    assert_eq!(c["closed_reason"], "Organiser", "{tournament}");
    assert!(c["closed_at"].is_string(), "{tournament}");
    assert!(tournament.get("commentary_channel").is_none(), "{tournament}");

    // switched on again: open, a new room
    let commentators = c["commentators"].clone();
    let (status, body) = t
        .owner_call(
            Method::Patch,
            &t.path(&format!("/{id}")),
            Some(json!({ "commentary": { "enabled": true, "commentators": commentators } })),
        )
        .await;
    assert_eq!(status, Status::Ok, "{body}");
    let tournament = t.tournament(&id).await;
    assert!(tournament["commentary"].get("closed_reason").is_none(), "{tournament}");
    assert!(tournament["commentary_channel"].is_string(), "{tournament}");
}

/// E2E K: started early by hand, the tournament starts now, in its
/// calendar too
#[rocket::async_test]
async fn an_early_start_moves_the_start_time() {
    let t = T::new().await;
    let id = t.open(json!({ "public": true })).await;
    let (a, b) = (t.person().await, t.person().await);
    t.registered(&id, &a).await;
    t.registered(&id, &b).await;
    let client = &t.harness.client;
    let dtstart = |file: String| {
        file.lines()
            .find(|l| l.starts_with("DTSTART"))
            .map(str::to_string)
            .unwrap_or_default()
    };
    let path = format!("/discover/tournaments/{id}/calendar.ics");
    let before = dtstart(client.get(path.clone()).dispatch().await.into_string().await.unwrap());
    assert!(!before.is_empty());
    t.step(&id, "start").await;
    let started = t.harness.db.fetch_tournament(&id).await.unwrap();
    assert!(started.starts_at <= Timestamp::now_utc(), "{:?}", started.starts_at);
    assert!(started.registration_closes_at <= started.starts_at);
    let after = dtstart(client.get(path).dispatch().await.into_string().await.unwrap());
    assert_ne!(before, after);
}

/// E2E O: a tournament in check-in still taking entries counts as open
/// for registration on Discover
#[rocket::async_test]
async fn check_in_still_counts_as_open_registration() {
    let t = T::new().await;
    let (_, before) = t
        .owner_call(Method::Get, "/discover/tournaments/summary", None)
        .await;
    let id = t.open(json!({ "public": true, "checkin_minutes": 30 })).await;
    t.step(&id, "checkin").await;
    let (status, after) = t
        .owner_call(Method::Get, "/discover/tournaments/summary", None)
        .await;
    assert_eq!(status, Status::Ok, "{after}");
    assert_eq!(
        after["open_registration"].as_u64().unwrap(),
        before["open_registration"].as_u64().unwrap() + 1,
        "{after}"
    );
}

/// E2E P: who was asked to be a substitute is seen by the captain, the
/// person asked and the organisers, not by the other members
#[rocket::async_test]
async fn substitute_invitations_stay_with_the_captain() {
    let t = T::new().await;
    let id = t.open(json!({ "team_size": 2 })).await;
    let (captain, mate, sub) = (t.person().await, t.person().await, t.person().await);
    let (_, team) = t
        .register(&id, &captain, json!({ "team_name": "Falcons" }))
        .await;
    let pid = team["_id"].as_str().unwrap().to_string();
    t.call(
        Method::Post,
        &t.path(&format!("/{id}/teams/{pid}/invite")),
        &captain.session,
        Some(json!({ "user": mate.user.id })),
    )
    .await;
    let (status, body) = t
        .call(Method::Post, &t.path(&format!("/{id}/teams/{pid}/accept")), &mate.session, None)
        .await;
    assert_eq!(status, Status::Ok, "{body}");
    let (status, body) = t
        .call(
            Method::Post,
            &t.path(&format!("/{id}/teams/{pid}/substitutes")),
            &captain.session,
            Some(json!({ "user": sub.user.id })),
        )
        .await;
    assert_eq!(status, Status::Ok, "{body}");
    let list = t.path(&format!("/{id}/participants"));
    let invited_seen_by = |list: &Value| {
        list.as_array()
            .unwrap()
            .iter()
            .find(|p| p["_id"] == pid.as_str())
            .map(|p| p["invited_substitutes"].clone())
            .unwrap_or(Value::Null)
    };
    let (_, seen) = t.call(Method::Get, &list, &captain.session, None).await;
    assert_eq!(invited_seen_by(&seen), json!([sub.user.id]), "{seen}");
    let (_, seen) = t.call(Method::Get, &list, &sub.session, None).await;
    assert_eq!(invited_seen_by(&seen), json!([sub.user.id]), "{seen}");
    let (_, seen) = t.owner_call(Method::Get, &list, None).await;
    assert_eq!(invited_seen_by(&seen), json!([sub.user.id]), "{seen}");
    let (_, seen) = t.call(Method::Get, &list, &mate.session, None).await;
    assert_eq!(invited_seen_by(&seen), Value::Null, "{seen}");
    let (_, view) = t
        .call(Method::Get, &t.path(&format!("/{id}")), &mate.session, None)
        .await;
    assert!(view["entry"].get("invited_substitutes").is_none(), "{view}");
}

/// The game's pictures are stored as the source's addresses and sent
/// through the proxy as configured now: a new proxy host keeps old
/// tournaments' pictures working
#[rocket::async_test]
async fn game_pictures_follow_the_proxy_host() {
    let t = T::with(|c| {
        c.api.games.igdb_client_id = String::new();
        c.api.games.steam = true;
        c.hosts.january_public = "https://old-proxy.example".into();
    })
    .await;
    crate::util::games::forget("dota", 10, &["steam:570"]).await;
    let id = t
        .create(json!({ "game_name": "Dota 2", "game_ref": { "id": "steam:570", "source": "Steam" } }))
        .await;
    let stored = t.harness.db.fetch_tournament(&id).await.unwrap().game_ref.unwrap();
    assert_eq!(
        stored.cover.as_deref(),
        Some("https://cdn.cloudflare.steamstatic.com/steam/apps/570/header.jpg")
    );
    assert!(t.tournament(&id).await["game_ref"]["cover"]
        .as_str()
        .unwrap()
        .starts_with("https://old-proxy.example/proxy?url="));

    let (_, list) = t.owner_call(Method::Get, &t.path(""), None).await;
    let listed = list
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["_id"] == id.as_str())
        .unwrap()["game_ref"]["icon"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(listed.starts_with("https://old-proxy.example/"), "{listed}");

    // the proxy moves: what is stored is sent through the new one
    let mut tournament = t.harness.db.fetch_tournament(&id).await.unwrap();
    let hosts = revolt_database::util::activity::Hosts {
        autumn: String::new(),
        january: "https://new-proxy.example".into(),
    };
    revolt_database::present_tournament(&mut tournament, &hosts);
    let cover = tournament.game_ref.unwrap().cover.unwrap();
    assert!(cover.starts_with("https://new-proxy.example/proxy?url=https%3A%2F%2Fcdn."), "{cover}");
}

async fn starting_today(t: &T) -> u64 {
    let (status, body) = t
        .owner_call(Method::Get, "/discover/tournaments/summary", None)
        .await;
    assert_eq!(status, Status::Ok, "{body}");
    body["starting_today"].as_u64().unwrap()
}

/// E2E B12: "starting today" counts only tournaments still to start, not
/// those running or already over
#[rocket::async_test]
async fn starting_today_leaves_out_what_already_started() {
    let t = T::new().await;
    let before = starting_today(&t).await;
    // started early by hand (so it starts today) and played to the end
    let id = t.open(json!({ "public": true })).await;
    let (a, b) = (t.person().await, t.person().await);
    t.registered(&id, &a).await;
    t.registered(&id, &b).await;
    t.step(&id, "start").await;
    assert_eq!(starting_today(&t).await, before, "running is not starting");
    t.play_out(&id).await;
    assert_eq!(t.tournament(&id).await["status"], "Finished");
    assert_eq!(starting_today(&t).await, before, "finished is not starting");
}

/// Empty, or left out of the JSON
fn empty(value: &Value) -> bool {
    value.is_null() || value.as_array().is_some_and(|a| a.is_empty())
}

/// Security review: people outside the server see a public tournament as
/// Discover shows it, in the server's own routes too: no referees,
/// commentators, creator or match rooms
#[rocket::async_test]
async fn outsiders_see_no_member_details_of_a_tournament() {
    let t = T::new().await;
    let (referee, commentator) = (t.person().await, t.person().await);
    let id = t.open(json!({ "public": true })).await;
    let (status, body) = t
        .owner_call(
            Method::Put,
            &t.path(&format!("/{id}/referees")),
            Some(json!({ "referees": [referee.user.id] })),
        )
        .await;
    assert_eq!(status, Status::Ok, "{body}");
    let (status, body) = t
        .owner_call(
            Method::Patch,
            &t.path(&format!("/{id}")),
            Some(json!({ "commentary": { "enabled": true, "commentators": [commentator.user.id] } })),
        )
        .await;
    assert_eq!(status, Status::Ok, "{body}");
    let (a, b) = (t.person().await, t.person().await);
    t.registered(&id, &a).await;
    t.registered(&id, &b).await;
    t.step(&id, "start").await;

    let outsider = t.outsider().await;
    let private = [&referee.user.id, &commentator.user.id, &t.owner.id];
    let (status, view) = t
        .call(Method::Get, &t.path(&format!("/{id}")), &outsider.session, None)
        .await;
    assert_eq!(status, Status::Ok, "{view}");
    let text = view.to_string();
    for id in private {
        assert!(!text.contains(id.as_str()), "{text}");
    }
    assert!(empty(&view["tournament"]["referees"]), "{view}");
    let (status, list) = t
        .call(Method::Get, &t.path(""), &outsider.session, None)
        .await;
    assert_eq!(status, Status::Ok, "{list}");
    assert_eq!(list.as_array().unwrap().len(), 1, "{list}");
    let text = list.to_string();
    for id in private {
        assert!(!text.contains(id.as_str()), "{text}");
    }

    // the match rooms are the server's: members see them, outsiders do not
    let (status, outside) = t
        .call(Method::Get, &t.path(&format!("/{id}/matches")), &outsider.session, None)
        .await;
    assert_eq!(status, Status::Ok, "{outside}");
    let m = &outside["matches"][0];
    assert!(m["text_channel"].is_null() && m["voice_channel"].is_null(), "{m}");
    let (status, inside) = t
        .call(Method::Get, &t.path(&format!("/{id}/matches")), &a.session, None)
        .await;
    assert_eq!(status, Status::Ok, "{inside}");
    assert!(inside["matches"][0]["text_channel"].is_string(), "{inside}");
    // members still see who referees
    let (_, view) = t
        .call(Method::Get, &t.path(&format!("/{id}")), &b.session, None)
        .await;
    assert_eq!(view["tournament"]["referees"], json!([referee.user.id]));
}

/// Security review: a profile shows outsiders what Discover shows; who
/// accepted the rules stays with the entry; nothing of an age-restricted
/// server for those who may not open it, nor of a server with tournaments
/// off
#[rocket::async_test]
async fn a_profile_shows_outsiders_only_what_discover_shows() {
    let t = T::new().await;
    let referee = t.person().await;
    let id = t
        .open(json!({ "public": true, "rules": "Be fair", "rules_acceptance": true }))
        .await;
    let (status, body) = t
        .owner_call(
            Method::Put,
            &t.path(&format!("/{id}/referees")),
            Some(json!({ "referees": [referee.user.id] })),
        )
        .await;
    assert_eq!(status, Status::Ok, "{body}");
    let (a, b) = (t.person().await, t.person().await);
    let (status, body) = t.register(&id, &a, json!({ "accept_rules": true })).await;
    assert_eq!(status, Status::Ok, "{body}");

    // somebody under age who shares another server with `a`, not this one
    let (mut account, viewer_session, viewer) = t.harness.new_user().await;
    let now = Timestamp::now_utc();
    account.age = Some(revolt_database::AccountAge::declare((
        now.year() - 16,
        u8::from(now.month()),
    )));
    account.save(&t.harness.db).await.unwrap();
    let (other, _) = t.harness.new_server(&a.user).await;
    for user in [&a.user, &viewer] {
        Member::create(&t.harness.db, &other, user, None).await.ok();
    }
    let profile = format!("/users/{}/tournaments", a.user.id);
    let (status, seen) = t.call(Method::Get, &profile, &viewer_session, None).await;
    assert_eq!(status, Status::Ok, "{seen}");
    assert_eq!(seen["entries"].as_array().unwrap().len(), 1, "{seen}");
    let text = seen.to_string();
    assert!(!text.contains(&referee.user.id), "{text}");
    assert!(!text.contains(&t.owner.id), "{text}");
    assert!(empty(&seen["entries"][0]["participant"]["rules_accepted_by"]), "{seen}");

    // a member sees the referees, still not who accepted the rules
    let (_, seen) = t.call(Method::Get, &profile, &b.session, None).await;
    assert_eq!(seen["entries"][0]["tournament"]["referees"], json!([referee.user.id]));
    assert!(empty(&seen["entries"][0]["participant"]["rules_accepted_by"]), "{seen}");
    // the person sees their own entry whole
    let (_, seen) = t.call(Method::Get, &profile, &a.session, None).await;
    assert_eq!(
        seen["entries"][0]["participant"]["rules_accepted_by"],
        json!([a.user.id])
    );

    // age-restricted: not for somebody who may not open it
    let db = &t.harness.db;
    db.update_server(
        &t.server.id,
        &revolt_database::PartialServer {
            nsfw: Some(true),
            ..Default::default()
        },
        vec![],
    )
    .await
    .unwrap();
    let (_, seen) = t.call(Method::Get, &profile, &viewer_session, None).await;
    assert_eq!(seen["entries"], json!([]), "{seen}");
    db.update_server(
        &t.server.id,
        &revolt_database::PartialServer {
            nsfw: Some(false),
            ..Default::default()
        },
        vec![],
    )
    .await
    .unwrap();

    // tournaments off: nothing, even for members
    let (status, body) = t
        .owner_call(
            Method::Patch,
            &format!("/servers/{}", t.server.id),
            Some(json!({ "tournaments": { "enabled": false } })),
        )
        .await;
    assert_eq!(status, Status::Ok, "{body}");
    let (_, seen) = t.call(Method::Get, &profile, &b.session, None).await;
    assert_eq!(seen["entries"], json!([]), "{seen}");
}

/// Security review: a named referee who also plays has no referee powers
/// over their own matches: no disqualifying their own entry or the side
/// they play, and they schedule and set the stream as a side
#[rocket::async_test]
async fn a_playing_referee_has_no_say_over_their_own_matches() {
    let t = T::new().await;
    let id = t
        .open(json!({ "format": "RoundRobin", "round_days": 2, "starts_at": at(10), "registration_closes_at": at(5) }))
        .await;
    let (referee, b) = (t.person().await, t.person().await);
    let (status, body) = t
        .owner_call(
            Method::Put,
            &t.path(&format!("/{id}/referees")),
            Some(json!({ "referees": [referee.user.id] })),
        )
        .await;
    assert_eq!(status, Status::Ok, "{body}");
    let own = t.registered(&id, &referee).await["_id"].as_str().unwrap().to_string();
    let other = t.registered(&id, &b).await["_id"].as_str().unwrap().to_string();
    t.step(&id, "start").await;
    let m = match_id(&t.matches(&id).await.remove(0));

    for entry in [&other, &own] {
        let (status, error) = t
            .call(
                Method::Post,
                &t.path(&format!("/{id}/participants/{entry}/disqualify")),
                &referee.session,
                Some(json!({ "reason": "cheating" })),
            )
            .await;
        assert_eq!(status, Status::Conflict, "{error}");
        assert_eq!(error["reason"], "own_match");
    }

    // a time is proposed, not set
    let (status, body) = t
        .call(
            Method::Post,
            &t.path(&format!("/{id}/matches/{m}/schedule")),
            &referee.session,
            Some(json!({ "at": at(60 * 24) })),
        )
        .await;
    assert_eq!(status, Status::Ok, "{body}");
    assert!(body["proposal"].is_object(), "{body}");
    assert!(body.get("scheduled_at").is_none(), "{body}");

    // the stream is set as a side: no referee decision in the log
    let (status, body) = t
        .call(
            Method::Post,
            &t.path(&format!("/{id}/matches/{m}/stream")),
            &referee.session,
            Some(json!({ "url": "https://example.com/live" })),
        )
        .await;
    assert_eq!(status, Status::Ok, "{body}");
    let (_, log) = t
        .owner_call(Method::Get, &t.path(&format!("/{id}/log")), None)
        .await;
    assert!(
        !log.as_array().unwrap().iter().any(|e| e["action"] == "Stream"),
        "{log}"
    );
}

/// Security review: the roles set on a tournament are handed out only by
/// those who rank above them: approving, starting and deciding the final;
/// running it again leaves out the roles you could not set
#[rocket::async_test]
async fn roles_are_handed_out_only_by_those_above_them() {
    let t = T::new().await;
    // made first: it ranks above the organiser's role
    let prize = t.harness.new_role(&t.server, 0, None).await;
    let organiser = t.person().await;
    t.grant(&organiser.user.id, ChannelPermission::ManageTournaments as u64)
        .await;
    let id = t
        .open(json!({
            "eligibility": { "approval_required": true },
            "participant_role": prize.id,
            "champion_role": prize.id
        }))
        .await;
    let (p, q) = (t.person().await, t.person().await);
    let mut entries = vec![];
    for person in [&p, &q] {
        let (status, entry) = t.register(&id, person, json!({})).await;
        assert_eq!(status, Status::Ok, "{entry}");
        assert_eq!(entry["status"], "Pending");
        entries.push(entry["_id"].as_str().unwrap().to_string());
    }
    let approve = t.path(&format!("/{id}/participants/{}/approve", entries[0]));
    let (status, error) = t.call(Method::Post, &approve, &organiser.session, None).await;
    assert_eq!(status, Status::Forbidden, "{error}");
    assert_eq!(error["type"], "NotElevated");
    for entry in &entries {
        let (status, body) = t
            .owner_call(
                Method::Post,
                &t.path(&format!("/{id}/participants/{entry}/approve")),
                None,
            )
            .await;
        assert_eq!(status, Status::Ok, "{body}");
    }

    // a copy by the organiser leaves the roles out
    let (status, copy) = t
        .call(
            Method::Post,
            &t.path(&format!("/{id}/clone")),
            &organiser.session,
            Some(json!({})),
        )
        .await;
    assert_eq!(status, Status::Ok, "{copy}");
    assert!(copy["tournament"]["participant_role"].is_null(), "{copy}");
    assert!(copy["tournament"]["champion_role"].is_null(), "{copy}");

    let (status, error) = t
        .call(
            Method::Post,
            &t.path(&format!("/{id}/state")),
            &organiser.session,
            Some(json!({ "to": "start" })),
        )
        .await;
    assert_eq!(status, Status::Forbidden, "{error}");
    assert_eq!(error["type"], "NotElevated");
    t.step(&id, "start").await;

    // the final: a named referee without the rank may not decide it
    let referee = t.person().await;
    let (status, body) = t
        .owner_call(
            Method::Put,
            &t.path(&format!("/{id}/referees")),
            Some(json!({ "referees": [referee.user.id] })),
        )
        .await;
    assert_eq!(status, Status::Ok, "{body}");
    let m = t.matches(&id).await.remove(0);
    let decision = json!({ "score_a": 1, "score_b": 0, "winner": m["a"], "reason": "played" });
    let (status, error) =
        resolve_as(&t, &id, &match_id(&m), &referee.session, decision.clone()).await;
    assert_eq!(status, Status::Forbidden, "{error}");
    assert_eq!(error["type"], "NotElevated");
    let (status, body) =
        resolve_as(&t, &id, &match_id(&m), &t.owner_session, decision).await;
    assert_eq!(status, Status::Ok, "{body}");
    assert_eq!(t.tournament(&id).await["status"], "Finished");
}

/// Security review: commentators (and referees) act on the commentary only
/// while they are members who are not timed out
#[rocket::async_test]
async fn a_timed_out_commentator_cannot_steer_the_commentary() {
    let t = T::new().await;
    let (id, _room, commentator) = on_air(&t).await;
    let m = match_id(&t.matches(&id).await.remove(0));
    let point = t.path(&format!("/{id}/commentary/match"));
    let (status, body) = t
        .call(Method::Post, &point, &commentator.session, Some(json!({ "match": m })))
        .await;
    assert_eq!(status, Status::Ok, "{body}");

    let db = &t.harness.db;
    let mut member = db
        .fetch_member(&t.server.id, &commentator.user.id)
        .await
        .unwrap();
    member
        .update(
            db,
            revolt_database::PartialMember {
                timeout: Some(Timestamp::now_utc() + Duration::hours(1)),
                ..Default::default()
            },
            vec![],
        )
        .await
        .unwrap();
    let (status, error) = t
        .call(Method::Post, &point, &commentator.session, Some(json!({ "match": m })))
        .await;
    assert_eq!(status, Status::Forbidden, "{error}");
    let (status, error) = t
        .call(
            Method::Post,
            &t.path(&format!("/{id}/commentary/open")),
            &commentator.session,
            None,
        )
        .await;
    assert_eq!(status, Status::Forbidden, "{error}");
}

/// A text channel of the test server, for announcements
async fn announce_channel(t: &T) -> String {
    let server = t.harness.db.fetch_server(&t.server.id).await.unwrap();
    t.harness.new_channel(&server).await.id().to_string()
}

/// The system messages of a channel, oldest first
async fn notices_in(t: &T, channel: &str) -> Vec<revolt_database::Message> {
    let mut messages = t
        .harness
        .db
        .fetch_messages(revolt_database::MessageQuery {
            filter: revolt_database::MessageFilter {
                channel: Some(channel.to_string()),
                ..Default::default()
            },
            limit: Some(100),
            time_period: revolt_database::MessageTimePeriod::Absolute {
                before: None,
                after: None,
                sort: None,
            },
        })
        .await
        .unwrap();
    messages.retain(|m| m.system.is_some());
    messages.sort_by(|a, b| a.id.cmp(&b.id));
    messages
}

fn mentioned(message: &revolt_database::Message) -> Vec<String> {
    let mut people = message.mentions.clone().unwrap_or_default();
    people.sort();
    people
}

fn sorted(people: &[&Person]) -> Vec<String> {
    let mut ids: Vec<String> = people.iter().map(|p| p.user.id.clone()).collect();
    ids.sort();
    ids
}

#[rocket::async_test]
async fn opening_the_check_in_mentions_who_has_to_check_in_and_reminds_once() {
    let t = T::new().await;
    let channel = announce_channel(&t).await;
    let id = t
        .open(json!({
            "max_participants": 4,
            "checkin_minutes": 30,
            "starts_at": at(60),
            "registration_closes_at": at(20),
            "announce_channel": channel,
        }))
        .await;
    let (a, b, c, gone) = (
        t.person().await,
        t.person().await,
        t.person().await,
        t.person().await,
    );
    for p in [&a, &b, &c, &gone] {
        t.registered(&id, p).await;
    }
    // who left the server is not mentioned any more
    let db = &t.harness.db;
    let server = db.fetch_server(&t.server.id).await.unwrap();
    db.fetch_member(&t.server.id, &gone.user.id)
        .await
        .unwrap()
        .remove(db, &server, revolt_database::RemovalIntention::Leave, true)
        .await
        .unwrap();

    t.step(&id, "checkin").await;
    let open: Vec<_> = notices_in(&t, &channel)
        .await
        .into_iter()
        .filter(|m| {
            matches!(
                &m.system,
                Some(revolt_database::SystemMessage::TournamentCheckinOpen { id: of, .. }) if of == &id
            )
        })
        .collect();
    assert_eq!(open.len(), 1);
    assert_eq!(mentioned(&open[0]), sorted(&[&a, &b, &c]));

    // a and c check in; ten minutes before the start b is reminded, once
    for p in [&a, &c] {
        let (status, body) = t
            .call(Method::Post, &t.path(&format!("/{id}/checkin")), &p.session, None)
            .await;
        assert_eq!(status, Status::Ok, "{body}");
    }
    let report = revolt_database::run_tournament_pass(db, Timestamp::now_utc() + Duration::minutes(40))
        .await
        .unwrap();
    assert_eq!(report.checkin_reminders, 0, "too early: {report:?}");
    for expected in [1, 0] {
        let report =
            revolt_database::run_tournament_pass(db, Timestamp::now_utc() + Duration::minutes(51))
                .await
                .unwrap();
        assert_eq!(report.checkin_reminders, expected, "{report:?}");
    }
    let reminders: Vec<_> = notices_in(&t, &channel)
        .await
        .into_iter()
        .filter(|m| {
            matches!(
                &m.system,
                Some(revolt_database::SystemMessage::TournamentCheckinReminder { .. })
            )
        })
        .collect();
    assert_eq!(reminders.len(), 1);
    assert_eq!(mentioned(&reminders[0]), sorted(&[&b]));

    // at the start b, who never checked in, is told they lost the place
    t.step(&id, "start").await;
    let missed: Vec<_> = notices_in(&t, &channel)
        .await
        .into_iter()
        .filter(|m| {
            matches!(
                &m.system,
                Some(revolt_database::SystemMessage::TournamentCheckinMissed { .. })
            )
        })
        .collect();
    assert_eq!(missed.len(), 1);
    assert_eq!(mentioned(&missed[0]), sorted(&[&b]));
}

#[rocket::async_test]
async fn cancelling_tells_everyone_entered() {
    let t = T::new().await;
    let channel = announce_channel(&t).await;
    let id = t.open(json!({ "announce_channel": channel })).await;
    let (a, b) = (t.person().await, t.person().await);
    t.registered(&id, &a).await;
    t.registered(&id, &b).await;
    t.step(&id, "cancel").await;
    let cancelled: Vec<_> = notices_in(&t, &channel)
        .await
        .into_iter()
        .filter(|m| {
            matches!(
                &m.system,
                Some(revolt_database::SystemMessage::TournamentCancelled { id: of, reason: None, .. }) if of == &id
            )
        })
        .collect();
    assert_eq!(cancelled.len(), 1);
    assert_eq!(mentioned(&cancelled[0]), sorted(&[&a, &b]));

    // too few at the start: called off on its own, and it says why
    let lonely = t
        .create(json!({
            "starts_at": at(30),
            "registration_closes_at": at(15),
            "announce_channel": channel,
        }))
        .await;
    t.step(&lonely, "open").await;
    t.registered(&lonely, &a).await;
    let report = revolt_database::run_tournament_pass(
        &t.harness.db,
        Timestamp::now_utc() + Duration::minutes(31),
    )
    .await
    .unwrap();
    assert_eq!(report.cancelled, 1, "{report:?}");
    let cancelled: Vec<_> = notices_in(&t, &channel)
        .await
        .into_iter()
        .filter(|m| {
            matches!(
                &m.system,
                Some(revolt_database::SystemMessage::TournamentCancelled { id: of, reason: Some(reason), .. })
                    if of == &lonely && reason == "not_enough_participants"
            )
        })
        .collect();
    assert_eq!(cancelled.len(), 1);
    assert_eq!(mentioned(&cancelled[0]), sorted(&[&a]));
}

#[rocket::async_test]
async fn a_new_start_time_tells_everyone_entered() {
    let t = T::new().await;
    let channel = announce_channel(&t).await;
    let id = t.open(json!({ "announce_channel": channel })).await;
    let a = t.person().await;
    t.registered(&id, &a).await;
    let (status, body) = t
        .owner_call(
            Method::Patch,
            &t.path(&format!("/{id}")),
            Some(json!({ "starts_at": at(180) })),
        )
        .await;
    assert_eq!(status, Status::Ok, "{body}");
    let moved: Vec<_> = notices_in(&t, &channel)
        .await
        .into_iter()
        .filter(|m| {
            matches!(
                &m.system,
                Some(revolt_database::SystemMessage::TournamentRescheduled { .. })
            )
        })
        .collect();
    assert_eq!(moved.len(), 1);
    assert_eq!(mentioned(&moved[0]), sorted(&[&a]));
    // a change of the name alone tells nobody
    let (status, _) = t
        .owner_call(
            Method::Patch,
            &t.path(&format!("/{id}")),
            Some(json!({ "name": "Winter Cup" })),
        )
        .await;
    assert_eq!(status, Status::Ok);
    assert_eq!(notices_in(&t, &channel).await.len(), 2, "opened, moved");
}

#[rocket::async_test]
async fn a_team_invitation_reaches_the_invited_person() {
    let t = T::new().await;
    let id = t.open(json!({ "team_size": 2 })).await;
    let captain = t.person().await;
    let (status, team) = t
        .register(&id, &captain, json!({ "team_name": "Falcons" }))
        .await;
    assert_eq!(status, Status::Ok, "{team}");
    let pid = team["_id"].as_str().unwrap();
    let invited = t.person().await;
    let (status, body) = t
        .call(
            Method::Post,
            &t.path(&format!("/{id}/teams/{pid}/invite")),
            &captain.session,
            Some(json!({ "user": invited.user.id })),
        )
        .await;
    assert_eq!(status, Status::Ok, "{body}");
    let sent = revolt_database::sent_tournament_notices::of(&id);
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0].pushed, vec![invited.user.id.clone()]);
    assert!(sent[0].mentioned.is_empty());
    assert!(sent[0].body.contains("Falcons"), "{}", sent[0].body);
}

#[rocket::async_test]
async fn without_rooms_a_match_is_called_in_the_announcement_channel() {
    let t = free_server().await;
    let channel = announce_channel(&t).await;
    let id = t.open(json!({ "announce_channel": channel })).await;
    let (a, b) = (t.person().await, t.person().await);
    t.registered(&id, &a).await;
    t.registered(&id, &b).await;
    t.step(&id, "start").await;
    let m = t.matches(&id).await.remove(0);
    assert!(m["text_channel"].is_null(), "no rooms on the free level");
    assert!(m["called_at"].is_string(), "{m}");
    let calls: Vec<_> = notices_in(&t, &channel)
        .await
        .into_iter()
        .filter(|x| {
            matches!(
                &x.system,
                Some(revolt_database::SystemMessage::TournamentMatchReady { match_id, .. })
                    if Some(match_id.as_str()) == m["_id"].as_str()
            )
        })
        .collect();
    assert_eq!(calls.len(), 1);
    assert_eq!(mentioned(&calls[0]), sorted(&[&a, &b]));
}

#[rocket::async_test]
async fn a_match_nobody_was_called_to_is_never_a_no_show() {
    let t = free_server().await;
    let id = t.open(json!({})).await;
    let (a, b) = (t.person().await, t.person().await);
    t.registered(&id, &a).await;
    t.registered(&id, &b).await;
    t.step(&id, "start").await;
    let m = t.matches(&id).await.remove(0);
    assert!(m["called_at"].is_null(), "no room, no channel: {m}");
    let db = &t.harness.db;
    let report = revolt_database::run_tournament_pass(db, Timestamp::now_utc() + Duration::minutes(11))
        .await
        .unwrap();
    assert_eq!(report.no_shows + report.disputed, 0, "{report:?}");
    assert_eq!(t.matches(&id).await[0]["status"], "Ready");

    // a channel set later: crond calls them, and the wait counts from then
    let channel = announce_channel(&t).await;
    let (status, body) = t
        .owner_call(
            Method::Patch,
            &t.path(&format!("/{id}")),
            Some(json!({ "announce_channel": channel })),
        )
        .await;
    assert_eq!(status, Status::Ok, "{body}");
    let report = revolt_database::run_tournament_pass(db, Timestamp::now_utc() + Duration::minutes(12))
        .await
        .unwrap();
    assert_eq!(report.called, 1, "{report:?}");
    assert_eq!(report.no_shows + report.disputed, 0, "{report:?}");
    assert!(t.matches(&id).await[0]["called_at"].is_string());
    let report = revolt_database::run_tournament_pass(db, Timestamp::now_utc() + Duration::minutes(11))
        .await
        .unwrap();
    assert_eq!(report.disputed, 1, "{report:?}");
}

#[rocket::async_test]
async fn a_report_asks_the_other_side_and_a_dispute_the_referees() {
    let t = T::new().await;
    let (id, a, b, m) = duel(&t).await;
    let room = t.matches(&id).await[0]["text_channel"]
        .as_str()
        .expect("a room")
        .to_string();
    t.call(
        Method::Post,
        &report_path(&t, &id, &m),
        &a.session,
        Some(json!({ "score_a": 1, "score_b": 0 })),
    )
    .await;
    let asked: Vec<_> = notices_in(&t, &room)
        .await
        .into_iter()
        .filter(|x| {
            matches!(
                &x.system,
                Some(revolt_database::SystemMessage::TournamentResultReported { score_a: 1, score_b: 0, .. })
            )
        })
        .collect();
    assert_eq!(asked.len(), 1);
    assert_eq!(mentioned(&asked[0]), sorted(&[&b]));
    t.call(
        Method::Post,
        &report_path(&t, &id, &m),
        &b.session,
        Some(json!({ "score_a": 0, "score_b": 1 })),
    )
    .await;
    let disputed: Vec<_> = notices_in(&t, &room)
        .await
        .into_iter()
        .filter(|x| {
            matches!(
                &x.system,
                Some(revolt_database::SystemMessage::TournamentMatchDisputed { reason, .. }) if reason == "reports_differ"
            )
        })
        .collect();
    assert_eq!(disputed.len(), 1);
    // no referee named: the organiser who made it
    assert_eq!(mentioned(&disputed[0]), vec![t.owner.id.clone()]);
}

/// The champion role needs a rank above it only for the step that ends the
/// tournament: a semi-final ends nothing; the other semi-final does once
/// the finalist waiting for its winner is out of play (the final goes to
/// that winner at once)
#[rocket::async_test]
async fn only_the_step_that_ends_the_tournament_needs_the_champion_rank() {
    let t = T::new().await;
    // made first: it ranks above everyone but the owner
    let prize = t.harness.new_role(&t.server, 0, None).await;
    let id = t.open(json!({ "champion_role": prize.id })).await;
    for _ in 0..4 {
        let p = t.person().await;
        t.registered(&id, &p).await;
    }
    t.step(&id, "start").await;
    let matches = t.matches(&id).await;
    let referee = t.person().await;
    let (status, body) = t
        .owner_call(
            Method::Put,
            &t.path(&format!("/{id}/referees")),
            Some(json!({ "referees": [referee.user.id] })),
        )
        .await;
    assert_eq!(status, Status::Ok, "{body}");
    let semis: Vec<Value> = matches.into_iter().filter(|m| m["round"] == 1).collect();
    assert_eq!(semis.len(), 2);
    let decision =
        |m: &Value| json!({ "score_a": 1, "score_b": 0, "winner": m["a"], "reason": "played" });

    // a semi-final ends nothing
    let (status, body) =
        resolve_as(&t, &id, &match_id(&semis[0]), &referee.session, decision(&semis[0])).await;
    assert_eq!(status, Status::Ok, "{body}");
    assert_eq!(t.tournament(&id).await["status"], "Running");

    // the finalist is out: the other semi-final now ends the tournament
    let (status, body) = t
        .owner_call(
            Method::Post,
            &t.path(&format!(
                "/{id}/participants/{}/disqualify",
                semis[0]["a"].as_str().unwrap()
            )),
            Some(json!({ "reason": "cheating" })),
        )
        .await;
    assert_eq!(status, Status::Ok, "{body}");
    let (status, error) =
        resolve_as(&t, &id, &match_id(&semis[1]), &referee.session, decision(&semis[1])).await;
    assert_eq!(status, Status::Forbidden, "{error}");
    assert_eq!(error["type"], "NotElevated");
    assert_eq!(t.tournament(&id).await["status"], "Running");
    let (status, body) =
        resolve_as(&t, &id, &match_id(&semis[1]), &t.owner_session, decision(&semis[1])).await;
    assert_eq!(status, Status::Ok, "{body}");
    let done = t.tournament(&id).await;
    assert_eq!(done["status"], "Finished", "{done}");
    assert_eq!(done["champion"], semis[1]["a"], "{done}");
}

/// A weekly tournament made by an organiser, its champion role set by the
/// owner above them
async fn weekly_by(t: &T, organiser: &Person, below: &str, above: &str) -> String {
    let (status, body) = t
        .call(
            Method::Post,
            &t.path(""),
            &organiser.session,
            Some(body(json!({ "repeat_weekly": true, "participant_role": below }))),
        )
        .await;
    assert_eq!(status, Status::Ok, "{body}");
    let id = body["tournament"]["_id"].as_str().unwrap().to_string();
    let (status, body) = t
        .owner_call(
            Method::Patch,
            &t.path(&format!("/{id}")),
            Some(json!({ "champion_role": above })),
        )
        .await;
    assert_eq!(status, Status::Ok, "{body}");
    t.step(&id, "open").await;
    let (a, b) = (t.person().await, t.person().await);
    t.registered(&id, &a).await;
    t.registered(&id, &b).await;
    t.step(&id, "start").await;
    t.play_out(&id).await;
    id
}

/// The next edition of a weekly tournament, made by crond
async fn next_edition(t: &T, id: &str) -> v0::Tournament {
    let db = &t.harness.db;
    let report = revolt_database::run_tournament_pass(db, Timestamp::now_utc())
        .await
        .unwrap();
    assert_eq!(report.repeated, 1, "{report:?}");
    let finished = db.fetch_tournament(id).await.unwrap();
    db.fetch_tournament(finished.next_edition.as_deref().unwrap())
        .await
        .unwrap()
}

/// The weekly repeat acts in its creator's name: it keeps only the roles
/// they could set themselves, as "run again" does
#[rocket::async_test]
async fn a_weekly_edition_keeps_only_the_roles_its_creator_can_give() {
    let t = T::new().await;
    let above = t.harness.new_role(&t.server, 0, None).await;
    let organiser = t.person().await;
    t.grant(&organiser.user.id, ChannelPermission::ManageTournaments as u64)
        .await;
    // ranks below every role there is now (the organiser's too)
    let server = t.harness.db.fetch_server(&t.server.id).await.unwrap();
    let below = t.harness.new_role(&server, 0, None).await;
    let id = weekly_by(&t, &organiser, &below.id, &above.id).await;
    let next = next_edition(&t, &id).await;
    assert_eq!(next.creator, organiser.user.id);
    assert_eq!(next.participant_role.as_deref(), Some(below.id.as_str()));
    assert_eq!(next.champion_role, None);
}

/// A creator no longer in the server gives no role at all
#[rocket::async_test]
async fn a_weekly_edition_of_a_creator_who_left_has_no_roles() {
    let t = T::new().await;
    let above = t.harness.new_role(&t.server, 0, None).await;
    let organiser = t.person().await;
    t.grant(&organiser.user.id, ChannelPermission::ManageTournaments as u64)
        .await;
    // ranks below every role there is now (the organiser's too)
    let server = t.harness.db.fetch_server(&t.server.id).await.unwrap();
    let below = t.harness.new_role(&server, 0, None).await;
    let id = weekly_by(&t, &organiser, &below.id, &above.id).await;
    let (status, body) = t
        .owner_call(
            Method::Delete,
            &format!("/servers/{}/members/{}", t.server.id, organiser.user.id),
            None,
        )
        .await;
    assert_eq!(status, Status::NoContent, "{body}");
    let next = next_edition(&t, &id).await;
    assert_eq!(next.participant_role, None);
    assert_eq!(next.champion_role, None);
}

// ---- leagues (proposal 0030) ----

/// A season straight in the database: one game, one region, open now
async fn league_season(t: &T, game: &str, region: v0::TournamentRegion, min_entries: u32) -> String {
    let now = Timestamp::now_utc();
    let season = v0::LeagueSeason {
        id: ulid::Ulid::new().to_string(),
        name: format!("Season {game}"),
        game: v0::LeagueGame {
            id: game.to_string(),
            name: game.to_string(),
            cover: None,
        },
        region,
        starts_at: now - Duration::days(1),
        ends_at: now + Duration::days(30),
        points: v0::LeaguePoints {
            first: 100,
            second: 70,
            top4: 50,
            top8: 30,
            played: 10,
        },
        best_results: 5,
        per_server: 2,
        min_entries,
        prizes: vec![v0::LeaguePrize {
            from: 1,
            to: 1,
            wings: None,
            note: Some("To be decided".into()),
        }],
        closed_at: None,
        final_table: None,
        prize_hooks: None,
        created_by: "staff".into(),
        created_at: now,
        updated_at: now,
    };
    t.harness.db.insert_league_season(&season).await.unwrap();
    season.id
}

/// A public Dota 2 tournament of `teams` Zrzur teams (2 players each),
/// played out: the better seed wins. Returns the tournament and each
/// (team, entry, captain).
async fn league_tournament(t: &T, teams: usize, extra: Value) -> (String, Vec<(String, String, Person)>) {
    let mut base = json!({
        "public": true,
        "team_size": 2,
        "game_name": "Dota 2",
        "game_ref": { "id": "steam:570", "source": "Steam" },
    });
    for (key, value) in extra.as_object().unwrap() {
        base[key] = value.clone();
    }
    let id = t.open(base).await;
    let mut entries = vec![];
    for _ in 0..teams {
        let (captain, mate) = (t.person().await, t.person().await);
        let team = zrzur_team(t, &captain, &[(&mate, v0::TeamRole::Member)]).await;
        let (status, entry) = t
            .register(&id, &captain, json!({ "team": team, "roster": [captain.user.id, mate.user.id] }))
            .await;
        assert_eq!(status, Status::Ok, "{entry}");
        let pid = entry["_id"].as_str().unwrap().to_string();
        let (status, body) = t
            .call(Method::Post, &t.path(&format!("/{id}/teams/{pid}/accept")), &mate.session, None)
            .await;
        assert_eq!(status, Status::Ok, "{body}");
        entries.push((team, pid, captain));
    }
    t.step(&id, "start").await;
    t.play_out(&id).await;
    assert_eq!(t.tournament(&id).await["status"], "Finished");
    (id, entries)
}

async fn league_t() -> T {
    let t = T::with(|c| {
        c.api.games.igdb_client_id = String::new();
        c.api.games.steam = true;
    })
    .await;
    crate::util::games::forget("dota", 10, &["steam:570", "steam:730"]).await;
    t
}

#[rocket::async_test]
async fn a_finished_team_tournament_gives_league_points() {
    let t = league_t().await;
    let global = league_season(&t, "steam:570", v0::TournamentRegion::All, 4).await;
    let other_game = league_season(&t, "steam:730", v0::TournamentRegion::All, 4).await;
    let europe = league_season(&t, "steam:570", v0::TournamentRegion::Europe, 4).await;
    let (id, entries) = league_tournament(&t, 4, json!({})).await;
    let champion = t.tournament(&id).await["champion"].as_str().unwrap().to_string();

    let (status, table) = t.owner_call(Method::Get, &format!("/leagues/{global}"), None).await;
    assert_eq!(status, Status::Ok, "{table}");
    assert_eq!(table["season"]["state"], "Active");
    assert_eq!(table["total"], 4, "{table}");
    let rows = table["rows"].as_array().unwrap();
    // four entries: half points (fewer than 8)
    let points: Vec<u64> = rows.iter().map(|r| r["points"].as_u64().unwrap()).collect();
    assert_eq!(points, vec![50, 35, 25, 25], "{table}");
    let ranks: Vec<u64> = rows.iter().map(|r| r["rank"].as_u64().unwrap()).collect();
    assert_eq!(ranks, vec![1, 2, 3, 3], "semi-final losers share third");
    let (winner_team, _, captain) = entries.iter().find(|(_, pid, _)| pid == &champion).unwrap();
    assert_eq!(rows[0]["team"]["_id"], winner_team.as_str());
    assert_eq!(rows[0]["titles"], 1);
    assert_eq!(rows[0]["played"], 1);

    // another game, and a region the tournament (open to all) is not in
    for season in [&other_game, &europe] {
        let (_, table) = t.owner_call(Method::Get, &format!("/leagues/{season}"), None).await;
        assert_eq!(table["total"], 0, "{season}: {table}");
    }

    // the team's detail and its badge
    let (status, detail) = t
        .call(Method::Get, &format!("/leagues/{global}/teams/{winner_team}"), &captain.session, None)
        .await;
    assert_eq!(status, Status::Ok, "{detail}");
    assert_eq!(detail["row"]["rank"], 1);
    assert_eq!(detail["results"][0]["tournament"], id.as_str());
    assert_eq!(detail["results"][0]["placement"], 1);
    assert_eq!(detail["results"][0]["entries"], 4);
    assert_eq!(detail["results"][0]["counted"], true);
    let (status, badges) = t
        .call(Method::Get, &format!("/teams/{winner_team}/leagues"), &captain.session, None)
        .await;
    assert_eq!(status, Status::Ok, "{badges}");
    assert_eq!(badges.as_array().unwrap().len(), 1, "{badges}");
    assert_eq!(badges[0]["season"], global.as_str());
    assert_eq!(badges[0]["rank"], 1);
    assert_eq!(badges[0]["state"], "Active");
}

#[rocket::async_test]
async fn small_private_or_off_season_tournaments_give_no_points() {
    let t = league_t().await;
    let strict = league_season(&t, "steam:570", v0::TournamentRegion::All, 5).await;
    // four teams: below this season's five
    league_tournament(&t, 4, json!({})).await;
    let (_, table) = t.owner_call(Method::Get, &format!("/leagues/{strict}"), None).await;
    assert_eq!(table["total"], 0, "{table}");

    // a regional season counts its region; a private tournament never counts
    let mena = league_season(&t, "steam:730", v0::TournamentRegion::Mena, 4).await;
    let (_, entries) = league_tournament(
        &t,
        4,
        json!({ "region": "Gulf", "game_name": "Counter-Strike 2", "game_ref": { "id": "steam:730", "source": "Steam" } }),
    )
    .await;
    let (_, table) = t.owner_call(Method::Get, &format!("/leagues/{mena}"), None).await;
    assert_eq!(table["total"], 4, "Gulf counts in MENA: {table}");
    league_tournament(
        &t,
        4,
        json!({ "public": false, "region": "Gulf", "game_name": "Counter-Strike 2", "game_ref": { "id": "steam:730", "source": "Steam" } }),
    )
    .await;
    let (_, table) = t.owner_call(Method::Get, &format!("/leagues/{mena}"), None).await;
    assert_eq!(table["total"], 4, "the private one adds nobody: {table}");
    for row in table["rows"].as_array().unwrap() {
        assert_eq!(row["played"], 1, "{table}");
    }

    // a disbanded team drops out of the table
    let (team, _, captain) = &entries[0];
    let name = t.harness.db.fetch_team(team).await.unwrap().name;
    let (status, body) = t
        .call(Method::Delete, &format!("/teams/{team}"), &captain.session, Some(json!({ "name": name })))
        .await;
    assert!(status == Status::Ok || status == Status::NoContent, "{body}");
    let (_, table) = t.owner_call(Method::Get, &format!("/leagues/{mena}"), None).await;
    assert_eq!(table["total"], 3, "{table}");
}

#[rocket::async_test]
async fn a_season_past_its_end_closes_and_keeps_its_table() {
    let t = league_t().await;
    let season = league_season(&t, "steam:570", v0::TournamentRegion::All, 4).await;
    let (_, entries) = league_tournament(&t, 4, json!({})).await;

    // the end passes
    let mut stored = t.harness.db.fetch_league_season(&season).await.unwrap();
    stored.ends_at = Timestamp::now_utc() - Duration::minutes(1);
    t.harness.db.save_league_season(&stored).await.unwrap();

    let (status, table) = t.owner_call(Method::Get, &format!("/leagues/{season}"), None).await;
    assert_eq!(status, Status::Ok, "{table}");
    assert_eq!(table["season"]["state"], "Closed");
    let frozen = table["season"]["final_table"].as_array().unwrap().clone();
    assert_eq!(frozen.len(), 4);
    let hooks = table["season"]["prize_hooks"].as_array().unwrap();
    assert_eq!(hooks.len(), 1, "first place only: {hooks:?}");
    assert_eq!(hooks[0]["place"], 1);
    assert_eq!(hooks[0]["status"], "NotAwarded");
    assert!(hooks[0]["wings"].is_null(), "no amount decided");

    // a closed season ignores later tournaments
    league_tournament(&t, 4, json!({})).await;
    let (_, again) = t.owner_call(Method::Get, &format!("/leagues/{season}"), None).await;
    assert_eq!(again["rows"], table["rows"]);

    // badges: a closed season shows top-3 finishes only
    let mut with_badge = 0;
    for (team, _, captain) in &entries {
        let (_, badges) = t.call(Method::Get, &format!("/teams/{team}/leagues"), &captain.session, None).await;
        for badge in badges.as_array().unwrap() {
            assert_eq!(badge["state"], "Closed");
            assert!(badge["rank"].as_u64().unwrap() <= 3);
            with_badge += 1;
        }
    }
    assert_eq!(with_badge, 4, "ranks 1, 2, 3, 3");
}

/// Someone invited, taken back and invited again gets one push; and nobody
/// invites a person who blocked them, or whom they blocked
#[rocket::async_test]
async fn invitations_push_once_and_respect_blocks() {
    let t = T::new().await;
    let id = t.open(json!({ "team_size": 3 })).await;
    let (captain, invited, blocker) = (t.person().await, t.person().await, t.person().await);
    let (_, team) = t.register(&id, &captain, json!({ "team_name": "Falcons" })).await;
    let pid = team["_id"].as_str().unwrap().to_string();
    let invite = t.path(&format!("/{id}/teams/{pid}/invite"));
    for _ in 0..3 {
        let (status, body) = t
            .call(Method::Post, &invite, &captain.session, Some(json!({ "user": invited.user.id })))
            .await;
        assert_eq!(status, Status::Ok, "{body}");
        let (status, _) = t
            .call(
                Method::Delete,
                &t.path(&format!("/{id}/teams/{pid}/invites/{}", invited.user.id)),
                &captain.session,
                None,
            )
            .await;
        assert_eq!(status, Status::NoContent);
    }
    assert_eq!(revolt_database::sent_tournament_notices::of(&id).len(), 1);

    let (status, _) = t
        .call(Method::Put, &format!("/users/{}/block", captain.user.id), &blocker.session, None)
        .await;
    assert_eq!(status, Status::Ok);
    for path in [invite, t.path(&format!("/{id}/teams/{pid}/substitutes"))] {
        let (status, body) = t
            .call(Method::Post, &path, &captain.session, Some(json!({ "user": blocker.user.id })))
            .await;
        assert_eq!(status, Status::Forbidden, "{body}");
        assert_eq!(body["type"], "BlockedByOther", "{body}");
    }
}

/// An organiser announces only where they can write themselves
#[rocket::async_test]
async fn an_announcement_channel_is_one_the_organiser_sees() {
    let t = T::new().await;
    let organiser = t.person().await;
    t.grant(&organiser.user.id, ChannelPermission::ManageTournaments as u64).await;
    let server = t.harness.db.fetch_server(&t.server.id).await.unwrap();
    let hidden = t.harness.new_channel(&server).await.id().to_string();
    let (status, body) = t
        .owner_call(
            Method::Put,
            &format!("/channels/{hidden}/permissions/default"),
            Some(json!({ "permissions": { "allow": 0, "deny": ChannelPermission::ViewChannel as u64 } })),
        )
        .await;
    assert_eq!(status, Status::Ok, "{body}");

    let (status, answer) = t
        .call(Method::Post, &t.path(""), &organiser.session, Some(body_with(&hidden)))
        .await;
    assert_eq!((status, answer["type"].as_str()), (Status::Forbidden, Some("MissingPermission")), "{answer}");
    let id = t.create(json!({})).await;
    let path = t.path(&format!("/{id}"));
    let (status, answer) = t
        .call(Method::Patch, &path, &organiser.session, Some(json!({ "announce_channel": hidden })))
        .await;
    assert_eq!((status, answer["type"].as_str()), (Status::Forbidden, Some("MissingPermission")), "{answer}");
    let (status, answer) = t.owner_call(Method::Patch, &path, Some(json!({ "announce_channel": hidden }))).await;
    assert_eq!(status, Status::Ok, "{answer}");
}

fn body_with(channel: &str) -> Value {
    body(json!({ "announce_channel": channel }))
}
