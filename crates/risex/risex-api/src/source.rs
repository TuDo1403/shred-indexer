//! [`Source`]: the three read-only handles, swapped whole on refresh, and the three questions asked of them.

use std::{
    collections::{BTreeMap, HashMap},
    fmt::Display,
    path::PathBuf,
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
};

use alloy::primitives::{Address, B256};
use rise_log::{LogError, LoggedBlock};
use risex_index::{
    INDEX_DIR, Index, IndexError, Pos, Table,
    ranges::{first_outside, intersect, merge, span, subtract},
};

use crate::{
    AccountId, AccountStateOut, ApiError, AsOf, Limits, Page, PageQuery, Point, Status,
    TableStatus, TxOut,
    cache::{Blocks, Key, SegmentCache, size_of},
    json::{TxOut as Tx, address_text},
    ranges::segment_of,
    set::{Now, Set},
    tail::{Tail, from_tail},
    work::{HeavyGuard, Permit, Work},
};

pub(crate) fn internal(e: impl Display) -> ApiError {
    ApiError::Internal(e.to_string())
}

pub(crate) fn index_error(e: IndexError) -> ApiError {
    internal(e)
}

/// The log, the index and the state engine, for requests. The files' handles are reopened by [`Self::refresh`]
/// and swapped in whole, so a request sees one set of them from start to end; the index is shared (DESIGN.md).
#[derive(Debug)]
pub struct Source {
    shared: Arc<Shared>,
    current: RwLock<Arc<Set>>,
    /// Held while a request that found its set stale opens a new one, so that a burst of such requests opens
    /// one.
    reopening: Mutex<()>,
}

#[derive(Debug)]
pub(crate) struct Shared {
    pub(crate) dir: PathBuf,
    pub(crate) limits: Limits,
    /// Behind a lock because a reader catching up or replaced needs `&mut`; a request holds a read guard for one
    /// call, or for several that must see one state of the reader: no catch-up and no swap happens while it is held.
    pub(crate) index: RwLock<Index>,
    pub(crate) cache: SegmentCache,
    pub(crate) heavy: AtomicUsize,
    pub(crate) tail: Mutex<Option<(TailKey, Arc<Tail>)>>,
    pub(crate) counts: Mutex<BTreeMap<String, u64>>,
    pub(crate) cold_loads: AtomicU64,
}

/// What a tail was built from: the open segment's blocks, and the sealed ranges the index covered then (the
/// addresses it resolves change when the builder runs).
type TailKey = ((u64, u64), Vec<(u64, u64)>);

/// What a request may answer for: the indexed ranges, the open segment, and the gaps: the blocks from the log's
/// first to its head that neither covers, whether the builder is behind or the log lacks them.
struct Plan {
    indexed: Vec<(u64, u64)>,
    tail: Option<(u64, u64)>,
    covered: Vec<(u64, u64)>,
    gaps: Vec<(u64, u64)>,
}

impl Source {
    /// Opens the log directory `dir`: its segments, its index (which must exist) and its state engine.
    ///
    /// # Errors
    /// [`ApiError::Internal`] when one of them cannot be opened.
    pub fn open(dir: &std::path::Path, limits: Limits) -> Result<Self, ApiError> {
        let index = Index::open_read_only(&dir.join(INDEX_DIR)).map_err(index_error)?;
        let shared = Shared {
            dir: dir.to_path_buf(),
            cache: SegmentCache::new(limits.segment_cache_bytes),
            limits,
            index: RwLock::new(index),
            heavy: AtomicUsize::new(0),
            tail: Mutex::new(None),
            counts: Mutex::new(BTreeMap::new()),
            cold_loads: AtomicU64::new(0),
        };
        let set = Set::load(&shared, None)?;
        Ok(Self {
            shared: Arc::new(shared),
            current: RwLock::new(Arc::new(set)),
            reopening: Mutex::new(()),
        })
    }

    /// Opens the handles again: the segments, anchors and stops as they are now, and the index caught up with
    /// its builder. A request already running keeps the set it started with.
    ///
    /// # Errors
    /// [`ApiError::Internal`] when a file cannot be read; the set in use stays.
    pub fn refresh(&self) -> Result<(), ApiError> {
        self.reopen(None)
    }

