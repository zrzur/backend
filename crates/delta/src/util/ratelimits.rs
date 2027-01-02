use revolt_ratelimits::ratelimiter::RatelimitResolver;
use rocket::{http::Method, Request};

pub struct DeltaRatelimits {
    /// `api.security.ratelimits.auth`
    pub auth_limit: u32,
}

/// Header the public-site servers (Discover, Designs) send with the shared
/// secret from `ZRZUR_INTERNAL_TOKEN`, so their server-side rendering does
/// not share the visitors' per-address buckets.
const INTERNAL_HEADER: &str = "x-zrzur-internal";

/// True if the request carries the configured internal secret
fn is_internal(request: &Request<'_>) -> bool {
    let Ok(secret) = std::env::var("ZRZUR_INTERNAL_TOKEN") else {
        return false;
    };
    let Some(given) = request.headers().get_one(INTERNAL_HEADER) else {
        return false;
    };
    // compare without stopping at the first difference
    secret.len() >= 16
        && secret.len() == given.len()
        && secret
            .bytes()
            .zip(given.bytes())
            .fold(0u8, |acc, (a, b)| acc | (a ^ b))
            == 0
}

impl<'a> RatelimitResolver<Request<'a>> for DeltaRatelimits {
    fn resolve_bucket<'r>(&self, request: &'r Request<'_>) -> (&'r str, Option<&'r str>) {
        if is_internal(request) && request.method() == Method::Get {
            return ("internal_sites", None);
        }

        let (segment, resource, extra) = (
            request.routed_segment(0),
            request.routed_segment(1),
            request.routed_segment(2),
        );

