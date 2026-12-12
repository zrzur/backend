use revolt_result::Result;

use crate::PriceRegion;

#[cfg(feature = "mongodb")]
mod mongodb;
mod reference;

#[async_trait]
pub trait AbstractPriceRegions: Sync + Send {
    async fn fetch_price_region(&self, country: &str) -> Result<Option<PriceRegion>>;
    async fn fetch_price_regions(&self) -> Result<Vec<PriceRegion>>;
    async fn save_price_region(&self, region: &PriceRegion) -> Result<()>;
    async fn delete_price_region(&self, country: &str) -> Result<()>;
}
