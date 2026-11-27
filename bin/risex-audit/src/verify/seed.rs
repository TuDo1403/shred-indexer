//! Seeding: the state a transaction started from, built from its pre-state for the entities its events name.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use alloy::primitives::{Address, B256, I256, U256};
use risex_abi::{Event, RisexEventsEvents as Ev};
use risex_state::{
    gaps::Gaps,
    ids::{RestingOrderId, WideOrderId},
    position::Position,
    reduce::Inexact,
    state::{Contracts, FeeTier, Funding, Market, State},
};

use super::{
    PreState,
    limits::{Limits, seed_limits},
};
use crate::ctx::{ACCOUNT_REGISTRY, FEE, FUNDING_RATE, VerifyCtx, key as key_step, signed};
use risex_layout::decode::{
    decode_balance, decode_fee_tier, decode_funding, decode_market, decode_position,
};
use risex_layout::{
    fields::Slots,
    locate::{Location, Step, extract, locate},
};

/// Which part of the state a compared field belongs to, so the fields a reported inexactness makes
/// meaningless can be left out.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Scope {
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
    pub(super) fn spoiled_by(self, market: u16, user: u32, why: Inexact) -> bool {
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
pub(super) struct Check {
    pub(super) field: &'static str,
    pub(super) key: String,
    pub(super) scope: Scope,
    pub(super) contract: Address,
    pub(super) at: Location,
    /// False when the transaction never touched the slot: the field was seeded as zero and the reducer must
    /// leave it alone.
    pub(super) in_pre: bool,
    pub(super) got: Box<dyn Fn(&State) -> U256>,
}

/// Reads one field of a stored struct back out of the reducer, in storage encoding.
pub(super) type Got<T> = fn(&T) -> U256;

/// A position's six storage members as the contract stores them, each as `(check label, member name, word)`.
/// One table for the verifier's seeds and for `shreds check`: the encoding the two compare against storage.
pub(crate) fn position_members(p: &Position) -> [(&'static str, &'static str, U256); 6] {
    [
        ("position.size", "size", unsigned(p.size, 16)),
        ("position.quoteAmount", "quoteAmount", unsigned(p.quote, 16)),
        (
            "position.lastFundingPayment",
            "lastFundingPayment",
            unsigned(p.last_funding, 16),
        ),
        ("position.leverage", "leverage", U256::from(p.leverage)),
        (
            "position.marginMode",
            "marginMode",
            U256::from(p.margin_mode as u8),
        ),
        (
            "position.isolatedUsdcBalance",
            "isolatedUsdcBalance",
            U256::from(p.isolated_balance),
        ),
    ]
}

/// Reads fields out of the pre-state, remembering each one for the comparison.
pub(super) struct Seeder<'a> {
    pub(super) ctx: &'a VerifyCtx<'a>,
    pub(super) pre: &'a PreState,
    pub(super) checks: Vec<Check>,
    /// Required fields the pre-state lacks.
    pub(super) missing: Vec<String>,
}

pub(super) fn key_word(n: u32) -> B256 {
    B256::from(U256::from(n))
}

/// An `i128` as the storage encoding of a signed member of `bytes` bytes.
pub(crate) fn unsigned(value: i128, bytes: u32) -> U256 {
    U256::from((value as u128) & (u128::MAX >> (128 - 8 * bytes)))
}

