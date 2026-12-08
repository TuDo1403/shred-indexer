//! The node's answers a run reads besides blocks: the order book's stored grid and storage words, at a block's hash.

use alloy::{
    primitives::{Address, B256, Bytes, U256},
    providers::{Provider, RootProvider},
    sol_types::SolCall,
};
use eyre::WrapErr;
use risex_config::Emitters;
use serde_json::json;

use crate::glue::NodeReads;

alloy::sol! {
    struct BookConfig {
        uint64 stepSize;
        uint64 stepPrice;
    }
    function getBookConfig(address protocol, uint16 marketId) external view returns (BookConfig memory);
}

/// The node over RPC: the orders manager's `getBookConfig` for the perps protocol, and `eth_getStorageAt`.
#[derive(Debug, Clone)]
pub struct RpcNode {
    /// The node.
    pub provider: RootProvider,
    /// The contract that stores the grids.
    pub orders_manager: Address,
    /// The protocol whose markets are asked for.
    pub perps_manager: Address,
}

impl RpcNode {
    /// The node at `provider`, asked the orders manager and the perps manager the config of `emitters` names: the one
    /// place the pair is taken, for the live run, `serve` and the replay, which must ask the same two. A config
    /// that lacks either is an error naming it.
    pub fn new(provider: RootProvider, emitters: &Emitters) -> eyre::Result<Self> {
        let contracts = emitters.contracts()?;
        Ok(Self {
            provider,
            orders_manager: contracts.orders_manager,
            perps_manager: contracts.perps_manager,
        })
    }
}

impl NodeReads for RpcNode {
    async fn book_config(&self, market: u16, block: B256) -> eyre::Result<(u64, u64)> {
        let call = getBookConfigCall {
            protocol: self.perps_manager,
            marketId: market,
        };
        // By hash, not by number: the grid must be the one of the block that was applied.
        let returned: Bytes = self
            .provider
            .raw_request(
                "eth_call".into(),
                (
                    json!({ "to": self.orders_manager, "data": Bytes::from(call.abi_encode()) }),
                    json!({ "blockHash": block }),
                ),
            )
            .await
            .wrap_err("eth_call getBookConfig")?;
        let config = getBookConfigCall::abi_decode_returns(&returned)
            .wrap_err("decoding getBookConfig's result")?;
        Ok((config.stepSize, config.stepPrice))
    }

    async fn storage_word(&self, contract: Address, slot: U256, block: B256) -> eyre::Result<U256> {
        // By hash too: the word must be the one at the end of the block that was applied.
        self.provider
            .raw_request(
                "eth_getStorageAt".into(),
                (contract, B256::from(slot), json!({ "blockHash": block })),
            )
            .await
            .wrap_err("eth_getStorageAt")
    }
}
