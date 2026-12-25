//! The history tables: what an account's and a market's margin inputs were after each transaction, so that
//! the state of an account at a point is read, not replayed.
//!
//! Each table keeps an entity's value **after** a position, written only where it differs from the last
//! value written. The value at a point is the newest entry at or before it: one reverse seek per entity.
//!
//! | Table | Entity | Value |
//! |---|---|---|
//! | `hacc` | an account | [`AccountHead`]: its address, collateral and the markets it has a leg in |
//! | `hleg` | an account's leg in a market | [`LegRecord`] |
//! | `hmkt` | a market | [`MarketRow`]: mark, funding, maintenance factor, whether it has a book |
//! | `hblk` | a block | its hash (32 bytes) and timestamp (`u64` big-endian) |
//!
//! The inexact pass writes them beside `inex` and they share its coverage, so a point is answered from them
//! only where `inex` is covered. Nothing here checks that: the caller does.
//!
//! A state range starts at an anchor, and the inexact pass writes every entity's value at the anchor block
//! (position `tx = u16::MAX`). A value older than that belongs to an earlier range, which another state
//! produced, and must not be used: the reads take a `since` position and treat an older entry as absent.

use std::collections::{BTreeMap, HashMap};

use alloy::primitives::{Address, B256, I256};
use risex_state::{spot::SpotAmounts, state::State, touched::Touched};
use risex_views::{
    AccountRecord, AccountView, LegRecord, MarketRow, MarketShape, account_record, active_users,
    market_row, market_shape, view_of,
};
use rocksdb::{Direction, IteratorMode, ReadOptions};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::{Batch, Index, IndexError, Pos, keys, store::whole};

pub(crate) const HACC: &str = "hacc";
pub(crate) const HLEG: &str = "hleg";
pub(crate) const HMKT: &str = "hmkt";
pub(crate) const HBLK: &str = "hblk";

/// An [`AccountRecord`] without its legs, which `hleg` holds one by one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountHead {
    /// Its address, if the state knew it.
    pub address: Option<Address>,
    /// Stored collateral, WAD. `None` when the sum overflowed.
    pub stored: Option<I256>,
    /// Its margin scale; 0 = the full margin.
    pub margin_scale: u32,
    /// The markets it has a leg in, ascending.
    pub markets: Vec<u16>,
    /// Its spot tokens; `None` when the state does not follow spot.
    pub spot: Option<BTreeMap<Address, SpotAmounts>>,
}

fn encode<T: Serialize>(value: &T) -> Result<Vec<u8>, IndexError> {
    bincode::serde::encode_to_vec(value, bincode::config::standard())
        .map_err(|e| IndexError::Io(std::io::Error::other(e)))
}

/// A value that must be read whole: bytes left over mean another layout or damage.
fn decode<T: DeserializeOwned>(bytes: &[u8], table: &'static str) -> Result<T, IndexError> {
    match bincode::serde::decode_from_slice(bytes, bincode::config::standard()) {
        Ok((value, read)) if read == bytes.len() => Ok(value),
        _ => Err(IndexError::Corrupt(table)),
    }
}

impl Batch<'_> {
    fn put_value(
        &mut self,
        table: &str,
        key: &[u8],
        value: &impl Serialize,
    ) -> Result<usize, IndexError> {
        let bytes = encode(value)?;
        self.wb.put_cf(self.index.cf(table), key, &bytes);
        Ok(bytes.len())
    }

    /// An account's record, without its legs, as it is after `pos`. Returns the bytes of the value.
    pub fn head(&mut self, user: u32, pos: Pos, head: &AccountHead) -> Result<usize, IndexError> {
        self.put_value(HACC, &keys::hacc(user, pos), head)
    }

    /// An account's leg in a market as it is after `pos`.
    pub fn leg(&mut self, user: u32, pos: Pos, leg: &LegRecord) -> Result<usize, IndexError> {
        self.put_value(HLEG, &keys::hleg(user, leg.market(), pos), leg)
    }

    /// A market's row as it is after `pos`.
    pub fn row(&mut self, pos: Pos, row: &MarketRow) -> Result<usize, IndexError> {
        self.put_value(HMKT, &keys::hmkt(row.market, pos), row)
    }

    /// A block's hash and timestamp.
    pub fn header(&mut self, block: u32, hash: &B256, timestamp: u64) {
        let mut v = [0; 40];
        v[..32].copy_from_slice(hash.as_slice());
        v[32..].copy_from_slice(&timestamp.to_be_bytes());
        self.wb.put_cf(self.index.cf(HBLK), keys::hblk(block), v);
    }
}

