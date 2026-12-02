use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::PathBuf,
};

use alloy::primitives::{Address, B256, U256};
use eyre::{WrapErr, ensure};
use rise_order::{Apply, tx_logs};
use rise_source::shred::{Frame, RawStorage, ShredRaw};
use risex_abi::{Event, decode};
use risex_config::Emitters;
use risex_dapp::{Exact, Risex, shred_words};
use risex_layout::fields::Slots;
use risex_state::{
    reduce::Inexact,
    state::{Contracts, State},
};
use serde::{Deserialize, Serialize};

use crate::{
    ctx::{TRADING_ACCOUNT, is_finding, key},
    verify::seed::{Entities, position_members},
};
use risex_layout::layout::Layout;
use risex_layout::locate::{Location, Step, extract, locate};
use risex_layout::roots::Roots;

use super::FRAMES;

/// Arguments of `shreds check`.
#[derive(Debug, clap::Args)]
pub struct CheckArgs {
    /// Config file listing the tracked contracts.
    #[arg(long)]
    pub config: PathBuf,
    /// Storage roots file (`audit/roots.toml`).
    #[arg(long)]
    pub roots: PathBuf,
    /// Storage layout file (`audit/layout/layout.json`).
    #[arg(long)]
    pub layout: PathBuf,
    /// The snapshot to start from, as of the block before the first recorded block.
    #[arg(long)]
    pub snapshot: PathBuf,
    /// Directory `record` wrote.
    #[arg(long)]
    pub frames: PathBuf,
    /// Directory for `report.json` and `diff.jsonl`.
    #[arg(long)]
    pub out: PathBuf,
    /// Settle the marks the reducer raises from each shred's own words, as `shred-indexer run --layout` does.
    #[arg(long)]
    pub patch: bool,
    /// Write the state at the end of the last block the recording holds whole as a snapshot: the block before
    /// the last shred's, which may be cut short. Refused when the recording holds none; not written, with a line
    /// on stderr, when the check stops before the last block (its report says why). The frames carry no block hash:
    /// give it with `--out-hash` to compare the snapshot with an import (zero otherwise).
    #[arg(long)]
    pub out_snapshot: Option<PathBuf>,
    /// The hash of the block `--out-snapshot` is of: the one before the last shred's.
    #[arg(long, requires = "out_snapshot")]
    pub out_hash: Option<B256>,
}

/// One storage member of a field the reducer holds: where it lives and what the reducer says it is.
struct Member {
    label: &'static str,
    contract: Address,
    at: Location,
    /// `None` when the reducer does not know the value (resting gaps of an account it never learned).
    value: Option<U256>,
}

/// A group of members the reducer writes together.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, PartialOrd, Ord)]
enum Field {
    Position(u16, u32),
    Gaps(u16, u32),
    Balance(Address, u32),
    OpenInterest(u16),
}

impl Field {
    const fn name(self) -> &'static str {
        match self {
            Self::Position(..) => "position",
            Self::Gaps(..) => "restingGaps",
            Self::Balance(..) => "balance",
            Self::OpenInterest(_) => "openInterest",
        }
    }

    /// Whether one of `marks` says the reducer is not exact about this field.
    fn marked(self, marks: &[(u16, u32, Inexact)]) -> bool {
        marks.iter().any(|&(market, user, _)| match self {
            Self::Position(m, u) | Self::Gaps(m, u) => (m, u) == (market, user),
            Self::Balance(_, u) => u == user,
            Self::OpenInterest(m) => m == market,
        })
    }
}

/// The words a shred lists, by tracked contract and slot.
type Listed = BTreeMap<Address, HashMap<U256, U256>>;

/// What the reducer held for each member before a shred.
type Before = HashMap<(Field, &'static str), Option<U256>>;

/// One row of `diff.jsonl`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffRow {
    /// Block of the shred.
    pub block: u64,
    /// Index of the shred in its block.
    pub shred: u32,
    /// `different`: the shred lists the slot and the word is not the reducer's value. `unlisted`: the
    /// reducer changed the field and the shred does not list its slot.
    pub kind: String,
    /// The field: position, restingGaps, balance or openInterest.
    pub field: String,
    /// The storage member of the field.
    pub member: String,
    /// The field with its market, user or token.
    pub key: String,
    /// The storage slot.
    pub slot: U256,
    /// The word's value for the member, when the shred lists the slot.
    pub expected: Option<U256>,
    /// The reducer's value.
    pub got: Option<U256>,
    /// The reducer reports this account's field as not exact.
    pub marked: bool,
}

