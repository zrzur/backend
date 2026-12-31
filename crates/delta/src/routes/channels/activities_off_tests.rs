//! Activities as they are shipped: `features.room_activities.enabled = false`.
//! Every address of theirs says so, whatever else of the section is filled in.
use revolt_models::v0::{RoomAppPlace, RoomAppState};
use rocket::http::{Method, Status};
use serde_json::{json, Value};

use super::room_apps_tests::Setup;

#[rocket::async_test]
async fn nothing_of_activities_is_there_while_they_are_off() {
    let shipped = include_str!("../../../../core/config/Revolt.toml");
    let section = shipped.split("[features.room_activities]").nth(1).unwrap().split("\n[").next().unwrap();
    for line in ["enabled = false", "watch = false", "draw = false", "apps = false", "ads = false", "chats = false"] {
        assert!(section.lines().any(|l| l == line), "{line}");
    }

    // everything was in use, then it is switched off
    let s = Setup::new(RoomAppState::Published).await;
    s.set(|app| app.places = vec![RoomAppPlace::Voice, RoomAppPlace::Chat, RoomAppPlace::Private]).await;
    s.sit(&s.a.0).await;
    assert_eq!(s.switch(json!({ "enabled": true })).await, Status::Ok);
    assert_eq!(s.open(&s.a.1, json!({ "consents": [] })).await.0, Status::Ok);
    revolt_config::overwrite_config(|config| config.features.room_activities.enabled = false).await;

    let any = json!({
        "enabled": true, "title": "x", "paused": true, "session": "x", "host": "draw.birds.org", "method": "dns", "consents": [], "action": { "type": "Next" },
        "type": "Next", "developer": "x", "max_people": 2, "mappings": [], "platforms": [], "places": [], "age": "all", "what": "shown", "scopes": [],
        "client_id": "x", "scope": ["identify"], "response_type": "code", "access_token": "x", "state": "x", "code_challenge": "x",
    });
    let mut others = vec![];
    let mut off = 0;
    for route in s.h.client.rocket().routes() {
        let path = route.uri.path();
        let ours = ["room_app", "room_sessions", "/activity", "/activities"].iter().any(|word| path.contains(word));
        // the newer mounts say the same under another name
        if !ours || path.starts_with("/0.") || path.contains("/activity_") {
            continue;
        }
        let id = match path.split('/').nth(1).unwrap_or_default() {
            "channels" => s.room.id().to_string(),
            "servers" => s.server.id.clone(),
            _ => s.bot.id.clone(),
        };
        let mut first = true;
        let asked: Vec<String> = path
            .split('/')
            .map(|part| match part {
                "<kind>" => "watch".to_string(),
                _ if part.starts_with('<') => if std::mem::take(&mut first) { id.clone() } else { s.bot.id.clone() },
                _ => part.to_string(),
            })
            .collect();
        let query = if path.ends_with("/friends") { "?session=x" } else if path.ends_with("/shelf") { "?channel=x" } else { "" };
        let body = (route.method != Method::Get && route.method != Method::Delete).then(|| any.clone());
        let (status, body) = s.call(&s.a.1, route.method, &format!("{}{query}", asked.join("/")), body).await;
        // no answer names an activity or says that one runs; what one allowed
        // to whom, one may always read
        let said = body.to_string();
        assert!(path == "/users/@me/room_apps" || !said.contains(&s.bot.id) && !said.contains("Draw"), "{} {path}: {said}", route.method);
        // not there, or not without the activities service's own key
        if body["type"] == "FeatureDisabled" || matches!(status.code, 401 | 404) {
            off += 1;
        } else {
            others.push(format!("{} {path}: {}", route.method, status.code));
        }
    }
    others.sort();
    // what stays: taking one's own away, the list of one's own consents, and
    // forms that are refused before anything is looked up
    let stays = [
        "DELETE /bots/<target>/room_app: 204",
        "DELETE /channels/<target>/activity: 204",
        "DELETE /users/@me/room_apps/<app>: 204",
        "GET /users/@me/room_apps: 200",
        "POST /channels/<target>/activity/watch: 422",
        "POST /room_apps/ads/<ad>/seen: 204",
        "PUT /bots/<target>/room_app: 422",
    ];
    assert_eq!(others, stays, "{off} are off");

    // a server cannot switch them on, and hears nothing new
    let on = json!({ "activities_enabled": true });
    let (status, body) = s.call(&s.a.1, Method::Patch, &format!("/servers/{}", s.server.id), Some(on)).await;
    assert_ne!(status, Status::Ok, "{body}");
    assert_eq!(body["type"], "FeatureDisabled");
    let (_, root) = s.call(&s.a.1, Method::Get, "/", None).await;
    for name in ["room_activities", "room_apps", "room_app_ads", "room_activity_chats"] {
        assert_eq!(root["features"][name], Value::Bool(false), "{name}");
    }
}
