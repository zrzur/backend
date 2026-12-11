use revolt_result::Result;

use crate::GiftCode;

#[cfg(feature = "mongodb")]
mod mongodb;
mod reference;

#[async_trait]
pub trait AbstractGiftCodes: Sync + Send {
    /// Insert a code; false when its order has one already
    async fn insert_gift_code(&self, code: &GiftCode) -> Result<bool>;

    async fn fetch_gift_code(&self, code: &str) -> Result<Option<GiftCode>>;

    async fn fetch_gift_code_by_order(&self, order_id: &str) -> Result<Option<GiftCode>>;

    /// Codes a person bought, newest first
    async fn fetch_gift_codes_by_buyer(&self, user_id: &str, limit: i64) -> Result<Vec<GiftCode>>;

    /// Take an open code for `user_id` in one step; false when it was
    /// redeemed or revoked meanwhile
    async fn claim_gift_code(&self, code: &str, user_id: &str, now_ms: i64) -> Result<bool>;

    /// Give a claimed code back (what it gives could not be delivered)
    async fn release_gift_code(&self, code: &str, user_id: &str) -> Result<()>;

    /// Mark the code of an order revoked (refund); returns it as it was
    async fn revoke_gift_code_of_order(&self, order_id: &str) -> Result<Option<GiftCode>>;
}
