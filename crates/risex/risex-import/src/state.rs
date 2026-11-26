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
use risex_layout::{
    decode::{
        decode_balance, decode_fee_tier, decode_funding, decode_gaps, decode_market,
        decode_position, decode_token_balance, signed,
    },
    locate::{Step, address_set_contains, locate, token_balance_slot},
    ns::{
        ACCOUNT_REGISTRY, FEE, FUNDING_RATE, GUARD, LIMIT_KEEPER, MARKET_BOOK, PERPS_MARKET,
        PORTFOLIO, TOKEN, TRADING_ACCOUNT, key,
    },
};
use risex_state::{
    limits::{Bucket, Policy},
    position::Position,
    state::{Contracts, FeeTier, State},
};
use serde::Serialize;
use tracing::{info, warn};
use url::Url;

use crate::{
    import::{
        ImportCtx, Route, RpcStorage, Storage, import_book, import_oracle, members,
        oracle_market_count, user_count,
    },
    reader::{OVERRIDE_CHUNK, OVERRIDE_CONCURRENT, is_untrusted},
};

/// Slots asked of the storage in one call: a failed call is retried whole, so this bounds what a failure
/// costs. It is a whole wave of the override route's calls (50,000 slots, 16 in flight), because the calls
/// of this helper run one after another: asking for fewer leaves calls in flight idle. A failure then costs
/// about ten seconds of reads on the override route; on the batch route it redoes up to 8,000 batches, which
/// is minutes, and is rare, since each batch is already tried four times before the call fails.
pub const CHUNK: usize = OVERRIDE_CHUNK * OVERRIDE_CONCURRENT;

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

/// Fails on a storage error and remembers that it did: a book whose import failed because the node did
/// not answer is not a book the mirror cannot hold.
struct Tracked<'a, S> {
    inner: &'a mut S,
    failed: bool,
}

impl<S: Storage> Storage for Tracked<'_, S> {
    fn words(&mut self, contract: Address, slots: &[U256]) -> eyre::Result<Vec<U256>> {
        let words = self.inner.words(contract, slots);
        self.failed |= words.is_err();
        words
    }
}

/// The slot holding the member at `path`.
fn slot(ctx: &ImportCtx<'_>, namespace: &str, path: &[Step<'_>]) -> eyre::Result<U256> {
    locate(ctx.roots, ctx.layout, namespace, path)
        .map(|at| at.slot)
        .ok_or_else(|| eyre!("the layout has no {namespace} member at {path:?}"))
}

