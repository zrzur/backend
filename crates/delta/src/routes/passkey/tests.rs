use crate::{rocket, util::test::TestHarness};
use revolt_config::overwrite_config;
use revolt_database::{
    util::passkey::{b64, testing::TestAuthenticator, RelyingParty},
    Account, MFATicket, Session,
};
use revolt_models::v0;
use rocket::http::{ContentType, Header, Status};

async fn harness() -> (TestHarness, RelyingParty) {
    // WebAuthn needs a host name: the test config's app is on 127.0.0.1
    overwrite_config(|config| config.hosts.app = "http://localhost:14701".to_string()).await;
    let rp = RelyingParty::current().await.expect("a relying party");
    (TestHarness::new().await, rp)
}

async fn ticket(harness: &TestHarness, account: &Account) -> String {
    let ticket = MFATicket::new(account.id.to_string(), true);
    ticket.save(&harness.db).await.unwrap();
    ticket.token
}

async fn add_passkey(
    harness: &TestHarness,
    rp: &RelyingParty,
    account: &Account,
    session: &Session,
    device: &TestAuthenticator,
) -> Status {
    let res = harness
        .client
        .post("/auth/passkey/register/challenge")
        .header(Header::new("X-Session-Token", session.token.clone()))
        .header(Header::new("X-MFA-Ticket", ticket(harness, account).await))
        .dispatch()
        .await;
    assert_eq!(res.status(), Status::Ok);
    let challenge: v0::PasskeyChallenge = res.into_json().await.unwrap();
    assert_eq!(challenge.rp_id, "localhost");
    assert_eq!(challenge.user.unwrap().id, b64(account.id.as_bytes()));
    let (client, data) = device.create(rp, &challenge.challenge);
    harness
        .client
        .post("/auth/passkey/register")
        .header(ContentType::JSON)
        .header(Header::new("X-Session-Token", session.token.clone()))
        .body(
            json!({ "name": "Laptop", "client_data_json": b64(&client), "authenticator_data": b64(&data) })
                .to_string(),
        )
        .dispatch()
        .await
        .status()
}

async fn sign_in_challenge(harness: &TestHarness) -> String {
    let res = harness.client.post("/auth/passkey/challenge").dispatch().await;
    assert_eq!(res.status(), Status::Ok);
    let challenge: v0::PasskeyChallenge = res.into_json().await.unwrap();
    assert!(challenge.user.is_none());
    challenge.challenge
}

async fn sign_in(harness: &TestHarness, id: &[u8], answer: (Vec<u8>, Vec<u8>, Vec<u8>)) -> (Status, Option<v0::ResponseLogin>) {
    let (client, data, signature) = answer;
    let res = harness
        .client
        .post("/auth/session/login")
        .header(ContentType::JSON)
        .body(
            json!({
                "passkey": {
                    "id": b64(id),
                    "client_data_json": b64(&client),
                    "authenticator_data": b64(&data),
                    "signature": b64(&signature),
                },
                "friendly_name": "Passkey test",
            })
            .to_string(),
        )
        .dispatch()
        .await;
    let status = res.status();
    (status, res.into_json().await)
}

#[rocket::async_test]
async fn a_passkey_is_added_and_signs_in_once_per_challenge() {
    let (harness, rp) = harness().await;
    let (account, session, _) = harness.new_user().await;
    let mut device = TestAuthenticator::new(21);
    assert_eq!(add_passkey(&harness, &rp, &account, &session, &device).await, Status::Ok);

    let stored = harness.db.fetch_account(&account.id).await.unwrap();
    assert_eq!(stored.passkeys.len(), 1);
    assert_eq!(stored.passkeys[0].name, "Laptop");

    // the same device again is refused (its id is taken)
    assert_ne!(add_passkey(&harness, &rp, &account, &session, &device).await, Status::Ok);

    let challenge = sign_in_challenge(&harness).await;
    let answer = device.get(&rp, &challenge);
    let (status, response) = sign_in(&harness, &device.credential_id, answer.clone()).await;
    assert_eq!(status, Status::Ok);
    match response {
        Some(v0::ResponseLogin::Success(session)) => assert_eq!(session.user_id, account.id),
        other => panic!("expected a session, got {other:?}"),
    }
    let stored = harness.db.fetch_account(&account.id).await.unwrap();
    assert_eq!(stored.passkeys[0].counter, 1);
    assert!(stored.passkeys[0].last_used_at.is_some());

    // the same answer again: the challenge is used up
    let (status, _) = sign_in(&harness, &device.credential_id, answer).await;
    assert_eq!(status, Status::Unauthorized);
}

