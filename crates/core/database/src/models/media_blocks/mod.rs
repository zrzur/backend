//! Media safety: fingerprints of files Trust & Safety removed, so the same
//! picture can't be uploaded again (proposal 0026). Off unless
//! `[features.media_safety] enabled` is set. Only fingerprints are kept here,
//! never the bytes: the bytes stay with the case as evidence, under its own
//! retention.

mod model;
mod ops;

pub use model::*;
pub use ops::*;
