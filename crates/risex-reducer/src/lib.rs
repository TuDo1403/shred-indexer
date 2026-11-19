//! The apply-and-report step over the state and the exact settling of a shred's marks, shared by the service
//! and the audit tool.

pub mod exact;
mod jsonl;
pub mod reducer;

pub use jsonl::write_jsonl;