/// The transaction of a position for a point's `tx`: the whole block (`None`, or an index past what a position
/// holds) is `u16::MAX`, one past the last transaction a block can have, as it is for the replay.
#[must_use]
pub fn tx_in_block(tx: Option<u32>) -> u16 {
    tx.map_or(u16::MAX, |tx| u16::try_from(tx).unwrap_or(u16::MAX))
}

/// The keys the history reads take for the point after transaction `tx` of `block` (`None`: the end of the
/// block), in the state range that starts at `anchor`: where to read (`at`) and the oldest value that is the
/// range's own (`since`, the anchor block's end, where the inexact pass writes every entity's value). `None`
/// when a block number does not fit a position.
#[must_use]
pub fn point_keys(block: u64, tx: Option<u32>, anchor: u64) -> Option<(Pos, Pos)> {
    let at = Pos {
        block: u32::try_from(block).ok()?,
        tx: tx_in_block(tx),
    };
    let since = Pos {
        block: u32::try_from(anchor).ok()?,
        tx: u16::MAX,
    };
    Some((at, since))
}

impl Index {
    /// The newest entry of `table` that shares the first `prefix` bytes of `key` and is not after it, if it
    /// is not older than `since`.
    fn newest(
        &self,
        table: &'static str,
        key: &[u8],
        prefix: usize,
        since: Pos,
    ) -> Result<Option<Box<[u8]>>, IndexError> {
        let mut ro = ReadOptions::default();
        ro.set_total_order_seek(true);
        let mut items = self.db.iterator_cf_opt(
            self.cf(table),
            ro,
            IteratorMode::From(key, Direction::Reverse),
        );
        let Some(item) = items.next() else {
            return Ok(None);
        };
        let (k, v) = item?;
        if k.get(..prefix) != key.get(..prefix) {
            return Ok(None);
        }
        whole(&k, key.len(), table)?;
        Ok((keys::hist_pos(&k) >= since).then_some(v))
    }

    /// The record of `user` as it was after `at`, from the values written at `since` or later; `None` when
    /// it has none. A listed leg that is missing is [`IndexError::Corrupt`].
    pub fn record_at(
        &self,
        user: u32,
        at: Pos,
        since: Pos,
    ) -> Result<Option<AccountRecord>, IndexError> {
        let Some(v) = self.newest(HACC, &keys::hacc(user, at), 4, since)? else {
            return Ok(None);
        };
        let head: AccountHead = decode(&v, HACC)?;
        let legs = head
            .markets
            .iter()
            .map(|&market| {
                let key = keys::hleg(user, market, at);
                let v = self
                    .newest(HLEG, &key, 6, since)?
                    .ok_or(IndexError::Corrupt(HLEG))?;
                decode(&v, HLEG)
            })
            .collect::<Result<_, IndexError>>()?;
        Ok(Some(AccountRecord {
            user,
            address: head.address,
            stored: head.stored,
            margin_scale: head.margin_scale,
            legs,
            spot: head.spot,
        }))
    }

    /// The row of every market that has one as it was after `at`, ascending by market, from the values
    /// written at `since` or later.
    pub fn rows_at(&self, at: Pos, since: Pos) -> Result<Vec<MarketRow>, IndexError> {
        let mut rows = Vec::new();
        let mut market = u16::MAX;
        loop {
            // The newest entry not after this key is this market's row at `at`, or the last entry of an
            // earlier market, which may lie after `at`: then it is looked up again at `at`.
            let key = keys::hmkt(market, at);
            let mut ro = ReadOptions::default();
            ro.set_total_order_seek(true);
            let mut items = self.db.iterator_cf_opt(
                self.cf(HMKT),
                ro,
                IteratorMode::From(&key, Direction::Reverse),
            );
            let Some(item) = items.next() else { break };
            let (k, v) = item?;
            whole(&k, key.len(), HMKT)?;
            let (found, pos) = (keys::hmkt_market(&k), keys::hist_pos(&k));
            if pos > at {
                // Always before `k`, so the loop moves on.
                market = found;
                continue;
            }
            if pos >= since {
                rows.push(decode(&v, HMKT)?);
            }
            if found == 0 {
                break;
            }
            market = found - 1;
        }
        rows.reverse();
        Ok(rows)
    }

