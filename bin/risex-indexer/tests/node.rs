//! The grid read from a live node.
#![allow(clippy::unwrap_used, missing_docs)]

use alloy::providers::{Provider, RootProvider};
use risex_config::Emitters;
use risex_indexer::glue::NodeReads;
use risex_indexer::node::RpcNode;

/// The node asks the orders manager and the perps manager the config names, and a config that lacks one is refused
/// naming it: the pair that `run`, `serve` and `backfill --replay` share.
#[test]
fn the_node_asks_the_two_contracts_the_config_names() {
    let config = concat!(env!("CARGO_MANIFEST_DIR"), "/../../config/mainnet.toml");
    let emitters = Emitters::load(std::path::Path::new(config)).unwrap();
    // Nothing is sent: the provider is built and never asked.
    let provider = || {
        RootProvider::<alloy::network::Ethereum>::new_http("http://127.0.0.1:1".parse().unwrap())
    };
    let node = RpcNode::new(provider(), &emitters).unwrap();
    assert_eq!(
        node.orders_manager,
        emitters.address("orders_manager").unwrap()
    );
    assert_eq!(
        node.perps_manager,
        emitters.address("perps_manager").unwrap()
    );
    let lacking = Emitters::parse(
        "chain_id = 4153\n[emitters]\nperps_manager = \"0x0000000000000000000000000000000000000001\"",
    )
    .unwrap();
    let error = RpcNode::new(provider(), &lacking).unwrap_err();
    assert!(error.to_string().contains("orders_manager"), "{error}");
}

/// Market 1's stored grid, read at a recent block's hash. Needs the network: run with `--ignored`.
#[tokio::test]
#[ignore = "calls the public mainnet endpoint"]
async fn mainnet_grid_of_market_1_is_read_by_block_hash() {
    let config = concat!(env!("CARGO_MANIFEST_DIR"), "/../../config/mainnet.toml");
    let emitters = Emitters::load(std::path::Path::new(config)).unwrap();
    let provider = RootProvider::<alloy::network::Ethereum>::new_http(
        "https://rpc.risechain.com".parse().unwrap(),
    );
    let number = provider.get_block_number().await.unwrap() - 5;
    let block = provider
        .get_block_by_number(number.into())
        .await
        .unwrap()
        .unwrap();
    let node = RpcNode {
        provider,
        orders_manager: emitters.address("orders_manager").unwrap(),
        perps_manager: emitters.address("perps_manager").unwrap(),
    };
    let grid = node.book_config(1, block.header.hash).await.unwrap();
    assert_eq!(grid, (1_000_000_000_000, 100_000_000_000_000_000));
}
