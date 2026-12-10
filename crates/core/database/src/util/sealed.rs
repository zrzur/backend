//! Encryption at rest for single fields (proposal 0024).
//!
//! A leaked database must be useless. Personal and secret fields are stored
//! sealed with AES-256-GCM-SIV under keys that never live in the database:
//!
//! - every value gets a fresh random nonce;
//! - the associated data binds the value to its place (collection, field,
//!   document id), so a sealed value copied into another row or field does
//!   not open;
//! - the stored form names its key (`zr1.<key id>.<base64url>`), so values
//!   sealed with an older key stay readable while a newer one seals.
//!
//! Lookups by value (login by email) use a blind index: an HMAC of the
//! normalised value under a separate key. Without that key a dump cannot be
//! searched for a known address.
//!
//! Every key is derived with HKDF-SHA256 from the configured secret and a
//! label of its own, so a key made for one job is never used for another.

use aes_gcm_siv::{
    aead::{Aead, KeyInit, Payload},
    Aes256GcmSiv, Nonce,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use hkdf::Hkdf;
use hmac::{Hmac, Mac};
use rand::RngCore;
use sha2::Sha256;
use zeroize::Zeroizing;

/// Version prefix of the stored form
const PREFIX: &str = "zr1";
const NONCE_LEN: usize = 12;
const FIELD_LABEL: &[u8] = b"zrzur field v1";
const INDEX_LABEL: &[u8] = b"zrzur index v1";
const PEPPER_LABEL: &[u8] = b"zrzur pepper v1";

/// Why a sealed value could not be opened
#[derive(Debug, PartialEq, Eq)]
pub enum SealError {
    /// Not in the `zr1.<id>.<data>` form
    Malformed,
    /// Sealed with a key this server does not have
    UnknownKey(String),
    /// Wrong key, wrong place, or changed: refused
    Refused,
    /// No keys configured
    NoKeys,
}

impl std::fmt::Display for SealError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SealError::Malformed => write!(f, "sealed value is malformed"),
            SealError::UnknownKey(id) => write!(f, "sealed with unknown key {id}"),
            SealError::Refused => write!(f, "sealed value refused"),
            SealError::NoKeys => write!(f, "no sealing keys configured"),
        }
    }
}

impl std::error::Error for SealError {}

/// Where a value lives: bound into its seal
#[derive(Clone, Copy, Debug)]
pub struct Place<'a> {
    pub collection: &'a str,
    pub field: &'a str,
    pub id: &'a str,
}

impl Place<'_> {
    fn associated_data(&self) -> Vec<u8> {
        // length-prefixed, so ("ab","c") and ("a","bc") differ
        let mut out = Vec::new();
        for part in [self.collection, self.field, self.id] {
            out.extend_from_slice(&(part.len() as u32).to_be_bytes());
            out.extend_from_slice(part.as_bytes());
        }
        out
    }
}

struct FieldKey {
    id: String,
    cipher: Aes256GcmSiv,
}

/// The server's sealing keys, made once at start from the configuration
pub struct Sealer {
    /// First key seals; every key opens
    keys: Vec<FieldKey>,
    index_key: Zeroizing<[u8; 32]>,
    pepper: Zeroizing<[u8; 32]>,
}

fn derive(secret: &[u8], label: &[u8]) -> Zeroizing<[u8; 32]> {
    let mut out = Zeroizing::new([0u8; 32]);
    Hkdf::<Sha256>::new(Some(b"zrzur at rest"), secret)
        .expand(label, out.as_mut())
        .expect("32 bytes is a valid HKDF-SHA256 length");
    out
}

/// A key id may only use characters that cannot clash with the separator
fn valid_key_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 16 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