        if let Some(segment) = segment {
            #[allow(clippy::redundant_locals)]
            let resource = resource;

            let method = request.method();
            match (segment, resource, method) {
                // end-to-end encryption (0023): one send may need a claim, a
                // commit, the GroupInfo and the saved state, and reading
                // history fetches the archive; a bucket of their own per
                // person, so encrypted chats neither slow the channel down
                // nor run out of room
                ("e2ee", _, _) => ("e2ee", None),
                ("channels", Some(_), _) if extra == Some("e2ee") => ("e2ee", None),
                // linked accounts call out to Steam: a bucket of their own
                ("users", Some("@me"), _) if extra == Some("connections") => {
                    ("connections", None)
                }
                // your events across your servers: with the other event reads
                ("users", Some("@me"), Method::Get) if extra == Some("events") => {
                    ("server_events_read", None)
                }
                ("users", Some("@me"), Method::Get) if extra == Some("applications") => {
                    ("applications_read", None)
                }
                // scheduled messages: a bucket of their own, so scheduling
                // can't be used to get round the send limits
                ("users", Some("@me"), _) if extra == Some("scheduled_messages") => {
                    ("scheduled_messages", None)
                }
                ("users", target, Method::Patch) => ("user_edit", target),
                ("users", _, _) => {
                    if let Some("default_avatar") = extra {
                        return ("default_avatar", None);
                    }

                    ("users", None)
                }
                // these make the server call out, or change a secret
                ("bots", Some(id), _) if extra == Some("interactions") => {
                    ("bot_endpoints", Some(id))
                }
                ("bots", Some(id), Method::Post) if extra == Some("room_app") => ("bot_endpoints", Some(id)),
                // a running game makes them for its players
                ("bots", Some(id), Method::Post) if extra == Some("room_app_links") => ("room_app_links", Some(id)),
                // a bot's commands (Discover, profiles): read often, by anyone,
                // and cached; the invite page counts servers and keeps "bots"
                ("bots", Some(_), Method::Get) if extra == Some("commands") => {
                    ("bot_public", None)
                }
                ("bots", _, _) => ("bots", None),
                // Interactions: users creating them share one bucket, autocomplete
                // (one request per pause in typing) has its own, and a bot's
                // answers and edits are limited per interaction
                ("interactions", Some("autocomplete"), _) => ("interactions_autocomplete", None),
                ("interactions", Some(id), _) => ("interaction_callbacks", Some(id)),
                ("interactions", _, _) => ("interactions", None),
                // votes: their own bucket per channel, so a busy poll can't
                // slow down sending messages
                ("channels", Some(id), Method::Put | Method::Delete)
                    if extra == Some("messages") && request.routed_segment(4) == Some("polls") =>
                {
                    ("poll_votes", Some(id))
                }
                // soundboard: a small bucket per person, so a sound can't
                // be spammed into a call (and doesn't slow down messages)
                ("channels", Some(_), Method::Post) if extra == Some("soundboard") => {
                    ("soundboard_play", None)
                }
                // joining, leaving and steering an activity: a bucket per room
                ("channels", Some(id), _) if matches!(extra, Some("activity" | "room_apps")) => ("room_activity", Some(id)),
                ("room_apps", _, Method::Post) => ("room_app_ads", None),
                ("room_apps", _, _) => ("room_app_shelf", None),
                ("channels", Some(_), Method::Post) if extra == Some("call_reactions") => {
                    ("call_react", None)
                }
                ("channels", Some(id), Method::Put) if extra == Some("voice_status") => {
                    ("voice_status", Some(id))
                }
                // stage hands and speakers: their own bucket per stage
                ("channels", Some(id), _) if extra == Some("stage") => ("stage", Some(id)),
                ("channels", Some(id), _) => {
                    if request.method() == Method::Post {
                        if let Some("messages") = extra {
                            return ("messaging", Some(id));
                        }
                        if let Some("typing") = extra {
                            return ("typing", Some(id));
                        }
                    }

                    ("channels", Some(id))
                }
                // member lists are paged and searched: their own bucket, so
                // scrolling a big list doesn't block server actions
                ("servers", Some(id), Method::Get)
                    if matches!(extra, Some("members" | "members_experimental_query")) =>
                {
                    ("member_list", Some(id))
                }
                // reading a template may make the server call out; a person
                // who pastes the wrong link a few times must still reach the build
                ("servers", Some("import"), Method::Post) if extra == Some("preview") => {
                    ("server_import_preview", None)
                }
                // a move from Discord takes several steps in a row (link,
                // start, bot, build, polls) and has its own daily limit:
                // apart from the template import's small bucket
                ("servers", Some("import"), _) if extra == Some("discord") => {
                    ("discord_move", None)
                }
                ("servers", Some("import"), Method::Post) => ("server_import", None),
                // server-wide message search reads many channels at once: one
                // small bucket per person, shared by every server, apart from
                // the server actions
                ("servers", Some(_), Method::Post) if extra == Some("messages") => {
                    ("message_search", None)
                }
                // scheduled events: reading the list (and the interested
                // list) is common, marking "Interested" a little less;
                // neither should hold up server actions
                // tournaments: reading (brackets refresh often) apart from
                // the actions, which have their own room per server
                ("servers", Some(_), Method::Get) if extra == Some("tournaments") => {
                    ("tournaments_read", None)
                }
                ("servers", Some(id), _) if extra == Some("tournaments") => {
                    ("tournaments", Some(id))
                }
                ("servers", Some(_), Method::Get) if extra == Some("events") => {
                    ("server_events_read", None)
                }
                ("servers", Some(id), _) if extra == Some("events") => {
                    ("server_events", Some(id))
                }
                // member applications (`/servers/<id>/member_applications/...`;
                // `applications` there are the installed bot apps): applying
                // is strict (one person, any server), reviewing has its own
                // room per server, reading is common
                ("servers", Some(_), Method::Post)
                    if extra == Some("member_applications")
                        && request.routed_segment(5) == Some("apply") =>
                {
                    ("applications_apply", None)
                }
                ("servers", Some(_), Method::Get) if extra == Some("member_applications") => {
                    ("applications_read", None)
                }
                ("servers", Some(id), _) if extra == Some("member_applications") => {
                    ("applications", Some(id))
                }
                // insights: switching between ranges never holds up server actions
                ("servers", Some(_), Method::Get) if extra == Some("insights") => {
                    ("server_insights", None)
                }
                ("servers", Some(id), _) => ("servers", Some(id)),
                ("auth", _, _) => {
                    if request.method() == Method::Delete {
                        ("auth_delete", None)
                    } else {
                        ("auth", None)
                    }
                }
                // badge program applications: eligibility counts members and
                // ownership checks call out to a domain, so both are slow
                ("badges", Some("applications" | "programs"), Method::Get) => ("badge_programs_read", None),
                ("badges", Some("applications"), _) => ("badge_programs", None),
                ("swagger", _, _) => ("swagger", None),
                ("discover", _, _) => ("discover", None),
                // the game catalogue calls out to IGDB or Steam on a miss
                ("games", _, _) => ("games", None),
                // invites to play and Ask to Join (proposal 0031)
                ("game-invites", _, _) => ("game_invites", None),
                // Creators submitting or revising designs
                ("community", Some("decorations" | "nameplates" | "frames"), Method::Post) => ("community_submit", None),
                ("community", Some("items"), Method::Patch) => ("community_submit", None),
                ("community", _, _) => ("community", None),
                // payment provider callbacks must never queue behind user purchases
                ("billing", Some("webhooks"), Method::Post) => ("billing_webhook", None),
                ("billing", _, Method::Get) => ("billing_read", None),
                // looking at a gift link is a read, sent as a POST only so
                // the code stays out of the path (K35)
                ("billing", Some("gifts"), Method::Post) if extra == Some("lookup") => {
                    ("billing_read", None)
                }
                ("billing", _, _) => ("billing", None),
                // Posting through a webhook has limits per webhook and per
                // channel in the route; this one only stops floods from one
                // address, which may serve many webhooks (a CI, a forge)
                // a new token and a test delivery are management, not sending:
                // they must not share the 100-per-10-s room of the posts
                ("webhooks", Some(id), Method::Post)
                    if matches!(extra, Some("token") | Some("test")) =>
                {
                    ("webhook_manage", Some(id))
                }
                ("webhooks", Some(_), Method::Post) if extra.is_some() => ("webhook_send", None),
                ("safety", Some("report"), _) => ("safety_report", Some("report")),
                // new reports and appeals share the strict bucket
                ("safety", Some("reports"), Method::Post) => ("safety_report", Some("report")),
                ("safety", Some("standing"), Method::Post) => ("safety_report", Some("report")),
                ("safety", Some("admin"), _) => ("safety_admin", None),
                ("safety", _, _) => ("safety", None),
                // platform staff: signing in and stepping up are strict
                ("staff", Some("session"), Method::Post) => ("staff_auth", None),
                ("staff", _, _) => ("staff", None),
                // plugins: own buckets so store traffic never slows chat start-up
                ("plugins", _, Method::Post) => ("plugins_write", None),
                ("plugins", _, _) => ("plugins", None),
                // teams: making one, inviting and applying are counted apart
                ("teams", None, Method::Post) => ("team_create", None),
                ("teams", Some(_), Method::Post)
                    if matches!(extra, Some("invites") | Some("apply")) =>
                {
                    ("team_requests", None)
                }
                ("teams", _, _) | ("team-requests", _, _) => ("teams", None),
                // our own service asks for everybody at once; every question is
                // sealed with its key, and a wrong one costs nothing
                ("activities", Some("still_there" | "place" | "avatar"), Method::Post) => ("activities_service", None),
                _ => ("any_dlta", None),
            }
        } else {
            ("any_dlta", None)
        }
    }

    fn resolve_bucket_limit(&self, bucket: &str) -> u32 {
        match bucket {
            // server-side rendering of the public sites (cached there)
            "internal_sites" => 600,
            "user_edit" => 2,
            "scheduled_messages" => 10,
            "connections" => 10,
            "users" => 20,
            "bots" => 10,
            "bot_public" => 40,
            "bot_endpoints" => 3,
            "room_app_links" => 20,
            "interactions" => 15,
            "interactions_autocomplete" => 30,
            "interaction_callbacks" => 10,
            "messaging" => 10,
            "typing" => 5,
            "poll_votes" => 10,
            "webhook_send" => 100,
            "webhook_manage" => 5,
            "channels" => 15,
            "e2ee" => 60,
            "soundboard_play" => 4,
            "call_react" => 10,
            "voice_status" => 3,
            "stage" => 20,
            "room_activity" => 25,
            "room_app_shelf" | "room_app_ads" => 20,
            "activities_service" => 5000,
            "servers" => 5,
            "server_import" => 3,
            "server_import_preview" => 8,
            "discord_move" => 20,
            "member_list" => 15,
            "message_search" => 5,
            "server_events_read" => 20,
            "server_events" => 10,
            "tournaments_read" => 30,
            "tournaments" => 15,
            "server_insights" => 10,
            "applications_apply" => 3,
            "applications_read" => 20,
            "applications" => 10,
            "auth" => self.auth_limit,
            "auth_delete" => 255,
            "default_avatar" => 255,
            "badge_programs" => 5,
            "badge_programs_read" => 10,
            "swagger" => 100,
            // Public browsing, also from the standalone Discover website
            "discover" => 40,
            "games" => 20,
            "game_invites" => 10,
            // Gallery browsing, uploads and reports
            "community" => 30,
            "community_submit" => 5,
            // Plus, supercharges and Discover promotion: purchases and
            // changes are rare, reading the plans and stats less so
            "billing" => 8,
            "billing_read" => 30,
            "billing_webhook" => 120,
            "safety" => 15,
            "safety_report" => 3,
            "safety_admin" => 60,
            "staff_auth" => 5,
            "staff" => 60,
            "plugins" => 40,
            "plugins_write" => 10,
            // teams (proposal 0008)
            "team_create" => 5,
            "team_requests" => 10,
            "teams" => 30,
            _ => 20,
        }
    }
}

