//! Proves the reducer against mainnet one transaction at a time.
//!
//! For one transaction the node gives the storage it read before running (its pre-state) and the storage it
//! wrote. The reducer is seeded from the pre-state with exactly the positions, balances and markets the
//! transaction's events name, the events are applied in log order, and every seeded field is compared with
//! what the transaction left in storage. No bootstrap and no local EVM are needed, and each transaction is an
//! independent test.
//!
//! A field the reducer needs but the transaction never touched is an error, not a zero: the contract computed
//! its result without that slot, so the reducer should not need it either.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    io::Write,
    path::PathBuf,
};

use alloy::{
    primitives::{Address, B256, Log, U256},
    providers::{Provider, RootProvider},
};
use eyre::{WrapErr, eyre};
use futures_util::{StreamExt, stream};
use rise_source::TxLogs;
use risex_abi::{DecodeError, Event, RisexEventsEvents as Ev, decode};
use risex_config::load_tokens;
use risex_state::{
    book::Book,
    gaps::GapBook,
    ids::{RestingOrderId, WideOrderId},
    oracle::Oracle,
    position::MarginMode,
    reduce::{Inexact, ReduceError},
    state::Contracts,
};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::{
    collect::{Account, PrestateDiff, SlotRow, class_of, receipt_logs},
    ctx::{ChainArgs, VerifyCtx},
    locate::extract,
};

mod limits;
pub(crate) mod seed;

use self::seed::{Entities, Scope, Seeder, seed};

/// Storage as one transaction saw it before running: every slot it read or wrote, by contract. This is the
/// node's `prestateTracer` output without `diffMode`.
#[derive(Debug, Default, Deserialize)]
#[serde(transparent)]
pub struct PreState {
    accounts: BTreeMap<Address, Account>,
}

impl PreState {
    /// The word at `slot` before the transaction. `None` when the transaction never touched the slot.
    pub fn word(&self, contract: &Address, slot: U256) -> Option<U256> {
        self.accounts.get(contract)?.storage.get(&slot).copied()
    }
}

/// One in-scope value that the reducer and the chain disagree on.
#[derive(Debug, Serialize)]
pub struct Mismatch {
    /// The transaction.
    pub tx: B256,
    /// The field, `position.quoteAmount` for example.
    pub field: String,
    /// Which instance of it: `market 2 user 0x883`.
    pub key: String,
    /// What the transaction left in storage.
    pub expected: String,
    /// What the reducer computed.
    pub got: String,
}

/// The outcome of verifying one transaction.
#[derive(Debug, Default, Serialize)]
pub struct TxVerdict {
    /// The transaction.
    pub tx: B256,
    /// Its event class, as in the attribution rows.
    pub class: String,
    /// In-scope values compared with storage.
    pub compared: u32,
    /// How many of the compared values the transaction changed. The rest (market config, a leverage no event
    /// in the transaction sets) only show that the reducer left alone what the chain left alone.
    pub changed: u32,
    /// Values that differ.
    pub mismatches: Vec<Mismatch>,
    /// Positions the reducer reported as not exact, `TakerFlip market 2 user 0x883`. Their affected fields are
    /// left out of the comparison.
    pub inexact: Vec<String>,
    /// Taker placements the contract settled in slices, with the position size before and after:
    /// `market 2 user 0x883 size -5 -> 3`. With an order book they are settled exactly and compared.
    #[serde(default)]
    pub sliced: Vec<String>,
    /// Slots of state the reducer holds that the transaction wrote but no check covered: a write to an entity
    /// none of its handled events names. Only filled when the caller supplies the written slots.
    pub uncovered: Vec<String>,
    /// A reducer error, or a slot the reducer needed that the transaction never touched.
    pub error: Option<String>,
    /// `OracleData` logs of the oracle that were compared with the mirrored mark: those of a market the
    /// mirror holds seeded.
    #[serde(default)]
    pub oracle_checkpoints: u32,
    /// `OracleData` logs of a market the mirror does not hold seeded: nothing was compared.
    #[serde(default)]
    pub oracle_checkpoints_ignored: u32,
    /// Checkpoints the mirrored mark failed. The transaction's other events are still applied.
    #[serde(default)]
    pub mark_errors: Vec<String>,
    /// Resting placements, each of which writes the owner's resting gaps.
    #[serde(default)]
    pub gap_writes: u32,
    /// Those whose gap the reducer could not compute (`RestingGap`).
    #[serde(default)]
    pub gap_writes_inexact: u32,
    /// Those whose computed gap was compared with the storage the transaction left.
    #[serde(default)]
    pub gap_writes_compared: u32,
    /// Maker chunks of Isolated positions settled with a known gap, so with their credit.
    #[serde(default)]
    pub credited_chunks: u32,
}