impl Sealer {
    /// `keys`: (id, secret) with the sealing key first; secrets of at least
    /// 32 bytes. `index_secret` and `pepper_secret`: separate secrets
    pub fn new(
        keys: &[(String, Vec<u8>)],
        index_secret: &[u8],
        pepper_secret: &[u8],
    ) -> Result<Sealer, String> {
        if keys.is_empty() {
            return Err("crypto.keys is empty".into());
        }
        let mut seen = std::collections::HashSet::new();
        let mut field_keys = Vec::new();
        for (id, secret) in keys {
            if !valid_key_id(id) {
                return Err(format!("crypto.keys: bad key id {id:?} (1-16 of a-z, 0-9, -)"));
            }
            if !seen.insert(id.clone()) {
                return Err(format!("crypto.keys: key id {id} used twice"));
            }
            if secret.len() < 32 {
                return Err(format!("crypto.keys: key {id} is shorter than 32 bytes"));
            }
            let key = derive(secret, FIELD_LABEL);
            field_keys.push(FieldKey {
                id: id.clone(),
                cipher: Aes256GcmSiv::new_from_slice(key.as_ref()).expect("32-byte key"),
            });
        }
        for (name, secret) in [("index_key", index_secret), ("pepper", pepper_secret)] {
            if secret.len() < 32 {
                return Err(format!("crypto.{name} is shorter than 32 bytes"));
            }
        }
        if keys.iter().any(|(_, k)| k == index_secret || k == pepper_secret) || index_secret == pepper_secret {
            return Err("crypto: every secret must be different".into());
        }
        Ok(Sealer {
            keys: field_keys,
            index_key: derive(index_secret, INDEX_LABEL),
            pepper: derive(pepper_secret, PEPPER_LABEL),
        })
    }

    /// Seal a value for its place
    pub fn seal(&self, place: Place, plain: &[u8]) -> String {
        let key = &self.keys[0];
        let mut nonce = [0u8; NONCE_LEN];
        rand::thread_rng().fill_bytes(&mut nonce);
        let sealed = key
            .cipher
            .encrypt(
                Nonce::from_slice(&nonce),
                Payload { msg: plain, aad: &place.associated_data() },
            )
            .expect("AES-GCM-SIV sealing does not fail for field-sized values");
        let mut data = Vec::with_capacity(NONCE_LEN + sealed.len());
        data.extend_from_slice(&nonce);
        data.extend_from_slice(&sealed);
        format!("{PREFIX}.{}.{}", key.id, URL_SAFE_NO_PAD.encode(data))
    }

    /// Open a sealed value; refused if it belongs to another place or was changed
    pub fn open(&self, place: Place, stored: &str) -> Result<Zeroizing<Vec<u8>>, SealError> {
        let mut parts = stored.splitn(3, '.');
        let (Some(PREFIX), Some(id), Some(data)) = (parts.next(), parts.next(), parts.next()) else {
            return Err(SealError::Malformed);
        };
        let key = self
            .keys
            .iter()
            .find(|key| key.id == id)
            .ok_or_else(|| SealError::UnknownKey(id.to_string()))?;
        let data = URL_SAFE_NO_PAD.decode(data).map_err(|_| SealError::Malformed)?;
        if data.len() < NONCE_LEN + 16 {
            return Err(SealError::Malformed);
        }
        let (nonce, sealed) = data.split_at(NONCE_LEN);
        key.cipher
            .decrypt(Nonce::from_slice(nonce), Payload { msg: sealed, aad: &place.associated_data() })
            .map(Zeroizing::new)
            .map_err(|_| SealError::Refused)
    }

    /// Open a sealed text value
    pub fn open_text(&self, place: Place, stored: &str) -> Result<String, SealError> {
        let bytes = self.open(place, stored)?;
        String::from_utf8(bytes.to_vec()).map_err(|_| SealError::Refused)
    }

    /// Whether a stored value is sealed with an older key and should be
    /// sealed again (rotation)
    pub fn needs_reseal(&self, stored: &str) -> bool {
        match stored.split('.').nth(1) {
            Some(id) if stored.starts_with("zr1.") => id != self.keys[0].id,
            _ => true,
        }
    }

    /// Whether a stored value is in the sealed form at all (migration)
    pub fn is_sealed(stored: &str) -> bool {
        stored.starts_with("zr1.") && stored.matches('.').count() >= 2
    }

    /// Blind index of an already normalised value, for one kind of lookup
    /// (`kind` keeps indexes of different fields apart)
    pub fn index(&self, kind: &str, normalised: &str) -> String {
        let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(self.index_key.as_ref()).expect("any key length");
        mac.update(&(kind.len() as u32).to_be_bytes());
        mac.update(kind.as_bytes());
        mac.update(normalised.as_bytes());
        URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes())
    }

    /// Keyed digest of a short secret (password before Argon2id, recovery
    /// codes, one-time codes): useless without the pepper
    pub fn pepper(&self, kind: &str, secret: &[u8]) -> Zeroizing<Vec<u8>> {
        let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(self.pepper.as_ref()).expect("any key length");
        mac.update(&(kind.len() as u32).to_be_bytes());
        mac.update(kind.as_bytes());
        mac.update(secret);
        Zeroizing::new(mac.finalize().into_bytes().to_vec())
    }
}