impl<'a> Seeder<'a> {
    /// Locates one field, reads it from the pre-state and registers it for comparison. A field the pre-state
    /// lacks reads as zero; when `required`, that is also recorded as an error.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn field(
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
        let at = locate(self.ctx.roots, self.ctx.layout, namespace, path);
        self.field_at(field, key, scope, contract, at, required, got)
    }

    /// `field` for a member whose location the caller has: `None` is a member the layout does not reach.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn field_at(
        &mut self,
        field: &'static str,
        key: &str,
        scope: Scope,
        contract: Address,
        at: Option<Location>,
        required: bool,
        got: impl Fn(&State) -> U256 + 'static,
    ) -> U256 {
        let Some(at) = at else {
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

    /// Where the fields of one account or one market sit, by the layout files every reader of storage shares.
    const fn slots(&self) -> Slots<'a> {
        Slots {
            roots: self.ctx.roots,
            layout: self.ctx.layout,
            perps_manager: self.ctx.contracts.perps_manager,
            collateral_manager: self.ctx.contracts.collateral_manager,
        }
    }

    /// The pre-state words at `slots` of `contract`: zero where the pre-state lacks one, or `slots` is `None`
    /// (the layout does not reach the field, which `field_at` records).
    fn words<const N: usize>(&self, contract: Address, slots: Option<[U256; N]>) -> [U256; N] {
        slots.map_or([U256::ZERO; N], |slots| {
            slots.map(|slot| self.pre.word(&contract, slot).unwrap_or_default())
        })
    }

    /// The pre-state word holding the member at `path`. Zero when the pre-state lacks it or the layout has
    /// no such member: `field` records both.
    pub(super) fn word(&self, contract: Address, namespace: &str, path: &[Step<'_>]) -> U256 {
        locate(self.ctx.roots, self.ctx.layout, namespace, path)
            .and_then(|at| self.pre.word(&contract, at.slot))
            .unwrap_or_default()
    }

    /// The user id the registry held for `account` before the transaction; 0 when it had none.
    pub(super) fn user_id(&mut self, account: Address) -> u32 {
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
    pub(super) fn fee_receiver(&mut self, protocol: Address, receiver: Address) -> u32 {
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
    pub(super) fn fee_tier(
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
    pub(super) fn default_fees(&mut self, maker: bool, taker: bool) -> (i16, i16) {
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

    pub(super) fn market(&mut self, id: u16) -> Market {
        let (key, pm, slots) = (
            format!("market {id}"),
            self.ctx.contracts.perps_manager,
            self.slots(),
        );
        let fields: [(&'static str, &[Step<'static>], Scope, Got<Market>); 6] = [
            (
                "market.maxLeverage",
                &[Step::Member("config"), Step::Member("maxLeverage")],
                Scope::Other,
                |m| U256::from(m.max_leverage),
            ),
            (
                "market.maintenanceMarginFactor",
                &[
                    Step::Member("config"),
                    Step::Member("maintenanceMarginFactor"),
                ],
                Scope::Other,
                |m| m.maintenance_margin_factor,
            ),
            (
                "market.quote",
                &[Step::Member("config"), Step::Member("quote")],
                Scope::Other,
                |m| U256::from_be_slice(m.quote_token.as_slice()),
            ),
            (
                "market.stepSize",
                &[Step::Member("config"), Step::Member("stepSize")],
                Scope::Other,
                |m| U256::from(m.step_size),
            ),
            (
                "market.stepPrice",
                &[Step::Member("config"), Step::Member("stepPrice")],
                Scope::Other,
                |m| U256::from(m.step_price),
            ),
            (
                "market.openInterest",
                &[Step::Member("openInterest")],
                Scope::OpenInterest(id),
                |m| U256::from(m.open_interest),
            ),
        ];
        for (field, member, scope, got) in fields {
            self.field_at(
                field,
                &key,
                scope,
                pm,
                slots.market_member(id, member),
                true,
                move |s| s.market(id).map_or(U256::ZERO, got),
            );
        }
        let [quote, step_size, open_interest] = self.words(pm, slots.market(id));
        decode_market(quote, step_size, open_interest)
    }

    pub(super) fn funding(&mut self, id: u16) -> Funding {
        let (key, contract) = (format!("market {id}"), self.ctx.contracts.funding);
        let path = |name| {
            [
                Step::Member("marketState"),
                key_step(id.into()),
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

    pub(super) fn position(&mut self, market: u16, user: u32, required: bool) -> Position {
        let (key, pm, slots) = (
            format!("market {market} user {user:#x}"),
            self.ctx.contracts.perps_manager,
            self.slots(),
        );
        let whole = Scope::Position(market, user);
        for (i, (field, name, _)) in position_members(&Position::default())
            .into_iter()
            .enumerate()
        {
            // The isolated balance is only compared for an isolated position.
            let scope = if name == "isolatedUsdcBalance" {
                Scope::Isolated(market, user)
            } else {
                whole
            };
            self.field_at(
                field,
                &key,
                scope,
                pm,
                slots.account(
                    market,
                    user,
                    &[Step::Member("position"), Step::Member(name)],
                ),
                required,
                move |s| position_members(&s.position(market, user))[i].2,
            );
        }
        let [size, funding] = self.words(pm, slots.position(market, user));
        decode_position(size, funding)
    }

    /// The account's resting gaps before the transaction, `None` when it never touched the slot: the
    /// contract reads it for a resting placement and for a chunk of an Isolated maker, and nothing the
    /// reducer does needs it otherwise. Only a slot the pre-state holds is compared.
    pub(super) fn gaps(&mut self, market: u16, user: u32) -> Option<Gaps> {
        let (pm, slots) = (self.ctx.contracts.perps_manager, self.slots());
        let side = |side| {
            slots.account(
                market,
                user,
                &[Step::Member("restingGaps"), Step::Member(side)],
            )
        };
        let Some(bid) = side("bid") else {
            self.missing
                .push("restingGaps has no location in the storage layout".to_owned());
            return None;
        };
        self.pre.word(&pm, bid.slot)?;
        let key = format!("market {market} user {user:#x}");
        let mut read = |field, name, got: fn(Gaps) -> u128| {
            self.field_at(
                field,
                &key,
                Scope::Gaps(market, user),
                pm,
                side(name),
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

    pub(super) fn balance(&mut self, token: Address, user: u32, required: bool) -> I256 {
        let contract = self.ctx.contracts.collateral_manager;
        let key = format!("token {token} user {user:#x}");
        let at = self.slots().balance(token, user);
        decode_balance(self.field_at(
            "balance",
            &key,
            Scope::Balance(user),
            contract,
            at,
            required,
            move |s| s.balance(token, user).into_raw(),
        ))
    }
}

/// What a transaction's events name: the entities to seed before applying them.
#[derive(Default)]
pub(crate) struct Entities {
    /// Markets whose config and open interest a fill reads.
    pub(crate) markets: BTreeSet<u16>,
    /// Markets whose funding state an event writes.
    pub(crate) funding: BTreeSet<u16>,
    /// Positions by user id; `true` when a fill applies to it, which reads every field.
    pub(crate) positions: BTreeMap<(u16, u32), bool>,
    /// Positions named by account address, with the same flag.
    pub(crate) positions_by_account: BTreeMap<(u16, Address), bool>,
    /// Owners of the resting placements, whose gaps the placement writes. The gaps of every position
    /// above are seeded too.
    pub(crate) resting: BTreeSet<(u16, u32)>,
    /// Balances an event moves directly.
    pub(crate) balances: BTreeSet<(Address, Address)>,
    /// `(protocol, token, receiver)` of each liquidation surcharge paid to an account. The contract knows the
    /// receiver by user id, from the protocol's fee storage, and never looks its address up in the registry.
    pub(crate) fee_receivers: BTreeSet<(Address, Address, Address)>,
    /// Every account address an event names, to be looked up in the registry.
    pub(crate) accounts: BTreeSet<Address>,
    /// Accounts registered by this transaction.
    pub(crate) registered: HashMap<Address, u32>,
    /// Accounts, markets and relayers whose fee tier in the perps protocol an event sets.
    pub(crate) user_tiers: BTreeSet<Address>,
    pub(crate) market_tiers: BTreeSet<u16>,
    pub(crate) relayer_tiers: BTreeSet<Address>,
    /// Whether an event sets the perps protocol's default maker rate, and its default taker rate.
    pub(crate) default_fees: (bool, bool),
    /// What the events say of the collateral manager's limits.
    pub(crate) limits: Limits,
}

impl Entities {
    /// Mirrors the emitter checks of `State::apply`: an event the reducer would ignore names nothing.
    #[expect(
        clippy::too_many_lines,
        reason = "long before the limit was set; splitting it is left for a later change (docs/audit/2026-11-refactor.md)"
    )]
    pub(crate) fn collect(c: &Contracts, events: &[(Address, Event)]) -> Self {
        let mut e = Self {
            limits: Limits::collect(c, events),
            ..Self::default()
        };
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

    pub(super) fn direct_balance(&mut self, token: Address, account: Address) {
        self.accounts.insert(account);
        self.balances.insert((token, account));
    }

    /// A leverage, margin-mode, isolated-balance or gap change: it writes one field and need not read the
    /// others.
    pub(super) fn setting(&mut self, market: u16, account: Address) {
        self.accounts.insert(account);
        self.positions_by_account
            .entry((market, account))
            .or_insert(false);
    }
}

/// Resting gaps read from a transaction's pre-state, by `(market, user)`.
pub(super) type PreGaps = Vec<((u16, u32), Gaps)>;

/// Builds the state the transaction started from, for the entities its events name, and the resting gaps
/// its pre-state holds for them. The gaps are not put into the state: the caller checks them against the
/// ones it carried first.
pub(super) fn seed(seeder: &mut Seeder<'_>, entities: Entities) -> (State, PreGaps) {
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
    seed_limits(seeder, &entities.limits, &mut state);
    (state, gaps)
}