/// The counts of transactions that decide the `verify` command's exit code.
#[derive(Debug, Default, Clone, Copy)]
pub struct VerifyTotals {
    /// Transactions verified.
    pub txs: u32,
    /// Settled-state values compared with storage, over all transactions.
    pub compared: u64,
    /// Transactions with a value that differs from storage.
    pub mismatching: u32,
    /// Transactions with a reducer error or a missing slot.
    pub errors: u32,
    /// Transactions with a write no check covered.
    pub uncovered: u32,
}

impl VerifyTotals {
    /// Whether the command exits non-zero.
    pub const fn failed(&self) -> bool {
        // Nothing verified or nothing compared is not a pass.
        self.txs == 0
            || self.compared == 0
            || self.mismatching != 0
            || self.errors != 0
            || self.uncovered != 0
    }
}

/// What replay carries from one transaction to the next: everything the reducer holds that a
/// transaction's own pre-state does not give.
#[derive(Debug, Default)]
pub struct Carried {
    /// The order-book mirrors, by market.
    pub books: BTreeMap<u16, Book>,
    /// The oracle inputs of the mark.
    pub oracle: Oracle,
    /// The resting gaps.
    pub gaps: GapBook,
}

/// The word a transaction left at `slot`. The diff shows a slot set from zero only under `post` and a slot
/// cleared to zero only under `pre`; a slot it does not list kept its pre-state value.
fn word_after(contract: &Address, slot: U256, pre: U256, diff: &PrestateDiff) -> U256 {
    let side = |accounts: &BTreeMap<Address, Account>| {
        accounts
            .get(contract)
            .and_then(|a| a.storage.get(&slot).copied())
    };
    match (side(&diff.post), side(&diff.pre)) {
        (Some(word), _) => word,
        (None, Some(_)) => U256::ZERO,
        (None, None) => pre,
    }
}

/// The kinds of order-book event the reducer acts on; counted in arrays indexed by `kind as usize`.
#[derive(Debug, Clone, Copy)]
pub(crate) enum BookEvent {
    /// A taker level.
    TakeLevel,
    /// A maker chunk.
    MakerChunk,
    /// A resting placement.
    Rest,
    /// The cancel of a resting order.
    Cancel,
    /// A reduce-only adjustment.
    ReduceOnly,
    /// A settlement call.
    Settlement,
}

impl BookEvent {
    /// How many kinds there are.
    pub(crate) const COUNT: usize = 6;
}