/// The sealer for a `[crypto]` configuration (keys in base64)
pub fn from_config(crypto: &revolt_config::Crypto) -> Result<Sealer, String> {
    use base64::engine::general_purpose::STANDARD;
    let decode = |name: &str, value: &str| {
        STANDARD
            .decode(value.trim())
            .map_err(|_| format!("crypto.{name} is not base64"))
    };
    let keys = crypto
        .keys
        .iter()
        .map(|key| Ok((key.id.clone(), decode("keys", &key.key)?)))
        .collect::<Result<Vec<_>, String>>()?;
    Sealer::new(&keys, &decode("index_key", &crypto.index_key)?, &decode("pepper", &crypto.pepper)?)
}

/// Made again only when the `[crypto]` settings change
static CURRENT: std::sync::Mutex<Option<([u8; 32], std::sync::Arc<Sealer>)>> =
    std::sync::Mutex::new(None);

/// This server's sealer, from the configuration
pub async fn sealer() -> revolt_result::Result<std::sync::Arc<Sealer>> {
    use sha2::Digest;
    let config = revolt_config::config().await;
    let mut digest = Sha256::new();
    for key in &config.crypto.keys {
        for part in [&key.id, &key.key] {
            digest.update((part.len() as u32).to_be_bytes());
            digest.update(part.as_bytes());
        }
    }
    for part in [&config.crypto.index_key, &config.crypto.pepper] {
        digest.update((part.len() as u32).to_be_bytes());
        digest.update(part.as_bytes());
    }
    let fingerprint: [u8; 32] = digest.finalize().into();
    let mut current = CURRENT.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some((known, sealer)) = current.as_ref() {
        if *known == fingerprint {
            return Ok(sealer.clone());
        }
    }
    let made = std::sync::Arc::new(from_config(&config.crypto).map_err(|problem| {
        log::error!("encryption at rest is not usable: {problem}");
        create_error!(InternalError)
    })?);
    *current = Some((fingerprint, made.clone()));
    Ok(made)
}

