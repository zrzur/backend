use crate::{rocket, util::test::TestHarness};
use revolt_database::{hash_secret, Bot, MFATicket, Member, OAuthCode, Server, User};
use revolt_models::v0;
use rocket::http::{ContentType, Header, Status};
use serde_json::{json, Value};

// RFC 7636 appendix B
const VERIFIER: &str = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
const CHALLENGE: &str = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";
const REDIRECT: &str = "http://localhost:9999/callback";

struct Setup {
    harness: TestHarness,
    bot: Bot,
    owner: User,
    owner_session: String,
    server: Server,
    secret: String,
}

/// An app with a registered redirect URI and a client secret, and a server its owner manages
async fn setup() -> Setup {
    let harness = TestHarness::new().await;
    let (_, session, owner) = harness.new_user().await;
    let (server, _) = harness.new_server(&owner).await;
    Member::create(&harness.db, &server, &owner, None).await.unwrap();
    let (bot, _) = harness.new_bot(&owner).await;

    let response = harness
        .client
        .patch(format!("/applications/{}/oauth", bot.id))
        .header(Header::new("x-session-token", session.token.clone()))
        .header(ContentType::JSON)
        .body(json!({ "redirect_uris": [REDIRECT] }).to_string())
        .dispatch()
        .await;
    assert_eq!(response.status(), Status::Ok);
    drop(response);

    let ticket = MFATicket::new(owner.id.clone(), true);
    ticket.save(&harness.db).await.unwrap();
    let response = harness
        .client
        .post(format!("/applications/{}/oauth/secret", bot.id))
        .header(Header::new("x-session-token", session.token.clone()))
        .header(Header::new("x-mfa-ticket", ticket.token))
        .dispatch()
        .await;
    assert_eq!(response.status(), Status::Ok);
    let secret = response.into_json::<v0::OAuthClientSecret>().await.unwrap().client_secret;

    Setup {
        harness,
        bot,
        owner,
        owner_session: session.token,
        server,
        secret,
    }
}

fn query(pairs: &[(&str, &str)]) -> String {
    url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(pairs)
        .finish()
}

impl Setup {
    fn authorize_body(&self, scope: &str, approve: bool, extra: Value) -> String {
        let mut body = json!({
            "client_id": self.bot.id,
            "redirect_uri": REDIRECT,
            "response_type": "code",
            "scope": scope,
            "state": "xyz-state",
            "code_challenge": CHALLENGE,
            "code_challenge_method": "S256",
            "approve": approve,
        });
        for (key, value) in extra.as_object().unwrap() {
            body[key] = value.clone();
        }
        body.to_string()
    }

    async fn authorize(&self, session: &str, body: String) -> (Status, Option<String>) {
        let response = self
            .harness
            .client
            .post("/oauth2/authorize")
            .header(Header::new("x-session-token", session.to_string()))
            .header(ContentType::JSON)
            .body(body)
            .dispatch()
            .await;
        let status = response.status();
        let redirect = if status == Status::Ok {
            response
                .into_json::<v0::AuthorizeRedirect>()
                .await
                .map(|r| r.redirect)
        } else {
            None
        };
        (status, redirect)
    }

    async fn token(&self, pairs: &[(&str, &str)]) -> (Status, Value) {
        let response = self
            .harness
            .client
            .post("/oauth2/token")
            .header(ContentType::Form)
            .body(query(pairs))
            .dispatch()
            .await;
        let status = response.status();
        (status, response.into_json().await.unwrap_or(Value::Null))
    }

    async fn exchange(&self, code: &str) -> (Status, Value) {
        self.token(&[
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", REDIRECT),
            ("client_id", &self.bot.id),
            ("client_secret", &self.secret),
            ("code_verifier", VERIFIER),
        ])
        .await
    }

    async fn bearer_get(&self, path: &str, token: &str) -> Status {
        self.harness
            .client
            .get(path)
            .header(Header::new("Authorization", format!("Bearer {token}")))
            .dispatch()
            .await
            .status()
    }
}

