//! What an import is allowed to read: the contracts' version at the block, and the proxies' implementations.

use alloy::primitives::{U256, uint};

/// The EIP-1967 slot a proxy keeps its implementation's address in.
pub(crate) const IMPLEMENTATION_SLOT: U256 =
    uint!(0x360894a13ba1a3210667c828492db98dca3e2076cc3735a920a3ca505d382bbc_U256);
