//! `--mode alerts`: email when Umami data crosses a configured rule.

pub mod evaluate;
pub mod runner;
pub mod state;

pub use runner::{AlertRunner, ALERT_TEMPLATE};
pub use state::{AlertState, StateLock};