    /// Opens everything again, one thread at a time and in order, so an older set never replaces a newer one.
    /// With `now`, what a failing request's own listing saw, only when the set in use is still behind it: a
    /// thread that waited behind another's reopening does not open the files again, but a set listed before
    /// the files or the index moved is reopened, whatever replaced the set the request started with. The files
    /// are read with no lock held; the index lock is taken for the index's own catching up and for reading
    /// its coverage. The index goes first, as the set reads its coverage: when it cannot be opened or caught up, the
    /// error returns before anything is listed, so the set in use, the log's listing too, stays whole (the refresher
    /// warns and tries again at its next period; a retried request gets the error).
    fn reopen(&self, now: Option<&Now>) -> Result<(), ApiError> {
        let _one = self.reopening.lock().map_err(internal)?;
        let previous = self.current.read().map_err(internal)?.clone();
        if now.is_some_and(|now| !previous.behind(now)) {
            return Ok(());
        }
        catch_up(&self.shared.index, Index::reopened)?;
        let set = Set::load(&self.shared, Some(&previous))?;
        *self.current.write().map_err(internal)? = Arc::new(set);
        Ok(())
    }

    /// The set in use now, for requests that must see one set from start to end. A poisoned lock is recovered: the
    /// set is only ever replaced whole, so no input makes this panic.
    pub fn view(&self) -> View {
        View {
            shared: Arc::clone(&self.shared),
            set: self.current.read().map_or_else(
                |poisoned| Arc::clone(&poisoned.into_inner()),
                |set| Arc::clone(&set),
            ),
        }
    }

    /// What the service holds and has done.
    ///
    /// # Errors
    /// [`ApiError::Internal`] when the index cannot be read.
    pub fn status(&self) -> Result<Status, ApiError> {
        self.counted("status", self.view().status())
    }

    /// An account's transactions, a page of them. See [`View::account_txs`].
    ///
    /// # Errors
    /// As [`View::account_txs`].
    pub fn account_txs(&self, id: AccountId, q: PageQuery) -> Result<Page<TxOut>, ApiError> {
        self.counted("account_txs", self.retrying(|v| v.account_txs(id, q)))
    }

    /// One transaction by hash. See [`View::tx`].
    ///
    /// # Errors
    /// As [`View::tx`].
    pub fn tx(&self, hash: B256) -> Result<TxOut, ApiError> {
        self.counted("tx", self.retrying(|v| v.tx(hash)))
    }

    /// An account's state at a point. See [`View::account_state`].
    ///
    /// # Errors
    /// As [`View::account_state`].
    pub fn account_state(&self, id: AccountId, at: Point) -> Result<AccountStateOut, ApiError> {
        self.counted("account_state", self.retrying(|v| v.account_state(id, at)))
    }

    /// Runs a question on the set in use. The writer seals the open segment, and that removes its file, between
    /// two refreshes, so a set can name a file that is gone; and a builder of another version drops the index's
    /// coverage, which fails a request that planned under it. When the question fails with an internal error
    /// and the log or the index moved that way since the set was listed ([`Set::behind`]), whatever the set's
    /// age, the set is opened again once, by one thread, and the question is asked again on it, once. An error
    /// that neither explains comes back as it is, with no reopening.
    fn retrying<T>(&self, run: impl Fn(&View) -> Result<T, ApiError>) -> Result<T, ApiError> {
        let view = self.view();
        match run(&view) {
            Err(e @ ApiError::Internal(_)) => match Set::now(&self.shared) {
                Ok(now) if view.set.behind(&now) => {
                    self.reopen(Some(&now))?;
                    run(&self.view())
                }
                _ => Err(e),
            },
            other => other,
        }
    }

