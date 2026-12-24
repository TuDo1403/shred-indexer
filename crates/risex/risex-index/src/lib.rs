//! Indexes over the event log: where in it to find an account's transactions and a transaction by its hash,
//! the positions the reducer could not make exact, and each account's and market's margin inputs after each
//! transaction. Everything here is derived from the log and can be deleted and rebuilt.
//!
//! The tables live in one embedded store (`RocksDB`). The checked lookups answer only inside the block ranges a
//! table's coverage lists: a range that is not wholly covered is [`IndexError::NotCovered`], never a short answer.
//! The raw walks and the history reads state nothing about coverage, and their caller reads it first. Numbers in
//! keys are big-endian, so byte order is numeric order.

/// The directory of the index in a log directory.
pub const INDEX_DIR: &str = "index";

pub mod build;
mod history;
pub mod keys;
mod names;
pub mod ranges;
mod store;

pub use history::{AccountHead, point_keys, tx_in_block};
pub use names::{Named, TxAccounts, decode_log, named, registers, tx_accounts};
pub use store::{Batch, Index, IndexError, InexactMark, TABLES, Table};

/// The version of the code that fills the tables. A table written by another version is dropped and rebuilt.
///
/// Raise it with any change that alters what a table holds for the same log: the keys, the accounts `named`
/// finds (a new ABI event, an old one that now decodes), where addresses are learned from (events; since
/// version 2 also the registry of an anchor), and the reducer, whose reports `inex` is made of.
///
/// Version 5 names the accounts of the events contracts v0.1.32 add, and its reducer reports by their rules.
///
/// Version 4 widens the count of users a `pend` value lists per log from a byte to four: a log can name any
/// number of accounts.
///
/// Version 3 adds the history tables (`hacc`, `hleg`, `hmkt`, `hblk`), which the inexact pass fills beside
/// `inex`: an index built before them has no values to answer from, so it builds those tables and `inex` again.
pub const BUILDER_VERSION: u32 = 5;

/// A transaction's position in the log: its block and its index in the block.
///
/// `u32` holds block numbers for 136 years at one a second; a transaction whose index in its block passes 65,535
/// is an error where positions are made, not a truncation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Pos {
    /// Block number.
    pub block: u32,
    /// Transaction index in the block.
    pub tx: u16,
}

impl Pos {
    /// The smallest position.
    pub const MIN: Self = Self { block: 0, tx: 0 };
}
