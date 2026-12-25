//! The reducer's whole state read out of raw contract storage at one block.
//!
//! [`state::import_state`] reads every field of the state through a [`import::Storage`]; [`import::RpcStorage`]
//! is that storage over a node, by `eth_call` with a code override or by `eth_getStorageAt` batches, and
//! [`state::Patient`] wraps it with the retries an import of millions of slots needs. [`guard::check_import_block`]
//! says whether a block may be imported at all.

pub mod book;
pub mod guard;
pub mod import;
pub mod reader;
mod rpc;
pub mod spot;
pub mod state;