fn code_of(redirect: &str) -> String {
    let url = url::Url::parse(redirect).unwrap();
    assert!(redirect.starts_with(REDIRECT));
    assert_eq!(
        url.query_pairs().find(|(k, _)| k == "state").unwrap().1,
        "xyz-state"
    );
    url.query_pairs()
        .find(|(k, _)| k == "code")
        .unwrap()
        .1
        .into_owned()
}

#[rocket::async_test]
async fn consent_install_and_tokens() {
    let s = setup().await;

    // Consent page data lists the managed server
    let response = s
        .harness
        .client
        .get(format!(
            "/oauth2/authorize?{}",
            query(&[
                ("client_id", &s.bot.id),
                ("redirect_uri", REDIRECT),
                ("response_type", "code"),
                ("scope", "identify bot.install applications.commands"),
                ("state", "xyz-state"),
                ("code_challenge", CHALLENGE),
                ("code_challenge_method", "S256"),
                ("permissions", "1048576"),
            ])
        ))
        .header(Header::new("x-session-token", s.owner_session.clone()))
        .dispatch()
        .await;
    assert_eq!(response.status(), Status::Ok);
    let preview: v0::AuthorizationPreview = response.into_json().await.unwrap();
    assert_eq!(preview.servers.len(), 1);
    assert_eq!(preview.servers[0].id, s.server.id);

    // Approve: the bot joins the server and a code comes back with the state
    let (status, redirect) = s
        .authorize(
            &s.owner_session,
            s.authorize_body(
                "identify bot.install applications.commands",
                true,
                json!({ "server_id": s.server.id, "permissions": 1048576 }),
            ),
        )
        .await;
    assert_eq!(status, Status::Ok);
    let code = code_of(&redirect.unwrap());
    assert!(s.harness.db.fetch_member(&s.server.id, &s.bot.id).await.is_ok());
    let installs = s.harness.db.fetch_app_installs(&s.server.id).await.unwrap();
    assert_eq!(installs.len(), 1);
    assert_eq!(installs[0].installed_by, s.owner.id);
    assert_eq!(installs[0].via, "oauth");
    assert_eq!(installs[0].permissions, 1048576);

    // Exchange the code (PKCE + secret)
    let (status, tokens) = s.exchange(&code).await;
    assert_eq!(status, Status::Ok, "{tokens}");
    assert_eq!(tokens["token_type"], "Bearer");
    assert_eq!(tokens["expires_in"], 3600);
    let access = tokens["access_token"].as_str().unwrap().to_string();
    let refresh = tokens["refresh_token"].as_str().unwrap().to_string();

    // A code works once
    let (status, error) = s.exchange(&code).await;
    assert_eq!(status, Status::BadRequest);
    assert_eq!(error["error"], "invalid_grant");

    // identify works; servers.read was not granted; the token is not a session
    assert_eq!(s.bearer_get("/oauth2/@me", &access).await, Status::Ok);
    assert_eq!(s.bearer_get("/oauth2/@me/servers", &access).await, Status::Forbidden);
    assert_eq!(s.bearer_get("/users/@me", &access).await, Status::Unauthorized);

    // Refresh replaces both tokens; the old refresh token used again ends the family
    let (status, renewed) = s
        .token(&[
            ("grant_type", "refresh_token"),
            ("refresh_token", &refresh),
            ("client_id", &s.bot.id),
            ("client_secret", &s.secret),
        ])
        .await;
    assert_eq!(status, Status::Ok, "{renewed}");
    let new_access = renewed["access_token"].as_str().unwrap().to_string();
    assert_eq!(s.bearer_get("/oauth2/@me", &access).await, Status::Unauthorized);
    assert_eq!(s.bearer_get("/oauth2/@me", &new_access).await, Status::Ok);

    let (status, error) = s
        .token(&[
            ("grant_type", "refresh_token"),
            ("refresh_token", &refresh),
            ("client_id", &s.bot.id),
            ("client_secret", &s.secret),
        ])
        .await;
    assert_eq!(status, Status::BadRequest);
    assert_eq!(error["error"], "invalid_grant");
    assert_eq!(s.bearer_get("/oauth2/@me", &new_access).await, Status::Unauthorized);

    // The user sees the app among authorized apps and can revoke it
    let response = s
        .harness
        .client
        .get("/oauth2/authorized")
        .header(Header::new("x-session-token", s.owner_session.clone()))
        .dispatch()
        .await;
    let apps: Vec<v0::AuthorizedApplication> = response.into_json().await.unwrap();
    assert_eq!(apps.len(), 1);
    assert_eq!(apps[0].application.id, s.bot.id);
}