    /// Takes one of the permits for heavy work and holds it until the guard is dropped, so that a test can leave
    /// the others none.
    ///
    /// # Errors
    /// [`ApiError::Busy`] when every permit is out.
    pub fn try_heavy(&self) -> Result<HeavyGuard<'_>, ApiError> {
        Permit::try_acquire(
            &self.shared.heavy,
            self.shared.limits.heavy_concurrency.max(1),
        )
        .map(HeavyGuard::new)
        .ok_or(ApiError::Busy)
    }

    /// Counts a request for `endpoint` and, if it failed, its error code.
    ///
    /// # Errors
    /// Returns `result` unchanged.
    fn counted<T>(&self, endpoint: &str, result: Result<T, ApiError>) -> Result<T, ApiError> {
        self.count(endpoint, result.as_ref().err().map(ApiError::code));
        result
    }

    /// Counts an error that `count` cannot see, which the answering caller counts: a `Timeout` (a read may outlive its
    /// request) and an `Internal` of a read that panicked (the panic skips the `count` of the read's own method).
    pub fn count_error(&self, code: &str) {
        if let Ok(mut counts) = self.shared.counts.lock() {
            *counts.entry(format!("errors.{code}")).or_default() += 1;
        }
    }

    /// How many answers `errors.<code>` of [`Source::status`] counts: the one figure of that error, which `/metrics`
    /// publishes by reading it here.
    pub fn error_count(&self, code: &str) -> u64 {
        self.shared.counts.lock().map_or(0, |counts| {
            counts.get(&format!("errors.{code}")).copied().unwrap_or(0)
        })
    }

    /// Sealed segments decompressed since the start.
    pub fn cold_loads(&self) -> u64 {
        self.shared.cold_loads.load(Ordering::Relaxed)
    }

    /// The limits the source was opened with.
    pub fn limits(&self) -> &Limits {
        &self.shared.limits
    }

    /// Counts a request under its endpoint and its error code, but not `timeout`: see `count_error`.
    pub fn count(&self, endpoint: &str, error: Option<&str>) {
        if let Ok(mut counts) = self.shared.counts.lock() {
            *counts.entry(format!("requests.{endpoint}")).or_default() += 1;
            if let Some(code) = error.filter(|code| *code != ApiError::Timeout.code()) {
                *counts.entry(format!("errors.{code}")).or_default() += 1;
            }
        }
    }
}

/// Catches the index up with its builder. A reader that must open the store again replays the builder's write-ahead
/// log, which takes as long as that log is long, so `reopened` (`Index::reopened`) makes the new reader under the read
/// lock that requests share. What a held guard guarantees is that the reader does not change under it: the write lock,
/// taken for the swap and for the in-place catch-up (which replays what the builder wrote since, as a drop of a table
/// would be), waits for every guard, and no guard is taken meanwhile. The caller is the only thread that replaces the
/// reader (`Source::reopening`), so nothing changes it between the open and the swap. A request waits for no open,
/// except on the retry path (`Source::retrying`), where it runs the reopen or waits behind the refresher's; otherwise
/// it waits only for an in-place catch-up: 2.0 ms at the median and 157 ms the longest of 47, timed in three builder
/// passes over `mainnet-r6`. In three other such passes with `/v1/status` polled, the slowest request was 102, 156 and
/// 128 ms, where the base binaries, which open the store under the write lock, gave 1,386 to 1,483 ms in three more.
fn catch_up(
    index: &RwLock<Index>,
    reopened: impl FnOnce(&Index) -> Result<Option<Index>, IndexError>,
) -> Result<(), ApiError> {
    let next = {
        let held = index.read().map_err(internal)?;
        reopened(&held).map_err(index_error)?
    };
    let mut held = index.write().map_err(internal)?;
    match next {
        // The old reader is dropped after the lock is released: closing it frees what its open replayed.
        Some(next) => {
            let old = std::mem::replace(&mut *held, next);
            drop(held);
            drop(old);
            Ok(())
        }
        None => held.catch_up().map_err(index_error),
    }
}

/// One set of handles, for the requests that run on it.
#[derive(Debug, Clone)]
pub struct View {
    pub(crate) shared: Arc<Shared>,
    pub(crate) set: Arc<Set>,
}

/// What of the piece `from..=to` a page asks for: its part inside the request's range, or `None` when that is
/// empty or the piece lies wholly behind the cursor (an earlier page visited it).
fn asked((from, to): (u64, u64), (lo, hi): (u64, u64), q: &PageQuery) -> Option<(u64, u64)> {
    let (from, to) = (from.max(lo), to.min(hi));
    let behind = q.cursor.is_some_and(|c| {
        let at = u64::from(c.block);
        (q.newest_first && at < from) || (!q.newest_first && at > to)
    });
    (from <= to && !behind).then_some((from, to))
}

impl View {
    fn head(&self) -> u64 {
        self.set.log.last().map_or(0, |r| r.1)
    }

