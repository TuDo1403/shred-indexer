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
    primitives::{Address, B256, I256, Log, U256},
    providers::{Provider, RootProvider},
};
use eyre::{WrapErr, eyre};
use futures_util::{StreamExt, stream};
use risex_abi::{Event, RisexEventsEvents as Ev, decode};
use risex_indexer::config::{Emitters, load_tokens};
use risex_source::TxLogs;
use risex_state::{
    book::Book,
    gaps::{GapBook, Gaps},
    ids::{RestingOrderId, WideOrderId},
    oracle::Oracle,
    position::{MarginMode, Position},
    reduce::{Inexact, ReduceError},
    state::{Contracts, FeeTier, Funding, Market, State},
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use url::Url;

use crate::{
    collect::{Account, PrestateDiff, SlotRow, class_of, receipt_logs},
    decode::{decode_balance, decode_fee_tier, decode_funding, decode_market, decode_position},
    layout::Layout,
    locate::{Location, Step, extract, locate},
    resolve::Roots,
};

const TRADING_ACCOUNT: &str = "risex.storage.perps.market.TradingAccount";
const PERPS_MARKET: &str = "risex.storage.perps.market.PerpsMarket";
const FUNDING_RATE: &str = "risex.storage.perps.market.CompactFundingRate";
const TOKEN: &str = "risex.storage.shared.token.Token";
const ACCOUNT_REGISTRY: &str = "risex.storage.shared.account.AccountRegistry";
const FEE: &str = "risex.storage.shared.fee.Fee";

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
        self.mismatching != 0 || self.errors != 0 || self.uncovered != 0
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

/// The fixed inputs of verification.
#[derive(Debug, Clone, Copy)]
pub struct VerifyCtx<'a> {
    pub(crate) roots: &'a Roots,
    pub(crate) layout: &'a Layout,
    pub(crate) emitters: &'a Emitters,
    pub(crate) contracts: Contracts,
    tokens: &'a HashMap<Address, u8>,
}

impl<'a> VerifyCtx<'a> {
    /// Fails when the config does not name one of the six contracts the reducer listens to.
    pub fn new(
        roots: &'a Roots,
        layout: &'a Layout,
        emitters: &'a Emitters,
        tokens: &'a HashMap<Address, u8>,
    ) -> eyre::Result<Self> {
        let address = |name: &str| {
            emitters
                .address(name)
                .ok_or_else(|| eyre!("config has no `{name}` emitter"))
        };
        let contracts = Contracts {
            perps_manager: address("perps_manager")?,
            orders_manager: address("orders_manager")?,
            collateral_manager: address("collateral_manager")?,
            fee_manager: address("fee_manager")?,
            funding: address("funding")?,
            account_registry: address("account_registry")?,
            oracle: address("oracle")?,
            stork: address("stork")?,
        };
        Ok(Self {
            roots,
            layout,
            emitters,
            contracts,
            tokens,
        })
    }
}

/// Which part of the state a compared field belongs to, so the fields a reported inexactness makes
/// meaningless can be left out.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Scope {
    /// A position field other than the isolated balance.
    Position(u16, u32),
    /// A position's isolated margin balance.
    Isolated(u16, u32),
    /// An account's resting gaps in a market.
    Gaps(u16, u32),
    /// A user's collateral balance.
    Balance(u32),
    /// A market's open interest.
    OpenInterest(u16),
    /// Nothing an inexact position affects.
    Other,
}

impl Scope {
    /// Whether an inexact position `(market, user)` makes a field of this scope incomparable.
    fn spoiled_by(self, market: u16, user: u32, why: Inexact) -> bool {
        match (why, self) {
            // The placement was not applied at all: the position, the realized profit and the open interest
            // are all stale.
            (Inexact::TakerFlip, Self::Position(m, u) | Self::Isolated(m, u)) => {
                (m, u) == (market, user)
            }
            (Inexact::TakerFlip, Self::Balance(u)) => u == user,
            (Inexact::TakerFlip, Self::OpenInterest(m)) => m == market,
            // Only the margin earmark lacks its credit; a gap write that was not computed leaves the mirror
            // with no gaps to compare.
            (Inexact::IsolatedMakerCredit, Self::Isolated(m, u))
            | (Inexact::RestingGap, Self::Gaps(m, u)) => (m, u) == (market, user),
            _ => false,
        }
    }
}

