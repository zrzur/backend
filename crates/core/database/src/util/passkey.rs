//! Passkeys (WebAuthn level 2, proposal 0026): ES256 (P-256) keys only,
//! attestation "none", user verification required. The server keeps each
//! passkey's public key and signature counter; the private key never leaves
//! the person's device or password manager.
//!
//! Challenges are random, single-use and live for [CHALLENGE_SECONDS] in
//! Redis. A sign-in challenge is not tied to an account, so asking for one
//! tells nothing about which accounts exist. Without Redis no challenge can
//! be issued or taken, and passkeys fail closed.

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use p256::ecdsa::{signature::Verifier, Signature, VerifyingKey};
use redis_kiss::{get_connection, redis};
use sha2::{Digest, Sha256};

/// Passkeys one account may have
pub const PASSKEY_LIMIT: usize = 10;
/// Seconds a challenge can be answered
pub const CHALLENGE_SECONDS: usize = 300;
/// Longest name a person can give a passkey
pub const PASSKEY_NAME_MAX: usize = 64;

const FLAG_USER_PRESENT: u8 = 0x01;
const FLAG_USER_VERIFIED: u8 = 0x04;
const FLAG_ATTESTED_DATA: u8 = 0x40;
/// COSE algorithm -7: ECDSA with SHA-256 on P-256
pub const COSE_ES256: i64 = -7;

/// Why a passkey answer was refused (logged, never shown in detail)
pub type Refusal = &'static str;

/// The site the passkeys belong to: the app's origin, and its host as the
/// relying party id
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelyingParty {
    pub id: String,
    pub origin: String,
}

impl RelyingParty {
    /// From the app's address (`[hosts] app`): `https://app.zrzur.com/x`
    /// gives origin `https://app.zrzur.com` and id `app.zrzur.com`
    pub fn from_app_url(app: &str) -> Option<RelyingParty> {
        let (scheme, rest) = app.split_once("://")?;
        if scheme != "https" && scheme != "http" {
            return None;
        }
        let authority = rest.split(['/', '?', '#']).next()?;
        let host = authority.rsplit_once(':').map_or(authority, |(host, port)| {
            if port.chars().all(|c| c.is_ascii_digit()) {
                host
            } else {
                authority
            }
        });
        if host.is_empty() || authority.contains('@') {
            return None;
        }
        // plain http only for a local address (browsers allow nothing else)
        if scheme == "http" && host != "localhost" && !host.ends_with(".localhost") {
            return None;
        }
        Some(RelyingParty {
            id: host.to_ascii_lowercase(),
            origin: format!("{scheme}://{}", authority.to_ascii_lowercase()),
        })
    }

    /// The relying party of this server's app
    pub async fn current() -> Option<RelyingParty> {
        RelyingParty::from_app_url(&revolt_config::config().await.hosts.app)
    }
}

