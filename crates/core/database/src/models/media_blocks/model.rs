/// Where a block came from
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(tag = "type")]
pub enum MediaBlockSource {
    /// A file Trust & Safety removed on a case (Remove message)
    Removed,
    /// An entry from an outside hash list (not used until a list is joined)
    List { name: String },
}

/// One blocked file: its SHA-256 and, for a picture, its perceptual hash
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct MediaBlock {
    #[serde(rename = "_id")]
    pub id: String,
    /// SHA-256 of the bytes as uploaded (the file hash id), hex
    pub sha256: String,
    /// 64-bit difference hash of a picture, 16 hex digits
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub perceptual: Option<String>,
    pub source: MediaBlockSource,
    /// The rule broken, as the case's category
    pub category: String,
    /// The case the file was removed on; lifting the action lifts the block
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub case_id: Option<String>,
    /// Who took the action (user id, or "system")
    pub actor_id: String,
    pub created_at: i64,
    /// How often an upload was refused for this block
    #[serde(default)]
    pub hits: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_hit_at: Option<i64>,
}

/// An upload refused because of a block, for Trust & Safety to look at
/// (who keeps trying)
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct MediaBlockHit {
    #[serde(rename = "_id")]
    pub id: String,
    pub block_id: String,
    pub uploader_id: String,
    /// `exact` or `similar`
    pub matched: String,
    pub at: i64,
}

/// A picture's 64-bit difference hash from 9 x 8 grey values, row by row:
/// one bit per neighbour pair, set when the left one is brighter. The same
/// picture scaled, re-compressed or slightly recoloured keeps most bits.
pub fn difference_hash(grey_9x8: &[u8]) -> Option<u64> {
    if grey_9x8.len() != 72 {
        return None;
    }
    let mut hash = 0u64;
    for row in 0..8 {
        for col in 0..8 {
            let left = grey_9x8[row * 9 + col];
            let right = grey_9x8[row * 9 + col + 1];
            hash = (hash << 1) | u64::from(left > right);
        }
    }
    Some(hash)
}

/// Stored form of a perceptual hash
pub fn perceptual_to_hex(hash: u64) -> String {
    format!("{hash:016x}")
}

/// A stored perceptual hash read back
pub fn perceptual_from_hex(hex: &str) -> Option<u64> {
    u64::from_str_radix(hex, 16).ok().filter(|_| hex.len() == 16)
}

/// How many bits two perceptual hashes differ in
pub fn perceptual_distance(a: u64, b: u64) -> u32 {
    (a ^ b).count_ones()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn difference_hash_reads_brightness_steps() {
        // every row falls from left to right: all bits set
        let falling: Vec<u8> = (0..8).flat_map(|_| (0..9).rev().map(|v| v as u8 * 20)).collect();
        assert_eq!(difference_hash(&falling), Some(u64::MAX));
        // every row rises: no bit set
        let rising: Vec<u8> = (0..8).flat_map(|_| (0..9).map(|v| v as u8 * 20)).collect();
        assert_eq!(difference_hash(&rising), Some(0));
        assert_eq!(difference_hash(&[0; 10]), None);
    }

    #[test]
    fn hex_round_trip_and_distance() {
        let hash = 0x0123_4567_89ab_cdef;
        assert_eq!(perceptual_from_hex(&perceptual_to_hex(hash)), Some(hash));
        assert_eq!(perceptual_from_hex("abc"), None);
        assert_eq!(perceptual_distance(0, 0b1011), 3);
    }
}
