//! The whole reducer state read out of raw storage at one block (`docs/audit/bootstrap-fields.md`).
//!
//! Every read is at the one block the [`Storage`] is bound to. What cannot be read is left absent in a way
//! the reducer reports, never filled in: a market whose book fails to import gets no book.

use std::{
    path::Path,
    time::{Duration, Instant},
};

use alloy::{
    eips::BlockId,
    primitives::{Address, B256, U256},
};
use eyre::{WrapErr, ensure, eyre};
use risex_config::{Emitters, Versions};
use risex_layout::{
    decode::{
        decode_balance, decode_fee_tier, decode_funding, decode_gaps, decode_market,
        decode_position, decode_token_balance, signed,
    },
    fields::Slots,
    layout::Layout,
    locate::{Step, address_set_values, locate, token_balance_slot},
    ns::{
        ACCOUNT_REGISTRY, FEE, FUNDING_RATE, GUARD, LIMIT_KEEPER, PERPS_MARKET, PORTFOLIO, TOKEN,
        key,
    },
    roots::Roots,
};
use risex_state::{
    follows_spot,
    limits::{Bucket, Policy},
    position::Position,
    releases_isolated,
    state::{Contracts, FeeTier, State},
};
use serde::Serialize;
use tracing::{info, warn};
use url::Url;

use crate::{
    book::{BookHeader, book_headers, import_books},
    guard::check_import_block,
    import::{
        ImportCtx, Route, RpcStorage, Storage, import_maker_scales, import_oracle, members, narrow,
        oracle_market_count, user_count, words,
    },
    reader::is_untrusted,
    spot::{SpotReport, import_spot},
};

/// Where the state lives and what cannot be enumerated from storage.
#[derive(Debug, Clone, Copy)]
pub struct BootstrapCtx<'a> {
    /// Roots, layout and the three contracts the book import reads.
    pub import: ImportCtx<'a>,
    /// Every contract the reducer listens to; the state is created for them.
    pub contracts: Contracts,
    /// Collateral tokens with their ERC-20 decimals.
    pub tokens: &'a [(Address, u8)],
    /// The slot of each token's mapping of balances, which no layout file holds. A token with none is refused:
    /// the manager's balance of it is the TVL the keeper reads, and zero is not a guess to make.
    pub balance_slots: &'a [(Address, u64)],
    /// Addresses that may hold a relayer fee tier. The tiers are keyed by address, so storage cannot list
    /// them: the set comes from event history, and a relayer missing from it has no tier in the state.
    pub relayers: &'a [Address],
    /// The tokens of the spot ledger with their ERC-20 decimals; `None` where the release at the block is not one spot is
    /// followed at (`risex_state::follows_spot`), and the state then holds no spot part.
    pub spot_tokens: Option<&'a [(Address, u8)]>,
}

/// The addresses of a relayers file: one a line, blank lines skipped. Relayer fee tiers are keyed by address,
/// so storage cannot list them: this file is where the set comes from.
pub fn read_relayers(path: &Path) -> eyre::Result<Vec<Address>> {
    std::fs::read_to_string(path)
        .wrap_err_with(|| format!("reading {}", path.display()))?
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(|line| line.parse().wrap_err_with(|| format!("relayer `{line}`")))
        .collect()
}

/// What one import read.
#[derive(Debug, Default, Serialize)]
pub struct ImportReport {
    /// User ids assigned: the registry's counter.
    pub users: u32,
    /// Markets imported.
    pub markets: u16,
    /// Positions with any non-zero field, flat ones that keep a leverage or margin mode included.
    pub positions: u64,
    /// Those whose size is not zero.
    pub nonzero_positions: u64,
    /// Non-zero collateral balances.
    pub balances: u64,
    /// The collateral manager's balances of the tokens at par, WAD: the TVL the limit keeper derives its limits from.
    pub manager_tvl: U256,
    /// Markets imported with their order book.
    pub books: u16,
    /// Markets imported without one, with why its import failed.
    pub books_failed: Vec<(u16, String)>,
    /// Accounts with a non-zero resting gap.
    pub gaps: u64,
    /// Fee tiers that are set: of users, markets and relayers.
    pub fee_tiers: u64,
    /// Relayers of the given set that hold a tier.
    pub relayers: u64,
    /// The spot part; `None` when the release at the block is not one it is followed at.
    pub spot: Option<SpotReport>,
    /// HTTP requests sent. Filled by the command.
    pub requests: u32,
    /// Wall-clock time of the import. Filled by the command.
    pub seconds: u64,
}