/// Base64url without padding, as WebAuthn uses
pub fn b64(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

/// Base64url read back (padding allowed)
pub fn unb64(text: &str) -> Option<Vec<u8>> {
    URL_SAFE_NO_PAD.decode(text.trim_end_matches('=')).ok()
}

/// A passkey the person's device just made, checked
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewPasskey {
    /// Credential id, base64url
    pub credential_id: String,
    /// Uncompressed P-256 point (65 bytes), base64url
    pub public_key: String,
    pub counter: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ceremony {
    Create,
    Get,
}

/// The challenge in a client's `clientDataJSON` (to find what it answers)
pub fn challenge_of(client_data_json: &[u8]) -> Option<String> {
    let value: serde_json::Value = serde_json::from_slice(client_data_json).ok()?;
    value.get("challenge")?.as_str().map(str::to_string)
}

fn check_client_data(
    client_data_json: &[u8],
    ceremony: Ceremony,
    challenge: &str,
    rp: &RelyingParty,
) -> Result<(), Refusal> {
    let value: serde_json::Value =
        serde_json::from_slice(client_data_json).map_err(|_| "client data is not JSON")?;
    let expected_type = match ceremony {
        Ceremony::Create => "webauthn.create",
        Ceremony::Get => "webauthn.get",
    };
    if value.get("type").and_then(|v| v.as_str()) != Some(expected_type) {
        return Err("wrong ceremony type");
    }
    // compare the decoded bytes: padding or not makes no difference
    let sent = value
        .get("challenge")
        .and_then(|v| v.as_str())
        .and_then(unb64)
        .ok_or("no challenge")?;
    if Some(sent) != unb64(challenge) {
        return Err("wrong challenge");
    }
    if value.get("origin").and_then(|v| v.as_str()) != Some(rp.origin.as_str()) {
        return Err("wrong origin");
    }
    if value.get("crossOrigin").and_then(|v| v.as_bool()) == Some(true) {
        return Err("cross-origin");
    }
    Ok(())
}

struct AuthenticatorData {
    rp_id_hash: [u8; 32],
    flags: u8,
    counter: u32,
    /// credential id and the uncompressed public key, at registration
    credential: Option<(Vec<u8>, Vec<u8>)>,
}

fn parse_authenticator_data(bytes: &[u8]) -> Result<AuthenticatorData, Refusal> {
    if bytes.len() < 37 {
        return Err("authenticator data too short");
    }
    let mut rp_id_hash = [0u8; 32];
    rp_id_hash.copy_from_slice(&bytes[..32]);
    let flags = bytes[32];
    let counter = u32::from_be_bytes([bytes[33], bytes[34], bytes[35], bytes[36]]);
    let credential = if flags & FLAG_ATTESTED_DATA != 0 {
        // AAGUID (16), id length (2), id, COSE key
        let rest = &bytes[37..];
        if rest.len() < 18 {
            return Err("attested data too short");
        }
        let id_len = u16::from_be_bytes([rest[16], rest[17]]) as usize;
        if id_len == 0 || id_len > 1023 || rest.len() < 18 + id_len {
            return Err("bad credential id");
        }
        let id = rest[18..18 + id_len].to_vec();
        let key = cose_es256_key(&rest[18 + id_len..])?;
        Some((id, key))
    } else {
        None
    };
    Ok(AuthenticatorData {
        rp_id_hash,
        flags,
        counter,
        credential,
    })
}

/// One CBOR item of a COSE key: an integer or a byte string
enum Cbor<'a> {
    Int(i64),
    Bytes(&'a [u8]),
}

/// Read a CBOR head: (major type, argument, bytes used)
fn cbor_head(bytes: &[u8]) -> Result<(u8, u64, usize), Refusal> {
    let first = *bytes.first().ok_or("CBOR ended")?;
    let (major, info) = (first >> 5, first & 31);
    let (value, used) = match info {
        0..=23 => (info as u64, 1),
        24..=27 => {
            let len = 1usize << (info - 24);
            let slice = bytes.get(1..1 + len).ok_or("CBOR ended")?;
            (slice.iter().fold(0u64, |acc, b| (acc << 8) | *b as u64), 1 + len)
        }
        _ => return Err("CBOR length not supported"),
    };
    Ok((major, value, used))
}

fn cbor_item(bytes: &[u8]) -> Result<(Cbor<'_>, usize), Refusal> {
    let (major, value, used) = cbor_head(bytes)?;
    match major {
        0 => Ok((Cbor::Int(i64::try_from(value).map_err(|_| "CBOR int")?), used)),
        1 => Ok((Cbor::Int(-1 - i64::try_from(value).map_err(|_| "CBOR int")?), used)),
        2 => {
            let len = usize::try_from(value).map_err(|_| "CBOR length")?;
            let data = bytes.get(used..used + len).ok_or("CBOR ended")?;
            Ok((Cbor::Bytes(data), used + len))
        }
        _ => Err("unexpected CBOR item in key"),
    }
}

/// The uncompressed point of a COSE EC2 key on P-256 for ES256 (kty 2,
/// alg -7, crv 1); anything else is refused
fn cose_es256_key(bytes: &[u8]) -> Result<Vec<u8>, Refusal> {
    let (major, pairs, mut at) = cbor_head(bytes)?;
    if major != 5 || pairs > 16 {
        return Err("COSE key is not a map");
    }
    let (mut kty, mut alg, mut crv) = (None, None, None);
    let (mut x, mut y) = (None, None);
    for _ in 0..pairs {
        let (key, used) = cbor_item(&bytes[at..])?;
        at += used;
        let (value, used) = cbor_item(&bytes[at..])?;
        at += used;
        let Cbor::Int(key) = key else {
            return Err("COSE label is not an integer");
        };
        match (key, value) {
            (1, Cbor::Int(v)) => kty = Some(v),
            (3, Cbor::Int(v)) => alg = Some(v),
            (-1, Cbor::Int(v)) => crv = Some(v),
            (-2, Cbor::Bytes(v)) => x = Some(v),
            (-3, Cbor::Bytes(v)) => y = Some(v),
            _ => {}
        }
    }
    if kty != Some(2) || alg != Some(COSE_ES256) || crv != Some(1) {
        return Err("only ES256 (P-256) passkeys are supported");
    }
    let (Some(x), Some(y)) = (x, y) else {
        return Err("COSE key has no point");
    };
    if x.len() != 32 || y.len() != 32 {
        return Err("bad point length");
    }
    let mut point = Vec::with_capacity(65);
    point.push(0x04);
    point.extend_from_slice(x);
    point.extend_from_slice(y);
    VerifyingKey::from_sec1_bytes(&point).map_err(|_| "point not on the curve")?;
    Ok(point)
}

fn check_flags_and_rp(data: &AuthenticatorData, rp: &RelyingParty) -> Result<(), Refusal> {
    if data.rp_id_hash[..] != Sha256::digest(rp.id.as_bytes())[..] {
        return Err("wrong relying party");
    }
    if data.flags & FLAG_USER_PRESENT == 0 {
        return Err("user not present");
    }
    if data.flags & FLAG_USER_VERIFIED == 0 {
        return Err("user not verified");
    }
    Ok(())
}

/// Check a new passkey (`navigator.credentials.create`): the client data and
/// the authenticator data (`response.getAuthenticatorData()`). Attestation is
/// "none": nothing about the device is checked or kept.
pub fn verify_registration(
    rp: &RelyingParty,
    challenge: &str,
    client_data_json: &[u8],
    authenticator_data: &[u8],
) -> Result<NewPasskey, Refusal> {
    check_client_data(client_data_json, Ceremony::Create, challenge, rp)?;
    let data = parse_authenticator_data(authenticator_data)?;
    check_flags_and_rp(&data, rp)?;
    let (id, key) = data.credential.ok_or("no credential in authenticator data")?;
    Ok(NewPasskey {
        credential_id: b64(&id),
        public_key: b64(&key),
        counter: data.counter,
    })
}

/// Check a sign-in with a passkey (`navigator.credentials.get`); the answer
/// is the new signature counter to keep
pub fn verify_assertion(
    rp: &RelyingParty,
    challenge: &str,
    public_key: &str,
    stored_counter: u32,
    client_data_json: &[u8],
    authenticator_data: &[u8],
    signature: &[u8],
) -> Result<u32, Refusal> {
    check_client_data(client_data_json, Ceremony::Get, challenge, rp)?;
    let data = parse_authenticator_data(authenticator_data)?;
    check_flags_and_rp(&data, rp)?;
    let point = unb64(public_key).ok_or("stored key unreadable")?;
    let key = VerifyingKey::from_sec1_bytes(&point).map_err(|_| "stored key unreadable")?;
    let signature = Signature::from_der(signature).map_err(|_| "signature not DER")?;
    let mut signed = authenticator_data.to_vec();
    signed.extend_from_slice(&Sha256::digest(client_data_json));
    key.verify(&signed, &signature)
        .map_err(|_| "signature does not match")?;
    // a counter that does not go up means a copied key (devices that never
    // count send 0 every time)
    if (data.counter != 0 || stored_counter != 0) && data.counter <= stored_counter {
        return Err("signature counter went back");
    }
    Ok(data.counter)
}

fn challenge_key(challenge: &str) -> String {
    format!("passkey:challenge:{challenge}")
}

/// What a challenge is for
pub fn purpose_sign_in() -> String {
    "sign-in".to_string()
}

/// A challenge for adding a passkey to this account
pub fn purpose_register(account_id: &str) -> String {
    format!("register:{account_id}")
}

/// A new random challenge (32 bytes) for this purpose, kept for
/// [CHALLENGE_SECONDS]; None when Redis is unreachable
pub async fn issue_challenge(purpose: &str) -> Option<String> {
    let challenge = b64(&rand::random::<[u8; 32]>());
    let mut conn = get_connection().await.ok()?.into_inner();
    redis::cmd("SET")
        .arg(challenge_key(&challenge))
        .arg(purpose)
        .arg("EX")
        .arg(CHALLENGE_SECONDS)
        .query_async::<_, ()>(&mut conn)
        .await
        .ok()?;
    Some(challenge)
}

/// Take a challenge (it works once): its purpose, if it was issued and has
/// not run out
pub async fn take_challenge(challenge: &str) -> Option<String> {
    if unb64(challenge).is_none_or(|bytes| bytes.len() != 32) {
        return None;
    }
    let mut conn = get_connection().await.ok()?.into_inner();
    redis::cmd("GETDEL")
        .arg(challenge_key(challenge))
        .query_async::<_, Option<String>>(&mut conn)
        .await
        .ok()
        .flatten()
}

/// A software authenticator, for tests only (also of other crates): one
/// P-256 key that answers `create` and `get` as a device would
pub mod testing {
    use super::*;
    use p256::ecdsa::{signature::Signer, SigningKey};
    #[allow(unused_imports)]
    use p256::elliptic_curve::sec1::ToEncodedPoint;

    pub const USER_PRESENT: u8 = FLAG_USER_PRESENT;
    pub const USER_VERIFIED: u8 = FLAG_USER_VERIFIED;

    /// A software authenticator for tests: one P-256 key
    pub struct TestAuthenticator {
        pub key: SigningKey,
        pub credential_id: Vec<u8>,
        pub counter: u32,
    }

    impl TestAuthenticator {
        pub fn new(seed: u8) -> TestAuthenticator {
            let secret = [seed.max(1); 32];
            TestAuthenticator {
                key: SigningKey::from_bytes(&secret.into()).unwrap(),
                credential_id: vec![seed; 16],
                counter: 0,
            }
        }

        pub fn client_data(kind: &str, challenge: &str, origin: &str) -> Vec<u8> {
            serde_json::json!({ "type": kind, "challenge": challenge, "origin": origin, "crossOrigin": false })
                .to_string()
                .into_bytes()
        }

        fn cose_key(&self) -> Vec<u8> {
            let point = self.key.verifying_key().to_encoded_point(false);
            let mut out = vec![0xa5, 0x01, 0x02, 0x03, 0x26, 0x20, 0x01, 0x21, 0x58, 0x20];
            out.extend_from_slice(point.x().unwrap());
            out.extend_from_slice(&[0x22, 0x58, 0x20]);
            out.extend_from_slice(point.y().unwrap());
            out
        }

        pub fn auth_data(&self, rp_id: &str, flags: u8, with_key: bool) -> Vec<u8> {
            let mut out = Sha256::digest(rp_id.as_bytes()).to_vec();
            out.push(flags | if with_key { FLAG_ATTESTED_DATA } else { 0 });
            out.extend_from_slice(&self.counter.to_be_bytes());
            if with_key {
                out.extend_from_slice(&[0u8; 16]);
                out.extend_from_slice(&(self.credential_id.len() as u16).to_be_bytes());
                out.extend_from_slice(&self.credential_id);
                out.extend_from_slice(&self.cose_key());
            }
            out
        }

        /// (clientDataJSON, authenticatorData) for `create`
        pub fn create(&self, rp: &RelyingParty, challenge: &str) -> (Vec<u8>, Vec<u8>) {
            (
                Self::client_data("webauthn.create", challenge, &rp.origin),
                self.auth_data(&rp.id, FLAG_USER_PRESENT | FLAG_USER_VERIFIED, true),
            )
        }

        /// (clientDataJSON, authenticatorData, DER signature) for `get`
        pub fn get(&mut self, rp: &RelyingParty, challenge: &str) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
            self.counter += 1;
            let client = Self::client_data("webauthn.get", challenge, &rp.origin);
            let data = self.auth_data(&rp.id, FLAG_USER_PRESENT | FLAG_USER_VERIFIED, false);
            let signature = self.sign(&data, &client);
            (client, data, signature)
        }

        pub fn sign(&self, data: &[u8], client: &[u8]) -> Vec<u8> {
            let mut signed = data.to_vec();
            signed.extend_from_slice(&Sha256::digest(client));
            let signature: Signature = self.key.sign(&signed);
            signature.to_der().as_bytes().to_vec()
        }
    }

}

#[cfg(test)]
mod tests {
    use super::testing::TestAuthenticator;
    use super::*;

    fn rp() -> RelyingParty {
        RelyingParty::from_app_url("https://app.zrzur.test/").unwrap()
    }

    const CHALLENGE: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";

    #[test]
    fn the_relying_party_is_the_app_host() {
        assert_eq!(
            RelyingParty::from_app_url("https://app.zrzur.com/channels"),
            Some(RelyingParty { id: "app.zrzur.com".into(), origin: "https://app.zrzur.com".into() })
        );
        assert_eq!(
            RelyingParty::from_app_url("http://localhost:5181"),
            Some(RelyingParty { id: "localhost".into(), origin: "http://localhost:5181".into() })
        );
        // plain http only on the own machine
        assert_eq!(RelyingParty::from_app_url("http://app.zrzur.com"), None);
        assert_eq!(RelyingParty::from_app_url("https://x@evil.test"), None);
        assert_eq!(RelyingParty::from_app_url("ftp://app.zrzur.com"), None);
    }

    #[test]
    fn a_new_passkey_is_read_and_its_sign_in_checks_out() {
        let rp = rp();
        let mut device = TestAuthenticator::new(7);
        let (client, data) = device.create(&rp, CHALLENGE);
        let passkey = verify_registration(&rp, CHALLENGE, &client, &data).unwrap();
        assert_eq!(passkey.credential_id, b64(&[7u8; 16]));
        assert_eq!(unb64(&passkey.public_key).unwrap().len(), 65);

        let (client, data, signature) = device.get(&rp, CHALLENGE);
        assert_eq!(
            verify_assertion(&rp, CHALLENGE, &passkey.public_key, 0, &client, &data, &signature),
            Ok(1)
        );
    }

    #[test]
    fn a_sign_in_is_refused_when_anything_is_off() {
        let rp = rp();
        let mut device = TestAuthenticator::new(9);
        let (client, data) = device.create(&rp, CHALLENGE);
        let key = verify_registration(&rp, CHALLENGE, &client, &data).unwrap().public_key;
        let (client, data, signature) = device.get(&rp, CHALLENGE);
        let check = |client: &[u8], data: &[u8], signature: &[u8], stored: u32| {
            verify_assertion(&rp, CHALLENGE, &key, stored, client, data, signature)
        };
        assert!(check(&client, &data, &signature, 0).is_ok());

        // another key's signature
        let other = TestAuthenticator::new(10);
        assert_eq!(
            check(&client, &data, &other.sign(&data, &client), 0),
            Err("signature does not match")
        );
        // a changed byte in what was signed
        let mut tampered = data.clone();
        tampered[36] ^= 1;
        assert_eq!(check(&client, &tampered, &signature, 0), Err("signature does not match"));
        // the same answer again (counter did not go up)
        assert_eq!(check(&client, &data, &signature, 1), Err("signature counter went back"));
        // another site, another challenge, another origin
        let other_rp = RelyingParty::from_app_url("https://evil.test").unwrap();
        assert!(verify_assertion(&other_rp, CHALLENGE, &key, 0, &client, &data, &signature).is_err());
        let wrong = "BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB";
        assert_eq!(
            verify_assertion(&rp, wrong, &key, 0, &client, &data, &signature),
            Err("wrong challenge")
        );
        let foreign = TestAuthenticator::client_data("webauthn.get", CHALLENGE, "https://evil.test");
        assert_eq!(check(&foreign, &data, &signature, 0), Err("wrong origin"));
        // a create answer offered as a sign-in
        let create = TestAuthenticator::client_data("webauthn.create", CHALLENGE, &rp.origin);
        assert_eq!(check(&create, &data, &signature, 0), Err("wrong ceremony type"));
        // without user verification (a tap but no PIN or fingerprint)
        let unverified = device.auth_data(&rp.id, FLAG_USER_PRESENT, false);
        let signed = device.sign(&unverified, &client);
        assert_eq!(check(&client, &unverified, &signed, 0), Err("user not verified"));
        // a signature that is not DER
        assert_eq!(check(&client, &data, &[1, 2, 3], 0), Err("signature not DER"));
    }

    #[test]
    fn only_es256_keys_on_this_site_are_accepted() {
        let rp = rp();
        let device = TestAuthenticator::new(3);
        let (client, mut data) = device.create(&rp, CHALLENGE);
        // alg -7 (0x26) at its place in the COSE key: make it -8 (EdDSA).
        // After it: crv (2), x head (3) and 32, y head (3) and 32 bytes
        let at = data.len() - 73;
        assert_eq!(data[at], 0x26);
        data[at] = 0x27;
        assert_eq!(
            verify_registration(&rp, CHALLENGE, &client, &data),
            Err("only ES256 (P-256) passkeys are supported")
        );
        // a point that is not on the curve
        let (client, mut data) = device.create(&rp, CHALLENGE);
        let last = data.len() - 1;
        data[last] ^= 0xff;
        assert_eq!(verify_registration(&rp, CHALLENGE, &client, &data), Err("point not on the curve"));
        // made for another site
        let (client, _) = device.create(&rp, CHALLENGE);
        let data = device.auth_data("evil.test", FLAG_USER_PRESENT | FLAG_USER_VERIFIED, true);
        assert_eq!(verify_registration(&rp, CHALLENGE, &client, &data), Err("wrong relying party"));
        // truncated
        assert!(verify_registration(&rp, CHALLENGE, &client, &[0u8; 20]).is_err());
    }
}
