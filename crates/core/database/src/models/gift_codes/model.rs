//! Gift links (P7-14): Zrzur Feather or Wings bought once and given by a
//! link. The code is the secret: whoever has the link can redeem it once.
//! A code is made when its order is delivered, one per order, so delivering
//! the same order twice changes nothing.

use iso8601_timestamp::Timestamp;
use rand::Rng;
use revolt_models::v0;

auto_derived!(
    /// A gift link (`gift_codes`)
    pub struct GiftCode {
        /// The code itself
        #[serde(rename = "_id")]
        pub id: String,
        /// The order that paid for it (one code per order)
        pub order_id: String,
        /// Who bought it
        pub from: String,
        pub item: v0::GiftItem,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub note: Option<String>,
        /// Milliseconds since the epoch
        pub created_at: i64,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub redeemed_by: Option<String>,
        /// Milliseconds since the epoch
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub redeemed_at: Option<i64>,
        /// Refunded or withdrawn
        #[serde(skip_serializing_if = "crate::if_false", default)]
        pub revoked: bool,
        /// Bought in test mode
        #[serde(default)]
        pub test: bool,
    }
);

/// Letters of a code: no 0/O, 1/I/L, so it can be read out and typed
const CODE_ALPHABET: &[u8] = b"23456789ABCDEFGHJKMNPQRSTUVWXYZabcdefghjkmnpqrstuvwxyz";

/// Length of a code: 16 of 54 letters, about 92 bits, never guessed
pub const GIFT_CODE_LENGTH: usize = 16;

/// A new random code
pub fn new_gift_code() -> String {
    let mut rng = rand::thread_rng();
    (0..GIFT_CODE_LENGTH)
        .map(|_| CODE_ALPHABET[rng.gen_range(0..CODE_ALPHABET.len())] as char)
        .collect()
}

/// Whether a string can be a code at all (checked before any lookup)
pub fn looks_like_gift_code(code: &str) -> bool {
    code.len() == GIFT_CODE_LENGTH && code.bytes().all(|b| CODE_ALPHABET.contains(&b))
}

fn timestamp_of(ms: i64) -> Timestamp {
    Timestamp::UNIX_EPOCH + iso8601_timestamp::Duration::milliseconds(ms)
}

impl GiftCode {
    pub fn state(&self) -> v0::GiftCodeState {
        if self.revoked {
            v0::GiftCodeState::Revoked
        } else if self.redeemed_by.is_some() {
            v0::GiftCodeState::Redeemed
        } else {
            v0::GiftCodeState::Open
        }
    }

    /// As shown to `viewer`: who redeemed it only to the buyer and to the
    /// one who redeemed it
    pub fn into_model(self, viewer: &str, app_url: &str) -> v0::GiftCode {
        let state = self.state();
        let sees_redeemer =
            viewer == self.from || self.redeemed_by.as_deref() == Some(viewer);
        v0::GiftCode {
            url: format!("{}/gift/{}", app_url.trim_end_matches('/'), self.id),
            code: self.id,
            item: self.item,
            from: self.from,
            note: self.note,
            created_at: timestamp_of(self.created_at),
            state,
            redeemed_by: self.redeemed_by.filter(|_| sees_redeemer),
            redeemed_at: self.redeemed_at.filter(|_| sees_redeemer).map(timestamp_of),
            test: self.test,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_are_long_random_and_readable() {
        let a = new_gift_code();
        let b = new_gift_code();
        assert_ne!(a, b);
        assert!(looks_like_gift_code(&a));
        assert!(!a.contains(['0', 'O', '1', 'I', 'l']));
        assert!(!looks_like_gift_code("short"));
        assert!(!looks_like_gift_code("0000000000000000"));
        assert!(!looks_like_gift_code("../../etc/passwd"));
    }
}