impl ImportReport {
    /// Whether the command exits non-zero: a market was imported without its book.
    pub const fn failed(&self) -> bool {
        !self.books_failed.is_empty()
    }
}

/// The tokens `manager` lists as supported, in the order its set holds them.
pub(crate) fn listed_tokens(
    storage: &mut impl Storage,
    ctx: &ImportCtx<'_>,
    manager: Address,
) -> eyre::Result<Vec<Address>> {
    let path = [Step::Member("supportedTokens"), Step::Member("_spacer")];
    let set = slot(ctx, TOKEN, &path)?;
    address_set_values(set, |slots| words(storage, manager, slots)).map(|set| set.values)
}

/// The slot holding the member at `path`.
pub(crate) fn slot(ctx: &ImportCtx<'_>, namespace: &str, path: &[Step<'_>]) -> eyre::Result<U256> {
    locate(ctx.roots, ctx.layout, namespace, path)
        .map(|at| at.slot)
        .ok_or_else(|| eyre!("the layout has no {namespace} member at {path:?}"))
}

/// The two words of each fee tier of the perps protocol in `map`, decoded.
fn fee_tiers(
    storage: &mut impl Storage,
    ctx: &BootstrapCtx<'_>,
    map: &str,
    keys: &[B256],
) -> eyre::Result<Vec<FeeTier>> {
    let slots = keys
        .iter()
        .flat_map(|key| {
            ["maker", "taker"].map(|side| {
                let path = [
                    Step::Scope(ctx.import.perps_manager),
                    Step::Member(map),
                    Step::Key(*key),
                    Step::Member(side),
                    Step::Member("feeBps"),
                ];
                slot(&ctx.import, FEE, &path)
            })
        })
        .collect::<eyre::Result<Vec<_>>>()?;
    Ok(words(storage, ctx.contracts.fee_manager, &slots)?
        .chunks_exact(2)
        .map(|tier| decode_fee_tier(tier[0], tier[1]))
        .collect())
}

/// Imports the state at `block` the way every import must: refuses a block the layout files or the proxies of ours
/// cannot be read at ([`check_import_block`]), then reads the whole state ([`import_state`]). The context comes
/// from `emitters` (its eleven contracts, the tokens with their decimals and balance slots), so a caller gives only
/// what differs between callers: the storage, the files, the relayers and the block. A step an import needs
/// before the read is added here, once.
pub fn check_and_import_state(
    storage: &mut impl Storage,
    emitters: &Emitters,
    versions: &Versions,
    (roots, layout): (&Roots, &Layout),
    relayers: &[Address],
    block: u64,
) -> eyre::Result<(State, ImportReport)> {
    let contracts = emitters.contracts()?;
    let tokens: Vec<(Address, u8)> = emitters.token_decimals().into_iter().collect();
    let balance_slots = emitters.token_balance_slots();
    check_import_block(storage, (emitters, versions, layout), block)?;
    let spot_tokens: Vec<(Address, u8)> = emitters.spot_token_decimals().into_iter().collect();
    // No storage says which rules the code runs: the release at the block does, and the check above holds it
    // against the implementations.
    let release = versions.at(block).map(|version| version.contracts.as_str());
    let ctx = BootstrapCtx {
        import: ImportCtx::new(roots, layout, &contracts),
        contracts,
        tokens: &tokens,
        balance_slots: &balance_slots,
        relayers,
        spot_tokens: release
            .is_some_and(follows_spot)
            .then_some(spot_tokens.as_slice()),
    };
    let (mut state, report) = import_state(storage, &ctx)?;
    if let Some(release) = release {
        state.set_isolated_release(releases_isolated(release));
    }
    Ok((state, report))
}

/// The state being read, and what each phase of the import needs of the ones before it.
struct Import<'a, S> {
    storage: &'a mut S,
    ctx: &'a BootstrapCtx<'a>,
    slots: Slots<'a>,
    /// The registry's counter: user ids run from 1 to this.
    users: u32,
    /// The headers of the books of the markets, each of which has a market in `state`.
    books: Vec<BookHeader>,
    state: State,
    report: ImportReport,
}

