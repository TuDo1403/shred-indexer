use std::{
    collections::{HashMap, HashSet},
    fmt::Debug,
    path::Path,
};

use alloy::primitives::{Address, B256};
use eyre::bail;
use rise_log::Reader;
use risex_index::{Pos, Table};
use serde::Serialize;

use super::{AccountArgs, open};

/// One transaction of an account.
#[derive(Debug, Serialize)]
pub struct AccountTx {
    /// Block.
    pub block: u32,
    /// Transaction index.
    pub tx: u16,
    /// How many of the transaction's logs name the account.
    pub logs: u8,
    /// The transaction's hash, with `--with-txs`.
    pub hash: Option<B256>,
    /// Its sender, with `--with-txs`.
    pub from: Option<Address>,
}

/// Result of `index account`.
#[derive(Debug, Serialize)]
pub struct AccountReport {
    /// The user id, if known.
    pub user: Option<u32>,
    /// Pending entries of the address: transactions that name it while it has no user id in the index.
    pub pending: u64,
    /// The range the index answers for, to read the list against.
    pub coverage: Vec<(u64, u64)>,
    /// The newest transactions.
    pub txs: Vec<AccountTx>,
}

/// `index account`.
pub fn account(args: &AccountArgs) -> eyre::Result<AccountReport> {
    let index = open(&args.log)?;
    let user = match (args.user, args.address) {
        (Some(user), _) => Some(user),
        (None, Some(address)) => index.user_of(address)?,
        (None, None) => bail!("--address or --user"),
    };
    let pending = match args.address {
        Some(address) => index.pending(address)?.len() as u64,
        None => 0,
    };
    let found = match user {
        Some(user) => index.account_txs(user, None, true, args.limit)?,
        None => Vec::new(),
    };
    let read = if args.with_txs {
        read_txs(&args.log, &found.iter().map(|f| f.0).collect::<Vec<_>>())?
    } else {
        HashMap::new()
    };
    let txs = found
        .into_iter()
        .map(|(pos, logs)| AccountTx {
            block: pos.block,
            tx: pos.tx,
            logs,
            hash: read.get(&pos).map(|t| t.0),
            from: read.get(&pos).map(|t| t.1),
        })
        .collect();
    Ok(AccountReport {
        user,
        pending,
        coverage: index.coverage(Table::Acct)?,
        txs,
    })
}

/// Each position's transaction hash and sender, read from the log. The blocks between the first and the last
/// position are read, which suits the newest transactions of an account and not a spread over the whole log.
fn read_txs(log: &Path, positions: &[Pos]) -> eyre::Result<HashMap<Pos, (B256, Address)>> {
    let (Some(first), Some(last)) = (
        positions.iter().map(|p| p.block).min(),
        positions.iter().map(|p| p.block).max(),
    ) else {
        return Ok(HashMap::new());
    };
    let wanted: HashSet<Pos> = positions.iter().copied().collect();
    let mut out = HashMap::new();
    let reader = Reader::open(log)?;
    rise_log::warn_misnamed(reader.misnamed());
    for block in reader.blocks(u64::from(first), u64::from(last)) {
        let block = block?;
        for tx in &block.txs {
            let pos = Pos {
                block: block.number as u32,
                tx: tx.tx_index as u16,
            };
            if wanted.contains(&pos) {
                out.insert(pos, (tx.tx_hash, tx.from));
            }
        }
    }
    Ok(out)
}