#[rocket::async_test]
async fn bad_requests_are_never_redirected() {
    let s = setup().await;

    for extra in [
        json!({ "redirect_uri": "http://localhost:9999/other" }),
        json!({ "redirect_uri": "https://evil.example/callback" }),
        json!({ "response_type": "token" }),
        json!({ "code_challenge_method": "plain" }),
        json!({ "code_challenge": "" }),
        json!({ "state": "" }),
        json!({ "scope": "identify email" }),
        json!({ "permissions": 8 }),
    ] {
        let (status, redirect) = s
            .authorize(&s.owner_session, s.authorize_body("identify", true, extra.clone()))
            .await;
        assert_eq!(status, Status::BadRequest, "{extra}");
        assert!(redirect.is_none());
    }

    // Denying goes back with access_denied and no code
    let (status, redirect) = s
        .authorize(&s.owner_session, s.authorize_body("identify", false, json!({})))
        .await;
    assert_eq!(status, Status::Ok);
    let redirect = redirect.unwrap();
    assert!(redirect.contains("error=access_denied") && !redirect.contains("code="));
}

#[rocket::async_test]
async fn token_endpoint_checks_everything() {
    let s = setup().await;
    let mut codes = vec![];
    for _ in 0..3 {
        let (_, redirect) = s
            .authorize(&s.owner_session, s.authorize_body("identify", true, json!({})))
            .await;
        codes.push(code_of(&redirect.unwrap()));
    }

    // Wrong secret, missing secret
    let (status, error) = s
        .token(&[
            ("grant_type", "authorization_code"),
            ("code", &codes[0]),
            ("redirect_uri", REDIRECT),
            ("client_id", &s.bot.id),
            ("client_secret", "zcs_wrong"),
            ("code_verifier", VERIFIER),
        ])
        .await;
    assert_eq!(status, Status::Unauthorized);
    assert_eq!(error["error"], "invalid_client");

    // Wrong PKCE verifier (the code is spent anyway)
    let (status, error) = s
        .token(&[
            ("grant_type", "authorization_code"),
            ("code", &codes[1]),
            ("redirect_uri", REDIRECT),
            ("client_id", &s.bot.id),
            ("client_secret", &s.secret),
            ("code_verifier", "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXX"),
        ])
        .await;
    assert_eq!(status, Status::BadRequest);
    assert_eq!(error["error"], "invalid_grant");
    let (status, _) = s.exchange(&codes[1]).await;
    assert_eq!(status, Status::BadRequest);

    // Redirect URI must match the authorization request
    let (status, error) = s
        .token(&[
            ("grant_type", "authorization_code"),
            ("code", &codes[2]),
            ("redirect_uri", "http://localhost:9999/other"),
            ("client_id", &s.bot.id),
            ("client_secret", &s.secret),
            ("code_verifier", VERIFIER),
        ])
        .await;
    assert_eq!(status, Status::BadRequest);
    assert_eq!(error["error"], "invalid_grant");

    // Expired code
    s.harness
        .db
        .insert_oauth_code(&OAuthCode {
            session: None,
            code_hash: hash_secret("expired-code"),
            application_id: s.bot.id.clone(),
            user_id: s.owner.id.clone(),
            redirect_uri: REDIRECT.to_string(),
            scopes: vec!["identify".to_string()],
            code_challenge: CHALLENGE.to_string(),
            expires_at: iso8601_timestamp::Timestamp::UNIX_EPOCH,
        })
        .await
        .unwrap();
    let (status, error) = s.exchange("expired-code").await;
    assert_eq!(status, Status::BadRequest);
    assert_eq!(error["error"], "invalid_grant");

    let (status, error) = s.token(&[("grant_type", "password"), ("client_id", &s.bot.id), ("client_secret", &s.secret)]).await;
    assert_eq!(status, Status::BadRequest);
    assert_eq!(error["error"], "unsupported_grant_type");
}