/// The market of an order-book event the reducer would act on, and its kind.
pub(crate) fn book_event(
    c: &Contracts,
    emitter: &Address,
    event: &Event,
) -> Option<(u16, BookEvent)> {
    let Event::Risex(event) = event else {
        return None;
    };
    let from_book =
        |protocol: &Address| *emitter == c.orders_manager && *protocol == c.perps_manager;
    let resting = |id: u64| WideOrderId(id).is_resting();
    match event {
        Ev::OnTakeLevel_1(e) if *emitter == c.perps_manager => {
            Some((e.marketId, BookEvent::TakeLevel))
        }
        Ev::OnSettleMakerChunk_1(e) if *emitter == c.perps_manager => {
            Some((e.marketId, BookEvent::MakerChunk))
        }
        Ev::PlaceOrder(e) if from_book(&e.protocol) && resting(e.orderId.to()) => {
            Some((e.marketId, BookEvent::Rest))
        }
        Ev::CancelOrder(e) if from_book(&e.protocol) && resting(e.orderId.to()) => {
            Some((e.marketId, BookEvent::Cancel))
        }
        Ev::ReduceOnlyOrderAdjusted(e) if from_book(&e.protocol) => {
            Some((e.marketId, BookEvent::ReduceOnly))
        }
        Ev::SettlementProgressed(e) if from_book(&e.protocol) => {
            Some((e.marketId, BookEvent::Settlement))
        }
        _ => None,
    }
}

/// Whether the transaction has an event that names settled state to seed. One that has none can be applied
/// with an empty pre-state: nothing is read and nothing is compared.
pub fn names_settled_state(logs: &[Log], ctx: &VerifyCtx<'_>) -> bool {
    let events: Vec<(Address, Event)> = logs
        .iter()
        .filter_map(|log| Some((log.address, decode(log).ok()?)))
        .collect();
    let e = Entities::collect(&ctx.contracts, &events);
    !(e.markets.is_empty()
        && e.funding.is_empty()
        && e.positions.is_empty()
        && e.positions_by_account.is_empty()
        && e.balances.is_empty()
        && e.fee_receivers.is_empty()
        && e.accounts.is_empty()
        && e.registered.is_empty()
        && e.market_tiers.is_empty()
        && e.relayer_tiers.is_empty()
        && e.default_fees == (false, false))
}

