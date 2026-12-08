//! The read layer of the account history service: for an account every transaction it took part in, what a
//! transaction did, and what an account's state was at a sealed block or after a transaction, from the event
//! log, the index store and the state engine, exactly or not at all.
//!
//! There is no HTTP here: [`Source`] holds three read-only handles (the log's [`rise_log::Reader`], the index
//! opened for reading, [`rise_history::History`]) and answers questions with typed values that serialise to
//! the service's JSON. It writes nothing of the log or the index but its index reader's own `index/secondary-*`
//! directory, removed when the [`Source`] is dropped, and makes no chain call, so it works with the indexer and the
//! index builder running, stopped or killed.
//!
//! **Exact or refused.** An answer comes only from ranges the log, the index table or the state engine says it
//! covers. A question about a range outside them is [`ApiError::NotCovered`] with the ranges that are covered;
//! what a page does not cover inside the log is listed in it, not hidden ([`Page::gaps`]). Every answer says which
//! block it is as of.
//!
//! **The tail.** The index covers sealed segments only. The newest blocks, in the open segment, are in no table,
//! so they are read from the log with the naming rule the builder uses, and a page that goes from the tail into
//! the index repeats nothing and skips nothing. A tail kept for fewer blocks of the same open segment is read on
//! from where it stopped, not from the segment's first block.
//!
//! **Bounds.** A page is at most [`Limits::page_max`] transactions; a request decompresses at most
//! [`Limits::cold_segments_per_request`] segments that are not cached, then returns the page it has with a
//! cursor; a state replay takes one of [`Limits::heavy_concurrency`] permits or is [`ApiError::Busy`], and
//! decompressing a segment (or reading the tail) waits for a permit while the request has time, then is
//! [`ApiError::Timeout`]; the decoded segments held never exceed [`Limits::segment_cache_bytes`].

use std::time::Duration;

use alloy::primitives::Address;
use risex_index::Pos;
use serde::Serialize;

pub mod cache;
mod json;
mod ranges;
mod set;
mod source;
mod state;
mod stored;
mod tail;
mod work;

pub use json::{LogOut, TxOut};
pub use source::{Source, View};
pub use work::HeavyGuard;

/// What bounds a request and the memory the service keeps.
#[derive(Debug, Clone)]
pub struct Limits {
    /// Transactions on a page when the request names no limit.
    pub page_default: usize,
    /// The most transactions on a page; a larger request is clamped and says so.
    pub page_max: usize,
    /// Sealed segments one request may decompress that the cache does not hold. At least 1.
    pub cold_segments_per_request: usize,
    /// Bytes of decoded segments the cache keeps, an estimate that is never below the data.
    pub segment_cache_bytes: u64,
    /// Requests that may decompress a segment or replay state at once: a replay over it is `Busy` at once, a
    /// decompression waits for a permit within the request's time.
    pub heavy_concurrency: usize,
    /// How long a request may take; a request checks it before each segment it decompresses.
    pub request_timeout: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            page_default: 50,
            page_max: 500,
            cold_segments_per_request: 4,
            segment_cache_bytes: 512 << 20,
            heavy_concurrency: 4,
            request_timeout: Duration::from_secs(10),
        }
    }
}

/// Why a question was not answered.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ApiError {
    /// The question is malformed: a cursor, a range, a limit or an id.
    #[error("bad request: {0}")]
    BadRequest(String),
    /// There is no such thing inside what is covered. For a hash, the ranges say where "none" holds; for an
    /// address, `pending` is how many entries wait under it for a registration the service has not seen.
    #[error("not found: {what}")]
    NotFound {
        /// What was asked for.
        what: String,
        /// The block ranges an absence is proven for.
        covered: Vec<(u64, u64)>,
        /// Entries waiting under an address that no registration resolves.
        pending: Option<u64>,
    },
    /// The question is about blocks that no source covers.
    #[error("block {block} is not covered")]
    NotCovered {
        /// The first block asked for that is outside what is covered.
        block: u64,
        /// The ranges that are covered.
        covered: Vec<(u64, u64)>,
    },
    /// Too many requests are decompressing or replaying; try again.
    #[error("busy")]
    Busy,
    /// The request ran past its time.
    #[error("timeout")]
    Timeout,
    /// A file could not be read or does not make sense: not the caller's doing.
    #[error("internal: {0}")]
    Internal(String),
}

impl ApiError {
    /// The code of [`ApiError::Internal`], for a reader of the count of internal errors, which has no error to ask.
    pub const INTERNAL: &'static str = "internal";

    /// The code of [`ApiError::NotFound`], for the answer to a path no route serves, which has no error to ask.
    pub const NOT_FOUND: &'static str = "not_found";

    /// The code the service answers with, and the one `errors.<code>` of [`Source::status`] counts it under.
    pub const fn code(&self) -> &'static str {
        match self {
            Self::BadRequest(_) => "bad_request",
            Self::NotFound { .. } => Self::NOT_FOUND,
            Self::NotCovered { .. } => "not_covered",
            Self::Busy => "busy",
            Self::Timeout => "timeout",
            Self::Internal(_) => Self::INTERNAL,
        }
    }
}

