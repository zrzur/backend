//! Prices by country (P7-06): which purchasing-power tier a country is in.
//!
//! The built-in table below is a starting point from the World Bank's
//! income groups and price levels, rounded to five tiers. Zrzur staff can
//! move a country in the console; that change is stored
//! (`billing_price_regions`) and wins over the table. Countries not listed
//! pay the base price (tier 1).

use revolt_config::RegionalPrices;

use crate::Database;

auto_derived!(
    /// A country moved to another tier by staff
    pub struct PriceRegion {
        /// ISO 3166-1 alpha-2, upper case
        #[serde(rename = "_id")]
        pub country: String,
        /// 1 to 5
        pub tier: u8,
        pub changed_by: String,
        /// Milliseconds since the epoch
        pub changed_at: i64,
    }
);

/// Tier 1 is the base price; the rest by falling price level
pub const BUILT_IN_TIERS: [(u8, &[&str]); 4] = [
    (
        2,
        &[
            "CL", "CZ", "EE", "GR", "HR", "HU", "LT", "LV", "OM", "PL", "PT", "SA", "SI", "SK",
            "TW", "UY",
        ],
    ),
    (
        3,
        &[
            "AL", "AM", "AR", "AZ", "BA", "BG", "BR", "BW", "BY", "CN", "CR", "GE", "JO", "KZ",
            "LB", "ME", "MK", "MX", "MY", "PA", "RO", "RS", "RU", "TH", "TR", "ZA",
        ],
    ),
    (
        4,
        &[
            "BO", "CO", "DO", "DZ", "EC", "GT", "HN", "ID", "IQ", "IR", "JM", "LK", "MA", "MD",
            "MN", "PE", "PH", "PY", "SV", "TN", "UA", "VN",
        ],
    ),
    (
        5,
        &[
            "AF", "BD", "CI", "CM", "EG", "ET", "GH", "HT", "KE", "KH", "LA", "MM", "MW", "MZ",
            "NG", "NI", "NP", "PK", "PS", "SD", "SN", "SY", "TZ", "UG", "VE", "YE", "ZM", "ZW",
        ],
    ),
];

/// Most tiers there can be
pub const MAX_PRICE_TIER: u8 = 5;

/// A country code as stored: two ASCII letters, upper case
pub fn country_code(value: &str) -> Option<String> {
    let value = value.trim();
    (value.len() == 2 && value.bytes().all(|b| b.is_ascii_alphabetic()))
        .then(|| value.to_ascii_uppercase())
        // Cloudflare's "unknown" and "Tor"
        .filter(|code| code != "XX" && code != "T1")
}

/// The built-in tier of a country
pub fn built_in_tier(country: &str) -> u8 {
    BUILT_IN_TIERS
        .iter()
        .find(|(_, countries)| countries.contains(&country))
        .map(|(tier, _)| *tier)
        .unwrap_or(1)
}

/// The tier of a country: staff's choice, else the built-in table
pub async fn tier_of(db: &Database, country: &str) -> u8 {
    match db.fetch_price_region(country).await {
        Ok(Some(region)) => region.tier,
        _ => built_in_tier(country),
    }
}

/// A price for a share of the base, rounded to the cent and never below
/// one cent
pub fn scaled(amount: u32, percent: u32) -> u32 {
    if percent >= 100 {
        return amount;
    }
    (((amount as u64) * (percent as u64) + 50) / 100).max(1) as u32
}

/// Where a buyer is, and the share of the base price they pay. `country`
/// is from the billing address of their last paid order or from the
/// request (`CF-IPCountry`, only believed behind Cloudflare).
pub async fn buyer_price(
    db: &Database,
    regional: &RegionalPrices,
    billing_country: Option<&str>,
    request_country: Option<&str>,
) -> (Option<String>, u32) {
    if !regional.enabled {
        return (None, 100);
    }
    // The billing country is what the buyer typed at the provider: it may
    // raise the price (a dearer country than the request's) but never lower
    // it. Without a request country (no Cloudflare in front) the full price.
    let request = request_country.and_then(country_code);
    let billing = billing_country.and_then(country_code);
    let mut chosen = match request {
        Some(country) => {
            let percent = regional.percent(tier_of(db, &country).await);
            (Some(country), percent)
        }
        None => (None, 100),
    };
    if let Some(country) = billing {
        let percent = regional.percent(tier_of(db, &country).await);
        if percent >= chosen.1 {
            chosen = (Some(country), percent);
        }
    }
    chosen
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn countries_and_shares() {
        assert_eq!(country_code(" de "), Some("DE".to_string()));
        assert_eq!(country_code("XX"), None);
        assert_eq!(country_code("T1"), None);
        assert_eq!(country_code("DEU"), None);
        assert_eq!(built_in_tier("AT"), 1);
        assert_eq!(built_in_tier("PL"), 2);
        assert_eq!(built_in_tier("EG"), 5);
        assert_eq!(scaled(499, 100), 499);
        assert_eq!(scaled(499, 40), 200);
        assert_eq!(scaled(499, 55), 274);
        assert_eq!(scaled(1, 20), 1);
        // no country in two tiers
        let mut seen = std::collections::HashSet::new();
        for (_, countries) in BUILT_IN_TIERS {
            for country in countries {
                assert!(seen.insert(*country), "{country} twice");
                assert_eq!(country_code(country).as_deref(), Some(*country));
            }
        }
        let on = RegionalPrices {
            enabled: true,
            ..Default::default()
        };
        assert_eq!(on.percent(1), 100);
        assert_eq!(on.percent(5), 40);
        assert_eq!(on.percent(9), 100);
        assert_eq!(RegionalPrices::default().percent(5), 100, "off: base price");
    }
}
