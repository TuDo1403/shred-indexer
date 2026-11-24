//! `apply_block` with a toy dapp: the text of a reducer error is the dapp's, or a count when it keeps none.
#![allow(missing_docs, clippy::unwrap_used)]

use alloy::primitives::{Address, B256, Log};
use rise_history::apply_block;
use rise_plugin::{Applied, Dapp};
use rise_source::{Block, TxLogs};

/// Counts each log of a transaction as an error. With `keeps_text` it keeps the text of the first.
#[derive(Clone)]
struct Failing {
    keeps_text: bool,
    last: Option<String>,
}

impl Dapp for Failing {
    type State = ();
    type Touched = ();

    fn reducer_version() -> String {
        "failing-1".into()
    }
    fn new(_: ()) -> Self {
        Self {
            keeps_text: false,
            last: None,
        }
    }
    fn state(&self) -> &() {
        &()
    }
    fn into_state(self) {}
    fn apply(&mut self, block: u64, _ts: u64, tx: &TxLogs, _words: Option<&str>) -> Applied {
        if tx.logs.is_empty() {
            return Applied::default();
        }
        self.last = self
            .keeps_text
            .then(|| format!("bad log 0 of transaction {} of block {block}", tx.tx_index));
        Applied {
            errors: tx.logs.len() as u32,
            undecodable: 0,
        }
    }
    fn first_error(&self) -> Option<&str> {
        self.last.as_deref()
    }
    fn begin_block(&mut self, _block: u64, _ts: u64) {}
    fn stand_in(&self) -> Self {
        Self::new(())
    }
    fn copy_for(&self, _old: &Self) -> Self {
        self.clone()
    }
    fn report_touched(&mut self, _on: bool) {}
    fn take_touched_into(&mut self, _into: &mut ()) {}
}

/// Block 7: transaction 0 has no logs, transaction 1 has two, transaction 2 one.
fn block() -> Block {
    let tx = |tx_index, logs| TxLogs {
        tx_index,
        tx_hash: B256::ZERO,
        from: Address::ZERO,
        first_log_index: 0,
        logs,
    };
    Block {
        parent_hash: None,
        number: 7,
        hash: B256::ZERO,
        timestamp: 1_000,
        txs: vec![
            tx(0, vec![]),
            tx(1, vec![Log::default(), Log::default()]),
            tx(2, vec![Log::default()]),
        ],
    }
}

#[test]
fn the_text_of_the_first_failing_transaction_is_the_dapps() {
    let mut dapp = Failing::new(());
    dapp.keeps_text = true;
    assert_eq!(
        apply_block(&mut dapp, &block(), None),
        Some((1, "bad log 0 of transaction 1 of block 7".to_owned()))
    );
}

#[test]
fn a_dapp_that_keeps_no_text_gets_a_count() {
    let mut dapp = Failing::new(());
    let (tx_index, message) = apply_block(&mut dapp, &block(), None).unwrap();
    assert_eq!(tx_index, 1);
    assert!(message.contains("2 error"), "{message}");
}
