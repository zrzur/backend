//! The launch token: a statement of this host that a developer's own server
//! can check without asking us. It says who (the person's number in this
//! activity), which activity, which session and which room, for two minutes.
//!
//! It is a JWT signed with Ed25519, so any library can read it. The public
//! key is at `<api>/activities/keys` as a JWK set. The key is used for
//! nothing else, and the kind (`typ`) is part of what is signed.
use base64::{
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD as B64},
    Engine as _,
};
use ed25519_dalek::{Signature, Signer as _, SigningKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

/// Seconds a launch token is good for
pub const LAUNCH_SECONDS: u64 = 120;
pub const LAUNCH_KIND: &str = "zrzur-launch+jwt";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Launch {
    /// The API's address
    pub iss: String,
    /// The bot's id
    pub aud: String,
    /// The person's number in this activity
    pub sub: String,
    /// The name others see the person by
    pub name: String,
    pub session: String,
    pub room: String,
    pub iat: u64,
    pub exp: u64,
    /// Different for every token: a server that accepts each once is safe
    /// from one that was copied
    pub jti: String,
    /// Its owner and testers try it; missing in what everybody opens. The
    /// room is the same one as of the public session beside it
    #[serde(skip_serializing_if = "std::ops::Not::not", default)]
    pub test: bool,
}

pub struct LaunchKey(pub(crate) SigningKey);

impl LaunchKey {
    /// 32 random bytes in Base64
    pub fn read(text: &str) -> Option<Self> {
        let bytes: [u8; 32] = STANDARD.decode(text.trim()).ok()?.try_into().ok()?;
        // an example left in the settings is no key
        (bytes.iter().any(|b| *b != bytes[0])).then(|| Self(SigningKey::from_bytes(&bytes)))
    }

    fn public(&self) -> String {
        B64.encode(self.0.verifying_key().as_bytes())
    }

    /// The key's name: the start of the hash of its public half
    pub fn id(&self) -> String {
        Sha256::digest(self.0.verifying_key().as_bytes())[..8].iter().map(|b| format!("{b:02x}")).collect()
    }

    /// What `/activities/keys` answers
    pub fn jwks(&self) -> serde_json::Value {
        serde_json::json!({ "keys": [{
            "kty": "OKP", "crv": "Ed25519", "alg": "EdDSA", "use": "sig", "kid": self.id(), "x": self.public(),
        }] })
    }

    pub fn sign(&self, launch: &Launch) -> String {
        self.sign_as(LAUNCH_KIND, launch)
    }

    pub(crate) fn sign_as<T: Serialize>(&self, kind: &str, launch: &T) -> String {
        let head = serde_json::json!({ "alg": "EdDSA", "typ": kind, "kid": self.id() });
        let part = |v: Vec<u8>| B64.encode(v);
        let text = format!(
            "{}.{}",
            part(serde_json::to_vec(&head).expect("plain data")),
            part(serde_json::to_vec(launch).expect("plain data"))
        );
        let signature = B64.encode(self.0.sign(text.as_bytes()).to_bytes());
        format!("{text}.{signature}")
    }
}

impl LaunchKey {
    /// Read a token of our own back, if this key signed it. Its time is not
    /// looked at.
    pub fn open(&self, token: &str) -> Option<Launch> {
        let (text, signature) = token.rsplit_once('.')?;
        let (head, body) = text.split_once('.')?;
        let head: serde_json::Value = serde_json::from_slice(&B64.decode(head).ok()?).ok()?;
        let signature = Signature::from_slice(&B64.decode(signature).ok()?).ok()?;
        self.0.verifying_key().verify_strict(text.as_bytes(), &signature).ok()?;
        (head["typ"] == LAUNCH_KIND).then(|| serde_json::from_slice(&B64.decode(body).ok()?).ok())?
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Verifier as _, VerifyingKey};

    #[test]
    fn anyone_can_check_it_with_the_public_key() {
        let key = LaunchKey::read(&STANDARD.encode((0..32).collect::<Vec<u8>>())).unwrap();
        let launch = Launch {
            iss: "https://api.example.org".into(),
            aud: "APP".into(),
            sub: "7".into(),
            name: "Lina".into(),
            session: "S".into(),
            room: "R".into(),
            iat: 1,
            exp: 121,
            jti: "J".into(),
            test: false,
        };
        // public ones look as if there were no such word
        assert!(!serde_json::to_string(&launch).unwrap().contains("test"));
        assert!(serde_json::to_string(&Launch { test: true, ..launch.clone() }).unwrap().ends_with(r#""test":true}"#));
        let token = key.sign(&launch);
        // the way a developer does it: nothing but the token and the key set
        let jwk = key.jwks()["keys"][0].clone();
        let public: [u8; 32] = B64.decode(jwk["x"].as_str().unwrap()).unwrap().try_into().unwrap();
        let public = VerifyingKey::from_bytes(&public).unwrap();
        let (text, signature) = token.rsplit_once('.').unwrap();
        let signature = Signature::from_slice(&B64.decode(signature).unwrap()).unwrap();
        public.verify(text.as_bytes(), &signature).unwrap();
        let (head, body) = text.split_once('.').unwrap();
        let head: serde_json::Value = serde_json::from_slice(&B64.decode(head).unwrap()).unwrap();
        assert_eq!((head["typ"].as_str(), head["kid"].as_str()), (Some(LAUNCH_KIND), jwk["kid"].as_str()));
        assert_eq!(serde_json::from_slice::<Launch>(&B64.decode(body).unwrap()).unwrap(), launch);
        assert_eq!(key.open(&token), Some(launch));
        assert_eq!(key.open(&token.replace(body, &B64.encode("{}"))), None);
        assert!(public.verify(text.replace(body, &B64.encode("{}")).as_bytes(), &signature).is_err());
    }

    #[test]
    fn only_a_real_key() {
        for bad in ["", "short", &STANDARD.encode([0u8; 32]), &STANDARD.encode([1u8; 31])] {
            assert!(LaunchKey::read(bad).is_none(), "{bad}");
        }
    }
}
