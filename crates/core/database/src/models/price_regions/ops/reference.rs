use revolt_result::Result;

use crate::{PriceRegion, ReferenceDb};

use super::AbstractPriceRegions;

#[async_trait]
impl AbstractPriceRegions for ReferenceDb {
    async fn fetch_price_region(&self, country: &str) -> Result<Option<PriceRegion>> {
        Ok(self.price_regions.lock().await.get(country).cloned())
    }

    async fn fetch_price_regions(&self) -> Result<Vec<PriceRegion>> {
        let mut list: Vec<_> = self.price_regions.lock().await.values().cloned().collect();
        list.sort_by(|a, b| a.country.cmp(&b.country));
        Ok(list)
    }

    async fn save_price_region(&self, region: &PriceRegion) -> Result<()> {
        self.price_regions
            .lock()
            .await
            .insert(region.country.clone(), region.clone());
        Ok(())
    }

    async fn delete_price_region(&self, country: &str) -> Result<()> {
        self.price_regions.lock().await.remove(country);
        Ok(())
    }
}
