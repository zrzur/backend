use reqwest::Client;
use sha1::Digest;
use std::{collections::HashSet, sync::LazyLock};

use revolt_config::config;

use crate::util::sealed::{sealer, Sealer};
use revolt_result::{Result, ToRevoltError};

static CLIENT: LazyLock<Client> = LazyLock::new(Client::new);
/// Argon2id with OWASP-recommended cost (19 MiB, 2 passes). Existing hashes
/// keep verifying because their parameters are stored in the encoded string.
static ARGON_CONFIG: LazyLock<argon2::Config<'static>> = LazyLock::new(|| argon2::Config {
    variant: argon2::Variant::Argon2id,
    mem_cost: 19 * 1024,
    time_cost: 2,
    lanes: 1,
    ..argon2::Config::default()
});

/// Minimum and maximum password length (characters)
pub const MIN_PASSWORD_LENGTH: usize = 10;
pub const MAX_PASSWORD_LENGTH: usize = 128;
static TOP_100K_COMPROMISED: LazyLock<HashSet<String>> = LazyLock::new(|| {
    include_str!("../../assets/pwned100k.txt")
        .split('\n')
        .map(|x| x.into())
        .collect()
});

#[derive(Deserialize)]
struct EasyPwnedResult {
    secure: bool,
}

/// Start of a peppered hash (0024): `$zr-pepper$v1$argon2id$...`. Hashes
/// without it are from before the pepper; they are replaced at the next
/// sign-in.
pub const PEPPER_PREFIX: &str = "$zr-pepper$v1";

/// What Argon2id hashes: the password under the server's pepper, so a
/// database dump alone cannot be cracked, whatever the password
fn peppered(sealer: &Sealer, plaintext_password: &str) -> zeroize::Zeroizing<Vec<u8>> {
    sealer.pepper("password", plaintext_password.as_bytes())
}

/// Hash a password: pepper, then Argon2id
pub async fn hash_password(plaintext_password: String) -> Result<String> {
    let sealer = sealer().await?;
    hash_password_with(&sealer, &plaintext_password)
}

pub fn hash_password_with(sealer: &Sealer, plaintext_password: &str) -> Result<String> {
    let hash = argon2::hash_encoded(
        &peppered(sealer, plaintext_password),
        nanoid::nanoid!(24).as_bytes(),
        &ARGON_CONFIG,
    )
    .to_internal_error()?;
    Ok(format!("{PEPPER_PREFIX}{hash}"))
}

/// Whether a password matches its stored hash (peppered or from before)
pub fn verify_password_with(sealer: &Sealer, stored: &str, plaintext_password: &str) -> bool {
    match stored.strip_prefix(PEPPER_PREFIX) {
        Some(hash) => argon2::verify_encoded(hash, &peppered(sealer, plaintext_password)),
        None => argon2::verify_encoded(stored, plaintext_password.as_bytes()),
    }
    .unwrap_or(false)
}

/// Whether a stored hash should be made again (no pepper yet)
pub fn needs_rehash(stored: &str) -> bool {
    !stored.is_empty() && !stored.starts_with(PEPPER_PREFIX)
}

pub async fn assert_safe(password: &str) -> Result<()> {
    // Long enough to resist guessing, short enough to keep hashing cheap.
    let length = password.chars().count();
    if length < MIN_PASSWORD_LENGTH {
        return Err(create_error!(ShortPassword));
    }
    if length > MAX_PASSWORD_LENGTH {
        return Err(revolt_result::failed_validation(vec![revolt_result::ValidationProblem {
            max: Some(MAX_PASSWORD_LENGTH as i64),
            ..revolt_result::ValidationProblem::new("password", "length")
        }]));
    }

    // Reject passwords made of a single repeated character or an obvious sequence
    if is_trivial(password) {
        return Err(create_error!(CompromisedPassword));
    }

    let config = config().await;

    if !config.api.security.easypwned.is_empty() {
        let mut hasher = sha1::Sha1::new();
        hasher.update(password);
        let pwd_hash = hasher.finalize();

        let result = match CLIENT
            .get(format!(
                "{}/hash/{pwd_hash:#02x}",
                &config.api.security.easypwned
            ))
            .send()
            .await
        {
            Ok(response) => match response.json::<EasyPwnedResult>().await {
                Ok(result) => Ok(result.secure),
                Err(e) => Err(e),
            },
            Err(e) => Err(e),
        };

        match &result {
            Err(e) => revolt_config::capture_error(e),
            Ok(true) => return Ok(()),
            // the breach database knows this password
            Ok(false) => return Err(create_error!(CompromisedPassword)),
        };
    };

    if TOP_100K_COMPROMISED.contains(password)
        || TOP_100K_COMPROMISED.contains(&password.to_lowercase())
    {
        return Err(create_error!(CompromisedPassword));
    };

    Ok(())
}