/// What `check` found.
#[derive(Debug, Default, Serialize)]
pub struct CheckReport {
    /// Shreds applied.
    pub shreds: u64,
    /// Transactions applied, those without logs included.
    pub txs: u64,
    /// Reducer errors while applying.
    pub errors: u64,
    /// Members whose slot the shred lists, compared with the reducer's value.
    pub fields_compared: u64,
    /// The same, by member.
    pub compared_by_member: BTreeMap<String, u64>,
    /// Of those, the ones that differ.
    pub fields_different: u64,
    /// Members the reducer changed and the shred does not list.
    pub fields_unlisted_changed: u64,
    /// Both counts, for the members of an account the reducer marked.
    pub rows_marked: u64,
    /// Members the reducer does not know, not compared.
    pub fields_unknown: u64,
    /// Members the layout cannot place.
    pub fields_unlocated: u64,
    /// Lines of the recording that are not JSON, a cut-short last line excepted: frames that were not checked.
    pub unparsed: u64,
    /// Logs of a contract of ours that did not decode.
    pub undecodable: u64,
    /// Slots listed by the shreds, by contract.
    pub slots_listed: BTreeMap<String, u64>,
    /// Slots of the perps or collateral manager that no compared field reaches.
    pub slots_not_attributed: u64,
    /// Inexact marks the reducer raised, by kind.
    pub marks: BTreeMap<String, u64>,
    /// In the patch mode: marks settled from the shreds' words, and marks left.
    pub exact_patched: u64,
    /// See `exact_patched`.
    pub exact_unpatched: u64,
    /// Of the settled, the gaps restored from what the state held before the mark: no word was listed.
    pub exact_from_prior: u64,
    /// Why the run ended before the frames did, if it did.
    pub stopped: Option<String>,
}

impl CheckReport {
    /// Whether the command exits non-zero: a difference, or anything that left part of the recording unchecked.
    pub const fn failed(&self) -> bool {
        self.fields_different != 0
            || self.fields_unlisted_changed != 0
            || self.errors != 0
            || self.undecodable != 0
            || self.unparsed != 0
            || self.fields_unlocated != 0
            || self.stopped.is_some()
            || self.fields_compared == 0
    }
}

/// The shreds applied to one state, and the comparison after each.
#[derive(Debug)]
pub(crate) struct Checker<'a> {
    /// The state, behind the indexer's own reducer: the marks it raises are the live run's.
    reducer: Risex,
    /// Settles the marks of each shred from its words, in the patch mode.
    exact: Option<Exact>,
    contracts: Contracts,
    roots: &'a Roots,
    layout: &'a Layout,
    emitters: &'a Emitters,
    last: Option<(u64, u32)>,
    /// The block whose first shred takes a copy of the state, if any: the recording's last.
    cut: Option<u64>,
    /// That copy, the state at the end of the block before `cut`, with its block and time.
    before_cut: Option<(State, u64, u64)>,
    /// The block of the last shred, and the transactions it has had so far.
    block: u64,
    tx_index: u32,
    /// The block time of the last shred.
    timestamp: u64,
    report: CheckReport,
    diffs: Vec<DiffRow>,
}

impl<'a> Checker<'a> {
    /// A checker that continues from `state`, as of `block`.
    pub(crate) fn new(
        state: State,
        block: u64,
        roots: &'a Roots,
        layout: &'a Layout,
        emitters: &'a Emitters,
    ) -> Self {
        let contracts = state.contracts();
        let mut reducer = Risex::new(state);
        reducer.last_block = block;
        Self {
            reducer,
            exact: None,
            contracts,
            roots,
            layout,
            emitters,
            last: Some((block, u32::MAX)),
            cut: None,
            before_cut: None,
            block,
            tx_index: 0,
            timestamp: 0,
            report: CheckReport::default(),
            diffs: Vec::new(),
        }
    }

