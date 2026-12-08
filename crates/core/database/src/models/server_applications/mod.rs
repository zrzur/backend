//! Server applications (proposal 0011): forms a server opens and the
//! applications people send with them. The models are the API's
//! (`revolt_models::v0::{ApplicationForm, ServerApplication}`), stored as
//! they are.

mod logic;
mod ops;

pub use logic::*;
pub use ops::*;