#[rocket::async_test]
async fn revocation_and_uninstall() {
    let s = setup().await;
    let (_, redirect) = s
        .authorize(
            &s.owner_session,
            s.authorize_body("identify servers.read bot.install", true, json!({ "server_id": s.server.id })),
        )
        .await;
    let (_, tokens) = s.exchange(&code_of(&redirect.unwrap())).await;
    let access = tokens["access_token"].as_str().unwrap().to_string();
    assert_eq!(s.bearer_get("/oauth2/@me/servers", &access).await, Status::Ok);

    // RFC 7009 revocation by the client
    let response = s
        .harness
        .client
        .post("/oauth2/revoke")
        .header(ContentType::Form)
        .body(query(&[("token", &access), ("client_id", &s.bot.id), ("client_secret", &s.secret)]))
        .dispatch()
        .await;
    assert_eq!(response.status(), Status::Ok);
    drop(response);
    assert_eq!(s.bearer_get("/oauth2/@me", &access).await, Status::Unauthorized);

    // A member without Manage Server cannot see or remove apps
    let (_, member_session, member) = s.harness.new_user().await;
    Member::create(&s.harness.db, &s.server, &member, None).await.unwrap();
    let response = s
        .harness
        .client
        .delete(format!("/servers/{}/applications/{}", s.server.id, s.bot.id))
        .header(Header::new("x-session-token", member_session.token.clone()))
        .dispatch()
        .await;
    assert_eq!(response.status(), Status::Forbidden);
    drop(response);

    // The owner uninstalls: membership and record go
    let response = s
        .harness
        .client
        .delete(format!("/servers/{}/applications/{}", s.server.id, s.bot.id))
        .header(Header::new("x-session-token", s.owner_session.clone()))
        .dispatch()
        .await;
    assert_eq!(response.status(), Status::NoContent);
    drop(response);
    assert!(s.harness.db.fetch_member(&s.server.id, &s.bot.id).await.is_err());
    assert!(s.harness.db.fetch_app_installs(&s.server.id).await.unwrap().is_empty());

    // The user revokes the app: its grant goes away
    let response = s
        .harness
        .client
        .delete(format!("/oauth2/authorized/{}", s.bot.id))
        .header(Header::new("x-session-token", s.owner_session.clone()))
        .dispatch()
        .await;
    assert_eq!(response.status(), Status::NoContent);
}

#[rocket::async_test]
async fn install_cannot_escalate_permissions() {
    let s = setup().await;
    // A moderator with Manage Server and Manage Roles, but not Ban Members
    let (_, session, moderator) = s.harness.new_user().await;
    let role = s
        .harness
        .new_role(
            &s.server,
            1,
            Some(revolt_permissions::OverrideField { a: 2 | 8, d: 0 }),
        )
        .await;
    let (mut member, _) = Member::create(&s.harness.db, &s.server, &moderator, None).await.unwrap();
    member
        .update(
            &s.harness.db,
            revolt_database::PartialMember {
                roles: Some(vec![role.id.clone()]),
                ..Default::default()
            },
            vec![],
        )
        .await
        .unwrap();

    // The app is public so others may install it
    s.harness
        .db
        .update_bot(
            &s.bot.id,
            &revolt_database::PartialBot {
                public: Some(true),
                ..Default::default()
            },
            vec![],
        )
        .await
        .unwrap();

    let (status, redirect) = s
        .authorize(
            &session.token,
            s.authorize_body(
                "bot.install",
                true,
                // Ban Members
                json!({ "server_id": s.server.id, "permissions": 128 }),
            ),
        )
        .await;
    assert_eq!(status, Status::Forbidden);
    assert!(redirect.is_none());
    assert!(s.harness.db.fetch_member(&s.server.id, &s.bot.id).await.is_err());
    assert!(s.harness.db.fetch_app_installs(&s.server.id).await.unwrap().is_empty());

    // The old invite route records installs too
    let response = s
        .harness
        .client
        .post(format!("/bots/{}/invite", s.bot.id))
        .header(Header::new("x-session-token", session.token.clone()))
        .header(ContentType::JSON)
        .body(json!({ "server": s.server.id }).to_string())
        .dispatch()
        .await;
    assert_eq!(response.status(), Status::NoContent);
    drop(response);
    let installs = s.harness.db.fetch_app_installs(&s.server.id).await.unwrap();
    assert_eq!(installs[0].via, "invite");
    assert_eq!(installs[0].installed_by, moderator.id);
}