    /// The record of `user` and its view at the point [`point_keys`] names, joined with the market rows there;
    /// `None` where the tables cannot answer: the point does not map, an account has no record, or a market has
    /// no book, which a view lists as a leg of every account and a record does not follow.
    pub fn view_at(
        &self,
        user: u32,
        block: u64,
        tx: Option<u32>,
        anchor: u64,
    ) -> Result<Option<(AccountRecord, AccountView)>, IndexError> {
        let Some((at, since)) = point_keys(block, tx, anchor) else {
            return Ok(None);
        };
        let rows = self.rows_at(at, since)?;
        if rows.iter().any(|row| !row.has_book) {
            return Ok(None);
        }
        let Some(record) = self.record_at(user, at, since)? else {
            return Ok(None);
        };
        let view = view_of(&record, |market| {
            let row = rows.binary_search_by_key(&market, |row| row.market).ok()?;
            Some(rows[row])
        });
        Ok(Some((record, view)))
    }

    /// A block's hash and timestamp, if the inexact pass has been through it.
    pub fn header(&self, block: u64) -> Result<Option<(B256, u64)>, IndexError> {
        let Ok(block) = u32::try_from(block) else {
            return Ok(None);
        };
        let Some(v) = self.db.get_cf(self.cf(HBLK), keys::hblk(block))? else {
            return Ok(None);
        };
        let v: [u8; 40] = v
            .as_slice()
            .try_into()
            .map_err(|_| IndexError::Corrupt(HBLK))?;
        let (hash, timestamp) = v.split_at(32);
        Ok(Some((
            B256::from_slice(hash),
            u64::from_be_bytes(
                timestamp
                    .try_into()
                    .map_err(|_| IndexError::Corrupt(HBLK))?,
            ),
        )))
    }
}

/// A write waiting until its block is known to be good.
enum Write {
    Head(u32, Pos, AccountHead),
    Leg(u32, Pos, LegRecord),
    Row(Pos, MarketRow),
}

/// What the inexact pass keeps of a state as it applies a block: the state reports, after each transaction, the
/// accounts and markets whose margin inputs may have changed ([`State::take_touched_into`]); the recorder
/// gathers their values and buffers the ones that differ from the last it wrote. A block's writes go to the
/// batch only when the block applied without a reducer error ([`Self::commit`]), so nothing is stored past the
/// coverage.
///
/// It reads the state's own lists, not the liquidatable monitor's publisher: the index is part of every
/// deployment and the monitor is a plugin. What the publisher adds to the lists is done here too: every
/// market's row when the time moves, and every account it holds a head for when any market changes shape.
///
/// Nothing here runs on the live path: the builder replays the log on its own thread.
pub(crate) struct Recorder {
    /// The last value written (or, for a resumed range, found in the store) for each entity.
    heads: HashMap<u32, AccountHead>,
    legs: HashMap<(u32, u16), LegRecord>,
    rows: HashMap<u16, MarketRow>,
    shapes: HashMap<u16, MarketShape>,
    /// The current block's writes.
    writes: Vec<Write>,
    /// What the state reported since the last [`Self::note`], reused.
    touched: Touched,
    /// Values written and their encoded bytes, for the build's report.
    pub(crate) changes: u64,
    pub(crate) bytes: u64,
}