/// Seeds a `State` from `pre` with exactly the entities `logs` name, applies the logs, and compares with
/// `post`.
///
/// `carried` is moved into the seeded state before the events are applied and taken back afterwards, also
/// when the verdict is an error. A book the reducer dropped after an error is then missing from it.
/// `timestamp` is the block's: the mark is computed for it.
///
/// Resting gaps the pre-state holds are the chain's value at the start of the transaction. Where the
/// carried mirror holds another value, that is a mismatch, and the transaction is verified from the
/// chain's value; where it holds none, the chain's value seeds it.
///
/// A failed `OracleData` checkpoint does not stop the transaction: it is recorded and the remaining events
/// are applied, so one wrong mark is one finding.
#[allow(clippy::too_many_arguments)]
#[expect(
    clippy::too_many_lines,
    reason = "long before the limit was set; splitting it is left for a later change (docs/audit/2026-11-refactor.md)"
)]
pub fn verify_tx(
    tx: B256,
    class: &str,
    logs: &[Log],
    pre: &PreState,
    post: &PrestateDiff,
    written: &[SlotRow],
    ctx: &VerifyCtx<'_>,
    carried: &mut Carried,
    timestamp: u64,
) -> TxVerdict {
    let mut verdict = TxVerdict {
        tx,
        class: class.to_owned(),
        ..TxVerdict::default()
    };
    // A log that does not decode is not one of ours; `State::apply` checks the emitter of those that do.
    let events: Vec<(Address, Event)> = logs
        .iter()
        .filter_map(|log| Some((log.address, decode(log).ok()?)))
        .collect();

    let mut seeder = Seeder {
        ctx,
        pre,
        checks: Vec::new(),
        missing: Vec::new(),
    };
    let listings = limits::Limits::collect(&ctx.contracts, &events);
    let (mut state, pre_gaps) = seed(&mut seeder, Entities::collect(&ctx.contracts, &events));
    // A transaction that is not applied in full leaves the books it has events for behind the chain: they
    // are dropped, so the caller sees a book failure instead of a mirror that silently skipped events.
    let drop_named = |books: &mut BTreeMap<u16, Book>| {
        for (emitter, event) in &events {
            if let Some((market, _)) = book_event(&ctx.contracts, emitter, event) {
                books.remove(&market);
            }
        }
    };
    // A tracked contract's known event that does not decode is not applied: the transaction is not checked.
    let malformed: Vec<String> = logs
        .iter()
        .filter(|log| ctx.emitters.name(&log.address).is_some())
        .filter_map(|log| decode(log).err())
        .filter(|e| matches!(e, DecodeError::Malformed { .. }))
        .map(|e| e.to_string())
        .collect();
    if !malformed.is_empty() {
        verdict.error = Some(malformed.join("; "));
        drop_named(&mut carried.books);
        return verdict;
    }
    if !seeder.missing.is_empty() {
        verdict.error = Some(seeder.missing.join("; "));
        drop_named(&mut carried.books);
        return verdict;
    }
    let sizes_before = state.clone();
    let held: Vec<u16> = carried.books.keys().copied().collect();
    for (market, book) in std::mem::take(&mut carried.books) {
        state.set_book(market, book);
    }
    *state.oracle_mut() = std::mem::take(&mut carried.oracle);
    *state.gap_book_mut() = std::mem::take(&mut carried.gaps);
    state.begin_block(timestamp);
    for ((market, user), stored) in pre_gaps {
        if let Some(mirrored) = state.gaps(market, user).filter(|gaps| *gaps != stored) {
            verdict.mismatches.push(Mismatch {
                tx,
                field: "restingGaps carried into the transaction".to_owned(),
                key: format!("market {market} user {user:#x}"),
                expected: format!("{stored:?}"),
                got: format!("{mirrored:?}"),
            });
        }
        state.seed_gaps(market, user, stored);
    }

    let mut failed = None;
    for (emitter, event) in &events {
        // Counted here, before the event is applied and whatever happens after it: a checkpoint is a
        // comparison only for a market the mirror holds seeded.
        if let Event::Risex(Ev::OracleData(e)) = event
            && *emitter == ctx.contracts.oracle
        {
            if state.oracle().is_seeded(e.marketId) {
                verdict.oracle_checkpoints += 1;
            } else {
                verdict.oracle_checkpoints_ignored += 1;
            }
        }
        match state.apply(emitter, event) {
            Ok(_) => {}
            Err(e @ ReduceError::MarkCheckpoint { .. }) => verdict.mark_errors.push(e.to_string()),
            Err(e) => {
                failed = Some(e);
                break;
            }
        }
    }
    verdict.sliced = state
        .sliced_placements()
        .iter()
        .map(|&(market, user)| {
            format!(
                "market {market} user {user:#x} size {} -> {}",
                sizes_before.position(market, user).size,
                state.position(market, user).size
            )
        })
        .collect();
    if let Err(e) = state.end_tx() {
        failed.get_or_insert(e);
    }
    // A book the reducer dropped after an error is missing from the map afterwards.
    for market in held {
        if let Some(book) = state.take_book(market) {
            carried.books.insert(market, book);
        }
    }
    if let Some(e) = failed {
        carried.oracle = std::mem::take(state.oracle_mut());
        carried.gaps = std::mem::take(state.gap_book_mut());
        verdict.error = Some(e.to_string());
        drop_named(&mut carried.books);
        return verdict;
    }
    let marked = |market, user, why| state.inexact().contains(&(market, user, why));
    // Accounts whose gaps have a check: the pre-state held their slot.
    let gap_checks: BTreeSet<(u16, u32)> = seeder
        .checks
        .iter()
        .filter_map(|check| match check.scope {
            Scope::Gaps(market, user) => Some((market, user)),
            _ => None,
        })
        .collect();
    for (emitter, event) in &events {
        let Event::Risex(event) = event else { continue };
        let c = &ctx.contracts;
        match event {
            Ev::PlaceOrder(e) if *emitter == c.orders_manager && e.protocol == c.perps_manager => {
                let id = WideOrderId(e.orderId.to());
                if id.is_resting() {
                    let inexact = marked(e.marketId, id.owner(), Inexact::RestingGap);
                    verdict.gap_writes += 1;
                    verdict.gap_writes_inexact += u32::from(inexact);
                    verdict.gap_writes_compared +=
                        u32::from(!inexact && gap_checks.contains(&(e.marketId, id.owner())));
                }
            }
            Ev::OnSettleMakerChunk_1(e) if *emitter == c.perps_manager => {
                let user = RestingOrderId(e.makerOrderId.to()).owner();
                let isolated = state.position(e.marketId, user).margin_mode == MarginMode::Isolated;
                verdict.credited_chunks +=
                    u32::from(isolated && !marked(e.marketId, user, Inexact::IsolatedMakerCredit));
            }
            _ => {}
        }
    }

    verdict.inexact = state
        .inexact()
        .iter()
        .map(|(market, user, why)| format!("{why:?} market {market} user {user:#x}"))
        .collect();
    for check in &seeder.checks {
        if state
            .inexact()
            .iter()
            .any(|&(market, user, why)| check.scope.spoiled_by(market, user, why))
        {
            continue;
        }
        let got = (check.got)(&state);
        let expected = if check.in_pre {
            verdict.compared += 1;
            // `in_pre` means the pre-state has the slot.
            let before = pre.word(&check.contract, check.at.slot).unwrap_or_default();
            let after = extract(
                word_after(&check.contract, check.at.slot, before, post),
                &check.at,
            );
            verdict.changed += u32::from(after != extract(before, &check.at));
            after
        } else {
            // Seeded as zero because the transaction never touched it: the reducer must not have either.
            U256::ZERO
        };
        if got != expected {
            verdict.mismatches.push(Mismatch {
                tx,
                field: check.field.to_owned(),
                key: check.key.clone(),
                expected: if check.in_pre {
                    format!("{expected:#x}")
                } else {
                    "untouched by the transaction".to_owned()
                },
                got: format!("{got:#x}"),
            });
        }
    }

    let (compared, found) = limits::check_listings(&seeder, &listings, post, &state, tx);
    verdict.compared += compared;
    verdict.mismatches.extend(found);

    // The checks only look at what the events name. A write to the same kind of state for anyone else would
    // otherwise pass unseen, so every written in-scope slot must belong to a check.
    let covered: BTreeSet<(&str, U256)> = seeder
        .checks
        .iter()
        .filter_map(|c| Some((ctx.emitters.name(&c.contract)?, c.at.slot)))
        .collect();
    verdict.uncovered = written
        .iter()
        .filter(|row| {
            // A changed slot `collect` could not attribute (a preimage it never saw) is unknown, not out of scope.
            (in_scope(row) || (row.path.is_none() && row.field.is_none() && row.pre != row.post))
                && !covered.contains(&(row.contract.as_str(), row.slot))
        })
        .map(|row| {
            format!(
                "{} slot {:#x} ({}) changed {}",
                row.contract,
                row.slot,
                row.field.as_deref().unwrap_or("?"),
                row.changed.join(",")
            )
        })
        .collect();
    carried.oracle = std::mem::take(state.oracle_mut());
    carried.gaps = std::mem::take(state.gap_book_mut());
    verdict
}

