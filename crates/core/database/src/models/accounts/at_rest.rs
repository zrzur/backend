//! How an account is kept in MongoDB (proposal 0024, level 1).
//!
//! The model in memory is unchanged; only the stored document differs:
//!
//! - `email` and `email_normalised` are sealed, each bound to its field and
//!   account, and `email_index` (a keyed HMAC of the normalised address)
//!   takes over lookups and uniqueness;
//! - the TOTP secret (`mfa.totp_token.secret`) is sealed.
//!
//! Documents written before this still open: a value that is not in the
//! sealed form is read as it is, and the migration seals it.

use bson::{Bson, Document};
use revolt_result::Result;

use crate::util::sealed::{Place, Sealer};

const COL: &str = "accounts";
/// Stored field of the blind index of the normalised address
pub const EMAIL_INDEX: &str = "email_index";
const SEALED_EMAIL_FIELDS: [&str; 2] = ["email", "email_normalised"];
const TOTP_FIELD: &str = "mfa.totp_token.secret";

/// Blind index of a normalised address (lookups are case-blind)
pub fn email_index(sealer: &Sealer, normalised: &str) -> String {
    sealer.index("accounts.email", &normalised.to_lowercase())
}

/// A stored address that is still plain text: an address always has an `@`,
/// a sealed value never does
fn is_sealed_email(value: &str) -> bool {
    !value.contains('@') && Sealer::is_sealed(value)
}

fn totp_secret_mut(document: &mut Document) -> Option<&mut Bson> {
    document
        .get_document_mut("mfa")
        .ok()?
        .get_document_mut("totp_token")
        .ok()?
        .get_mut("secret")
}

fn refused(field: &str) -> revolt_result::Error {
    // never the value, only where
    log::error!("a sealed account field ({field}) did not open");
    create_error!(InternalError)
}

/// Seal a serialised account for storage. Values already sealed are left.
pub fn seal_account_document(sealer: &Sealer, document: &mut Document) -> Result<()> {
    let id = document
        .get_str("_id")
        .map_err(|_| create_error!(InternalError))?
        .to_string();
    if let Ok(normalised) = document.get_str("email_normalised") {
        if !is_sealed_email(normalised) {
            let index = email_index(sealer, normalised);
            document.insert(EMAIL_INDEX, index);
        }
    }
    for field in SEALED_EMAIL_FIELDS {
        if let Some(Bson::String(value)) = document.get_mut(field) {
            if !is_sealed_email(value) {
                let place = Place { collection: COL, field, id: &id };
                *value = sealer.seal(place, value.as_bytes());
            }
        }
    }
    if let Some(Bson::String(secret)) = totp_secret_mut(document) {
        if !Sealer::is_sealed(secret) {
            let place = Place { collection: COL, field: TOTP_FIELD, id: &id };
            *secret = sealer.seal(place, secret.as_bytes());
        }
    }
    Ok(())
}

/// Open a stored account document into its plain form
pub fn open_account_document(sealer: &Sealer, document: &mut Document) -> Result<()> {
    let id = document
        .get_str("_id")
        .map_err(|_| create_error!(InternalError))?
        .to_string();
    document.remove(EMAIL_INDEX);
    for field in SEALED_EMAIL_FIELDS {
        if let Some(Bson::String(value)) = document.get_mut(field) {
            if is_sealed_email(value) {
                let place = Place { collection: COL, field, id: &id };
                *value = sealer.open_text(place, value).map_err(|_| refused(field))?;
            }
        }
    }
    if let Some(Bson::String(secret)) = totp_secret_mut(document) {
        if Sealer::is_sealed(secret) {
            let place = Place { collection: COL, field: TOTP_FIELD, id: &id };
            *secret = sealer.open_text(place, secret).map_err(|_| refused(TOTP_FIELD))?;
        }
    }
    Ok(())
}

