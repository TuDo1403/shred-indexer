//! The apply-and-report step over the state and the exact settling of a shred's marks, shared by the service
//! and the audit tool.

mod exact;
pub mod history;
mod jsonl;
mod risex;

pub use exact::{Exact, Words, shred_words};
pub use jsonl::write_jsonl;
pub use risex::{ErrorRow, InexactRow, ROWS_KEPT, Risex, UndecodableRow};