/// The words at `slots`, in order.
fn words(storage: &mut impl Storage, contract: Address, slots: &[U256]) -> eyre::Result<Vec<U256>> {
    let mut words = Vec::with_capacity(slots.len());
    for chunk in slots.chunks(CHUNK) {
        let read = storage.words(contract, chunk)?;
        ensure!(
            read.len() == chunk.len(),
            "asked for {} storage words, got {}",
            chunk.len(),
            read.len()
        );
        words.extend(read);
    }
    Ok(words)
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

/// Reads every field of [`State`] at the storage's block.
///
/// Positions are found by the second position word of every (market, user): leverage and margin mode
/// outlive a flat position, and both live there. A position whose second word is zero (opened before the
/// market's first funding settlement, with no leverage set) is found through the account's active-market
/// bitmaps instead. The first word and the gaps are read only for the accounts found either way.
#[expect(
    clippy::too_many_lines,
    reason = "long before the limit was set; splitting it is left for a later change (docs/audit/2026-11-refactor.md)"
)]
pub fn import_state(
    storage: &mut impl Storage,
    ctx: &BootstrapCtx<'_>,
) -> eyre::Result<(State, ImportReport)> {
    let (import, c) = (&ctx.import, &ctx.contracts);
    let pm = import.perps_manager;
    let mut state = State::new(*c);
    let mut report = ImportReport::default();
    let key32 = |n: u32| B256::from(U256::from(n));

    // 1. The registry: ids run from 1 to the counter; the addresses are packed end to end, 20 bytes each,
    //    big-endian across consecutive words (`LibPackedAddressVector`).
    let users = user_count(storage, import)?;
    report.users = users;
    let packed = (0..(users as usize * 20).div_ceil(32))
        .map(|index| {
            let path = [Step::Member("s_packedAddresses"), key(index as u64)];
            slot(import, ACCOUNT_REGISTRY, &path)
        })
        .collect::<eyre::Result<Vec<_>>>()?;
    let stream: Vec<u8> = words(storage, import.account_registry, &packed)?
        .iter()
        .flat_map(|word| word.to_be_bytes::<32>())
        .collect();
    for (user, account) in (1..=users).zip(stream.chunks_exact(20)) {
        let account = Address::from_slice(account);
        ensure!(
            !account.is_zero(),
            "user id {user} has no address in the registry"
        );
        state.register(account, user);
    }

    // 2. Markets: config and open interest, funding, and the book's grid.
    let count = oracle_market_count(storage, import, c.oracle)?;
    // One word of an active-market bitmap covers ids 0 to 255.
    ensure!(count < 256, "{count} markets: more than one bitmap word");
    let market_slots = (1..=count)
        .flat_map(|market| {
            let base = [Step::Member("marketById"), key(market.into())];
            let config = |name| [&base[..], &[Step::Member("config"), Step::Member(name)]].concat();
            [
                config("quote"),
                config("stepSize"),
                [&base[..], &[Step::Member("openInterest")]].concat(),
            ]
            .map(|path| slot(import, PERPS_MARKET, &path))
        })
        .collect::<eyre::Result<Vec<_>>>()?;
    let market_words = words(storage, pm, &market_slots)?;
    let funding_slots = (1..=count)
        .map(|market| {
            let path = [
                Step::Member("marketState"),
                key(market.into()),
                Step::Member("accumulated"),
            ];
            slot(import, FUNDING_RATE, &path)
        })
        .collect::<eyre::Result<Vec<_>>>()?;
    let funding_words = words(storage, c.funding, &funding_slots)?;
    let grid_paths: Vec<Vec<Step<'_>>> = (1..=count)
        .flat_map(|market| {
            ["stepSize", "stepPrice"].map(|name| {
                vec![
                    Step::Scope(pm),
                    Step::Member("bookByMarketId"),
                    key(market.into()),
                    Step::Member("queue"),
                    Step::Member("config"),
                    Step::Member(name),
                ]
            })
        })
        .collect();
    let grids = members(
        storage,
        import,
        import.orders_manager,
        MARKET_BOOK,
        &grid_paths,
    )?;
    let mut markets = Vec::new();
    for (((market, config), funding), grid) in (1..=count)
        .zip(market_words.chunks_exact(3))
        .zip(&funding_words)
        .zip(grids.chunks_exact(2))
    {
        let mut imported = decode_market(config[0], config[1], config[2]);
        // An id the perps manager never opened has no quote token.
        if imported.quote_token.is_zero() {
            continue;
        }
        // The matching engine works on the book's grid and the fill formulas on the market's. A book on
        // another grid cannot be mirrored beside this market: it is not imported, and the market is
        // reduced from the fill events alone.
        if grid[0] != U256::from(imported.step_size) {
            let why = format!(
                "the book's step size {} is not the market config's {}",
                grid[0], imported.step_size
            );
            report.books_failed.push((market, why));
        } else if grid[1] != U256::from(imported.step_price) {
            let why = format!(
                "the book's step price {} is not the market config's {}",
                grid[1], imported.step_price
            );
            report.books_failed.push((market, why));
        }
        imported.funding = decode_funding(*funding);
        state.set_market(market, imported);
        markets.push(market);
    }
    report.markets = markets.len() as u16;

    // 3. Positions and gaps.
    let account_slot = |market: u16, user: u32, part: &'static str, member: &'static str| {
        let path = [
            Step::Member("tradingAccountByMarketId"),
            key(market.into()),
            key(user.into()),
            Step::Member(part),
            Step::Member(member),
        ];
        slot(import, TRADING_ACCOUNT, &path)
    };
    let pairs: Vec<(u16, u32)> = markets
        .iter()
        .flat_map(|market| (1..=users).map(|user| (*market, user)))
        .collect();
    let second = pairs
        .iter()
        .map(|(market, user)| account_slot(*market, *user, "position", "lastFundingPayment"))
        .collect::<eyre::Result<Vec<_>>>()?;
    let second = words(storage, pm, &second)?;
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
                slot(import, PORTFOLIO, &path)
            })
        })
        .collect::<eyre::Result<Vec<_>>>()?;
    let active: Vec<U256> = words(storage, pm, &bitmap_slots)?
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
        .flat_map(|(market, user, _)| {
            [
                account_slot(*market, *user, "position", "size"),
                account_slot(*market, *user, "restingGaps", "bid"),
            ]
        })
        .collect::<eyre::Result<Vec<_>>>()?;
    let rest = words(storage, pm, &rest)?;
    for ((market, user, second), rest) in held.into_iter().zip(rest.chunks_exact(2)) {
        let position = decode_position(rest[0], second);
        if position != Position::default() {
            report.positions += 1;
            report.nonzero_positions += u64::from(position.size != 0);
            state.set_position(market, user, position);
        }
        if !rest[1].is_zero() {
            report.gaps += 1;
            state.seed_gaps(market, user, decode_gaps(rest[1]));
        }
    }

    // 4. Collateral balances.
    for (token, decimals) in ctx.tokens {
        state.set_token_decimals(*token, *decimals);
        let slots = (1..=users)
            .map(|user| {
                let path = [
                    Step::Member("balance"),
                    Step::Key(token.into_word()),
                    key(user.into()),
                ];
                slot(import, TOKEN, &path)
            })
            .collect::<eyre::Result<Vec<_>>>()?;
        for (user, word) in (1..=users).zip(words(storage, c.collateral_manager, &slots)?) {
            if !word.is_zero() {
                report.balances += 1;
                state.set_balance(*token, user, decode_balance(word));
            }
        }
    }

    // 4b. The collateral manager's balance of each token, which is the TVL, and the limits derived from it: the
    //     keeper's policy and the manager's global bucket (the per-token buckets are not held).
    for (token, _) in ctx.tokens {
        let (_, mapping) = ctx
            .balance_slots
            .iter()
            .find(|(held, _)| held == token)
            .ok_or_else(|| eyre!("the config gives no balance slot for token {token}"))?;
        let at = token_balance_slot(c.collateral_manager, *mapping);
        let word = words(storage, *token, &[at])?[0];
        state.set_manager_balance(*token, decode_token_balance(word));
        // The keeper sums the tokens the manager lists, not every one the config follows.
        let set = slot(
            import,
            TOKEN,
            &[Step::Member("supportedTokens"), Step::Member("_spacer")],
        )?;
        let listed = address_set_contains(set, *token, |at| {
            words(storage, c.collateral_manager, &[at]).map(|read| read[0])
        })?;
        state.set_token_supported(*token, listed);
    }
    report.manager_tvl = state
        .manager_tvl()
        .ok_or_else(|| eyre!("the collateral manager's balances do not sum"))?;
    let policy = [
        "tokenCapBps",
        "globalCapBps",
        "tokenWindowBlocks",
        "globalWindowBlocks",
    ]
    .map(|name| vec![Step::Member("policy"), Step::Member(name)]);
    let policy = members(
        storage,
        import,
        c.collateral_limit_keeper,
        LIMIT_KEEPER,
        &policy,
    )?;
    // `members` cut each one to its width: the casts keep what is there.
    state.set_limit_policy(Policy {
        token_cap_bps: policy[0].to(),
        global_cap_bps: policy[1].to(),
        token_window_blocks: policy[2].to(),
        global_window_blocks: policy[3].to(),
    });
    let bucket = ["capacity", "refillPerBlock", "enabled"]
        .map(|name| vec![Step::Member("globalBucket"), Step::Member(name)]);
    let bucket = members(storage, import, c.collateral_manager, GUARD, &bucket)?;
    state.set_global_bucket(Bucket {
        capacity: bucket[0].to(),
        refill_per_block: bucket[1].to(),
        enabled: !bucket[2].is_zero(),
    });

    // 5. Fee tiers of the perps protocol.
    let defaults = ["defaultMakerFeeBps", "defaultTakerFeeBps"]
        .map(|name| vec![Step::Scope(pm), Step::Member(name)]);
    let defaults = members(storage, import, c.fee_manager, FEE, &defaults)?;
    state.set_default_fees(signed(defaults[0], 2) as i16, signed(defaults[1], 2) as i16);
    let unset = FeeTier::default();
    let keys: Vec<B256> = markets
        .iter()
        .map(|market| key32((*market).into()))
        .collect();
    for (market, tier) in markets
        .iter()
        .zip(fee_tiers(storage, ctx, "marketFeeTiers", &keys)?)
    {
        if tier != unset {
            report.fee_tiers += 1;
            state.set_market_fee_tier(*market, tier);
        }
    }
    let keys: Vec<B256> = (1..=users).map(key32).collect();
    for (user, tier) in (1..=users).zip(fee_tiers(storage, ctx, "feeTiers", &keys)?) {
        if tier != unset {
            report.fee_tiers += 1;
            state.set_fee_tier(user, tier);
        }
    }
    let keys: Vec<B256> = ctx.relayers.iter().map(Address::into_word).collect();
    for (relayer, tier) in
        ctx.relayers
            .iter()
            .zip(fee_tiers(storage, ctx, "relayerFeeTiers", &keys)?)
    {
        if tier != unset {
            report.fee_tiers += 1;
            report.relayers += 1;
            state.set_relayer_fee_tier(*relayer, tier);
        }
    }

    // 6. The oracle, then each market's book. Every gap a market holds was read above where one can
    //    matter, so an account without an entry has none.
    *state.oracle_mut() = import_oracle(storage, import, c.oracle, c.stork, count)?;
    for market in markets {
        state.set_gaps_complete(market);
        if report
            .books_failed
            .iter()
            .any(|(failed, _)| *failed == market)
        {
            continue;
        }
        let mut tracked = Tracked {
            inner: &mut *storage,
            failed: false,
        };
        match import_book(&mut tracked, import, market) {
            Ok(book) => {
                report.books += 1;
                state.set_book(market, book);
            }
            Err(error) if tracked.failed => return Err(error),
            Err(error) => report.books_failed.push((market, format!("{error:#}"))),
        }
    }
    Ok((state, report))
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