/// Reads every field of [`State`] at the storage's block.
///
/// Positions are found by the second position word of every (market, user): leverage and margin mode
/// outlive a flat position, and both live there. A position whose second word is zero (opened before the
/// market's first funding settlement, with no leverage set) is found through the account's active-market
/// bitmaps instead. The first word and the gaps are read only for the accounts found either way.
///
/// Fails when what storage holds is not what the layout says (a market with no quote token, a token the manager
/// lists and the config does not, a count no deployment has), naming what disagrees.
pub fn import_state(
    storage: &mut impl Storage,
    ctx: &BootstrapCtx<'_>,
) -> eyre::Result<(State, ImportReport)> {
    let slots = Slots {
        roots: ctx.import.roots,
        layout: ctx.import.layout,
        perps_manager: ctx.import.perps_manager,
        collateral_manager: ctx.contracts.collateral_manager,
    };
    let mut import = Import {
        storage,
        ctx,
        slots,
        users: 0,
        books: Vec::new(),
        state: State::new(ctx.contracts),
        report: ImportReport::default(),
    };
    import.registry()?;
    import.markets()?;
    import.positions()?;
    import.maker_scales()?;
    import.collateral()?;
    import.fees()?;
    import.growth_discounts()?;
    import.oracle_and_books()?;
    if let Some(tokens) = ctx.spot_tokens {
        let (spot, report) = import_spot(import.storage, ctx, tokens, import.users)?;
        import.state.set_spot(Some(spot));
        import.report.spot = Some(report);
    }
    Ok((import.state, import.report))
}

