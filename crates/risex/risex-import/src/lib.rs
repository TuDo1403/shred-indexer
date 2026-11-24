//! The reducer's whole state read out of raw contract storage at one block.
//!
//! [`state::import_state`] reads every field of the state through a [`import::Storage`]; [`import::RpcStorage`]
//! is that storage over `eth_getStorageAt`, and [`state::Patient`] wraps it with the retries an import of
//! millions of slots needs. [`ns`] holds the storage namespaces of the contracts' structs.

pub mod import;
pub mod ns;
pub mod reader;
mod rpc;
pub mod state;