/// Whether a stored document still has a plain field to seal (migration)
pub fn needs_sealing(sealer: &Sealer, document: &Document) -> bool {
    let plain_email = SEALED_EMAIL_FIELDS.iter().any(|field| {
        document
            .get_str(field)
            .is_ok_and(|value| !is_sealed_email(value) || sealer.needs_reseal(value))
    });
    let plain_totp = document
        .get_document("mfa")
        .and_then(|mfa| mfa.get_document("totp_token"))
        .and_then(|totp| totp.get_str("secret"))
        .is_ok_and(|secret| !Sealer::is_sealed(secret) || sealer.needs_reseal(secret));
    plain_email || plain_totp || !document.contains_key(EMAIL_INDEX)
}

/// Seal again under the current key (migration and key rotation): open what
/// is sealed, then seal everything
pub fn reseal_account_document(sealer: &Sealer, document: &mut Document) -> Result<()> {
    open_account_document(sealer, document)?;
    seal_account_document(sealer, document)
}

#[cfg(test)]
mod tests {
    use super::*;
    use bson::doc;

    fn sealer(first: &str) -> Sealer {
        let keys = vec![
            (first.to_string(), vec![first.as_bytes()[0]; 32]),
            ("old".to_string(), vec![9; 32]),
        ];
        Sealer::new(&keys, &[2; 32], &[3; 32]).unwrap()
    }

    fn account() -> Document {
        doc! {
            "_id": "01ACCOUNT",
            "email": "Layla.Test+x@example.test",
            "email_normalised": "layla.test@example.test",
            "password": "$argon2id$...",
            "mfa": { "totp_token": { "status": "Enabled", "secret": "JBSWY3DPEHPK3PXP" } },
        }
    }

    #[test]
    fn sealed_document_holds_no_address_or_secret_and_opens_again() {
        let sealer = sealer("new");
        let mut stored = account();
        seal_account_document(&sealer, &mut stored).unwrap();
        let text = format!("{stored:?}");
        for plain in ["Layla", "layla", "example.test", "JBSWY3DPEHPK3PXP"] {
            assert!(!text.contains(plain), "{plain} leaked");
        }
        assert_eq!(
            stored.get_str(EMAIL_INDEX).unwrap(),
            email_index(&sealer, "Layla.Test@Example.test")
        );
        assert!(!needs_sealing(&sealer, &stored));
        // sealing twice changes nothing
        let again = stored.clone();
        seal_account_document(&sealer, &mut stored).unwrap();
        assert_eq!(stored, again);

        open_account_document(&sealer, &mut stored).unwrap();
        assert_eq!(stored, account());
    }

    #[test]
    fn plain_documents_from_before_still_open() {
        let sealer = sealer("new");
        let mut stored = account();
        assert!(needs_sealing(&sealer, &stored));
        open_account_document(&sealer, &mut stored).unwrap();
        assert_eq!(stored, account());
        // an address that looks like the sealed form is still an address
        let mut odd = doc! { "_id": "01ODD", "email": "zr1.a.b@example.test", "email_normalised": "zr1.a.b@example.test" };
        open_account_document(&sealer, &mut odd).unwrap();
        assert_eq!(odd.get_str("email").unwrap(), "zr1.a.b@example.test");
    }

    #[test]
    fn a_sealed_value_moved_to_another_account_is_refused() {
        let sealer = sealer("new");
        let mut first = account();
        seal_account_document(&sealer, &mut first).unwrap();
        let mut other = doc! { "_id": "01OTHER", "email": first.get_str("email").unwrap(), "email_normalised": "x@example.test" };
        assert!(open_account_document(&sealer, &mut other).is_err());
    }

    #[test]
    fn rotation_reseals_values_of_an_older_key() {
        let old = Sealer::new(&[("old".to_string(), vec![9; 32])], &[2; 32], &[3; 32]).unwrap();
        let mut stored = account();
        seal_account_document(&old, &mut stored).unwrap();
        let current = sealer("new");
        assert!(needs_sealing(&current, &stored));
        reseal_account_document(&current, &mut stored).unwrap();
        assert!(stored.get_str("email").unwrap().starts_with("zr1.new."));
        assert!(!needs_sealing(&current, &stored));
        open_account_document(&current, &mut stored).unwrap();
        assert_eq!(stored, account());
    }
}