/// Same character repeated, or a straight run like "1234567890" / "abcdefghij"
fn is_trivial(password: &str) -> bool {
    let chars: Vec<char> = password.to_lowercase().chars().collect();
    if chars.windows(2).all(|w| w[0] == w[1]) {
        return true;
    }
    // digits wrap around, so "1234567890" counts as one run
    let step = |w: &[char]| match (w[0].to_digit(10), w[1].to_digit(10)) {
        (Some(a), Some(b)) => match (b as i64 - a as i64).rem_euclid(10) {
            1 => 1,
            9 => -1,
            other => other,
        },
        _ => (w[1] as i64) - (w[0] as i64),
    };
    let first = step(&chars[0..2]);
    (first == 1 || first == -1) && chars.windows(2).all(|w| step(w) == first)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sealer(pepper: u8) -> Sealer {
        Sealer::new(&[("k1".to_string(), vec![1; 32])], &[2; 32], &[pepper; 32]).unwrap()
    }

    #[test]
    fn peppered_hashes_verify_only_with_the_pepper() {
        let with = sealer(3);
        let stored = hash_password_with(&with, "correct horse battery").unwrap();
        assert!(stored.starts_with("$zr-pepper$v1$argon2id$"));
        assert!(!needs_rehash(&stored));
        assert!(verify_password_with(&with, &stored, "correct horse battery"));
        assert!(!verify_password_with(&with, &stored, "correct horse batterz"));
        // the dump alone (another pepper, or none) checks nothing
        assert!(!verify_password_with(&sealer(4), &stored, "correct horse battery"));
        let bare = stored.strip_prefix(PEPPER_PREFIX).unwrap();
        assert!(!argon2::verify_encoded(bare, b"correct horse battery").unwrap());
    }

    #[test]
    fn hashes_from_before_the_pepper_still_verify_and_ask_for_a_rehash() {
        let old = argon2::hash_encoded(b"an old password", b"saltsaltsaltsalt", &ARGON_CONFIG).unwrap();
        assert!(needs_rehash(&old));
        assert!(verify_password_with(&sealer(3), &old, "an old password"));
        assert!(!verify_password_with(&sealer(3), &old, "another password"));
        // a scrubbed account (empty hash) has nothing to upgrade or match
        assert!(!needs_rehash(""));
        assert!(!verify_password_with(&sealer(3), "", ""));
    }

    #[test]
    fn trivial_passwords_are_detected() {
        assert!(is_trivial("aaaaaaaaaaaa"));
        assert!(is_trivial("1234567890"));
        assert!(is_trivial("abcdefghijk"));
        assert!(is_trivial("9876543210"));
        assert!(!is_trivial("correct horse battery"));
        assert!(!is_trivial("Zr7!pQ2mLw9x"));
    }

    #[test]
    fn hashes_use_argon2id_and_verify() {
        let hash = hash_password_with(&sealer(3), "Zr7!pQ2mLw9x-long").unwrap();
        let argon = hash.strip_prefix(PEPPER_PREFIX).unwrap();
        assert!(argon.starts_with("$argon2id$v=19$m=19456,t=2,p=1$"));
        assert!(verify_password_with(&sealer(3), &hash, "Zr7!pQ2mLw9x-long"));
        assert!(!verify_password_with(&sealer(3), &hash, "wrong password"));
    }
}