impl<S: Storage> Import<'_, S> {
    /// The registry: ids run from 1 to the counter; the addresses are packed end to end, 20 bytes each,
    /// big-endian across consecutive words (`LibPackedAddressVector`).
    fn registry(&mut self) -> eyre::Result<()> {
        let import = &self.ctx.import;
        self.users = user_count(self.storage, import)?;
        self.report.users = self.users;
        let packed = (0..(self.users as usize * 20).div_ceil(32))
            .map(|index| {
                let path = [Step::Member("s_packedAddresses"), key(index as u64)];
                slot(import, ACCOUNT_REGISTRY, &path)
            })
            .collect::<eyre::Result<Vec<_>>>()?;
        let stream: Vec<u8> = words(self.storage, import.account_registry, &packed)?
            .iter()
            .flat_map(|word| word.to_be_bytes::<32>())
            .collect();
        for (user, account) in (1..=self.users).zip(stream.chunks_exact(20)) {
            let account = Address::from_slice(account);
            ensure!(
                !account.is_zero(),
                "user id {user} has no address in the registry"
            );
            self.state.register(account, user);
        }
        Ok(())
    }

    /// Markets `1..=marketCount` of the perps manager: config and open interest, funding, and the book's grid. Every
    /// one has a quote token, so one that reads none is storage the layout does not describe.
    fn markets(&mut self) -> eyre::Result<()> {
        let (ctx, pm) = (self.ctx, self.ctx.import.perps_manager);
        let (import, c) = (&ctx.import, &ctx.contracts);
        let count = members(
            self.storage,
            import,
            pm,
            PERPS_MARKET,
            [[Step::Member("marketCount")]],
        )?[0];
        let count: u16 = narrow(count, "the perps manager's marketCount")?;
        // One word of an active-market bitmap covers ids 0 to 255.
        ensure!(count < 256, "{count} markets: more than one bitmap word");
        let ids: Vec<u16> = (1..=count).collect();
        let market_slots = ids
            .iter()
            .map(|market| {
                self.slots
                    .market(*market)
                    .ok_or_else(|| eyre!("the layout has no market config for market {market}"))
            })
            .collect::<eyre::Result<Vec<_>>>()?
            .concat();
        let market_words = words(self.storage, pm, &market_slots)?;
        let funding_slots = ids
            .iter()
            .map(|market| {
                let path = [
                    Step::Member("marketState"),
                    key((*market).into()),
                    Step::Member("accumulated"),
                ];
                slot(import, FUNDING_RATE, &path)
            })
            .collect::<eyre::Result<Vec<_>>>()?;
        let funding_words = words(self.storage, c.funding, &funding_slots)?;
        let headers = book_headers(self.storage, import, &ids)?;
        for (((market, config), funding), header) in ids
            .iter()
            .zip(market_words.chunks_exact(3))
            .zip(&funding_words)
            .zip(headers)
        {
            let mut imported = decode_market(config[0], config[1], config[2]);
            ensure!(
                !imported.quote_token.is_zero(),
                "market {market} of the {count} the perps manager counts has no quote token: the layout and the deployment disagree"
            );
            // The matching engine works on the book's grid and the fill formulas on the market's. A book on
            // another grid cannot be mirrored beside this market: it is not imported, and the market is
            // reduced from the fill events alone.
            let (step_size, step_price) = (imported.step_size, imported.step_price);
            if header.step_size != U256::from(step_size) {
                let why = format!(
                    "the book's step size {} is not the market config's {step_size}",
                    header.step_size
                );
                self.report.books_failed.push((*market, why));
            } else if header.step_price != U256::from(step_price) {
                let why = format!(
                    "the book's step price {} is not the market config's {step_price}",
                    header.step_price
                );
                self.report.books_failed.push((*market, why));
            } else {
                self.books.push(header);
            }
            imported.funding = decode_funding(*funding);
            self.state.set_market(*market, imported);
        }
        self.report.markets = count;
        Ok(())
    }

    /// The market ids of the state.
    fn market_ids(&self) -> Vec<u16> {
        (1..=self.report.markets).collect()
    }

    /// Positions and gaps.
    fn positions(&mut self) -> eyre::Result<()> {
        let (ctx, users, pm) = (self.ctx, self.users, self.ctx.import.perps_manager);
        let missing = |what: &str, market: u16, user: u32| {
            eyre!("the layout has no {what} for market {market}, user {user}")
        };
        let pairs: Vec<(u16, u32)> = self
            .market_ids()
            .into_iter()
            .flat_map(|market| (1..=users).map(move |user| (market, user)))
            .collect();
        let second = pairs
            .iter()
            .map(|(market, user)| {
                self.slots
                    .position_funding(*market, *user)
                    .ok_or_else(|| missing("position", *market, *user))
            })
            .collect::<eyre::Result<Vec<_>>>()?;
        let second = words(self.storage, pm, &second)?;
        let bitmap_slots = (1..=users)
            .flat_map(|user| {
                ["crossMarkets", "isolatedMarkets"].map(|mode| {
                    let path = [
                        Step::Member("portfolioByUserId"),
                        key(user.into()),
                        Step::Member(mode),
                        Step::Member("map"),
                        key(0),
                    ];
                    slot(&ctx.import, PORTFOLIO, &path)
                })
            })
            .collect::<eyre::Result<Vec<_>>>()?;
        let active: Vec<U256> = words(self.storage, pm, &bitmap_slots)?
            .chunks_exact(2)
            .map(|modes| modes[0] | modes[1])
            .collect();
        let held: Vec<(u16, u32, U256)> = pairs
            .into_iter()
            .zip(second)
            .filter(|((market, user), second)| {
                !second.is_zero() || active[*user as usize - 1].bit(usize::from(*market))
            })
            .map(|((market, user), second)| (market, user, second))
            .collect();
        let rest = held
            .iter()
            .map(|(market, user, _)| {
                let size = self.slots.position(*market, *user).map(|slots| slots[0]);
                let gaps = self.slots.gaps(*market, *user);
                Ok([
                    size.ok_or_else(|| missing("position", *market, *user))?,
                    gaps.ok_or_else(|| missing("resting gaps", *market, *user))?,
                ])
            })
            .collect::<eyre::Result<Vec<_>>>()?
            .concat();
        let rest = words(self.storage, pm, &rest)?;
        for ((market, user, second), rest) in held.into_iter().zip(rest.chunks_exact(2)) {
            let position = decode_position(rest[0], second);
            if position != Position::default() {
                self.report.positions += 1;
                self.report.nonzero_positions += u64::from(position.size != 0);
                self.state.set_position(market, user, position);
            }
            if !rest[1].is_zero() {
                self.report.gaps += 1;
                self.state.seed_gaps(market, user, decode_gaps(rest[1]));
            }
        }
        Ok(())
    }

    /// The margin scales of the trusted makers. The contract lists its makers nowhere, so the word of every user is read.
    fn maker_scales(&mut self) -> eyre::Result<()> {
        let users = 1..=self.users;
        let scales = import_maker_scales(self.storage, &self.ctx.import, users.clone())?;
        for (user, scale) in users.zip(scales) {
            if scale != 0 {
                self.state.set_maker_scale(user, scale);
            }
        }
        Ok(())
    }

    /// Collateral balances; then the collateral manager's balance of each token, which is the TVL, and the limits
    /// derived from it: the keeper's policy and the manager's global bucket (the per-token buckets are not held).
    ///
    /// The keeper sums the tokens the manager lists, so the list is read whole: a listed token the config lacks
    /// has balances this import would miss and a balance the TVL would, and is refused.
    fn collateral(&mut self) -> eyre::Result<()> {
        let (ctx, users) = (self.ctx, self.users);
        let (import, c) = (&ctx.import, &ctx.contracts);
        let listed = listed_tokens(self.storage, import, c.collateral_manager)?;
        if let Some(token) = listed
            .iter()
            .find(|token| ctx.tokens.iter().all(|(known, _)| known != *token))
        {
            return Err(eyre!(
                "the collateral manager lists token {token}, which the config's [tokens] does not: \
                 its decimals and balance slot are a config release"
            ));
        }
        for (token, decimals) in ctx.tokens {
            self.state.set_token_decimals(*token, *decimals);
            let slots = (1..=users)
                .map(|user| {
                    self.slots
                        .balance(*token, user)
                        .map(|at| at.slot)
                        .ok_or_else(|| eyre!("the layout has no collateral balance of user {user}"))
                })
                .collect::<eyre::Result<Vec<_>>>()?;
            for (user, word) in (1..=users).zip(words(self.storage, c.collateral_manager, &slots)?)
            {
                if !word.is_zero() {
                    self.report.balances += 1;
                    self.state.set_balance(*token, user, decode_balance(word));
                }
            }
        }
        for (token, _) in ctx.tokens {
            let (_, mapping) = ctx
                .balance_slots
                .iter()
                .find(|(held, _)| held == token)
                .ok_or_else(|| eyre!("the config gives no balance slot for token {token}"))?;
            let at = token_balance_slot(c.collateral_manager, *mapping);
            let word = words(self.storage, *token, &[at])?[0];
            // Decimals are set above, so the balance is taken.
            ensure!(
                self.state
                    .set_manager_balance(*token, decode_token_balance(word)),
                "the collateral manager's balance of token {token} was not taken: no decimals"
            );
            self.state
                .set_token_supported(*token, listed.contains(token));
        }
        self.report.manager_tvl = self
            .state
            .manager_tvl()
            .ok_or_else(|| eyre!("the collateral manager's balances do not sum"))?;
        const POLICY: [&str; 4] = [
            "tokenCapBps",
            "globalCapBps",
            "tokenWindowBlocks",
            "globalWindowBlocks",
        ];
        let paths = POLICY.map(|name| [Step::Member("policy"), Step::Member(name)]);
        let policy = members(
            self.storage,
            import,
            c.collateral_limit_keeper,
            LIMIT_KEEPER,
            paths,
        )?;
        let field = |i: usize| format!("the keeper's policy {}", POLICY[i]);
        self.state.set_limit_policy(Policy {
            token_cap_bps: narrow(policy[0], field(0))?,
            global_cap_bps: narrow(policy[1], field(1))?,
            token_window_blocks: narrow(policy[2], field(2))?,
            global_window_blocks: narrow(policy[3], field(3))?,
        });
        let bucket = ["capacity", "refillPerBlock", "enabled"]
            .map(|name| [Step::Member("globalBucket"), Step::Member(name)]);
        let bucket = members(self.storage, import, c.collateral_manager, GUARD, bucket)?;
        self.state.set_global_bucket(Bucket {
            capacity: narrow(bucket[0], "the global bucket's capacity")?,
            refill_per_block: narrow(bucket[1], "the global bucket's refillPerBlock")?,
            enabled: !bucket[2].is_zero(),
        });
        Ok(())
    }

    /// The growth discount of each market. A block before contracts v0.1.33 reads zero.
    fn growth_discounts(&mut self) -> eyre::Result<()> {
        let ctx = self.ctx;
        let markets = self.market_ids();
        let slots = markets
            .iter()
            .map(|market| {
                let path = [
                    Step::Scope(ctx.import.perps_manager),
                    Step::Member("growthDiscountBps"),
                    Step::Key(B256::from(U256::from(*market))),
                ];
                slot(&ctx.import, FEE, &path)
            })
            .collect::<eyre::Result<Vec<_>>>()?;
        let discounts = words(self.storage, ctx.contracts.fee_manager, &slots)?;
        for (market, word) in markets.into_iter().zip(discounts) {
            let discount = narrow(word, format!("the growth discount of market {market}"))?;
            self.state.set_growth_discount(market, discount);
        }
        Ok(())
    }

    /// Fee tiers of the perps protocol: the defaults, then those of the markets, the users and the relayers.
    fn fees(&mut self) -> eyre::Result<()> {
        let (ctx, users) = (self.ctx, self.users);
        let pm = ctx.import.perps_manager;
        let key32 = |n: u32| B256::from(U256::from(n));
        let defaults = ["defaultMakerFeeBps", "defaultTakerFeeBps"]
            .map(|name| [Step::Scope(pm), Step::Member(name)]);
        let defaults = members(
            self.storage,
            &ctx.import,
            ctx.contracts.fee_manager,
            FEE,
            defaults,
        )?;
        self.state
            .set_default_fees(signed(defaults[0], 2) as i16, signed(defaults[1], 2) as i16);
        let unset = FeeTier::default();
        let markets = self.market_ids();
        let keys: Vec<B256> = markets
            .iter()
            .map(|market| key32((*market).into()))
            .collect();
        for (market, tier) in
            markets
                .iter()
                .zip(fee_tiers(self.storage, ctx, "marketFeeTiers", &keys)?)
        {
            if tier != unset {
                self.report.fee_tiers += 1;
                self.state.set_market_fee_tier(*market, tier);
            }
        }
        let keys: Vec<B256> = (1..=users).map(key32).collect();
        for (user, tier) in (1..=users).zip(fee_tiers(self.storage, ctx, "feeTiers", &keys)?) {
            if tier != unset {
                self.report.fee_tiers += 1;
                self.state.set_fee_tier(user, tier);
            }
        }
        let keys: Vec<B256> = ctx.relayers.iter().map(Address::into_word).collect();
        for (relayer, tier) in
            ctx.relayers
                .iter()
                .zip(fee_tiers(self.storage, ctx, "relayerFeeTiers", &keys)?)
        {
            if tier != unset {
                self.report.fee_tiers += 1;
                self.report.relayers += 1;
                self.state.set_relayer_fee_tier(*relayer, tier);
            }
        }
        Ok(())
    }

    /// The oracle, then each market's book. Every gap a market holds was read where one can matter, so an
    /// account without an entry has none.
    fn oracle_and_books(&mut self) -> eyre::Result<()> {
        let (ctx, users) = (self.ctx, self.users);
        let (import, c) = (&ctx.import, &ctx.contracts);
        let count = oracle_market_count(self.storage, import, c.oracle)?;
        *self.state.oracle_mut() = import_oracle(self.storage, import, c.oracle, c.stork, count)?;
        for market in self.market_ids() {
            self.state.set_gaps_complete(market);
        }
        for (market, book) in import_books(self.storage, import, users, &self.books)? {
            match book {
                Ok(book) => {
                    self.report.books += 1;
                    self.state.set_book(market, book);
                }
                Err(error) => self
                    .report
                    .books_failed
                    .push((market, format!("{error:#}"))),
            }
        }
        Ok(())
    }
}

