//! Where the contracts keep each field in storage.
//!
//! [`layout`] reads forge's storage layout and names a slot, [`locate`] walks it forward from a field to its
//! slot, [`roots`] holds the ERC-7201 namespace roots, [`ns`] names the namespaces, and [`decode`] unpacks the stored structs the reducer
//! holds. No I/O beyond reading the two files, no network.

pub mod decode;
pub mod fields;
pub mod layout;
pub mod locate;
pub mod ns;
pub mod roots;