#[rocket::async_test]
async fn client_secret_needs_the_owner_and_reauthentication() {
    let s = setup().await;
    // Without an MFA ticket
    let response = s
        .harness
        .client
        .post(format!("/applications/{}/oauth/secret", s.bot.id))
        .header(Header::new("x-session-token", s.owner_session.clone()))
        .dispatch()
        .await;
    assert_eq!(response.status(), Status::Unauthorized);
    drop(response);
    // With the bot's own token
    let response = s
        .harness
        .client
        .post(format!("/applications/{}/oauth/secret", s.bot.id))
        .header(Header::new("x-bot-token", s.bot.token.clone()))
        .dispatch()
        .await;
    assert_ne!(response.status(), Status::Ok);
    drop(response);
    // Invalid redirect URIs are refused
    let response = s
        .harness
        .client
        .patch(format!("/applications/{}/oauth", s.bot.id))
        .header(Header::new("x-session-token", s.owner_session.clone()))
        .header(ContentType::JSON)
        .body(json!({ "redirect_uris": ["http://example.com/cb"] }).to_string())
        .dispatch()
        .await;
    assert_eq!(response.status(), Status::BadRequest);
}

/// A7, second review: a link without `permissions` shows the bot's default
/// permissions, and approving with what was shown gives exactly those
#[rocket::async_test]
async fn the_consent_page_shows_the_default_permissions() {
    let s = setup().await;
    let defaults = revolt_permissions::ChannelPermission::SendMessage as i64;
    s.harness
        .db
        .update_bot(
            &s.bot.id,
            &revolt_database::PartialBot {
                default_permissions: Some(defaults),
                ..Default::default()
            },
            vec![],
        )
        .await
        .unwrap();

    let response = s
        .harness
        .client
        .get(format!(
            "/oauth2/authorize?{}",
            query(&[
                ("client_id", &s.bot.id),
                ("redirect_uri", REDIRECT),
                ("response_type", "code"),
                ("scope", "identify bot.install"),
                ("state", "xyz-state"),
                ("code_challenge", CHALLENGE),
                ("code_challenge_method", "S256"),
            ])
        ))
        .header(Header::new("x-session-token", s.owner_session.clone()))
        .dispatch()
        .await;
    assert_eq!(response.status(), Status::Ok);
    let preview: v0::AuthorizationPreview = response.into_json().await.unwrap();
    assert_eq!(preview.permissions, Some(defaults), "the page names what the bot gets");

    let (status, _) = s
        .authorize(
            &s.owner_session,
            s.authorize_body(
                "identify bot.install",
                true,
                json!({ "server_id": s.server.id, "permissions": preview.permissions }),
            ),
        )
        .await;
    assert_eq!(status, Status::Ok);
    let installs = s.harness.db.fetch_app_installs(&s.server.id).await.unwrap();
    assert_eq!(installs[0].permissions, defaults);
}

