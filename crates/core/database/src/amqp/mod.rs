#[allow(clippy::module_inception)]
pub mod amqp;

pub use amqp::{AMQP, connect_rabbit, get_amqp, try_get_amqp};