/// An account as a request names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccountId {
    /// The exchange's user id, from 1.
    User(u32),
    /// An address, resolved through a registration the service has seen.
    Address(Address),
}

/// A point in the log: the end of `block`, or after transaction `tx` of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Point {
    /// The block.
    pub block: u64,
    /// The transaction index; a value past the block's last stored transaction is the whole block.
    pub tx: Option<u32>,
}

/// What a page asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PageQuery {
    /// Start strictly after this position, in the order asked for.
    pub cursor: Option<Pos>,
    /// How many transactions; `None` is [`Limits::page_default`].
    pub limit: Option<usize>,
    /// Newest first, or oldest first.
    pub newest_first: bool,
    /// Only blocks from here; the whole range must be covered.
    pub from_block: Option<u64>,
    /// Only blocks up to here; the whole range must be covered.
    pub to_block: Option<u64>,
}

impl Default for PageQuery {
    fn default() -> Self {
        Self {
            cursor: None,
            limit: None,
            newest_first: true,
            from_block: None,
            to_block: None,
        }
    }
}

/// What an answer is as of.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct AsOf {
    /// The newest block the log holds, the open segment included.
    pub block: u64,
    /// The transaction, for a state asked for after one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tx: Option<u32>,
}

/// A page of an account's transactions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Page<T> {
    /// What the answer is as of.
    pub as_of: AsOf,
    /// The transactions, in the order asked for.
    pub items: Vec<T>,
    /// The cursor of the next page (`block:tx`); `None` at the end.
    pub next: Option<String>,
    /// The limit applied, after clamping.
    pub limit: usize,
    /// The request's limit was above the maximum and was clamped.
    pub limit_clamped: bool,
    /// The page ended before its limit because the request reached its bound on segments to decompress;
    /// `next` continues it.
    pub partial: bool,
    /// The block ranges this answer is exact for.
    pub covered: Vec<(u64, u64)>,
    /// The blocks from the log's first to its head that this answer does not cover, so that transactions in them
    /// are missing from the timeline: the builder is behind, or the log lacks them (a hole in it, as the
    /// writer's and `risex-audit log stat`'s gaps are) until a backfill fills them.
    pub gaps: Vec<(u64, u64)>,
}

/// An account's state at a point.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AccountStateOut {
    /// The point; `block` is the block of the state, not the head.
    pub as_of: Point,
    /// The block's hash.
    pub block_hash: String,
    /// The block's timestamp, seconds.
    pub timestamp: u64,
    /// The account's user id.
    pub user: u32,
    /// Its address.
    pub address: String,
    /// The state engine's replay: the block it started from and how many blocks it applied.
    pub replay: Replay,
    /// `risex_views::account_view` of the state.
    pub view: serde_json::Value,
    /// The positions of the account that the reducer could not make exact since the state range's anchor, or
    /// `None` when the index's `inex` table does not cover that range.
    pub inexact: Option<Vec<InexactOut>>,
}

/// How a state was reached.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Replay {
    /// The block of the state the replay started from.
    pub from: u64,
    /// Blocks applied from there.
    pub blocks: u64,
}

/// A position the reducer could not make exact, and why.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct InexactOut {
    /// The block.
    pub block: u32,
    /// The transaction's index in it.
    pub tx: u16,
    /// The market.
    pub market: u16,
    /// `taker_flip`, `isolated_maker_credit` or `resting_gap`.
    pub reason: &'static str,
}

/// What the service holds and has done.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Status {
    /// The newest block the log holds, the open segment included.
    pub head: Option<u64>,
    /// The ranges the log holds.
    pub log: Vec<(u64, u64)>,
    /// The open segment's blocks, if it holds any.
    pub open: Option<(u64, u64)>,
    /// The state ranges this build holds, as `(anchor, last)`: it reads their anchors' reducer (a damaged anchor is
    /// held too, for a query in its range to say what is wrong).
    pub state: Vec<(u64, u64)>,
    /// The blocks where state stopped, and why.
    pub stops: Vec<(u64, String)>,
    /// What each index table covers.
    pub index: Vec<TableStatus>,
    /// Entries waiting under an address with no registration seen, at the last refresh.
    pub pending_entries: u64,
    /// Bytes of decoded segments cached, and how many segments.
    pub cache: (u64, usize),
    /// Segments decompressed since the start.
    pub cold_loads: u64,
    /// How many requests, by endpoint, and how many answered with each error code.
    pub counts: std::collections::BTreeMap<String, u64>,
}

/// One index table's coverage.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TableStatus {
    /// The table.
    pub table: &'static str,
    /// The ranges it covers.
    pub ranges: Vec<(u64, u64)>,
    /// The builder version that wrote them.
    pub version: Option<u32>,
}

/// The position a cursor names.
///
/// # Errors
/// [`ApiError::BadRequest`] when the text is not `block:tx` with both numbers in range.
pub fn parse_cursor(text: &str) -> Result<Pos, ApiError> {
    let bad = || ApiError::BadRequest(format!("cursor {text:?} is not block:tx"));
    let (block, tx) = text.split_once(':').ok_or_else(bad)?;
    Ok(Pos {
        block: block.parse().map_err(|_| bad())?,
        tx: tx.parse().map_err(|_| bad())?,
    })
}