    /// Settles each shred's marks from its words, as the live run does (`risex_dapp::Exact`).
    #[must_use]
    pub(crate) fn with_exact(mut self, exact: Exact) -> Self {
        self.reducer.state.report_forgotten(true);
        self.exact = Some(exact);
        self
    }

    /// Keeps the state as it stands when the first shred of `block` arrives, once: the state at the end of the
    /// block before it, which a recording whose last block is `block` holds whole.
    #[must_use]
    pub(crate) const fn with_cut(mut self, block: u64) -> Self {
        self.cut = Some(block);
        self
    }

    /// The copy `with_cut` asked for: the state, and the block and time it is as of. `None` when the checker
    /// has not reached the shred.
    pub(crate) const fn take_cut(&mut self) -> Option<(State, u64, u64)> {
        self.before_cut.take()
    }

    /// The members of `field` as the reducer holds them now.
    fn members(&mut self, field: Field) -> Vec<Member> {
        let (pm, cm) = (
            self.contracts.perps_manager,
            self.contracts.collateral_manager,
        );
        let at = |namespace, path: &[Step<'_>]| locate(self.roots, self.layout, namespace, path);
        let slots = Slots {
            roots: self.roots,
            layout: self.layout,
            perps_manager: pm,
            collateral_manager: cm,
        };
        let mut out = Vec::new();
        let mut put = |label, contract, location: Option<Location>, value| match location {
            Some(at) => out.push(Member {
                label,
                contract,
                at,
                value,
            }),
            None => self.report.fields_unlocated += 1,
        };
        match field {
            Field::Position(market, user) => {
                let p = self.reducer.state.position(market, user);
                let path = |member| {
                    [
                        Step::Member("tradingAccountByMarketId"),
                        key(market.into()),
                        key(user.into()),
                        Step::Member("position"),
                        Step::Member(member),
                    ]
                };
                for (_, member, value) in position_members(&p) {
                    put(member, pm, at(TRADING_ACCOUNT, &path(member)), Some(value));
                }
            }
            Field::Gaps(market, user) => {
                let gaps = self.reducer.state.gaps(market, user);
                for (label, side) in [("restingGaps.bid", "bid"), ("restingGaps.ask", "ask")] {
                    let path = [
                        Step::Member("tradingAccountByMarketId"),
                        key(market.into()),
                        key(user.into()),
                        Step::Member("restingGaps"),
                        Step::Member(side),
                    ];
                    let value = gaps.map(|g| U256::from(if side == "bid" { g.bid } else { g.ask }));
                    put(label, pm, at(TRADING_ACCOUNT, &path), value);
                }
            }
            Field::Balance(token, user) => {
                let value = self.reducer.state.balance(token, user).into_raw();
                put("balance", cm, slots.balance(token, user), Some(value));
            }
            Field::OpenInterest(market) => {
                let value = self
                    .reducer
                    .state
                    .market(market)
                    .map(|m| U256::from(m.open_interest));
                put("openInterest", pm, slots.open_interest(market), value);
            }
        }
        out
    }

    /// The fields the events of a shred name. Accounts named by address are looked up in the registry as it
    /// is now, so a call before the shred sees the accounts known before it.
    fn fields(&self, e: &Entities, tokens: &BTreeSet<Address>) -> BTreeSet<Field> {
        let mut out = BTreeSet::new();
        let mut users = BTreeSet::new();
        let mut positions: BTreeSet<(u16, u32)> = e.positions.keys().copied().collect();
        positions.extend(e.resting.iter().copied());
        for &(market, account) in e.positions_by_account.keys() {
            if let Some(user) = self.reducer.state.user_id(&account) {
                positions.insert((market, user));
            }
        }
        for &(market, user) in &positions {
            out.insert(Field::Position(market, user));
            out.insert(Field::Gaps(market, user));
            out.insert(Field::OpenInterest(market));
            users.insert(user);
        }
        for market in &e.markets {
            out.insert(Field::OpenInterest(*market));
        }
        for account in &e.accounts {
            users.extend(self.reducer.state.user_id(account));
        }
        let mut direct = Vec::new();
        for &(token, account) in &e.balances {
            if let Some(user) = self.reducer.state.user_id(&account) {
                users.insert(user);
                direct.push((token, user));
            }
        }
        for user in users {
            for &token in tokens {
                out.insert(Field::Balance(token, user));
            }
        }
        for (token, user) in direct {
            out.insert(Field::Balance(token, user));
        }
        out
    }

    /// Applies one shred and compares. `Err` when the shred does not follow the last one: the recording is
    /// not a continuous stretch of the chain from there.
    pub(crate) fn shred(&mut self, shred: &ShredRaw<'_>) -> eyre::Result<()> {
        let at = (shred.block_number, shred.shred_idx);
        let last = self.last.expect("set by new");
        if at == last {
            return Ok(());
        }
        let follows = if at.0 == last.0 {
            at.1 == last.1.wrapping_add(1)
        } else {
            at.0 == last.0 + 1 && at.1 == 0
        };
        ensure!(follows, "shred {at:?} does not follow {last:?}");
        if self.cut == Some(at.0) && at.1 == 0 {
            // Still the last shred's block and time: the end of the block before this one.
            self.before_cut = Some((self.reducer.state.clone(), self.block, self.timestamp));
        }
        self.last = Some(at);
        self.report.shreds += 1;

        if at.0 != self.block {
            self.block = at.0;
            self.tx_index = 0;
        }
        let mut txs = Vec::new();
        for tx in &shred.transactions {
            txs.push(tx_logs(tx, self.tx_index));
            self.tx_index += 1;
        }
        // The logs are counted here, not from the reducer's rows: it keeps only the last `ROWS_KEPT` of every
        // emitter's, and the other contracts' events on chain push a finding of ours out of them.
        let mut events: Vec<(Address, Event)> = Vec::new();
        for log in txs.iter().flat_map(|tx| &tx.logs) {
            match decode(log) {
                Ok(event) => events.push((log.address, event)),
                Err(_) => {
                    self.report.undecodable += u64::from(is_finding(
                        &self.contracts,
                        Some(self.emitters),
                        &log.address,
                    ))
                }
            }
        }
        let entities = Entities::collect(&self.contracts, &events);
        let tokens: BTreeSet<Address> = self.reducer.state.balance_tokens().collect();

        // What the reducer held before the shred, for the fields named before it.
        let mut before = Before::new();
        for field in self.fields(&entities, &tokens) {
            for m in self.members(field) {
                before.insert((field, m.label), m.value);
            }
        }

        self.timestamp = shred.block_timestamp;
        for tx in &txs {
            let errors = self.reducer.errors;
            self.reducer.apply(at.0, shred.block_timestamp, tx);
            self.report.errors += self.reducer.errors - errors;
        }
        self.report.txs += txs.len() as u64;
        // The marks still open: this shred's (with `--patch` each shred settles or gives up its own at its end).
        let marks = self.reducer.open.clone();
        // The words are read from the shred's own text, as the live run reads them.
        let text = shred.state_changes.map(|raw| raw.get());
        let storage = text.map(RawStorage::new);
        if let Some(exact) = self.exact.as_mut() {
            match text {
                Some(text) => exact.patch(&mut self.reducer, &shred_words(text, &self.contracts)?),
                // No words: the marks are given up, as the live run does, not settled from an earlier prior.
                None => exact.give_up(&mut self.reducer),
            }
        }
        let listed = self.listed(storage.as_ref())?;

        self.compare(at, &listed, &entities, &tokens, &before, &marks);
        Ok(())
    }

    /// The words the shred lists, for each of the tracked contracts.
    fn listed(&self, storage: Option<&RawStorage>) -> eyre::Result<Listed> {
        let c = &self.contracts;
        let mut listed = Listed::new();
        let Some(storage) = storage else {
            return Ok(listed);
        };
        for contract in crate::ctx::listened(c) {
            listed.insert(contract, storage.words(contract)?);
        }
        Ok(listed)
    }

    /// The fields named, now, against the words the shred lists and the values they had before it.
    fn compare(
        &mut self,
        at: (u64, u32),
        listed: &Listed,
        entities: &Entities,
        tokens: &BTreeSet<Address>,
        before: &Before,
        marks: &[(u16, u32, Inexact)],
    ) {
        let empty = HashMap::new();
        let words = |contract: &Address| listed.get(contract).unwrap_or(&empty);
        for (contract, words) in listed.iter().filter(|(_, words)| !words.is_empty()) {
            let name = self
                .emitters
                .name(contract)
                .map_or_else(|| format!("{contract:#x}"), str::to_owned);
            *self.report.slots_listed.entry(name).or_default() += words.len() as u64;
        }
        let mut reached: BTreeSet<(Address, U256)> = BTreeSet::new();
        for field in self.fields(entities, tokens) {
            let marked = field.marked(marks);
            for m in self.members(field) {
                reached.insert((m.contract, m.at.slot));
                let listed = words(&m.contract)
                    .get(&m.at.slot)
                    .map(|w| extract(*w, &m.at));
                let was = before.get(&(field, m.label));
                let row = |kind: &str| DiffRow {
                    block: at.0,
                    shred: at.1,
                    kind: kind.to_owned(),
                    field: field.name().to_owned(),
                    member: m.label.to_owned(),
                    key: format!("{field:?}"),
                    slot: m.at.slot,
                    expected: listed,
                    got: m.value,
                    marked,
                };
                match (listed, m.value) {
                    (Some(_), None) => self.report.fields_unknown += 1,
                    (Some(word), Some(value)) => {
                        self.report.fields_compared += 1;
                        *self
                            .report
                            .compared_by_member
                            .entry(m.label.to_owned())
                            .or_default() += 1;
                        if word != value {
                            self.report.fields_different += 1;
                            self.report.rows_marked += u64::from(marked);
                            self.diffs.push(row("different"));
                        }
                    }
                    // Not listed: it is fine when the reducer did not change it. A field the reducer had no
                    // value for before the shred (a new account) was zero.
                    (None, value) => {
                        let previous = was.copied().unwrap_or(Some(U256::ZERO));
                        if value.is_some() && value != previous {
                            self.report.fields_unlisted_changed += 1;
                            self.report.rows_marked += u64::from(marked);
                            self.diffs.push(row("unlisted"));
                        }
                    }
                }
            }
        }
        for contract in [
            self.contracts.perps_manager,
            self.contracts.collateral_manager,
        ] {
            self.report.slots_not_attributed += words(&contract)
                .keys()
                .filter(|slot| !reached.contains(&(contract, **slot)))
                .count() as u64;
        }
    }

    /// The report and the rows so far.
    pub(crate) fn finish(mut self) -> (CheckReport, Vec<DiffRow>) {
        self.report.marks = self.reducer.inexact_counts.clone();
        if let Some(exact) = &self.exact {
            self.report.exact_patched = exact.patched;
            self.report.exact_unpatched = exact.unpatched;
            self.report.exact_from_prior = exact.from_prior;
        }
        (self.report, self.diffs)
    }
}

/// Applies the recorded frames of `text` from the shred `first` on. `Ok(false)` when there is no such shred.
/// A line that is not JSON is counted, unless it is the last and has no newline: a recorder stopped mid-write cuts
/// it short. A shred that does not follow the last ends the run, which is recorded in the report.
fn apply_frames(checker: &mut Checker<'_>, text: &str, first: (u64, u32)) -> eyre::Result<bool> {
    // The recorder ends every complete frame with a newline: only a last line without one was cut short.
    let cut_line = (!text.ends_with('\n')).then(|| text.lines().count().saturating_sub(1));
    let mut started = false;
    for (n, line) in text.lines().enumerate() {
        // The frame as the live stream reads it, so the shred and its words are read by the same decoder.
        let shred = match serde_json::from_str::<Frame<ShredRaw<'_>>>(line) {
            Ok(frame) if !frame.error => frame.params.result,
            Ok(_) => continue,
            Err(error) => match serde_json::from_str::<serde_json::Value>(line) {
                Err(_) => {
                    checker.report.unparsed += u64::from(Some(n) != cut_line);
                    continue;
                }
                // The subscription's answer and the like: JSON, and no shred.
                Ok(value) if value.pointer("/params/result").is_none() => continue,
                Ok(_) => {
                    return Err(error)
                        .wrap_err_with(|| format!("line {}: a shred that does not read", n + 1));
                }
            },
        };
        if !started {
            // The first shred applied is the first of the block after the snapshot's.
            if (shred.block_number, shred.shred_idx) != first {
                continue;
            }
            started = true;
        }
        if let Err(error) = checker.shred(&shred) {
            checker.report.stopped = Some(error.to_string());
            break;
        }
    }
    Ok(started)
}