#[cfg(test)]
mod tests {
    use revolt_ratelimits::ratelimiter::{RatelimitInformation, Ratelimiter};

    #[test]
    fn a_rate_limit_says_when_to_retry_and_has_no_type() {
        let body = serde_json::to_value(RatelimitInformation::failure(&Ratelimiter {
            key: 1,
            limit: 10,
            remaining: 0,
            reset: 1500,
            global: true,
        }))
        .unwrap();
        assert_eq!(
            body,
            serde_json::json!({ "retry_after": 1500, "global": true })
        );
    }
}

#[cfg(test)]
mod test {
    use rocket::http::{Header, Status};

    use crate::util::test::TestHarness;

    /// What a browser sends before a cross-site call
    async fn preflight<'c>(
        harness: &'c TestHarness,
        path: &'static str,
    ) -> rocket::local::asynchronous::LocalResponse<'c> {
        harness
            .client
            .options(path)
            .header(Header::new("origin", "https://app.zrzur.com"))
            .header(Header::new("access-control-request-method", "POST"))
            .header(Header::new("access-control-request-headers", "content-type,x-session-token"))
            .dispatch()
            .await
    }

    /// Making a new webhook token and sending a test delivery are counted in
    /// a small bucket of their own (5 per 10 s per webhook), not in the 100
    /// of the posts through the webhook (audit 2026-11-21, A21)
    #[rocket::async_test]
    async fn webhook_management_has_its_own_bucket() {
        let harness = TestHarness::new().await;
        let limit_of = |path: String| {
            let harness = &harness;
            async move {
                let res = harness
                    .client
                    .post(path.clone())
                    .header(Header::new("content-type", "application/json"))
                    .body("{}")
                    .dispatch()
                    .await;
                (
                    res.headers().get_one("x-ratelimit-limit").map(str::to_string),
                    res.headers().get_one("x-ratelimit-bucket").map(str::to_string),
                )
            }
        };
        let id = "01HWEBHOOK0000000000000000";
        let (token_limit, token_bucket) = limit_of(format!("/webhooks/{id}/token")).await;
        let (test_limit, _) = limit_of(format!("/webhooks/{id}/test")).await;
        let (send_limit, send_bucket) = limit_of(format!("/webhooks/{id}/some-secret-token")).await;
        assert_eq!(token_limit.as_deref(), Some("5"));
        assert_eq!(test_limit.as_deref(), Some("5"));
        assert_eq!(send_limit.as_deref(), Some("100"));
        assert_ne!(token_bucket, send_bucket);
    }

    /// Gift codes moved from the path into the body (K35): looking at one
    /// keeps the read limit it had as a GET (30), redeeming keeps the
    /// strict billing one (8)
    #[rocket::async_test]
    async fn gift_code_routes_keep_their_limits() {
        let harness = TestHarness::new().await;
        let limit_of = |path: &'static str| {
            let harness = &harness;
            async move {
                let res = harness
                    .client
                    .post(path)
                    .header(Header::new("content-type", "application/json"))
                    .body(r#"{"code":"ABCDEFGH23456789"}"#)
                    .dispatch()
                    .await;
                res.headers().get_one("x-ratelimit-limit").map(str::to_string)
            }
        };
        assert_eq!(limit_of("/billing/gifts/lookup").await.as_deref(), Some("30"));
        assert_eq!(limit_of("/billing/gifts/redeem").await.as_deref(), Some("8"));
    }

    /// End-to-end encryption has one bucket per person (60), apart from the
    /// channel's: a send may need several e2ee calls
    #[rocket::async_test]
    async fn e2ee_has_its_own_bucket() {
        let harness = TestHarness::new().await;
        let limit_of = |path: String| {
            let harness = &harness;
            async move {
                let res = harness
                    .client
                    .post(path.clone())
                    .header(Header::new("content-type", "application/json"))
                    .body("{}")
                    .dispatch()
                    .await;
                (
                    res.headers().get_one("x-ratelimit-limit").map(str::to_string),
                    res.headers().get_one("x-ratelimit-bucket").map(str::to_string),
                )
            }
        };
        let id = "01HCHANNEL0000000000000000";
        let (claim_limit, claim_bucket) = limit_of("/e2ee/key_packages/claim".to_string()).await;
        let (commit_limit, commit_bucket) = limit_of(format!("/channels/{id}/e2ee/commit")).await;
        let (message_limit, message_bucket) = limit_of(format!("/channels/{id}/messages")).await;
        assert_eq!(claim_limit.as_deref(), Some("60"));
        assert_eq!(commit_limit.as_deref(), Some("60"));
        assert_eq!(claim_bucket, commit_bucket);
        assert_eq!(message_limit.as_deref(), Some("10"));
        assert_ne!(commit_bucket, message_bucket);
    }

    /// Member applications have their buckets: applying (3), reading (20)
    /// and reviewing (10); the installed bot apps of a server stay with the
    /// server actions (5)
    #[rocket::async_test]
    async fn member_applications_have_their_own_buckets() {
        let harness = TestHarness::new().await;
        let limit_of = |method: rocket::http::Method, path: &'static str| {
            let harness = &harness;
            async move {
                let res = harness
                    .client
                    .req(method, path)
                    .header(Header::new("content-type", "application/json"))
                    .body("{}")
                    .dispatch()
                    .await;
                (
                    res.headers().get_one("x-ratelimit-limit").map(str::to_string),
                    res.headers().get_one("x-ratelimit-bucket").map(str::to_string),
                )
            }
        };
        use rocket::http::Method::{Get, Post};
        let (apply, apply_bucket) =
            limit_of(Post, "/servers/x/member_applications/forms/y/apply").await;
        let (read, read_bucket) = limit_of(Get, "/servers/x/member_applications/forms").await;
        let (one, _) = limit_of(Get, "/servers/x/member_applications/y").await;
        let (vote, vote_bucket) = limit_of(Post, "/servers/x/member_applications/y/vote").await;
        let (apps, apps_bucket) = limit_of(Get, "/servers/x/applications").await;
        assert_eq!(apply.as_deref(), Some("3"));
        assert_eq!(read.as_deref(), Some("20"));
        assert_eq!(one.as_deref(), Some("20"));
        assert_eq!(vote.as_deref(), Some("10"));
        assert_eq!(apps.as_deref(), Some("5"));
        assert_ne!(apply_bucket, read_bucket);
        assert_ne!(read_bucket, vote_bucket);
        assert_ne!(vote_bucket, apps_bucket);
    }

    /// A move from Discord (link, start, bot, build in a row) has its own
    /// bucket, apart from the template import's 3 (proposal 0047)
    #[rocket::async_test]
    async fn a_discord_move_has_its_own_bucket() {
        let harness = TestHarness::new().await;
        let limit_of = |method: rocket::http::Method, path: &'static str| {
            let harness = &harness;
            async move {
                let res = harness
                    .client
                    .req(method, path)
                    .header(Header::new("content-type", "application/json"))
                    .body("{}")
                    .dispatch()
                    .await;
                (
                    res.headers().get_one("x-ratelimit-limit").map(str::to_string),
                    res.headers().get_one("x-ratelimit-bucket").map(str::to_string),
                )
            }
        };
        use rocket::http::Method::{Get, Post};
        let (link, link_bucket) = limit_of(Post, "/servers/import/discord/link/start").await;
        let (bot, bot_bucket) = limit_of(Post, "/servers/import/discord/moves/x/bot").await;
        let (poll, poll_bucket) = limit_of(Get, "/servers/import/discord/moves/x").await;
        let (import, import_bucket) = limit_of(Post, "/servers/import").await;
        assert_eq!(link.as_deref(), Some("20"));
        assert_eq!(bot.as_deref(), Some("20"));
        assert_eq!(poll.as_deref(), Some("20"));
        assert_eq!(link_bucket, bot_bucket);
        assert_eq!(bot_bucket, poll_bucket);
        assert_eq!(import.as_deref(), Some("3"));
        assert_ne!(import_bucket, link_bucket);
    }

    /// The default stays strict whatever a test stack sets
    #[rocket::async_test]
    async fn auth_limit_defaults_to_fifteen() {
        assert_eq!(revolt_config::config().await.api.security.ratelimits.auth, 15);
    }

    /// A preflight must never meet the limiter: it would use up the bucket of
    /// the call it announces, and a 429 here carries no CORS headers, so the
    /// browser reports a failed fetch instead of a limit.
    #[rocket::async_test]
    async fn preflight_is_not_rate_limited() {
        revolt_config::overwrite_config(|config| {
            config.hosts.app = "https://app.zrzur.com".to_string();
        })
        .await;
        let harness = TestHarness::new().await;

        for path in ["/auth/account/", "/auth/session/login", "/users/@me"] {
            let res = preflight(&harness, path).await;
            assert!(res.status().class().is_success(), "{path}: {}", res.status());
            assert_eq!(
                res.headers().get_one("access-control-allow-origin"),
                Some("https://app.zrzur.com"),
                "{path}"
            );
            assert_eq!(res.headers().get_one("x-ratelimit-bucket"), None, "{path}");
        }

        // and a real call is still counted
        let res = harness
            .client
            .post("/auth/session/login")
            .header(Header::new("content-type", "application/json"))
            .body("{}")
            .dispatch()
            .await;
        assert_ne!(res.status(), Status::NotFound);
        assert!(res.headers().get_one("x-ratelimit-bucket").is_some());
    }

    /// Saving the profile (`PATCH /users/@me`) has a bucket of its own: the
    /// reads of `/users` an app makes when it opens and when Settings opens
    /// never use up a save (review of 2026-11-22). Reads of other users and
    /// of your own profile share the `users` bucket.
    #[rocket::async_test]
    async fn a_profile_save_is_not_counted_with_the_users_reads() {
        let harness = TestHarness::new().await;
        let (_, session, user) = harness.new_user().await;
        let headers = |res: &rocket::local::asynchronous::LocalResponse<'_>| {
            (
                res.headers().get_one("x-ratelimit-limit").map(str::to_string),
                res.headers().get_one("x-ratelimit-bucket").map(str::to_string),
            )
        };
        let token = Header::new("x-session-token", session.token.clone());

        let read = harness.client.get("/users/@me").header(token.clone()).dispatch().await;
        let profile = harness
            .client
            .get(format!("/users/{}/profile", user.id))
            .header(token.clone())
            .dispatch()
            .await;
        let save = harness
            .client
            .patch("/users/@me")
            .header(token)
            .header(Header::new("content-type", "application/json"))
            .body(r#"{"display_name":"Layla"}"#)
            .dispatch()
            .await;

        let (read_limit, read_bucket) = headers(&read);
        let (_, profile_bucket) = headers(&profile);
        let (save_limit, save_bucket) = headers(&save);
        assert_eq!(read_limit.as_deref(), Some("20"));
        assert_eq!(read_bucket, profile_bucket, "reads share one bucket");
        assert_eq!(save_limit.as_deref(), Some("2"));
        assert!(save_bucket.is_some());
        assert_ne!(save_bucket, read_bucket, "a save has its own bucket");
    }
}
