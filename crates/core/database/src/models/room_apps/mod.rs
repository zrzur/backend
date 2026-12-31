//! Activities of bots (proposal 0067): the page a bot's owner registers, who
//! may open it, and what each person allowed it. The activity itself is a
//! part of the bot (`Bot.room_app`); sessions live in Redis only
//! (`voice::activity`).

mod ads;
mod links;
mod model;
mod ops;

pub use ads::*;
pub use links::*;
pub use model::*;
pub use ops::*;