/// Retries a failed read for up to an hour, 30 seconds apart: an import is over a million slots, and the
/// archive node has stretches where it answers nothing. Reports progress every 100,000 words.
#[derive(Debug)]
pub struct Patient {
    inner: RpcStorage,
    words: u64,
    started: Instant,
}

impl Patient {
    /// Storage of the chain behind `rpc` as of the end of `block`: see [`RpcStorage::new`].
    pub fn new(rpc: Url, block: BlockId) -> Self {
        Self {
            inner: RpcStorage::new(rpc, block),
            words: 0,
            started: Instant::now(),
        }
    }

    /// The same, reading by `route` (the default is [`Route::Override`], which falls back to batches).
    #[must_use]
    pub fn with_route(mut self, route: Route) -> Self {
        self.inner = self.inner.with_route(route);
        self
    }

    /// HTTP requests sent so far.
    pub fn requests(&self) -> u32 {
        self.inner.requests()
    }
}

impl Storage for Patient {
    fn words(&mut self, contract: Address, slots: &[U256]) -> eyre::Result<Vec<U256>> {
        const ATTEMPTS: u32 = 120;
        let mut failures = 0;
        let words = loop {
            match self.inner.words(contract, slots) {
                Ok(words) => break words,
                // The node would answer the same again: waiting an hour changes nothing.
                Err(error) if is_untrusted(&error) => return Err(error),
                Err(error) if failures == ATTEMPTS => return Err(error),
                Err(error) => {
                    failures += 1;
                    warn!(
                        "storage read failed ({failures}/{ATTEMPTS}), retrying in 30 s: {error:#}"
                    );
                    tokio::task::block_in_place(|| std::thread::sleep(Duration::from_secs(30)));
                }
            }
        };
        let before = self.words;
        self.words += words.len() as u64;
        if self.words / 100_000 != before / 100_000 {
            info!(
                "{} words read, {} requests, {} s",
                self.words,
                self.inner.requests(),
                self.started.elapsed().as_secs()
            );
        }
        Ok(words)
    }
}
