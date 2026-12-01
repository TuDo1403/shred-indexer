//! `risex-audit index`: what the index store under `<log>/index` holds, one account or one transaction
//! through it, its comparison with a scan of the log, and the history tables' comparison with the state engine.

use std::{
    fmt::Debug,
    path::{Path, PathBuf},
};

use alloy::primitives::{Address, B256};
use clap::{Args, Subcommand};
use eyre::WrapErr;
use risex_index::Index;

/// Index commands.
#[derive(Debug, Subcommand)]
pub enum IndexCommand {
    /// Coverage, entries and bytes of each table.
    Stat(StatArgs),
    /// An account's newest transactions, found through the index.
    Account(AccountArgs),
    /// A transaction found by its hash through the index, and confirmed against the log.
    Tx(TxArgs),
    /// Compares the event tables of the index (`acct`, `addr`, `pend`, `txh`) with a scan of the log, and samples
    /// the queries; exits 1 on any difference. It does not compare `inex`; `index history` compares the history tables.
    Check(CheckArgs),
    /// Compares the stored account and market changes with the state engine's replay at sampled points; exits
    /// 1 on any difference, or when nothing was compared.
    History(HistoryArgs),
}

/// Arguments of `index stat`.
#[derive(Debug, Args)]
pub struct StatArgs {
    /// The log directory; the index is in its `index` directory.
    #[arg(long)]
    pub log: PathBuf,
}

/// Arguments of `index account`.
#[derive(Debug, Args)]
pub struct AccountArgs {
    /// The log directory.
    #[arg(long)]
    pub log: PathBuf,
    /// The account's address.
    #[arg(long, required_unless_present = "user", conflicts_with = "user")]
    pub address: Option<Address>,
    /// The account's user id.
    #[arg(long)]
    pub user: Option<u32>,
    /// The most transactions listed.
    #[arg(long, default_value_t = 20)]
    pub limit: usize,
    /// Also read each transaction from the log: its hash and sender (what an answer of the API costs).
    #[arg(long)]
    pub with_txs: bool,
}

/// Arguments of `index tx`.
#[derive(Debug, Args)]
pub struct TxArgs {
    /// The log directory.
    #[arg(long)]
    pub log: PathBuf,
    /// The transaction's hash.
    #[arg(long)]
    pub hash: B256,
}

/// Arguments of `index check`.
#[derive(Debug, Args)]
pub struct CheckArgs {
    /// The log directory.
    #[arg(long)]
    pub log: PathBuf,
    /// Accounts whose whole list is compared through the query: the 20 busiest, the rest at random.
    #[arg(long, default_value_t = 200)]
    pub accounts: usize,
    /// Transaction hashes drawn from the log that must be found.
    #[arg(long, default_value_t = 2_000)]
    pub hashes: usize,
    /// Random hashes that must not be found.
    #[arg(long, default_value_t = 100)]
    pub misses: usize,
    /// Seed of the draws; at least 1.
    #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u64).range(1..))]
    pub seed: u64,
}

/// Arguments of `index history`.
#[derive(Debug, Args)]
pub struct HistoryArgs {
    /// The log directory.
    #[arg(long)]
    pub log: PathBuf,
    /// Account samples: a point and a user each.
    #[arg(long, default_value_t = 2_000)]
    pub samples: u64,
    /// Users compared at one point, which costs one replay; at least 1.
    #[arg(long, default_value_t = 25, value_parser = clap::builder::RangedU64ValueParser::<usize>::new().range(1..))]
    pub users_per_point: usize,
    /// Seed of the draws.
    #[arg(long, default_value_t = 1)]
    pub seed: u64,
}

fn open(log: &Path) -> eyre::Result<Index> {
    Index::open_read_only(&log.join(risex_index::INDEX_DIR)).wrap_err("opening the index")
}

mod account;
mod check;
mod history;
mod stat;
mod tx;

pub use account::{AccountReport, AccountTx, account};
pub use check::{CheckReport, Totals, check};
pub use history::{Difference, HistoryReport, history, print_history};
pub use stat::{CoverageRow, StatReport, TableRow, stat};
pub use tx::{TxFound, TxReport, tx};