/// Whether a written slot holds state the reducer maintains, going by the field name `collect` attributed to it (`docs/audit/attribution.md`).
fn in_scope(row: &SlotRow) -> bool {
    let changed = |members: &[&str]| row.changed.iter().any(|c| members.contains(&c.as_str()));
    match row.field.as_deref() {
        Some(
            "risex.storage.perps.market.TradingAccount.tradingAccountByMarketId[·][·].position"
            | "risex.storage.perps.market.TradingAccount.tradingAccountByMarketId[·][·].restingGaps"
            | "risex.storage.shared.token.Token.balance[·][·]"
            | "risex.storage.collateral.LimitKeeper.policy"
            // The label does not carry the protocol: a tier of another protocol, which the reducer does
            // not hold, is reported uncovered too.
            | "risex.storage.shared.fee.Fee{·}.feeTiers[·].maker"
            | "risex.storage.shared.fee.Fee{·}.feeTiers[·].taker"
            | "risex.storage.shared.fee.Fee{·}.marketFeeTiers[·].maker"
            | "risex.storage.shared.fee.Fee{·}.marketFeeTiers[·].taker"
            | "risex.storage.shared.fee.Fee{·}.relayerFeeTiers[·].maker"
            | "risex.storage.shared.fee.Fee{·}.relayerFeeTiers[·].taker",
        ) => true,
        Some("risex.storage.shared.fee.Fee{·}") => {
            changed(&["defaultMakerFeeBps", "defaultTakerFeeBps"])
        }
        // The manager's global bucket and the keeper's policy: what a sync and `setPolicy` write. The bucket's
        // available value and last block change with every withdrawal and are not held.
        Some("risex.storage.collateral.Guard.globalBucket") => {
            changed(&["capacity", "refillPerBlock", "enabled"])
        }
        Some("risex.storage.perps.market.PerpsMarket.marketById[·]") => changed(&["openInterest"]),
        Some("risex.storage.perps.market.PerpsMarket.marketById[·].config") => changed(&[
            "quote",
            "maxLeverage",
            "maintenanceMarginFactor",
            "stepSize",
            "stepPrice",
        ]),
        Some("risex.storage.perps.market.CompactFundingRate.marketState[·]") => {
            changed(&["accumulated", "currentFundingRate", "lastUpdatedAt"])
        }
        _ => false,
    }
}