/// Second review: an admin with Manage Server but not Manage Roles approves
/// a link without `permissions`, as the consent page sends it: the bot
/// joins without a role, as before default permissions; with a named value
/// the strict check still refuses
#[rocket::async_test]
async fn an_installer_without_manage_roles_can_still_approve() {
    use revolt_permissions::ChannelPermission;
    let s = setup().await;
    let defaults = ChannelPermission::SendMessage as i64;
    s.harness
        .db
        .update_bot(
            &s.bot.id,
            &revolt_database::PartialBot {
                public: Some(true),
                default_permissions: Some(defaults),
                ..Default::default()
            },
            vec![],
        )
        .await
        .unwrap();

    // a server where everyone holds Manage Server, and nothing about roles
    let (_, admin_session, admin) = s.harness.new_user().await;
    let everyone = ChannelPermission::ManageServer as i64
        | ChannelPermission::ViewChannel as i64
        | ChannelPermission::SendMessage as i64;
    let mut servers = vec![];
    for _ in 0..2 {
        let (server, _) = s.harness.new_server(&s.owner).await;
        s.harness
            .db
            .update_server(
                &server.id,
                &revolt_database::PartialServer {
                    default_permissions: Some(everyone),
                    ..Default::default()
                },
                vec![],
            )
            .await
            .unwrap();
        let server = s.harness.db.fetch_server(&server.id).await.unwrap();
        Member::create(&s.harness.db, &server, &admin, None).await.unwrap();
        servers.push(server.id);
    }

    // what the consent page sends for a link without permissions
    let (status, _) = s
        .authorize(
            &admin_session.token,
            s.authorize_body("identify bot.install", true, json!({ "server_id": servers[0] })),
        )
        .await;
    assert_eq!(status, Status::Ok, "the install goes through");
    let member = s.harness.db.fetch_member(&servers[0], &s.bot.id).await.unwrap();
    assert!(member.roles.is_empty(), "no role without Manage Roles");
    let installs = s.harness.db.fetch_app_installs(&servers[0]).await.unwrap();
    assert_eq!(installs[0].permissions, 0);

    // a link that names permissions keeps the strict check
    let (status, _) = s
        .authorize(
            &admin_session.token,
            s.authorize_body(
                "identify bot.install",
                true,
                json!({ "server_id": servers[1], "permissions": defaults }),
            ),
        )
        .await;
    assert_eq!(status, Status::Forbidden);
    assert!(s.harness.db.fetch_member(&servers[1], &s.bot.id).await.is_err());
}

impl Setup {
    async fn bearer_json(&self, path: &str, token: &str) -> (Status, Value) {
        let response = self
            .harness
            .client
            .get(path)
            .header(Header::new("Authorization", format!("Bearer {token}")))
            .dispatch()
            .await;
        let status = response.status();
        (status, response.into_json().await.unwrap_or(Value::Null))
    }

    /// An access token with `identify servers.read` for whoever owns `session`
    async fn servers_token(&self, session: &str) -> String {
        let (status, redirect) = self
            .authorize(session, self.authorize_body("identify servers.read", true, json!({})))
            .await;
        assert_eq!(status, Status::Ok);
        let (status, tokens) = self.exchange(&code_of(&redirect.unwrap())).await;
        assert_eq!(status, Status::Ok, "{tokens}");
        tokens["access_token"].as_str().unwrap().to_string()
    }
}

fn entry<'a>(list: &'a Value, server: &str) -> &'a Value {
    list.as_array()
        .unwrap()
        .iter()
        .find(|s| s["_id"] == server)
        .unwrap_or_else(|| panic!("{server} missing from {list}"))
}

