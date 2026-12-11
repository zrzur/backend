use futures::StreamExt;
use mongodb::options::{FindOneAndUpdateOptions, FindOptions, ReturnDocument};
use revolt_result::Result;

use crate::GiftCode;
use crate::MongoDb;

use super::AbstractGiftCodes;

static COL: &str = "gift_codes";

#[async_trait]
impl AbstractGiftCodes for MongoDb {
    async fn insert_gift_code(&self, code: &GiftCode) -> Result<bool> {
        match self.col::<GiftCode>(COL).insert_one(code).await {
            Ok(_) => Ok(true),
            // the unique order index: this order has its code already
            Err(error) if format!("{error:?}").contains("E11000") => Ok(false),
            Err(_) => Err(create_database_error!("insert_one", COL)),
        }
    }

    async fn fetch_gift_code(&self, code: &str) -> Result<Option<GiftCode>> {
        self.col::<GiftCode>(COL)
            .find_one(doc! { "_id": code })
            .await
            .map_err(|_| create_database_error!("find_one", COL))
    }

    async fn fetch_gift_code_by_order(&self, order_id: &str) -> Result<Option<GiftCode>> {
        self.col::<GiftCode>(COL)
            .find_one(doc! { "order_id": order_id })
            .await
            .map_err(|_| create_database_error!("find_one", COL))
    }

    async fn fetch_gift_codes_by_buyer(&self, user_id: &str, limit: i64) -> Result<Vec<GiftCode>> {
        let options = FindOptions::builder()
            .sort(doc! { "from": 1_i32, "created_at": -1_i32 })
            .limit(limit)
            .build();
        let mut cursor = self
            .col::<GiftCode>(COL)
            .find(doc! { "from": user_id })
            .with_options(options)
            .await
            .map_err(|_| create_database_error!("find", COL))?;
        let mut found = vec![];
        while let Some(code) = cursor.next().await {
            found.push(code.map_err(|_| create_database_error!("find", COL))?);
        }
        Ok(found)
    }

    async fn claim_gift_code(&self, code: &str, user_id: &str, now_ms: i64) -> Result<bool> {
        self.col::<GiftCode>(COL)
            .update_one(
                doc! { "_id": code, "redeemed_by": { "$exists": false }, "revoked": { "$ne": true } },
                doc! { "$set": { "redeemed_by": user_id, "redeemed_at": now_ms } },
            )
            .await
            .map(|result| result.modified_count == 1)
            .map_err(|_| create_database_error!("update_one", COL))
    }

    async fn release_gift_code(&self, code: &str, user_id: &str) -> Result<()> {
        self.col::<GiftCode>(COL)
            .update_one(
                doc! { "_id": code, "redeemed_by": user_id },
                doc! { "$unset": { "redeemed_by": 1_i32, "redeemed_at": 1_i32 } },
            )
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("update_one", COL))
    }

    async fn revoke_gift_code_of_order(&self, order_id: &str) -> Result<Option<GiftCode>> {
        self.col::<GiftCode>(COL)
            .find_one_and_update(
                doc! { "order_id": order_id },
                doc! { "$set": { "revoked": true } },
            )
            .with_options(
                FindOneAndUpdateOptions::builder()
                    .return_document(ReturnDocument::Before)
                    .build(),
            )
            .await
            .map_err(|_| create_database_error!("find_one_and_update", COL))
    }
}