/// Arguments of the `verify` command.
#[derive(Debug, clap::Args)]
pub struct VerifyArgs {
    /// The tracked contracts, the storage files and the node to read from.
    #[command(flatten)]
    pub chain: ChainArgs,
    /// Transactions to verify.
    #[arg(long = "tx")]
    pub txs: Vec<B256>,
    /// A `collect` rows file: every distinct transaction in it is verified too.
    #[arg(long)]
    pub from_rows: Option<PathBuf>,
    /// Output file, one JSON verdict per line.
    #[arg(long)]
    pub out: PathBuf,
}

/// Transactions fetched from the node at once. Each needs three small requests.
const CONCURRENT_FETCHES: usize = 8;

/// A transaction's logs, the timestamp of its block, and its storage before and after.
async fn fetch(
    provider: &RootProvider,
    tx: B256,
) -> eyre::Result<(Vec<Log>, u64, PreState, PrestateDiff)> {
    let (number, logs) = receipt_logs(provider, tx).await?;
    let block = provider
        .get_block_by_number(number.into())
        .await
        .wrap_err_with(|| format!("block {number}"))?
        .ok_or_else(|| eyre!("block {number} of {tx} not found"))?;
    let (pre, diff) = fetch_states(provider, tx).await?;
    Ok((logs, block.header.timestamp, pre, diff))
}

/// The storage a transaction read before running and the storage it wrote.
pub(crate) async fn fetch_states(
    provider: &RootProvider,
    tx: B256,
) -> eyre::Result<(PreState, PrestateDiff)> {
    let pre = provider
        .raw_request(
            "debug_traceTransaction".into(),
            (tx, json!({ "tracer": "prestateTracer" })),
        )
        .await
        .wrap_err_with(|| format!("pre-state of {tx}"))?;
    let diff = provider
        .raw_request(
            "debug_traceTransaction".into(),
            (
                tx,
                json!({ "tracer": "prestateTracer", "tracerConfig": { "diffMode": true } }),
            ),
        )
        .await
        .wrap_err_with(|| format!("storage diff of {tx}"))?;
    Ok((pre, diff))
}