/// One seeded field: where it lives, and how to read it back out of the reducer in storage encoding.
struct Check {
    field: &'static str,
    key: String,
    scope: Scope,
    contract: Address,
    at: Location,
    /// False when the transaction never touched the slot: the field was seeded as zero and the reducer must
    /// leave it alone.
    in_pre: bool,
    got: Box<dyn Fn(&State) -> U256>,
}

/// Reads one field of a stored struct back out of the reducer, in storage encoding.
type Got<T> = fn(&T) -> U256;

/// Reads fields out of the pre-state, remembering each one for the comparison.
struct Seeder<'a> {
    ctx: &'a VerifyCtx<'a>,
    pre: &'a PreState,
    checks: Vec<Check>,
    /// Required fields the pre-state lacks.
    missing: Vec<String>,
}

fn key_word(n: u32) -> B256 {
    B256::from(U256::from(n))
}

fn key_of(n: u32) -> Step<'static> {
    Step::Key(key_word(n))
}

/// A signed storage member of `bytes` bytes as `i128`.
pub(crate) fn signed(raw: U256, bytes: u32) -> i128 {
    let unused = 128 - 8 * bytes;
    ((raw.to::<u128>() << unused) as i128) >> unused
}

/// An `i128` as the storage encoding of a signed member of `bytes` bytes.
fn unsigned(value: i128, bytes: u32) -> U256 {
    U256::from((value as u128) & (u128::MAX >> (128 - 8 * bytes)))
}