    pub(crate) fn index(&self) -> Result<std::sync::RwLockReadGuard<'_, Index>, ApiError> {
        self.shared.index.read().map_err(internal)
    }

    fn plan(&self, table: Table) -> Result<Plan, ApiError> {
        let coverage = self.index()?.coverage(table).map_err(index_error)?;
        let indexed = intersect(&coverage, &self.set.sealed_ranges);
        let tail = self.set.open;
        let covered = merge(indexed.iter().copied().chain(tail).collect());
        // From the span, not the listing: a block the log lacks is in no listed range, and is a gap all the same.
        let gaps = subtract(span(&self.set.log).as_slice(), &covered);
        Ok(Plan {
            indexed,
            tail,
            covered,
            gaps,
        })
    }

    /// Fails when a drop took coverage that `plan` counted on after the plan was made. The plan's coverage is read
    /// before the lookups, so that a build landing between them only adds entries; read again after them, it
    /// keeps an absence from being proven by ranges that are gone.
    fn still_covered(&self, table: Table, plan: &Plan) -> Result<(), ApiError> {
        let now = self.index()?.coverage(table).map_err(index_error)?;
        if subtract(&plan.indexed, &now).is_empty() {
            Ok(())
        } else {
            Err(internal("the index lost ranges while the request ran"))
        }
    }

    fn tail(&self, plan: &Plan, work: &mut Work<'_>) -> Result<Option<Arc<Tail>>, ApiError> {
        let Some(range) = plan.tail else {
            return Ok(None);
        };
        let key = (range, plan.indexed.clone());
        let cached = |this: &Self| -> Result<Option<Arc<Tail>>, ApiError> {
            let slot = this.shared.tail.lock().map_err(internal)?;
            Ok(slot
                .as_ref()
                .filter(|(have, _)| *have == key)
                .map(|(_, t)| Arc::clone(t)))
        };
        if let Some(tail) = cached(self)? {
            return Ok(Some(tail));
        }
        // No lock is held while the segment is read, so a request that waits for a permit blocks nobody else: the
        // index lock is taken for the lookup of addresses, one call. Two requests that both missed may both
        // build, which the permits bound.
        work.heavy_wait()?;
        let lookup = |addresses: &[Address]| {
            let index = self.index()?;
            let mut found = HashMap::new();
            for &a in addresses {
                if let Some(user) = index.user_of(a).map_err(index_error)? {
                    found.insert(a, user);
                }
            }
            Ok(found)
        };
        // The open segment only grows: a tail kept for fewer of its blocks, under the same index coverage, is
        // read on from where it stopped. It is taken out of the slot, so that it is not shared and copied; a
        // request that comes meanwhile builds its own, as any that missed does.
        let kept = self
            .shared
            .tail
            .lock()
            .map_err(internal)?
            .take_if(|((open, indexed), _)| {
                open.0 == range.0 && open.1 < range.1 && *indexed == plan.indexed
            });
        let tail = match kept {
            Some((_, kept)) => {
                Arc::unwrap_or_clone(kept).grown(&self.set.reader, range.1, &lookup)?
            }
            None => Tail::build(&self.set.reader, range, &lookup)?,
        };
        let tail = Arc::new(tail);
        // The addresses were resolved against the index as it is now. A drop that took coverage this request
        // counted on while the segment was read leaves them unresolved: the request fails (it is asked again
        // on a new set) and the tail is not kept under the old coverage.
        self.still_covered(Table::Acct, plan)?;
        *self.shared.tail.lock().map_err(internal)? = Some((key, Arc::clone(&tail)));
        Ok(Some(tail))
    }

    /// What the service holds: the log, the state ranges, what each index table covers, and its counters.
    ///
    /// # Errors
    /// [`ApiError::Internal`] when the index cannot be read.
    pub fn status(&self) -> Result<Status, ApiError> {
        let index = self.index()?;
        let mut tables = Vec::new();
        for table in Table::ALL {
            tables.push(TableStatus {
                table: table.name(),
                ranges: index.coverage(table).map_err(index_error)?,
                version: index.stored_version(table).map_err(index_error)?,
            });
        }
        Ok(Status {
            head: self.set.log.last().map(|r| r.1),
            log: self.set.log.clone(),
            open: self.set.open,
            state: self.set.state.iter().map(|r| (r.anchor, r.last)).collect(),
            stops: self.set.stops.clone(),
            index: tables,
            pending_entries: self.set.pending_entries,
            cache: self.shared.cache.held(),
            cold_loads: self.shared.cold_loads.load(Ordering::Relaxed),
            counts: self
                .shared
                .counts
                .lock()
                .map(|c| c.clone())
                .unwrap_or_default(),
        })
    }

    /// The decoded blocks of a sealed segment: from the cache, or decompressed now when the request is
    /// still within its bound; `None` when it is not.
    fn segment(&self, work: &mut Work<'_>, key: Key) -> Result<Option<Blocks>, ApiError> {
        if let Some(blocks) = self.shared.cache.get(key) {
            return Ok(Some(blocks));
        }
        if work.cold >= work.cap {
            return Ok(None);
        }
        work.check_time()?;
        work.heavy_wait()?;
        let blocks = self
            .set
            .reader
            .blocks(key.0, key.1)
            .collect::<Result<Vec<LoggedBlock>, LogError>>()
            .map_err(internal)?;
        let bytes = size_of(&blocks);
        let blocks = Arc::new(blocks);
        self.shared.cache.insert(key, Arc::clone(&blocks), bytes);
        work.cold += 1;
        self.shared.cold_loads.fetch_add(1, Ordering::Relaxed);
        Ok(Some(blocks))
    }

    /// The transaction at `pos`, out of the tail or a sealed segment; `None` when the segment is past the
    /// request's bound. `hash` also has to match when given.
    fn tx_at(
        &self,
        work: &mut Work<'_>,
        tail: Option<&Tail>,
        pos: Pos,
        hash: Option<B256>,
    ) -> Result<Option<Option<TxOut>>, ApiError> {
        let block = u64::from(pos.block);
        let (blocks, first) = match (tail, self.set.open) {
            (Some(t), Some((a, b))) if a <= block && block <= b => {
                t.chunk_of(block).unwrap_or((Arc::default(), t.first))
            }
            _ => {
                let Some(key) = segment_of(&self.set.sealed, block) else {
                    return Err(internal(format!("block {block} is in no sealed segment")));
                };
                let Some(blocks) = self.segment(work, key)? else {
                    return Ok(None);
                };
                (blocks, key.0)
            }
        };
        let found = usize::try_from(block - first)
            .ok()
            .and_then(|i| blocks.get(i))
            .and_then(|b| {
                b.txs
                    .iter()
                    .find(|t| t.tx_index == u32::from(pos.tx))
                    .filter(|t| hash.is_none_or(|h| t.tx_hash == h))
                    .map(|t| Tx::of(b.number, b.timestamp, t))
            });
        Ok(Some(found))
    }

    /// A page of an account's transactions.
    ///
    /// The answer holds the covered part of the timeline and the open segment; the blocks from the log's first to
    /// its head that it does not cover, a hole in the log among them, are in `gaps`. A cursor, or a requested range,
    /// outside what is covered is [`ApiError::NotCovered`]; an address no registration resolves is
    /// [`ApiError::NotFound`] with the entries waiting under it.
    ///
    /// # Errors
    /// [`ApiError::BadRequest`], `NotCovered`, `NotFound`, `Timeout` or `Internal`.
    pub fn account_txs(&self, id: AccountId, q: PageQuery) -> Result<Page<TxOut>, ApiError> {
        let limits = &self.shared.limits;
        let mut work = Work::new(&self.shared, limits.cold_segments_per_request.max(1));
        let plan = self.plan(Table::Acct)?;
        let wanted = q.limit.unwrap_or(limits.page_default);
        if wanted == 0 {
            return Err(ApiError::BadRequest("limit is 0".to_owned()));
        }
        let limit = wanted.min(limits.page_max);
        let (lo, hi) = (q.from_block.unwrap_or(0), q.to_block.unwrap_or(u64::MAX));
        if lo > hi {
            return Err(ApiError::BadRequest(format!(
                "from_block {lo} is after to_block {hi}"
            )));
        }
        let not_covered = |block| ApiError::NotCovered {
            block,
            covered: plan.covered.clone(),
        };
        if q.from_block.is_some() || q.to_block.is_some() {
            // An explicit range is answered whole or refused: an open end is clipped to what the log holds, the
            // head above and its first block below (an upper end before it has nothing to answer from).
            let to = hi.min(self.head());
            let from = q
                .from_block
                .unwrap_or_else(|| self.set.log.first().map_or(0, |r| r.0).min(to));
            if let Some(block) = first_outside(&plan.covered, from, to.max(from)) {
                return Err(not_covered(block));
            }
        }
        if let Some(c) = q.cursor
            && first_outside(&plan.covered, u64::from(c.block), u64::from(c.block)).is_some()
        {
            return Err(not_covered(u64::from(c.block)));
        }
        let known = match id {
            AccountId::User(0) => {
                return Err(ApiError::BadRequest("user ids start at 1".to_owned()));
            }
            AccountId::User(user) => Ok(user),
            AccountId::Address(a) => self.index()?.user_of(a).map_err(index_error)?.ok_or(a),
        };
        // The open segment is read only for what needs it: a piece of the timeline that lies in it, or an
        // address that the index has no registration for.
        let reads_tail = plan.tail.is_some_and(|r| asked(r, (lo, hi), &q).is_some());
        let tail = if known.is_err() || reads_tail {
            self.tail(&plan, &mut work)?
        } else {
            None
        };
        let user = match known {
            Ok(user) => user,
            Err(address) => self.unregistered(address, &plan, tail.as_deref())?,
        };
        // One position past the page tells whether another follows. At `usize::MAX` there is no such count, and the
        // page then holds every position there is, so `more` is false, as it should be.
        let want = limit.saturating_add(1);
        let found = self.positions(user, &q, (lo, hi), &plan, tail.as_deref(), want)?;
        let more = found.len() > limit;
        let mut items = Vec::new();
        let mut partial = false;
        for &(pos, logs) in found.iter().take(limit) {
            match self.tx_at(&mut work, tail.as_deref(), pos, None)? {
                Some(Some(mut tx)) => {
                    tx.account_logs = Some(logs);
                    items.push(tx);
                }
                Some(None) => {
                    return Err(internal(format!("the log has no transaction at {pos:?}")));
                }
                None => {
                    partial = true;
                    break;
                }
            }
        }
        let next = (more || partial)
            .then(|| items.last().map(|t| (t.block, t.tx_index)))
            .flatten()
            .map(|(block, tx)| format!("{block}:{tx}"));
        Ok(Page {
            as_of: AsOf {
                block: self.head(),
                tx: None,
            },
            items,
            next,
            limit,
            limit_clamped: wanted > limit,
            partial,
            covered: plan.covered,
            gaps: plan.gaps,
        })
    }

    /// The user of an address the index does not know: one the open segment registers, else `NotFound` with the
    /// entries waiting under it.
    fn unregistered(
        &self,
        address: Address,
        plan: &Plan,
        tail: Option<&Tail>,
    ) -> Result<u32, ApiError> {
        if let Some(user) = tail.and_then(|t| t.registered.get(&address)) {
            return Ok(*user);
        }
        let waiting = self.index()?.pending(address).map_err(index_error)?.len() as u64
            + tail
                .and_then(|t| t.pending.get(&address))
                .copied()
                .unwrap_or(0);
        // After the count, so that a drop between the registration lookup and the count is caught: the count
        // is of the entries of ranges the index still holds.
        self.still_covered(Table::Acct, plan)?;
        Err(ApiError::NotFound {
            what: format!("account {}: no registration seen", address_text(&address)),
            covered: plan.covered.clone(),
            pending: Some(waiting),
        })
    }

    /// `want` positions of `user` after the cursor in the order asked for, walking the covered pieces from the
    /// newest (or the oldest) and the tail in its place among them.
    fn positions(
        &self,
        user: u32,
        q: &PageQuery,
        (lo, hi): (u64, u64),
        plan: &Plan,
        tail: Option<&Tail>,
        want: usize,
    ) -> Result<Vec<(Pos, u8)>, ApiError> {
        let mut pieces: Vec<(u64, u64, bool)> =
            plan.indexed.iter().map(|r| (r.0, r.1, false)).collect();
        pieces.extend(plan.tail.map(|r| (r.0, r.1, true)));
        pieces.sort_unstable();
        if q.newest_first {
            pieces.reverse();
        }
        let mut out: Vec<(Pos, u8)> = Vec::new();
        for (from, to, is_tail) in pieces {
            let Some((from, to)) = asked((from, to), (lo, hi), q) else {
                continue;
            };
            if out.len() == want {
                break;
            }
            let room = want - out.len();
            if is_tail {
                if let Some(tail) = tail {
                    out.extend(from_tail(tail, user, (from, to), q, room));
                }
            } else {
                let got = self
                    .index()?
                    .account_txs_in(user, from, to, q.cursor, q.newest_first, room)
                    .map_err(index_error)?;
                out.extend(got);
            }
        }
        Ok(out)
    }

    /// One transaction by its hash, all 32 bytes compared in the log.
    ///
    /// # Errors
    /// [`ApiError::NotFound`] carrying the ranges an absence is proven for; `Timeout` or `Internal`.
    pub fn tx(&self, hash: B256) -> Result<TxOut, ApiError> {
        let mut work = Work::new(&self.shared, usize::MAX);
        let plan = self.plan(Table::Txh)?;
        let candidates = self.index()?.tx_candidates(hash).map_err(index_error)?;
        for pos in candidates {
            let block = u64::from(pos.block);
            // Only where the plan says the table is answering: a position beyond it is not yet readable.
            if !plan.indexed.iter().any(|r| r.0 <= block && block <= r.1) {
                continue;
            }
            // An indexed position lies in a sealed segment: the open segment is read only if they all miss.
            if let Some(Some(tx)) = self.tx_at(&mut work, None, pos, Some(hash))? {
                return Ok(tx);
            }
        }
        let tail = self.tail(&plan, &mut work)?;
        if let Some(pos) = tail.as_deref().and_then(|t| t.by_hash.get(&hash)).copied()
            && let Some(Some(tx)) = self.tx_at(&mut work, tail.as_deref(), pos, Some(hash))?
        {
            return Ok(tx);
        }
        self.still_covered(Table::Txh, &plan)?;
        Err(ApiError::NotFound {
            what: format!("transaction {hash:#x}"),
            covered: plan.covered,
            pending: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::{sync::mpsc, time::Duration};

    use super::*;

    /// Opening the index again replays the writer's log, which takes as long as the log is big, and a request that
    /// needs the index waits for a lock held meanwhile: the open is made while a request is answered, and the
    /// lock is taken to put the new reader in place only.
    #[test]
    fn a_request_is_answered_while_the_index_is_opened_again() {
        let dir = tempfile::tempdir().expect("tempdir");
        let _writer = Index::open(dir.path()).expect("writer");
        let index = RwLock::new(Index::open_read_only(dir.path()).expect("reader"));
        let (began, started) = mpsc::channel();
        let (finish, finishing) = mpsc::channel::<()>();
        let (answer, answered) = mpsc::channel();
        let (index, path) = (&index, dir.path());
        std::thread::scope(|scope| {
            let reopen = scope.spawn(move || {
                catch_up(index, |_| {
                    began.send(()).expect("announce");
                    finishing.recv().expect("finish");
                    Ok(Some(Index::open_read_only(path)?))
                })
            });
            started.recv().expect("the open began");
            scope.spawn(move || {
                let coverage = index.read().expect("lock").coverage(Table::Acct);
                answer.send(coverage.is_ok()).expect("answer");
            });
            let waited = answered.recv_timeout(Duration::from_secs(10));
            finish.send(()).expect("let the open end");
            assert_eq!(waited, Ok(true), "the request waited for the open");
            reopen.join().expect("thread").expect("catch up");
        });
    }

    /// A request reads the index through one guard, across several reads, and what the guard sees must not change
    /// under it: a reader is caught up in place, which replays what the builder wrote since, under the write lock.
    #[test]
    fn a_reader_a_request_holds_is_not_caught_up_meanwhile() {
        let dir = tempfile::tempdir().expect("tempdir");
        let writer = Index::open(dir.path()).expect("writer");
        let index = RwLock::new(Index::open_read_only(dir.path()).expect("reader"));
        writer
            .write(writer.batch(), &[(Table::Acct, 0, 9)])
            .expect("write");
        let (done, finished) = mpsc::channel();
        let held = index.read().expect("lock");
        std::thread::scope(|scope| {
            scope.spawn(|| done.send(catch_up(&index, Index::reopened)).expect("done"));
            // 300 ms is time enough for a catch-up that does not wait for the guard.
            let early = finished.recv_timeout(Duration::from_millis(300));
            let seen = held.coverage(Table::Acct).expect("coverage");
            drop(held);
            let late = finished.recv_timeout(Duration::from_secs(10));
            assert!(early.is_err(), "the catch-up ran beside the guard");
            assert!(seen.is_empty(), "the guard saw {seen:?}");
            assert!(late.expect("the catch-up ends with the guard").is_ok());
        });
        let caught_up = index.read().expect("lock").coverage(Table::Acct);
        assert_eq!(caught_up.expect("coverage"), [(0, 9)]);
    }
}
