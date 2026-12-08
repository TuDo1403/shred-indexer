//! A node that accepts the connection and never answers must fail a read, not hang the import.
#![allow(clippy::unwrap_used, missing_docs)]

use alloy::eips::BlockId;
use std::{
    net::TcpListener,
    time::{Duration, Instant},
};

use alloy::primitives::{Address, U256};
use risex_import::import::{RpcStorage, Storage};

#[tokio::test(flavor = "multi_thread")]
async fn a_node_that_never_answers_fails_the_read_instead_of_hanging_it() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap())
        .parse()
        .unwrap();
    // Accepts every connection and answers none of them.
    std::thread::spawn(move || {
        let held: Vec<_> = listener.incoming().collect();
        drop(held);
    });
    let mut storage =
        RpcStorage::new(url, BlockId::number(1)).with_batch_timeout(Duration::from_millis(200));
    let started = Instant::now();
    let error = storage.words(Address::ZERO, &[U256::ZERO]).unwrap_err();
    // The first try and the three retries, each cut off at 200 ms, with the retries' pauses (3 s).
    assert!(
        started.elapsed() < Duration::from_secs(30),
        "{:?}",
        started.elapsed()
    );
    let error = format!("{error:#}");
    assert!(error.contains("no answer within"), "{error}");
    assert!(error.contains("block 0x1"), "{error}");
}
