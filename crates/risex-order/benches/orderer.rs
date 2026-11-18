//! The orderer over the replay fixture (`fixtures/replay`): every stored transaction of its 100 blocks as
//! one shred, then the block's seal, through `on_shred` and `on_sealed` to `Ordered`. Time per transaction.
//!
//! The log keeps only the transactions with a tracked log, so they are renumbered from 0 in each block: the
//! orderer wants every index of a block.
#![allow(clippy::unwrap_used, missing_docs)]

use std::{hint::black_box, path::Path};

use criterion::{BatchSize, Criterion, Throughput, criterion_group, criterion_main};
use risex_order::Orderer;
use risex_source::{
    Block,
    shred::{self, Receipt, Shred, ShredTx, Tx},
};

const FIRST: u64 = 26_946_853;
const LAST: u64 = 26_946_952;

/// The blocks, their transactions renumbered from 0, and each block's shreds.
fn fixture() -> Vec<(Vec<Shred>, Block)> {
    let dir = Path::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/replay"
    ));
    risex_log::Reader::open(dir)
        .unwrap()
        .blocks(FIRST, LAST)
        .map(|block| {
            let mut block = block.unwrap().to_block();
            for (tx, index) in block.txs.iter_mut().zip(0..) {
                tx.tx_index = index;
            }
            let shreds = block
                .txs
                .iter()
                .map(|tx| Shred {
                    block_number: block.number,
                    block_timestamp: block.timestamp,
                    shred_idx: tx.tx_index,
                    transactions: vec![ShredTx {
                        transaction: Tx {
                            from: Some(tx.from),
                            to: None,
                            input: Default::default(),
                            hash: tx.tx_hash,
                        },
                        receipt: Receipt {
                            status: Some(1),
                            logs: tx
                                .logs
                                .iter()
                                .map(|log| shred::Log {
                                    address: log.address,
                                    topics: log.topics().to_vec(),
                                    data: log.data.data.clone(),
                                })
                                .collect(),
                        },
                    }],
                    state_changes: Default::default(),
                })
                .collect();
            (shreds, block)
        })
        .collect()
}

fn orderer(c: &mut Criterion) {
    let blocks = fixture();
    let txs: u64 = blocks.iter().map(|(_, b)| b.txs.len() as u64).sum();
    let mut group = c.benchmark_group("orderer");
    group.throughput(Throughput::Elements(txs));
    group.bench_function("shreds_then_seal", |b| {
        b.iter_batched(
            || blocks.clone(),
            |blocks| {
                let mut orderer = Orderer::new(FIRST);
                let mut out = Vec::new();
                for (shreds, block) in blocks {
                    for shred in shreds {
                        orderer.on_shred(shred, None, &mut out);
                    }
                    orderer.on_sealed(block, &mut out).unwrap();
                    black_box(&out);
                    out.clear();
                }
            },
            BatchSize::LargeInput,
        );
    });
    group.finish();
}

criterion_group!(benches, orderer);
criterion_main!(benches);
