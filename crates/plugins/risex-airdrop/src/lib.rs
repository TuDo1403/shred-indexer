//! The airdrop as a replay-only plugin (`DESIGN.md`).

mod consume;
mod extract;
pub mod merkle;

pub use consume::AirdropWorker;
pub use extract::{Airdrop, AirdropRecord};
