//! The grid read from a live node.
#![allow(clippy::unwrap_used, missing_docs)]

use alloy::providers::{Provider, RootProvider};
use risex_config::Emitters;
use risex_indexer::books::OrderBook;
use risex_indexer::glue::BookConfigs;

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
    let books = OrderBook {
        provider,
        orders_manager: emitters.address("orders_manager").unwrap(),
        perps_manager: emitters.address("perps_manager").unwrap(),
    };
    let grid = books.book_config(1, block.header.hash).await.unwrap();
    assert_eq!(grid, (1_000_000_000_000, 100_000_000_000_000_000));
}