impl std::fmt::Debug for Sealer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let ids: Vec<&str> = self.keys.iter().map(|key| key.id.as_str()).collect();
        f.debug_struct("Sealer").field("key_ids", &ids).finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn secret(byte: u8) -> Vec<u8> {
        vec![byte; 32]
    }

    fn sealer(keys: &[(&str, u8)]) -> Sealer {
        let keys: Vec<(String, Vec<u8>)> = keys.iter().map(|(id, b)| (id.to_string(), secret(*b))).collect();
        Sealer::new(&keys, &secret(0xA1), &secret(0xB2)).unwrap()
    }

    const EMAIL: Place = Place { collection: "accounts", field: "email", id: "01ACCOUNT" };

    #[test]
    fn a_value_round_trips_and_hides_the_plain_text() {
        let s = sealer(&[("k1", 1)]);
        let stored = s.seal(EMAIL, b"layla@example.test");
        assert!(stored.starts_with("zr1.k1."));
        assert!(!stored.contains("layla"));
        assert_eq!(s.open_text(EMAIL, &stored).unwrap(), "layla@example.test");
    }

    #[test]
    fn the_same_value_seals_differently_each_time() {
        let s = sealer(&[("k1", 1)]);
        assert_ne!(s.seal(EMAIL, b"same"), s.seal(EMAIL, b"same"));
    }

    #[test]
    fn a_value_moved_to_another_row_or_field_is_refused() {
        let s = sealer(&[("k1", 1)]);
        let stored = s.seal(EMAIL, b"layla@example.test");
        let other_row = Place { id: "01OTHER", ..EMAIL };
        let other_field = Place { field: "new_email", ..EMAIL };
        assert_eq!(s.open(other_row, &stored).unwrap_err(), SealError::Refused);
        assert_eq!(s.open(other_field, &stored).unwrap_err(), SealError::Refused);
    }

    #[test]
    fn a_changed_value_is_refused() {
        let s = sealer(&[("k1", 1)]);
        let stored = s.seal(EMAIL, b"layla@example.test");
        let mut data = URL_SAFE_NO_PAD.decode(stored.rsplit('.').next().unwrap()).unwrap();
        let last = data.len() - 1;
        data[last] ^= 1;
        let changed = format!("zr1.k1.{}", URL_SAFE_NO_PAD.encode(data));
        assert_eq!(s.open(EMAIL, &changed).unwrap_err(), SealError::Refused);
    }

    #[test]
    fn a_wrong_key_with_the_same_id_is_refused() {
        let stored = sealer(&[("k1", 1)]).seal(EMAIL, b"x");
        assert_eq!(sealer(&[("k1", 9)]).open(EMAIL, &stored).unwrap_err(), SealError::Refused);
    }

    #[test]
    fn rotation_keeps_old_values_readable() {
        let old = sealer(&[("k1", 1)]);
        let stored_old = old.seal(EMAIL, b"before");
        let rotated = sealer(&[("k2", 2), ("k1", 1)]);
        assert_eq!(rotated.open_text(EMAIL, &stored_old).unwrap(), "before");
        assert!(rotated.needs_reseal(&stored_old));
        let stored_new = rotated.seal(EMAIL, b"after");
        assert!(stored_new.starts_with("zr1.k2."));
        assert!(!rotated.needs_reseal(&stored_new));
        // once k1 is retired, its values are unknown, not silently wrong
        let retired = sealer(&[("k2", 2)]);
        assert_eq!(retired.open(EMAIL, &stored_old).unwrap_err(), SealError::UnknownKey("k1".into()));
    }

    #[test]
    fn malformed_values_are_refused() {
        let s = sealer(&[("k1", 1)]);
        for bad in ["", "plain@example.test", "zr1.k1", "zr1.k1.%%%", "zr2.k1.AAAA", "zr1.k1.AAAA"] {
            assert!(s.open(EMAIL, bad).is_err(), "{bad}");
        }
        assert!(!Sealer::is_sealed("layla@example.test"));
        assert!(Sealer::is_sealed(&s.seal(EMAIL, b"x")));
        assert!(s.needs_reseal("layla@example.test"));
    }

    #[test]
    fn the_blind_index_is_stable_keyed_and_kind_specific() {
        let s = sealer(&[("k1", 1)]);
        let a = s.index("email", "layla@example.test");
        assert_eq!(a, s.index("email", "layla@example.test"));
        assert_ne!(a, s.index("email", "omar@example.test"));
        assert_ne!(a, s.index("new_email", "layla@example.test"));
        // another index key gives another index: a dump cannot be searched
        let other = Sealer::new(&[("k1".into(), secret(1))], &secret(0xC3), &secret(0xB2)).unwrap();
        assert_ne!(a, other.index("email", "layla@example.test"));
        // rotating field keys does not change the index (lookups keep working)
        assert_eq!(a, sealer(&[("k2", 2), ("k1", 1)]).index("email", "layla@example.test"));
    }

    #[test]
    fn the_pepper_is_keyed_and_kind_specific() {
        let s = sealer(&[("k1", 1)]);
        let p = s.pepper("password", b"correct horse");
        assert_eq!(p.len(), 32);
        assert_ne!(*p, *s.pepper("recovery", b"correct horse"));
        let other = Sealer::new(&[("k1".into(), secret(1))], &secret(0xA1), &secret(0xD4)).unwrap();
        assert_ne!(*p, *other.pepper("password", b"correct horse"));
    }

    #[test]
    fn bad_configuration_is_refused() {
        let ok = |keys: Vec<(String, Vec<u8>)>, i: Vec<u8>, p: Vec<u8>| Sealer::new(&keys, &i, &p);
        assert!(ok(vec![], secret(2), secret(3)).is_err());
        assert!(ok(vec![("k1".into(), vec![1; 31])], secret(2), secret(3)).is_err());
        assert!(ok(vec![("k.1".into(), secret(1))], secret(2), secret(3)).is_err());
        assert!(ok(vec![("k1".into(), secret(1)), ("k1".into(), secret(4))], secret(2), secret(3)).is_err());
        assert!(ok(vec![("k1".into(), secret(1))], secret(1), secret(3)).is_err());
        assert!(ok(vec![("k1".into(), secret(1))], secret(2), secret(2)).is_err());
        assert!(ok(vec![("k1".into(), secret(1))], secret(2), vec![3; 16]).is_err());
    }

    #[test]
    fn debug_never_prints_keys() {
        let text = format!("{:?}", sealer(&[("k1", 1)]));
        assert!(text.contains("k1") && !text.contains("1, 1, 1"));
    }
}
