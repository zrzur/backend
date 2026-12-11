use mongodb::options::{FindOptions, ReplaceOptions};
use revolt_result::Result;

use crate::{MongoDb, PriceRegion};

use super::AbstractPriceRegions;

static COL: &str = "billing_price_regions";

#[async_trait]
impl AbstractPriceRegions for MongoDb {
    async fn fetch_price_region(&self, country: &str) -> Result<Option<PriceRegion>> {
        self.col::<PriceRegion>(COL)
            .find_one(doc! { "_id": country })
            .await
            .map_err(|_| create_database_error!("find_one", COL))
    }

    async fn fetch_price_regions(&self) -> Result<Vec<PriceRegion>> {
        self.find_with_options(
            COL,
            doc! {},
            FindOptions::builder().sort(doc! { "_id": 1_i32 }).build(),
        )
        .await
        .map_err(|_| create_database_error!("find", COL))
    }

    async fn save_price_region(&self, region: &PriceRegion) -> Result<()> {
        self.col::<PriceRegion>(COL)
            .replace_one(doc! { "_id": &region.country }, region)
            .with_options(ReplaceOptions::builder().upsert(true).build())
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("replace_one", COL))
    }

    async fn delete_price_region(&self, country: &str) -> Result<()> {
        self.col::<PriceRegion>(COL)
            .delete_one(doc! { "_id": country })
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("delete_one", COL))
    }
}