/// Runs the `verify` command. `Ok(false)` when its totals [`VerifyTotals::failed`].
pub async fn run(args: VerifyArgs) -> eyre::Result<bool> {
    let (emitters, roots, layout) = args.chain.load()?;
    let tokens = load_tokens(&args.chain.config)?;
    let ctx = VerifyCtx::new(&roots, &layout, &emitters, &tokens)?;
    let provider = RootProvider::<alloy::network::Ethereum>::new_http(args.chain.rpc.clone());

    // Distinct transactions in first-seen order: the rows file lists one per written slot.
    let mut txs = args.txs.clone();
    let mut written: HashMap<B256, Vec<SlotRow>> = HashMap::new();
    if let Some(path) = &args.from_rows {
        let text = std::fs::read_to_string(path)
            .wrap_err_with(|| format!("reading {}", path.display()))?;
        for line in text.lines() {
            let row: SlotRow = serde_json::from_str(line)
                .wrap_err_with(|| format!("parsing {}", path.display()))?;
            txs.push(row.tx);
            written.entry(row.tx).or_default().push(row);
        }
    }
    let mut seen = BTreeSet::new();
    txs.retain(|tx| seen.insert(*tx));

    let file = std::fs::File::create(&args.out)
        .wrap_err_with(|| format!("creating {}", args.out.display()))?;
    let mut out = std::io::BufWriter::new(file);
    let (mut changed, mut totals) = (0u64, VerifyTotals::default());
    let mut inexact: BTreeMap<String, u32> = BTreeMap::new();
    // `buffered` keeps the verdicts in input order.
    let mut fetched = stream::iter(&txs)
        .map(|tx| async { (*tx, fetch(&provider, *tx).await) })
        .buffered(CONCURRENT_FETCHES);
    while let Some((tx, result)) = fetched.next().await {
        let (logs, timestamp, pre, diff) = result?;
        let class = class_of(
            &TxLogs {
                tx_index: 0,
                tx_hash: tx,
                from: Default::default(),
                first_log_index: 0,
                logs: logs.clone(),
            },
            ctx.emitters,
        );
        let rows = written.get(&tx).map_or(&[][..], Vec::as_slice);
        // Nothing carried: this command verifies settled state alone, each transaction on its own.
        let verdict = verify_tx(
            tx,
            &class,
            &logs,
            &pre,
            &diff,
            rows,
            &ctx,
            &mut Carried::default(),
            timestamp,
        );
        totals.txs += 1;
        totals.compared += u64::from(verdict.compared);
        changed += u64::from(verdict.changed);
        totals.uncovered += u32::from(!verdict.uncovered.is_empty());
        totals.mismatching += u32::from(!verdict.mismatches.is_empty());
        totals.errors += u32::from(verdict.error.is_some());
        // One transaction counts once per reason, however many positions it left inexact.
        let reasons: BTreeSet<&str> = verdict
            .inexact
            .iter()
            .filter_map(|why| why.split(' ').next())
            .collect();
        for reason in reasons {
            *inexact.entry(reason.to_owned()).or_default() += 1;
        }
        serde_json::to_writer(&mut out, &verdict)?;
        out.write_all(b"\n")?;
    }
    out.flush()?;
    // The uncovered-write check needs the written slots: only `--from-rows` brings them.
    let uncovered = if args.from_rows.is_some() {
        totals.uncovered.to_string()
    } else {
        "n/a".to_owned()
    };
    println!(
        "transactions {} compared {} changed {changed} mismatching {} errors {} uncovered {uncovered} inexact {inexact:?}",
        txs.len(),
        totals.compared,
        totals.mismatching,
        totals.errors,
    );
    Ok(!totals.failed())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::path::Path;

    use risex_config::Emitters;
    use risex_state::position::Position;

    use super::*;
    use crate::{
        bootstrap::{BootstrapCtx, import_state},
        ctx::{ACCOUNT_REGISTRY, PERPS_MARKET, TRADING_ACCOUNT, key},
        import::{ImportCtx, MapStorage},
        layout::Layout,
        locate::{Step, locate},
        resolve::Roots,
    };

    const MANIFEST: &str = env!("CARGO_MANIFEST_DIR");

    /// The verifier's seeder and the bootstrap read a position through one decoder: the same two words
    /// give the same position either way.
    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "long before the limit was set; splitting it is left for a later change (docs/audit/2026-11-refactor.md)"
    )]
    fn seeder_and_import_decode_a_position_identically() {
        let roots = Roots::load(Path::new(&format!("{MANIFEST}/../../audit/roots.toml"))).unwrap();
        let layout = Layout::load(Path::new(&format!(
            "{MANIFEST}/../../audit/layout/layout.json"
        )))
        .unwrap();
        let emitters =
            Emitters::load(Path::new(&format!("{MANIFEST}/../../config/mainnet.toml"))).unwrap();
        let tokens = HashMap::new();
        let ctx = VerifyCtx::new(&roots, &layout, &emitters, &tokens).unwrap();
        let c = ctx.contracts;
        let slot = |namespace: &str, path: &[Step<'_>]| {
            locate(&roots, &layout, namespace, path).unwrap().slot
        };
        let position = |name| {
            [
                Step::Member("tradingAccountByMarketId"),
                key(1),
                key(1),
                Step::Member("position"),
                Step::Member(name),
            ]
        };
        // Every field non-zero, the signed ones negative.
        let first = (U256::from(400) << 128) | (U256::MAX >> 128);
        let second = (U256::from(12) << 144) | (U256::from(0x0107) << 128) | (U256::MAX >> 128);
        let words = [
            (
                c.perps_manager,
                slot(TRADING_ACCOUNT, &position("size")),
                first,
            ),
            (
                c.perps_manager,
                slot(TRADING_ACCOUNT, &position("leverage")),
                second,
            ),
        ];

        let pre = PreState {
            accounts: BTreeMap::from([(
                c.perps_manager,
                Account {
                    storage: words.iter().map(|(_, slot, word)| (*slot, *word)).collect(),
                },
            )]),
        };
        let mut seeder = Seeder {
            ctx: &ctx,
            pre: &pre,
            checks: Vec::new(),
            missing: Vec::new(),
        };
        let seeded = seeder.position(1, 1, true);
        assert!(seeder.missing.is_empty(), "{:?}", seeder.missing);

        // The least an import needs around the position: one user, one market with a quote token.
        let mut map = MapStorage(words.into_iter().map(|(c, s, w)| ((c, s), w)).collect());
        let mut put = |contract, namespace: &str, path: &[Step<'_>], word: U256| {
            map.0.insert((contract, slot(namespace, path)), word);
        };
        put(
            c.account_registry,
            ACCOUNT_REGISTRY,
            &[Step::Member("s_currentUserId")],
            U256::from(1),
        );
        put(
            c.account_registry,
            ACCOUNT_REGISTRY,
            &[Step::Member("s_packedAddresses"), key(0)],
            U256::MAX,
        );
        put(
            c.oracle,
            "risex.storage.oracles.Perps",
            &[Step::Member("maxMarketId")],
            U256::from(1),
        );
        let quote = [
            Step::Member("marketById"),
            key(1),
            Step::Member("config"),
            Step::Member("quote"),
        ];
        put(c.perps_manager, PERPS_MARKET, &quote, U256::from(1));
        let (state, _) = import_state(
            &mut map,
            &BootstrapCtx {
                import: ImportCtx {
                    roots: &roots,
                    layout: &layout,
                    orders_manager: c.orders_manager,
                    perps_manager: c.perps_manager,
                    account_registry: c.account_registry,
                },
                contracts: c,
                tokens: &[],
                balance_slots: &[],
                relayers: &[],
            },
        )
        .unwrap();

        assert_eq!(state.position(1, 1), seeded);
        assert_eq!(
            seeded,
            Position {
                size: -1,
                quote: 400,
                last_funding: -1,
                leverage: 7,
                margin_mode: MarginMode::Isolated,
                isolated_balance: 12,
            }
        );
    }
}