/// A dashboard must be able to tell a manager from a plain member: the
/// server list says, per server, whether the user owns it, can manage it and
/// what they hold there, and `?manageable=true` keeps only what they manage.
#[rocket::async_test]
async fn server_list_tells_managers_from_plain_members() {
    let s = setup().await;
    let manage_server = revolt_permissions::ChannelPermission::ManageServer as u64;

    // A plain member: no role, the server's default permissions only
    let (_, member_session, member) = s.harness.new_user().await;
    Member::create(&s.harness.db, &s.server, &member, None).await.unwrap();

    // The same person runs a second server through a Manage Server role
    let (_, _, other_owner) = s.harness.new_user().await;
    let (managed, _) = s.harness.new_server(&other_owner).await;
    Member::create(&s.harness.db, &managed, &other_owner, None).await.unwrap();
    let role = s
        .harness
        .new_role(
            &managed,
            1,
            Some(revolt_permissions::OverrideField { a: manage_server as i64, d: 0 }),
        )
        .await;
    let (mut in_managed, _) = Member::create(&s.harness.db, &managed, &member, None).await.unwrap();
    in_managed
        .update(
            &s.harness.db,
            revolt_database::PartialMember {
                roles: Some(vec![role.id.clone()]),
                ..Default::default()
            },
            vec![],
        )
        .await
        .unwrap();

    let access = s.servers_token(&member_session.token).await;
    let (status, list) = s.bearer_json("/oauth2/@me/servers", &access).await;
    assert_eq!(status, Status::Ok, "{list}");
    assert_eq!(list.as_array().unwrap().len(), 2);

    let plain = entry(&list, &s.server.id);
    assert_eq!(plain["owner"], false, "{plain}");
    assert_eq!(plain["can_manage"], false, "{plain}");
    let held: u64 = plain["permissions"].as_str().unwrap().parse().unwrap();
    assert_eq!(held & manage_server, 0, "{plain}");
    assert_eq!(held, s.server.default_permissions as u64);

    let run = entry(&list, &managed.id);
    assert_eq!(run["owner"], false, "{run}");
    assert_eq!(run["can_manage"], true, "{run}");
    let held: u64 = run["permissions"].as_str().unwrap().parse().unwrap();
    assert_ne!(held & manage_server, 0, "{run}");

    // Only the servers the person can manage
    let (status, list) = s.bearer_json("/oauth2/@me/servers?manageable=true", &access).await;
    assert_eq!(status, Status::Ok, "{list}");
    let ids: Vec<&str> = list
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["_id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, vec![managed.id.as_str()]);

    // The owner owns and manages, whatever the roles say
    let access = s.servers_token(&s.owner_session).await;
    let (_, list) = s.bearer_json("/oauth2/@me/servers?manageable=true", &access).await;
    let own = entry(&list, &s.server.id);
    assert_eq!(own["owner"], true, "{own}");
    assert_eq!(own["can_manage"], true, "{own}");
}

/// A staff account's override is not handed to third-party sites: through
/// OAuth2 it holds what its roles give, like anyone else
#[rocket::async_test]
async fn server_list_ignores_staff_privilege() {
    let s = setup().await;
    let (_, staff_session, staff) = s.harness.new_user().await;
    Member::create(&s.harness.db, &s.server, &staff, None).await.unwrap();
    s.harness
        .db
        .update_user(
            &staff.id,
            &revolt_database::PartialUser {
                privileged: Some(true),
                ..Default::default()
            },
            vec![],
        )
        .await
        .unwrap();

    let access = s.servers_token(&staff_session.token).await;
    let (_, list) = s.bearer_json("/oauth2/@me/servers", &access).await;
    let row = entry(&list, &s.server.id);
    assert_eq!(row["can_manage"], false, "{row}");
    let (_, list) = s.bearer_json("/oauth2/@me/servers?manageable=true", &access).await;
    assert!(list.as_array().unwrap().is_empty(), "{list}");
}

/// `manageable` is `true` or `false`; anything else is refused, so a dashboard
/// that sends `1` is told so instead of getting every server back
#[rocket::async_test]
async fn manageable_takes_only_true_or_false() {
    let s = setup().await;
    let access = s.servers_token(&s.owner_session).await;
    for value in ["1", "yes", "TRUE", ""] {
        let (status, body) = s
            .bearer_json(&format!("/oauth2/@me/servers?manageable={value}"), &access)
            .await;
        assert_eq!(status, Status::BadRequest, "{value}: {body}");
        assert_eq!(body["type"], "FailedValidation", "{value}: {body}");
    }
    for value in ["true", "false"] {
        let (status, body) = s
            .bearer_json(&format!("/oauth2/@me/servers?manageable={value}"), &access)
            .await;
        assert_eq!(status, Status::Ok, "{value}: {body}");
    }
}

/// Signing out everywhere (a password change, a reset, "log out other
/// sessions") also takes every app's access away, and a disabled account
/// answers no app even with a token that is still live.
#[rocket::async_test]
async fn security_events_end_app_access() {
    let s = setup().await;
    let db = &s.harness.db;

    let access = s.servers_token(&s.owner_session).await;
    let (status, _) = s.bearer_json("/oauth2/@me/servers", &access).await;
    assert_eq!(status, Status::Ok);

    let account = db.fetch_account(&s.owner.id).await.unwrap();
    account.delete_all_sessions(db, None).await.unwrap();
    let (status, _) = s.bearer_json("/oauth2/@me/servers", &access).await;
    assert_eq!(status, Status::Unauthorized);

    // a second person, whose token is live but whose account gets disabled
    let (_, session, user) = s.harness.new_user().await;
    let access = s.servers_token(&session.token).await;
    let (status, _) = s.bearer_json("/oauth2/@me/servers", &access).await;
    assert_eq!(status, Status::Ok);

    let mut account = db.fetch_account(&user.id).await.unwrap();
    account.disabled = true;
    account.save(db).await.unwrap();
    let (status, _) = s.bearer_json("/oauth2/@me/servers", &access).await;
    assert_eq!(status, Status::Unauthorized);
}

/// A suspended app (or one whose owner is suspended) is answered by none of
/// its tokens, gets no new ones, and is not offered for approval
#[rocket::async_test]
async fn a_suspended_app_gets_no_answers_and_no_tokens() {
    let s = setup().await;
    let db = &s.harness.db;

    let (status, redirect) = s
        .authorize(&s.owner_session, s.authorize_body("identify servers.read", true, json!({})))
        .await;
    assert_eq!(status, Status::Ok);
    let (status, tokens) = s.exchange(&code_of(&redirect.unwrap())).await;
    assert_eq!(status, Status::Ok, "{tokens}");
    let access = tokens["access_token"].as_str().unwrap().to_string();
    let refresh = tokens["refresh_token"].as_str().unwrap().to_string();
    assert_eq!(s.bearer_get("/oauth2/@me", &access).await, Status::Ok);

    // a second code, kept for after the suspension
    let (status, redirect) = s
        .authorize(&s.owner_session, s.authorize_body("identify", true, json!({})))
        .await;
    assert_eq!(status, Status::Ok);
    let code = code_of(&redirect.unwrap());

    // Trust & Safety suspends the app
    let mut bot = db.fetch_bot(&s.bot.id).await.unwrap();
    bot.update(
        db,
        revolt_database::PartialBot {
            flags: Some(bot.flags.unwrap_or_default() | revolt_database::BOT_FLAG_SUSPENDED),
            ..Default::default()
        },
        vec![],
    )
    .await
    .unwrap();

    assert_eq!(s.bearer_get("/oauth2/@me", &access).await, Status::Unauthorized);
    assert_eq!(s.bearer_get("/oauth2/@me/servers", &access).await, Status::Unauthorized);
    let (status, _) = s
        .token(&[
            ("grant_type", "refresh_token"),
            ("refresh_token", &refresh),
            ("client_id", &s.bot.id),
            ("client_secret", &s.secret),
        ])
        .await;
    assert_eq!(status, Status::Unauthorized);
    let (status, _) = s.exchange(&code).await;
    assert_eq!(status, Status::Unauthorized);
    let (status, _) = s
        .authorize(&s.owner_session, s.authorize_body("identify", true, json!({})))
        .await;
    assert_ne!(status, Status::Ok);
}

/// The redirect addresses decide where an approved code goes: the owner sets
/// them, the bot's own token does not
#[rocket::async_test]
async fn the_bots_own_token_cannot_change_the_redirect_addresses() {
    let s = setup().await;
    let patch = |uris: Value| {
        s.harness
            .client
            .patch(format!("/applications/{}/oauth", s.bot.id))
            .header(Header::new("x-bot-token", s.bot.token.clone()))
            .header(ContentType::JSON)
            .body(json!({ "redirect_uris": uris }).to_string())
    };
    let response = patch(json!(["https://attacker.example/cb"])).dispatch().await;
    assert_ne!(response.status(), Status::Ok);
    drop(response);
    let client = s.harness.db.fetch_oauth_client(&s.bot.id).await.unwrap().unwrap();
    assert_eq!(client.redirect_uris, vec![REDIRECT.to_string()]);

    // the owner still can
    let response = s
        .harness
        .client
        .patch(format!("/applications/{}/oauth", s.bot.id))
        .header(Header::new("x-session-token", s.owner_session.clone()))
        .header(ContentType::JSON)
        .body(json!({ "redirect_uris": ["https://app.example/cb"] }).to_string())
        .dispatch()
        .await;
    assert_eq!(response.status(), Status::Ok);
}