/// The block of the last shred frame of `text`, read as `apply_frames` reads a frame.
fn last_block(text: &str) -> Option<u64> {
    text.lines().rev().find_map(|line| {
        let frame = serde_json::from_str::<Frame<ShredRaw<'_>>>(line).ok()?;
        (!frame.error).then_some(frame.params.result.block_number)
    })
}

/// Runs `shreds check`: the report says what was found; see [`CheckReport::failed`].
pub fn check(args: &CheckArgs) -> eyre::Result<CheckReport> {
    let _lock = args
        .out_snapshot
        .as_deref()
        .map(rise_store::lock_snapshot)
        .transpose()?;
    let emitters = Emitters::load(&args.config)?;
    let (roots, layout) = (Roots::load(&args.roots)?, Layout::load(&args.layout)?);
    let (header, state) = rise_store::read::<risex_state::state::State>(
        &args.snapshot,
        &risex_state::reducer_version(),
    )
    .wrap_err_with(|| format!("reading {}", args.snapshot.display()))?;
    let text = std::fs::read_to_string(args.frames.join(FRAMES))
        .wrap_err_with(|| format!("reading the frames in {}", args.frames.display()))?;
    let contracts = state.contracts();
    let mut checker = Checker::new(state, header.block, &roots, &layout, &emitters);
    if args.patch {
        checker = checker.with_exact(Exact::load(&args.roots, &args.layout, contracts)?);
    }
    if args.out_snapshot.is_some() {
        // The last block may be cut short, so the snapshot is the end of the one before it: the state when its first
        // shred arrives, which is why the last block is found first. The recording holds that block only when the
        // last is after `header.block + 1`; otherwise the one before it is the snapshot's own.
        let last = last_block(&text).filter(|&last| last > header.block + 1);
        let last = last.ok_or_else(|| {
            eyre::eyre!(
                "--out-snapshot: the recording holds no whole block after the snapshot's block {}: it needs the shreds \
                 of two blocks, and the last may be cut short",
                header.block
            )
        })?;
        checker = checker.with_cut(last);
    }
    ensure!(
        apply_frames(&mut checker, &text, (header.block + 1, 0))?,
        "no shred 0 of block {} in the frames",
        header.block + 1
    );
    let cut = checker.take_cut();
    let (report, diffs) = checker.finish();
    std::fs::create_dir_all(&args.out)
        .wrap_err_with(|| format!("creating {}", args.out.display()))?;
    risex_dapp::write_jsonl(&args.out.join("diff.jsonl"), &diffs)?;
    std::fs::write(
        args.out.join("report.json"),
        serde_json::to_string_pretty(&report)?,
    )?;
    if let Some(path) = &args.out_snapshot {
        // Whatever the comparison found: the snapshot is what the shreds produced, to compare with an import. `None`
        // only when the check stopped before the last block, which the report says: no state is the end of a block.
        match cut {
            Some((state, block, timestamp)) => {
                rise_store::write(
                    path,
                    &risex_state::reducer_version(),
                    header.chain_id,
                    block,
                    args.out_hash.unwrap_or_default(),
                    timestamp,
                    &state,
                )?;
            }
            None => eprintln!(
                "shreds check: stopped before the recording's last block: {} was not written",
                path.display()
            ),
        }
    }
    Ok(report)
}

#[cfg(test)]
mod tests;
