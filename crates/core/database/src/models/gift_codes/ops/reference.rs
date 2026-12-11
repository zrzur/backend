use revolt_result::Result;

use crate::GiftCode;
use crate::ReferenceDb;

use super::AbstractGiftCodes;

#[async_trait]
impl AbstractGiftCodes for ReferenceDb {
    async fn insert_gift_code(&self, code: &GiftCode) -> Result<bool> {
        let mut codes = self.gift_codes.lock().await;
        if codes.contains_key(&code.id) || codes.values().any(|c| c.order_id == code.order_id) {
            return Ok(false);
        }
        codes.insert(code.id.clone(), code.clone());
        Ok(true)
    }

    async fn fetch_gift_code(&self, code: &str) -> Result<Option<GiftCode>> {
        Ok(self.gift_codes.lock().await.get(code).cloned())
    }

    async fn fetch_gift_code_by_order(&self, order_id: &str) -> Result<Option<GiftCode>> {
        Ok(self
            .gift_codes
            .lock()
            .await
            .values()
            .find(|code| code.order_id == order_id)
            .cloned())
    }

    async fn fetch_gift_codes_by_buyer(&self, user_id: &str, limit: i64) -> Result<Vec<GiftCode>> {
        let mut list: Vec<_> = self
            .gift_codes
            .lock()
            .await
            .values()
            .filter(|code| code.from == user_id)
            .cloned()
            .collect();
        list.sort_by(|a, b| (b.created_at, &b.id).cmp(&(a.created_at, &a.id)));
        list.truncate(limit.max(0) as usize);
        Ok(list)
    }

    async fn claim_gift_code(&self, code: &str, user_id: &str, now_ms: i64) -> Result<bool> {
        let mut codes = self.gift_codes.lock().await;
        match codes.get_mut(code) {
            Some(found) if !found.revoked && found.redeemed_by.is_none() => {
                found.redeemed_by = Some(user_id.to_string());
                found.redeemed_at = Some(now_ms);
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    async fn release_gift_code(&self, code: &str, user_id: &str) -> Result<()> {
        if let Some(found) = self.gift_codes.lock().await.get_mut(code) {
            if found.redeemed_by.as_deref() == Some(user_id) {
                found.redeemed_by = None;
                found.redeemed_at = None;
            }
        }
        Ok(())
    }

    async fn revoke_gift_code_of_order(&self, order_id: &str) -> Result<Option<GiftCode>> {
        let mut codes = self.gift_codes.lock().await;
        Ok(codes
            .values_mut()
            .find(|code| code.order_id == order_id)
            .map(|code| {
                let before = code.clone();
                code.revoked = true;
                before
            }))
    }
}