impl Recorder {
    /// Starts from `state`, the state at the block before the replay: every market's row and every active
    /// account's record. They are buffered at `at` (the block's end) only when `write` is set, that is when
    /// the store does not hold them yet; otherwise they only seed what a later change is compared with.
    pub(crate) fn start(state: &mut State, at: Pos, write: bool) -> Self {
        state.report_touched(true);
        let mut recorder = Self {
            heads: HashMap::new(),
            legs: HashMap::new(),
            rows: HashMap::new(),
            shapes: HashMap::new(),
            writes: Vec::new(),
            touched: Touched::default(),
            changes: 0,
            bytes: 0,
        };
        recorder.touched.users = active_users(state);
        if let Some(spot) = state.spot() {
            recorder.touched.users.extend(spot.users());
        }
        recorder.note(state, at, write, true);
        recorder
    }

    /// The block's time moved every mark: called after the time is set and before the first transaction.
    /// Written at the block's first position, which a transaction at index 0 overwrites.
    pub(crate) fn time_moved(&mut self, state: &mut State, at: Pos) {
        state.take_touched_into(&mut self.touched);
        self.note(state, at, true, true);
    }

    /// After the transaction at `at` was applied.
    pub(crate) fn after_tx(&mut self, state: &mut State, at: Pos) {
        state.take_touched_into(&mut self.touched);
        self.note(state, at, true, false);
    }

    /// Buffers, at `at`, what differs from the last value written, among the rows and accounts the state
    /// reported. `every_market` looks at every market's row: the time moves all marks, and an oracle written
    /// as a whole names no market. A market that changes shape changes the legs of its holders, which the
    /// state does not name (it names only the market), so every account that holds a record is gathered again.
    fn note(&mut self, state: &State, at: Pos, write: bool, every_market: bool) {
        let mut touched = std::mem::take(&mut self.touched);
        if every_market || touched.oracle {
            touched.markets.clear();
            touched.markets.extend(state.markets().map(|(id, _)| id));
        }
        let mut shaped = false;
        for &market in &touched.markets {
            let (Some(row), Some(shape)) = (market_row(state, market), market_shape(state, market))
            else {
                continue;
            };
            shaped |= self.shapes.insert(market, shape) != Some(shape);
            if self.rows.insert(market, row) != Some(row) && write {
                self.writes.push(Write::Row(at, row));
            }
        }
        if shaped {
            touched.users.extend(self.heads.keys().copied());
        }
        touched.users.append(&mut touched.spot);
        touched.users.sort_unstable();
        touched.users.dedup();
        for &user in &touched.users {
            self.account(user, account_record(state, user), at, write);
        }
        touched.users.clear();
        touched.markets.clear();
        touched.oracle = false;
        self.touched = touched;
    }

    fn account(&mut self, user: u32, record: AccountRecord, at: Pos, write: bool) {
        // Most of what a touched account holds is unchanged: compare first, and build or clone only a change.
        let same_head = self.heads.get(&user).is_some_and(|head| {
            head.address == record.address
                && head.stored == record.stored
                && head.margin_scale == record.margin_scale
                && head.spot == record.spot
                && head
                    .markets
                    .iter()
                    .copied()
                    .eq(record.legs.iter().map(LegRecord::market))
        });
        let head = (!same_head).then(|| AccountHead {
            address: record.address,
            stored: record.stored,
            margin_scale: record.margin_scale,
            markets: record.legs.iter().map(LegRecord::market).collect(),
            spot: record.spot,
        });
        for leg in record.legs {
            let key = (user, leg.market());
            if self.legs.get(&key) == Some(&leg) {
                continue;
            }
            if write {
                self.writes.push(Write::Leg(user, at, leg.clone()));
            }
            self.legs.insert(key, leg);
        }
        if let Some(head) = head {
            if write {
                self.writes.push(Write::Head(user, at, head.clone()));
            }
            self.heads.insert(user, head);
        }
    }

    /// The block applied without an error: its writes go to `batch`.
    pub(crate) fn commit(&mut self, batch: &mut Batch<'_>) -> Result<(), IndexError> {
        for write in self.writes.drain(..) {
            self.bytes += match write {
                Write::Head(user, at, head) => batch.head(user, at, &head)?,
                Write::Leg(user, at, leg) => batch.leg(user, at, &leg)?,
                Write::Row(at, row) => batch.row(at, &row)?,
            } as u64;
            self.changes += 1;
        }
        Ok(())
    }

    /// The block had a reducer error: nothing of it is kept.
    pub(crate) fn discard(&mut self) {
        self.writes.clear();
    }
}
