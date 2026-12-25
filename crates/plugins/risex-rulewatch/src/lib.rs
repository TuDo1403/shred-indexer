//! The rule table asked at each flush, and a page while a rule is broken (`DESIGN.md`).

mod consume;
mod extract;

pub use consume::RuleWorker;
pub use extract::{RuleRecord, RuleWatch};
