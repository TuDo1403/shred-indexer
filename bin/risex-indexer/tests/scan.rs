//! Decode coverage: which logs decode, which fail, and which come from contracts we do not track.
#![allow(clippy::unwrap_used, missing_docs)]

use std::{path::Path, process::ExitCode};

use alloy::primitives::{Address, B256, Bytes, Log};
use clap::Parser;
use rise_source::{Block, BlockSource, FileSource};
use risex_config::Emitters;
use risex_indexer::scan::{Report, ScanArgs, scan_block};

const MAINNET_TOML: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../config/mainnet.toml");

async fn fixture() -> Block {
    FileSource::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../fixtures"))
        .block(26_708_390)
        .await
        .unwrap()
}

fn scan(block: &Block) -> Report {
    let emitters = Emitters::load(Path::new(MAINNET_TOML)).unwrap();
    let mut r = Report::default();
    scan_block(block, &emitters, &mut r);
    r
}

#[tokio::test]
async fn fixture_block_is_fully_covered() {
    let r = scan(&fixture().await);
    assert!(r.ok());
    assert_eq!(
        r.decoded.values().sum::<u64>() + r.unconfigured.values().sum::<u64>(),
        294
    );
    assert_eq!(r.decoded[&("orders_manager".to_string(), "PlaceOrder")], 10);
    assert_eq!(r.decoded[&("stork".to_string(), "ValueUpdate")], 139);
}

#[tokio::test]
async fn unknown_topic_from_configured_emitter_fails_the_scan() {
    let mut block = fixture().await;
    let om: Address = "0xe03c1d5081eb2d0e6bfd62a949c5b12efa44f2cd"
        .parse()
        .unwrap();
    let topic = B256::repeat_byte(0x22);
    block.txs[0]
        .logs
        .push(Log::new_unchecked(om, vec![topic], Bytes::new()));
    let r = scan(&block);
    assert!(!r.ok());
    let u = &r.undecodable[0];
    assert_eq!(
        (u.block, u.tx_index, u.emitter.as_str(), u.topic0),
        (26_708_390, 0, "orders_manager", Some(topic))
    );
}

/// A collateral token emits events the reducer has no use for: its log that does not decode lands in no bucket, where
/// the same log of a contract of ours fails the scan.
#[tokio::test]
async fn an_undecodable_log_of_a_collateral_token_does_not_fail_the_scan() {
    let mut block = fixture().await;
    let token = Emitters::load(Path::new(MAINNET_TOML))
        .unwrap()
        .address("usdc_e")
        .unwrap();
    let before = scan(&block);
    block.txs[0].logs.push(Log::new_unchecked(
        token,
        vec![B256::repeat_byte(0x22)],
        Bytes::new(),
    ));
    let r = scan(&block);
    assert!(r.ok());
    assert_eq!(
        (r.decoded, r.unconfigured),
        (before.decoded, before.unconfigured)
    );
}

#[tokio::test]
async fn unknown_emitter_is_reported_but_does_not_fail() {
    let mut block = fixture().await;
    let stranger = Address::repeat_byte(0x99);
    let topic = B256::repeat_byte(0x22);
    block.txs[0]
        .logs
        .push(Log::new_unchecked(stranger, vec![topic], Bytes::new()));
    let r = scan(&block);
    assert!(r.ok());
    assert_eq!(r.unconfigured[&(stranger, Some(topic))], 1);
}

#[tokio::test]
async fn topicless_log_from_configured_emitter_fails_the_scan() {
    let mut block = fixture().await;
    let om: Address = "0xe03c1d5081eb2d0e6bfd62a949c5b12efa44f2cd"
        .parse()
        .unwrap();
    block.txs[2]
        .logs
        .push(Log::new_unchecked(om, vec![], Bytes::new()));
    let r = scan(&block);
    assert_eq!(
        (
            r.undecodable.len(),
            r.undecodable[0].tx_index,
            r.undecodable[0].topic0
        ),
        (1, 2, None)
    );
}

#[derive(Parser)]
struct Cli {
    #[command(flatten)]
    scan: ScanArgs,
}

/// The exit code of `scan --dir fixtures --from 26708390 --to <to>`: the fixtures hold block 26,708,390 only.
async fn exit_to(to: &str) -> ExitCode {
    let fixtures = concat!(env!("CARGO_MANIFEST_DIR"), "/../../fixtures");
    let words = [
        "scan",
        "--config",
        MAINNET_TOML,
        "--dir",
        fixtures,
        "--from",
        "26708390",
        "--to",
        to,
    ];
    risex_indexer::scan::scan(Cli::try_parse_from(words).unwrap().scan)
        .await
        .unwrap()
}

/// A range that runs past the blocks the source has is scanned as far as it goes, and that is not the range that
/// was asked for: exit 1, the coverage printed all the same.
#[tokio::test]
async fn a_range_the_source_could_not_complete_exits_1() {
    assert_eq!(exit_to("26708390").await, ExitCode::SUCCESS);
    assert_eq!(exit_to("26708391").await, ExitCode::FAILURE);
}

#[test]
fn duplicate_address_in_config_is_rejected() {
    let text = r#"
        chain_id = 1
        [emitters]
        a = "0x00000000000000000000000000000000000000a1"
        b = "0x00000000000000000000000000000000000000A1"
    "#;
    assert!(Emitters::parse(text).is_err());
}

#[test]
fn config_names_resolve_by_address() {
    let text = r#"
        chain_id = 1
        [emitters]
        a = "0x00000000000000000000000000000000000000a1"
    "#;
    let e = Emitters::parse(text).unwrap();
    assert_eq!(
        e.name(
            &"0x00000000000000000000000000000000000000a1"
                .parse()
                .unwrap()
        ),
        Some("a")
    );
    assert_eq!(e.name(&Address::ZERO), None);
}