#[rocket::async_test]
async fn adding_needs_a_ticket_and_challenges_do_not_cross() {
    let (harness, rp) = harness().await;
    let (account, session, _) = harness.new_user().await;
    let device = TestAuthenticator::new(22);

    // no MFA ticket: no challenge to add one
    let res = harness
        .client
        .post("/auth/passkey/register/challenge")
        .header(Header::new("X-Session-Token", session.token.clone()))
        .dispatch()
        .await;
    assert_ne!(res.status(), Status::Ok);

    // a sign-in challenge cannot add a passkey
    let challenge = sign_in_challenge(&harness).await;
    let (client, data) = device.create(&rp, &challenge);
    let res = harness
        .client
        .post("/auth/passkey/register")
        .header(ContentType::JSON)
        .header(Header::new("X-Session-Token", session.token.clone()))
        .body(
            json!({ "name": "Laptop", "client_data_json": b64(&client), "authenticator_data": b64(&data) })
                .to_string(),
        )
        .dispatch()
        .await;
    assert_eq!(res.status(), Status::BadRequest);
    assert!(harness.db.fetch_account(&account.id).await.unwrap().passkeys.is_empty());

    // another account's challenge cannot be used either
    let (other, other_session, _) = harness.new_user().await;
    let res = harness
        .client
        .post("/auth/passkey/register/challenge")
        .header(Header::new("X-Session-Token", other_session.token.clone()))
        .header(Header::new("X-MFA-Ticket", ticket(&harness, &other).await))
        .dispatch()
        .await;
    let theirs: v0::PasskeyChallenge = res.into_json().await.unwrap();
    let (client, data) = device.create(&rp, &theirs.challenge);
    let res = harness
        .client
        .post("/auth/passkey/register")
        .header(ContentType::JSON)
        .header(Header::new("X-Session-Token", session.token.clone()))
        .body(
            json!({ "name": "Laptop", "client_data_json": b64(&client), "authenticator_data": b64(&data) })
                .to_string(),
        )
        .dispatch()
        .await;
    assert_eq!(res.status(), Status::BadRequest);

    // an unknown passkey answers like a wrong one
    let mut stranger = TestAuthenticator::new(23);
    let challenge = sign_in_challenge(&harness).await;
    let answer = stranger.get(&rp, &challenge);
    let (status, _) = sign_in(&harness, &stranger.credential_id, answer).await;
    assert_eq!(status, Status::Unauthorized);
}

#[rocket::async_test]
async fn a_removed_passkey_no_longer_signs_in() {
    let (harness, rp) = harness().await;
    let (account, session, _) = harness.new_user().await;
    let mut device = TestAuthenticator::new(24);
    assert_eq!(add_passkey(&harness, &rp, &account, &session, &device).await, Status::Ok);
    let id = b64(&device.credential_id);

    // renaming needs no ticket
    let res = harness
        .client
        .patch(format!("/auth/passkey/{id}"))
        .header(ContentType::JSON)
        .header(Header::new("X-Session-Token", session.token.clone()))
        .body(json!({ "name": "  Phone  " }).to_string())
        .dispatch()
        .await;
    assert_eq!(res.status(), Status::Ok);
    let list: Vec<v0::PasskeyInfo> = harness
        .client
        .get("/auth/passkey/")
        .header(Header::new("X-Session-Token", session.token.clone()))
        .dispatch()
        .await
        .into_json()
        .await
        .unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].name, "Phone");

    // removing needs one
    let res = harness
        .client
        .delete(format!("/auth/passkey/{id}"))
        .header(Header::new("X-Session-Token", session.token.clone()))
        .dispatch()
        .await;
    assert_ne!(res.status(), Status::NoContent);
    let res = harness
        .client
        .delete(format!("/auth/passkey/{id}"))
        .header(Header::new("X-Session-Token", session.token.clone()))
        .header(Header::new("X-MFA-Ticket", ticket(&harness, &account).await))
        .dispatch()
        .await;
    assert_eq!(res.status(), Status::NoContent);
    assert!(harness.db.fetch_account(&account.id).await.unwrap().passkeys.is_empty());

    let challenge = sign_in_challenge(&harness).await;
    let answer = device.get(&rp, &challenge);
    let (status, _) = sign_in(&harness, &device.credential_id, answer).await;
    assert_eq!(status, Status::Unauthorized);
}