impl Seeder<'_> {
    /// Locates one field, reads it from the pre-state and registers it for comparison. A field the pre-state
    /// lacks reads as zero; when `required`, that is also recorded as an error.
    #[allow(clippy::too_many_arguments)]
    fn field(
        &mut self,
        field: &'static str,
        key: &str,
        scope: Scope,
        contract: Address,
        namespace: &str,
        path: &[Step<'_>],
        required: bool,
        got: impl Fn(&State) -> U256 + 'static,
    ) -> U256 {
        let Some(at) = locate(self.ctx.roots, self.ctx.layout, namespace, path) else {
            self.missing
                .push(format!("{field} has no location in the storage layout"));
            return U256::ZERO;
        };
        let word = self.pre.word(&contract, at.slot);
        if word.is_none() && required {
            self.missing
                .push(format!("needed {field} of {key}, not in the pre-state"));
        }
        self.checks.push(Check {
            field,
            key: key.to_owned(),
            scope,
            contract,
            at,
            in_pre: word.is_some(),
            got: Box::new(got),
        });
        word.map_or(U256::ZERO, |w| extract(w, &at))
    }

    /// The pre-state word holding the member at `path`. Zero when the pre-state lacks it or the layout has
    /// no such member: `field` records both.
    fn word(&self, contract: Address, namespace: &str, path: &[Step<'_>]) -> U256 {
        locate(self.ctx.roots, self.ctx.layout, namespace, path)
            .and_then(|at| self.pre.word(&contract, at.slot))
            .unwrap_or_default()
    }

    /// The user id the registry held for `account` before the transaction; 0 when it had none.
    fn user_id(&mut self, account: Address) -> u32 {
        let path = [
            Step::Member("s_userIdByAccount"),
            Step::Key(account.into_word()),
        ];
        let registry = self.ctx.contracts.account_registry;
        self.field(
            "registry.userId",
            &format!("account {account}"),
            Scope::Other,
            registry,
            ACCOUNT_REGISTRY,
            &path,
            true,
            move |s| U256::from(s.user_id(&account).unwrap_or(0)),
        )
        .to()
    }

    /// The user id of the account a protocol's liquidation surcharge is paid to, from its fee storage; 0 when
    /// it has none.
    fn fee_receiver(&mut self, protocol: Address, receiver: Address) -> u32 {
        let path = [
            Step::Scope(protocol),
            Step::Member("liquidationFeeReceiverId"),
        ];
        let fee_manager = self.ctx.contracts.fee_manager;
        self.field(
            "fee.liquidationFeeReceiverId",
            &format!("protocol {protocol}"),
            Scope::Other,
            fee_manager,
            FEE,
            &path,
            true,
            move |s| U256::from(s.user_id(&receiver).unwrap_or(0)),
        )
        .to()
    }

    /// One fee tier of the perps protocol before the transaction: `map` is the mapping's name and
    /// `map_key` the entry's key, `got` reads the tier back out of the reducer. An event that sets a
    /// tier wrote both of its words, so the pre-state holds them.
    fn fee_tier(
        &mut self,
        map: &'static str,
        map_key: B256,
        key: &str,
        got: impl Fn(&State) -> FeeTier + Clone + 'static,
    ) -> FeeTier {
        let fee_manager = self.ctx.contracts.fee_manager;
        let pm = self.ctx.contracts.perps_manager;
        let fields: [(&'static str, &'static str, &'static str, Got<FeeTier>); 4] = [
            ("feeTier.maker.feeBps", "maker", "feeBps", |t| {
                unsigned(t.maker.fee_ppm.into(), 2)
            }),
            ("feeTier.maker.isSet", "maker", "isSet", |t| {
                U256::from(t.maker.is_set)
            }),
            ("feeTier.taker.feeBps", "taker", "feeBps", |t| {
                unsigned(t.taker.fee_ppm.into(), 2)
            }),
            ("feeTier.taker.isSet", "taker", "isSet", |t| {
                U256::from(t.taker.is_set)
            }),
        ];
        let path = |side, member| {
            [
                Step::Scope(pm),
                Step::Member(map),
                Step::Key(map_key),
                Step::Member(side),
                Step::Member(member),
            ]
        };
        for (field, side, member, read) in fields {
            let got = got.clone();
            self.field(
                field,
                key,
                Scope::Other,
                fee_manager,
                FEE,
                &path(side, member),
                true,
                move |s| read(&got(s)),
            );
        }
        decode_fee_tier(
            self.word(fee_manager, FEE, &path("maker", "feeBps")),
            self.word(fee_manager, FEE, &path("taker", "feeBps")),
        )
    }

    /// The perps protocol's default `(maker, taker)` rates before the transaction. Only the side an
    /// event of the transaction sets is required of the pre-state.
    fn default_fees(&mut self, maker: bool, taker: bool) -> (i16, i16) {
        let fee_manager = self.ctx.contracts.fee_manager;
        let pm = self.ctx.contracts.perps_manager;
        let key = format!("protocol {pm}");
        let mut read = |field, member, required, got: fn(&State) -> i16| {
            let path = [Step::Scope(pm), Step::Member(member)];
            let raw = self.field(
                field,
                &key,
                Scope::Other,
                fee_manager,
                FEE,
                &path,
                required,
                move |s| unsigned(got(s).into(), 2),
            );
            signed(raw, 2) as i16
        };
        (
            read("fee.defaultMakerFeeBps", "defaultMakerFeeBps", maker, |s| {
                s.default_fees().0
            }),
            read("fee.defaultTakerFeeBps", "defaultTakerFeeBps", taker, |s| {
                s.default_fees().1
            }),
        )
    }

    fn market(&mut self, id: u16) -> Market {
        let (key, pm) = (format!("market {id}"), self.ctx.contracts.perps_manager);
        let base = [Step::Member("marketById"), key_of(id.into())];
        let config = |name| {
            [
                base.as_slice(),
                &[Step::Member("config"), Step::Member(name)],
            ]
            .concat()
        };
        let open_interest = [base.as_slice(), &[Step::Member("openInterest")]].concat();
        let fields: [(&'static str, Vec<Step<'_>>, Scope, Got<Market>); 6] = [
            (
                "market.maxLeverage",
                config("maxLeverage"),
                Scope::Other,
                |m| U256::from(m.max_leverage),
            ),
            (
                "market.maintenanceMarginFactor",
                config("maintenanceMarginFactor"),
                Scope::Other,
                |m| m.maintenance_margin_factor,
            ),
            ("market.quote", config("quote"), Scope::Other, |m| {
                U256::from_be_slice(m.quote_token.as_slice())
            }),
            ("market.stepSize", config("stepSize"), Scope::Other, |m| {
                U256::from(m.step_size)
            }),
            ("market.stepPrice", config("stepPrice"), Scope::Other, |m| {
                U256::from(m.step_price)
            }),
            (
                "market.openInterest",
                open_interest.clone(),
                Scope::OpenInterest(id),
                |m| U256::from(m.open_interest),
            ),
        ];
        for (field, path, scope, got) in fields {
            self.field(
                field,
                &key,
                scope,
                pm,
                PERPS_MARKET,
                &path,
                true,
                move |s| s.market(id).map_or(U256::ZERO, got),
            );
        }
        decode_market(
            self.word(pm, PERPS_MARKET, &config("quote")),
            self.word(pm, PERPS_MARKET, &config("stepSize")),
            self.word(pm, PERPS_MARKET, &open_interest),
        )
    }

    fn funding(&mut self, id: u16) -> Funding {
        let (key, contract) = (format!("market {id}"), self.ctx.contracts.funding);
        let path = |name| {
            [
                Step::Member("marketState"),
                key_of(id.into()),
                Step::Member(name),
            ]
        };
        let fields: [(&'static str, &'static str, Got<Funding>); 3] = [
            ("funding.accumulated", "accumulated", |f| {
                unsigned(f.accumulated, 16)
            }),
            // An int96 on chain.
            ("funding.currentFundingRate", "currentFundingRate", |f| {
                unsigned(f.current_rate, 12)
            }),
            ("funding.lastUpdatedAt", "lastUpdatedAt", |f| {
                U256::from(f.last_updated_at)
            }),
        ];
        for (field, name, got) in fields {
            self.field(
                field,
                &key,
                Scope::Other,
                contract,
                FUNDING_RATE,
                &path(name),
                true,
                move |s| s.market(id).map_or(U256::ZERO, |m| got(&m.funding)),
            );
        }
        decode_funding(self.word(contract, FUNDING_RATE, &path("accumulated")))
    }

    fn position(&mut self, market: u16, user: u32, required: bool) -> Position {
        let (key, pm) = (
            format!("market {market} user {user:#x}"),
            self.ctx.contracts.perps_manager,
        );
        let path = |name| {
            [
                Step::Member("tradingAccountByMarketId"),
                key_of(market.into()),
                key_of(user),
                Step::Member("position"),
                Step::Member(name),
            ]
        };
        let whole = Scope::Position(market, user);
        let fields: [(&'static str, &'static str, Scope, Got<Position>); 6] = [
            ("position.size", "size", whole, |p| unsigned(p.size, 16)),
            ("position.quoteAmount", "quoteAmount", whole, |p| {
                unsigned(p.quote, 16)
            }),
            (
                "position.lastFundingPayment",
                "lastFundingPayment",
                whole,
                |p| unsigned(p.last_funding, 16),
            ),
            ("position.leverage", "leverage", whole, |p| {
                U256::from(p.leverage)
            }),
            ("position.marginMode", "marginMode", whole, |p| {
                U256::from(p.margin_mode as u8)
            }),
            (
                "position.isolatedUsdcBalance",
                "isolatedUsdcBalance",
                Scope::Isolated(market, user),
                |p| U256::from(p.isolated_balance),
            ),
        ];
        for (field, name, scope, got) in fields {
            self.field(
                field,
                &key,
                scope,
                pm,
                TRADING_ACCOUNT,
                &path(name),
                required,
                move |s| got(&s.position(market, user)),
            );
        }
        decode_position(
            self.word(pm, TRADING_ACCOUNT, &path("size")),
            self.word(pm, TRADING_ACCOUNT, &path("lastFundingPayment")),
        )
    }

    /// The account's resting gaps before the transaction, `None` when it never touched the slot: the
    /// contract reads it for a resting placement and for a chunk of an Isolated maker, and nothing the
    /// reducer does needs it otherwise. Only a slot the pre-state holds is compared.
    fn gaps(&mut self, market: u16, user: u32) -> Option<Gaps> {
        let pm = self.ctx.contracts.perps_manager;
        let path = |side| {
            [
                Step::Member("tradingAccountByMarketId"),
                key_of(market.into()),
                key_of(user),
                Step::Member("restingGaps"),
                Step::Member(side),
            ]
        };
        let Some(at) = locate(
            self.ctx.roots,
            self.ctx.layout,
            TRADING_ACCOUNT,
            &path("bid"),
        ) else {
            self.missing
                .push("restingGaps has no location in the storage layout".to_owned());
            return None;
        };
        self.pre.word(&pm, at.slot)?;
        let key = format!("market {market} user {user:#x}");
        let mut read = |field, side, got: fn(Gaps) -> u128| {
            self.field(
                field,
                &key,
                Scope::Gaps(market, user),
                pm,
                TRADING_ACCOUNT,
                &path(side),
                false,
                move |s| {
                    s.gaps(market, user)
                        .map_or(U256::ZERO, |g| U256::from(got(g)))
                },
            )
            .to()
        };
        Some(Gaps {
            bid: read("restingGaps.bid", "bid", |g| g.bid),
            ask: read("restingGaps.ask", "ask", |g| g.ask),
        })
    }

    fn balance(&mut self, token: Address, user: u32, required: bool) -> I256 {
        let path = [
            Step::Member("balance"),
            Step::Key(token.into_word()),
            key_of(user),
        ];
        let contract = self.ctx.contracts.collateral_manager;
        let key = format!("token {token} user {user:#x}");
        decode_balance(self.field(
            "balance",
            &key,
            Scope::Balance(user),
            contract,
            TOKEN,
            &path,
            required,
            move |s| s.balance(token, user).into_raw(),
        ))
    }
}

/// What a transaction's events name: the entities to seed before applying them.
#[derive(Default)]
struct Entities {
    /// Markets whose config and open interest a fill reads.
    markets: BTreeSet<u16>,
    /// Markets whose funding state an event writes.
    funding: BTreeSet<u16>,
    /// Positions by user id; `true` when a fill applies to it, which reads every field.
    positions: BTreeMap<(u16, u32), bool>,
    /// Positions named by account address, with the same flag.
    positions_by_account: BTreeMap<(u16, Address), bool>,
    /// Owners of the resting placements, whose gaps the placement writes. The gaps of every position
    /// above are seeded too.
    resting: BTreeSet<(u16, u32)>,
    /// Balances an event moves directly.
    balances: BTreeSet<(Address, Address)>,
    /// `(protocol, token, receiver)` of each liquidation surcharge paid to an account. The contract knows the
    /// receiver by user id, from the protocol's fee storage, and never looks its address up in the registry.
    fee_receivers: BTreeSet<(Address, Address, Address)>,
    /// Every account address an event names, to be looked up in the registry.
    accounts: BTreeSet<Address>,
    /// Accounts registered by this transaction.
    registered: HashMap<Address, u32>,
    /// Accounts, markets and relayers whose fee tier in the perps protocol an event sets.
    user_tiers: BTreeSet<Address>,
    market_tiers: BTreeSet<u16>,
    relayer_tiers: BTreeSet<Address>,
    /// Whether an event sets the perps protocol's default maker rate, and its default taker rate.
    default_fees: (bool, bool),
}

impl Entities {
    /// Mirrors the emitter checks of `State::apply`: an event the reducer would ignore names nothing.
    fn collect(c: &Contracts, events: &[(Address, Event)]) -> Self {
        let mut e = Self::default();
        for (emitter, event) in events {
            let Event::Risex(event) = event else { continue };
            let from = |contract: Address| *emitter == contract;
            match event {
                Ev::OnTakeLevel_1(ev) if from(c.perps_manager) => {
                    e.markets.insert(ev.marketId);
                    e.positions.insert(
                        (ev.marketId, WideOrderId(ev.takerOrderId.to()).owner()),
                        true,
                    );
                }
                Ev::OnSettleMakerChunk_1(ev) if from(c.perps_manager) => {
                    e.markets.insert(ev.marketId);
                    e.positions.insert(
                        (ev.marketId, RestingOrderId(ev.makerOrderId.to()).owner()),
                        true,
                    );
                }
                Ev::MatchOtcOrder(ev) if from(c.perps_manager) => {
                    e.markets.insert(ev.marketId);
                    for party in [ev.maker, ev.taker] {
                        e.accounts.insert(party);
                        e.positions_by_account.insert((ev.marketId, party), true);
                    }
                }
                Ev::PlaceOrder(ev)
                    if from(c.orders_manager)
                        && ev.protocol == c.perps_manager
                        && WideOrderId(ev.orderId.to()).is_resting() =>
                {
                    e.resting
                        .insert((ev.marketId, WideOrderId(ev.orderId.to()).owner()));
                }
                Ev::RestingGapsBackfilled(ev) if from(c.perps_manager) => {
                    e.setting(ev.marketId, ev.account)
                }
                Ev::DepositedCollateral(ev) if from(c.collateral_manager) => {
                    e.direct_balance(ev.token, ev.receiver)
                }
                Ev::WithdrawnCollateral(ev) if from(c.collateral_manager) => {
                    e.direct_balance(ev.token, ev.sender)
                }
                Ev::CollectedLiquidationFees(ev)
                    if from(c.fee_manager) && ev.receiver != Address::ZERO =>
                {
                    e.fee_receivers.insert((ev.protocol, ev.token, ev.receiver));
                }
                Ev::UpdateLeverage(ev) if from(c.perps_manager) => {
                    e.setting(ev.marketId, ev.account)
                }
                Ev::UpdateMarginMode(ev) if from(c.perps_manager) => {
                    e.setting(ev.marketId, ev.account)
                }
                Ev::UpdateIsolatedPositionMarginBalance(ev) if from(c.perps_manager) => {
                    e.setting(ev.marketId, ev.account)
                }
                Ev::SettleFundingRate(ev) if from(c.funding) => {
                    e.funding.insert(ev.marketId);
                }
                Ev::SetDividendYield(ev) if from(c.funding) => {
                    e.funding.insert(ev.marketId);
                }
                Ev::AccountRegistered(ev) if from(c.account_registry) => {
                    e.accounts.insert(ev.account);
                    e.registered.insert(ev.account, ev.userId);
                }
                Ev::UpdateFeeTier(ev) if from(c.fee_manager) && ev.protocol == c.perps_manager => {
                    e.accounts.insert(ev.account);
                    e.user_tiers.insert(ev.account);
                }
                Ev::UpdateMarketFeeTier(ev)
                    if from(c.fee_manager) && ev.protocol == c.perps_manager =>
                {
                    e.market_tiers.insert(ev.marketId);
                }
                Ev::UpdateRelayerFeeTier(ev)
                    if from(c.fee_manager) && ev.protocol == c.perps_manager =>
                {
                    e.relayer_tiers.insert(ev.relayer);
                }
                Ev::UpdateDefaultMakerFee(ev)
                    if from(c.fee_manager) && ev.protocol == c.perps_manager =>
                {
                    e.default_fees.0 = true;
                }
                Ev::UpdateDefaultTakerFee(ev)
                    if from(c.fee_manager) && ev.protocol == c.perps_manager =>
                {
                    e.default_fees.1 = true;
                }
                Ev::OpenMarket_0(ev) if from(c.perps_manager) => {
                    e.markets.insert(ev.marketId);
                }
                Ev::UpdateMarketConfig_0(ev) if from(c.perps_manager) => {
                    e.markets.insert(ev.marketId);
                }
                _ => {}
            }
        }
        e
    }

    fn direct_balance(&mut self, token: Address, account: Address) {
        self.accounts.insert(account);
        self.balances.insert((token, account));
    }

    /// A leverage, margin-mode, isolated-balance or gap change: it writes one field and need not read the
    /// others.
    fn setting(&mut self, market: u16, account: Address) {
        self.accounts.insert(account);
        self.positions_by_account
            .entry((market, account))
            .or_insert(false);
    }
}

/// Resting gaps read from a transaction's pre-state, by `(market, user)`.
type PreGaps = Vec<((u16, u32), Gaps)>;

/// Builds the state the transaction started from, for the entities its events name, and the resting gaps
/// its pre-state holds for them. The gaps are not put into the state: the caller checks them against the
/// ones it carried first.
fn seed(seeder: &mut Seeder<'_>, entities: Entities) -> (State, PreGaps) {
    let mut state = State::new(seeder.ctx.contracts);
    for (token, decimals) in seeder.ctx.tokens {
        state.set_token_decimals(*token, *decimals);
    }

    // Accounts first: everything keyed by address needs the user id. One registered by this transaction is
    // not put in the state (its `AccountRegistered` event will), but its id is known for seeding.
    let mut ids = entities.registered;
    for account in entities.accounts {
        let id = seeder.user_id(account);
        if id != 0 {
            state.register(account, id);
            ids.insert(account, id);
        }
    }

    let mut direct_balances = entities.balances;
    for (protocol, token, receiver) in entities.fee_receivers {
        let id = seeder.fee_receiver(protocol, receiver);
        if id != 0 {
            state.register(receiver, id);
            ids.insert(receiver, id);
            direct_balances.insert((token, receiver));
        }
    }

    // Fee tiers of the perps protocol. No fill reads them, so only an event that sets one names it.
    for account in entities.user_tiers {
        // An unregistered account has no tier to seed; applying its event reports it.
        if let Some(&user) = ids.get(&account) {
            let key = format!("user {user:#x}");
            let tier = seeder.fee_tier("feeTiers", key_word(user), &key, move |s| s.fee_tier(user));
            state.set_fee_tier(user, tier);
        }
    }
    for market in entities.market_tiers {
        let key = format!("market {market}");
        let tier = seeder.fee_tier("marketFeeTiers", key_word(market.into()), &key, move |s| {
            s.market_fee_tier(market)
        });
        state.set_market_fee_tier(market, tier);
    }
    for relayer in entities.relayer_tiers {
        let key = format!("relayer {relayer}");
        let tier = seeder.fee_tier("relayerFeeTiers", relayer.into_word(), &key, move |s| {
            s.relayer_fee_tier(&relayer)
        });
        state.set_relayer_fee_tier(relayer, tier);
    }
    if entities.default_fees != (false, false) {
        let (maker, taker) = seeder.default_fees(entities.default_fees.0, entities.default_fees.1);
        state.set_default_fees(maker, taker);
    }

    for &id in &entities.markets {
        let market = seeder.market(id);
        state.set_market(id, market);
    }
    for id in entities.funding {
        let funding = seeder.funding(id);
        // A funding event needs the market to exist; its config is only read by fills.
        let mut market = state.market(id).cloned().unwrap_or(Market {
            step_size: 0,
            step_price: 0,
            max_leverage: 0,
            maintenance_margin_factor: U256::ZERO,
            quote_token: Address::ZERO,
            open_interest: 0,
            funding,
        });
        market.funding = funding;
        state.set_market(id, market);
    }

    let mut positions = entities.positions;
    for ((market, account), filled) in entities.positions_by_account {
        // An unregistered account has no position to seed; applying its event reports it.
        if let Some(&user) = ids.get(&account) {
            *positions.entry((market, user)).or_insert(false) |= filled;
        }
    }
    // A fill credits realized profit to the user's balance of the market's quote token, but only when it
    // closes or flips: the transaction need not have touched that slot.
    let mut balances: BTreeMap<(Address, u32), bool> = BTreeMap::new();
    for (&(market, user), &filled) in &positions {
        if let (true, Some(m)) = (filled, state.market(market)) {
            balances.entry((m.quote_token, user)).or_insert(false);
        }
    }
    for (token, account) in direct_balances {
        if let Some(&user) = ids.get(&account) {
            balances.insert((token, user), true);
        }
    }

    let with_gaps: BTreeSet<(u16, u32)> =
        positions.keys().copied().chain(entities.resting).collect();
    for ((market, user), filled) in positions {
        let position = seeder.position(market, user, filled);
        state.set_position(market, user, position);
    }
    let gaps = with_gaps
        .into_iter()
        .filter_map(|(market, user)| Some(((market, user), seeder.gaps(market, user)?)))
        .collect();
    for ((token, user), required) in balances {
        let balance = seeder.balance(token, user, required);
        state.set_balance(token, user, balance);
    }
    (state, gaps)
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

/// The market of an order-book event the reducer would act on, and its kind: 0 taker level, 1 maker chunk,
/// 2 resting placement, 3 cancel of a resting order, 4 reduce-only adjustment, 5 settlement call.
pub(crate) fn book_event(c: &Contracts, emitter: &Address, event: &Event) -> Option<(u16, usize)> {
    let Event::Risex(event) = event else {
        return None;
    };
    let from_book =
        |protocol: &Address| *emitter == c.orders_manager && *protocol == c.perps_manager;
    let resting = |id: u64| WideOrderId(id).is_resting();
    match event {
        Ev::OnTakeLevel_1(e) if *emitter == c.perps_manager => Some((e.marketId, 0)),
        Ev::OnSettleMakerChunk_1(e) if *emitter == c.perps_manager => Some((e.marketId, 1)),
        Ev::PlaceOrder(e) if from_book(&e.protocol) && resting(e.orderId.to()) => {
            Some((e.marketId, 2))
        }
        Ev::CancelOrder(e) if from_book(&e.protocol) && resting(e.orderId.to()) => {
            Some((e.marketId, 3))
        }
        Ev::ReduceOnlyOrderAdjusted(e) if from_book(&e.protocol) => Some((e.marketId, 4)),
        Ev::SettlementProgressed(e) if from_book(&e.protocol) => Some((e.marketId, 5)),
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

    // The checks only look at what the events name. A write to the same kind of state for anyone else would
    // otherwise pass unseen, so every written in-scope slot must belong to a check.
    let covered: BTreeSet<(&str, U256)> = seeder
        .checks
        .iter()
        .filter_map(|c| Some((ctx.emitters.name(&c.contract)?, c.at.slot)))
        .collect();
    verdict.uncovered = written
        .iter()
        .filter(|row| in_scope(row) && !covered.contains(&(row.contract.as_str(), row.slot)))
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

/// Whether a written slot holds state the reducer maintains, going by the name plan 2's attribution gave it.
fn in_scope(row: &SlotRow) -> bool {
    let changed = |members: &[&str]| row.changed.iter().any(|c| members.contains(&c.as_str()));
    match row.field.as_deref() {
        Some(
            "risex.storage.perps.market.TradingAccount.tradingAccountByMarketId[·][·].position"
            | "risex.storage.perps.market.TradingAccount.tradingAccountByMarketId[·][·].restingGaps"
            | "risex.storage.shared.token.Token.balance[·][·]"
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
    /// Config file listing the tracked contracts and token decimals.
    #[arg(long)]
    pub config: PathBuf,
    /// Storage roots file (`audit/roots.toml`).
    #[arg(long)]
    pub roots: PathBuf,
    /// Storage layout file (`audit/layout/layout.json`).
    #[arg(long)]
    pub layout: PathBuf,
    /// JSON-RPC endpoint with `debug_traceTransaction`.
    #[arg(long)]
    pub rpc: Url,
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
    let emitters = Emitters::load(&args.config)?;
    let tokens = load_tokens(&args.config)?;
    let roots = Roots::load(&args.roots)?;
    let layout = Layout::load(&args.layout)?;
    let ctx = VerifyCtx::new(&roots, &layout, &emitters, &tokens)?;
    let provider = RootProvider::<alloy::network::Ethereum>::new_http(args.rpc.clone());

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
    let (mut compared, mut changed, mut totals) = (0u64, 0u64, VerifyTotals::default());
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
        compared += u64::from(verdict.compared);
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
    println!(
        "transactions {} compared {compared} changed {changed} mismatching {} errors {} uncovered {} inexact {inexact:?}",
        txs.len(),
        totals.mismatching,
        totals.errors,
        totals.uncovered
    );
    Ok(!totals.failed())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::path::Path;

    use super::*;
    use crate::{
        bootstrap::{BootstrapCtx, import_state},
        import::{ImportCtx, MapStorage},
    };

    const MANIFEST: &str = env!("CARGO_MANIFEST_DIR");

    /// The verifier's seeder and the bootstrap read a position through one decoder: the same two words
    /// give the same position either way.
    #[test]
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
                key_of(1),
                key_of(1),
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
            &[Step::Member("s_packedAddresses"), key_of(0)],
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
            key_of(1),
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
