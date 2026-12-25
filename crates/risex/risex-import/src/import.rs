//! What every import reads through: the [`Storage`] trait and its fixed [`MapStorage`], the [`ImportCtx`] that says
//! where the layout puts things, the checked reads built on them, and the reads of the oracle and of the resting
//! gaps, which need no book. The books are `book.rs`, the whole state `state.rs`.

use std::{collections::BTreeMap, fmt::Display};

use alloy::primitives::{Address, B256, I256, U256};
use eyre::{ensure, eyre};
use risex_layout::{
    decode::{decode_gaps, signed},
    fields::Slots,
    layout::Layout,
    locate::{Step, entry_slot, extract, locate},
    ns::{ACCOUNT_REGISTRY, FEEDS, PERPS_ORACLE, TRUSTED_MAKER, key},
    roots::Roots,
};
use risex_state::{gaps::Gaps, oracle::Oracle, state::Contracts};

use crate::reader::{OVERRIDE_CHUNK, OVERRIDE_CONCURRENT};

/// The mapping slot of Stork's latest value per feed id (M§2.9): the word is `quantizedValue << 64 | timestampNs`.
/// A code constant where a token's balance slot is configuration: there is one Stork, and a token's slot differs
/// from one token to the next.
const STORK_VALUES_SLOT: u8 = 3;

/// The most users an import accepts. The registry's counter is a `uint32` the layout may read from the wrong slot,
/// and a counter that large would make the import ask for billions of slots. There are tens of thousands of users
/// today; a counter above this is a layout that does not match the deployment, not a registry to read.
pub(crate) const MAX_USERS: u32 = 1 << 22;

/// Slots asked of the storage in one call: a failed call is retried whole, so this bounds what a failure
/// costs. It is a whole wave of the override route's calls (50,000 slots, 16 in flight), because the calls
/// of [`words`] run one after another: asking for fewer leaves calls in flight idle. A failure then costs
/// about ten seconds of reads on the override route; on the batch route it redoes up to 8,000 batches, which
/// is minutes, and is rare, since each batch is already tried four times before the call fails.
pub(crate) const CHUNK: usize = OVERRIDE_CHUNK * OVERRIDE_CONCURRENT;

/// Reads storage words. The importer never sees the network.
pub trait Storage {
    /// The words at `slots` of `contract`, in the same order: exactly one word for each slot, which the importer
    /// checks once, in `words`.
    fn words(&mut self, contract: Address, slots: &[U256]) -> eyre::Result<Vec<U256>>;
}

pub use crate::rpc::{Route, RpcStorage, retry};

/// A fixed map, for tests and for reading a recorded pre-state. A slot it does not hold reads as zero.
#[derive(Debug, Default)]
pub struct MapStorage(pub BTreeMap<(Address, U256), U256>);

impl Storage for MapStorage {
    fn words(&mut self, contract: Address, slots: &[U256]) -> eyre::Result<Vec<U256>> {
        Ok(slots
            .iter()
            .map(|slot| self.0.get(&(contract, *slot)).copied().unwrap_or_default())
            .collect())
    }
}

/// Where the books live.
#[derive(Debug, Clone, Copy)]
pub struct ImportCtx<'a> {
    /// Namespace roots.
    pub roots: &'a Roots,
    /// Storage layout.
    pub layout: &'a Layout,
    /// The contract holding the books.
    pub orders_manager: Address,
    /// The protocol whose books are read.
    pub perps_manager: Address,
    /// The contract holding the user id counter.
    pub account_registry: Address,
}

impl<'a> ImportCtx<'a> {
    /// The context of the deployment whose contracts are `contracts`: the one place the three addresses are copied.
    pub const fn new(roots: &'a Roots, layout: &'a Layout, contracts: &Contracts) -> Self {
        Self {
            roots,
            layout,
            orders_manager: contracts.orders_manager,
            perps_manager: contracts.perps_manager,
            account_registry: contracts.account_registry,
        }
    }
}

/// `word` as the integer of type `T` the reducer keeps the field `what` in. A word too wide for it is a layout that
/// does not match the deployment: it is an error that says so, not a panic.
pub(crate) fn narrow<T: TryFrom<U256>>(word: U256, what: impl Display) -> eyre::Result<T> {
    T::try_from(word).map_err(|_| {
        eyre!(
            "{what} reads {word:#x}, too wide for the field: the layout and the deployment disagree"
        )
    })
}

/// The words at `slots`, in order, at most [`CHUNK`] slots to a call.
pub(crate) fn words(
    storage: &mut impl Storage,
    contract: Address,
    slots: &[U256],
) -> eyre::Result<Vec<U256>> {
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

/// The values of the members at `paths` of `namespace` in `contract`, in order, each slot read once.
pub(crate) fn members<'a, P: AsRef<[Step<'a>]>>(
    storage: &mut impl Storage,
    ctx: &ImportCtx<'_>,
    contract: Address,
    namespace: &str,
    paths: impl IntoIterator<Item = P>,
) -> eyre::Result<Vec<U256>> {
    let at = paths
        .into_iter()
        .map(|path| {
            locate(ctx.roots, ctx.layout, namespace, path.as_ref()).ok_or_else(|| {
                eyre!(
                    "the layout has no {namespace} member at {:?}",
                    path.as_ref()
                )
            })
        })
        .collect::<eyre::Result<Vec<_>>>()?;
    let mut slots: Vec<U256> = at.iter().map(|at| at.slot).collect();
    slots.sort_unstable();
    slots.dedup();
    let words = words(storage, contract, &slots)?;
    // Every member's slot is in `slots`, which is sorted: its word is where the slot would be inserted.
    Ok(at
        .iter()
        .map(|at| extract(words[slots.partition_point(|slot| *slot < at.slot)], at))
        .collect())
}

/// The user id counter of the registry: every assigned id is at most this. More than 2^22 is an error.
pub fn user_count(storage: &mut impl Storage, ctx: &ImportCtx<'_>) -> eyre::Result<u32> {
    let path = [Step::Member("s_currentUserId")];
    let users = members(storage, ctx, ctx.account_registry, ACCOUNT_REGISTRY, [path])?;
    let users: u32 = narrow(users[0], "the registry's s_currentUserId")?;
    ensure!(
        users <= MAX_USERS,
        "the registry's s_currentUserId is {users}, over the {MAX_USERS} an import accepts: the layout and the deployment disagree, or the registry has outgrown the limit"
    );
    Ok(users)
}

/// The highest market id the oracle has state for (`maxMarketId`).
pub fn oracle_market_count(
    storage: &mut impl Storage,
    ctx: &ImportCtx<'_>,
    oracle: Address,
) -> eyre::Result<u16> {
    let path = [Step::Member("maxMarketId")];
    narrow(
        members(storage, ctx, oracle, PERPS_ORACLE, [path])?[0],
        "the oracle's maxMarketId",
    )
}

/// The oracle's inputs of the mark as storage holds them (M§2.1, M§6.1): the two words of each market
/// `1..=markets`, the price id and policy word of each feed a market is bound to, and Stork's word for
/// that id. A feed's freshness limit is its own `maxAgeSeconds`, not the market's cached read limit.
pub fn import_oracle(
    storage: &mut impl Storage,
    ctx: &ImportCtx<'_>,
    oracle: Address,
    stork: Address,
    markets: u16,
) -> eyre::Result<Oracle> {
    const MARKET: [(&str, &str); 7] = [
        ("price", "impactBidPrice"),
        ("price", "impactAskPrice"),
        ("price", "externalIndexFeedSlot"),
        ("price", "externalMarkFeedSlot"),
        ("ema", "premiumEma"),
        // v0.1.31; a byte that was padding before, so it reads false at older blocks.
        ("price", "delisted"),
        // v0.1.32, and padding before, in the same way.
        ("price", "tradingHalted"),
    ];
    const FEED: [&str; 6] = [
        "priceId",
        "fallbackPrice",
        "fallbackTimestampNs",
        "halted",
        "maxAgeSeconds",
        "fallbackOnly",
    ];
    let paths: Vec<Vec<Step<'_>>> = (1..=markets)
        .flat_map(|market| {
            MARKET.map(|(part, member)| {
                vec![
                    Step::Member("markets"),
                    Step::Index(market.into()),
                    Step::Member(part),
                    Step::Member(member),
                ]
            })
        })
        .collect();
    let values = members(storage, ctx, oracle, PERPS_ORACLE, &paths)?;

    let mut result = Oracle::default();
    // Feed slot to price id; slot 0 means "not bound".
    let mut feeds: BTreeMap<u64, B256> = BTreeMap::new();
    let mut bindings = Vec::with_capacity(usize::from(markets));
    for (market, v) in (1..=markets).zip(values.chunks_exact(MARKET.len())) {
        let state = result.market_mut(market);
        state.impact_bid = v[0];
        state.impact_ask = v[1];
        // An int96 on chain.
        state.premium_ema = signed(v[4], 12);
        state.delisted = !v[5].is_zero();
        state.trading_halted = !v[6].is_zero();
        let slot = |word, what| narrow::<u64>(word, format!("market {market}'s {what} feed slot"));
        let (index, mark) = (slot(v[2], "index")?, slot(v[3], "mark")?);
        feeds.extend(
            [index, mark]
                .into_iter()
                .filter(|slot| *slot != 0)
                .map(|slot| (slot, B256::ZERO)),
        );
        bindings.push((market, index, mark));
    }

    let slots: Vec<u64> = feeds.keys().copied().collect();
    let paths: Vec<Vec<Step<'_>>> = slots
        .iter()
        .flat_map(|slot| {
            FEED.map(|member| {
                vec![
                    Step::Member("feeds"),
                    Step::Index(*slot),
                    Step::Member(member),
                ]
            })
        })
        .collect();
    let values = members(storage, ctx, oracle, FEEDS, &paths)?;
    for (slot, v) in slots.iter().zip(values.chunks_exact(FEED.len())) {
        let id = B256::from(v[0]);
        feeds.insert(*slot, id);
        let feed = result.feed_mut(id);
        feed.fallback_price = v[1];
        feed.fallback_timestamp_ns = narrow(v[2], format!("feed {id}'s fallbackTimestampNs"))?;
        feed.halted = !v[3].is_zero();
        feed.max_age_secs = narrow(v[4], format!("feed {id}'s maxAgeSeconds"))?;
        feed.fallback_only = !v[5].is_zero();
    }
    let ids: Vec<B256> = feeds.values().copied().collect();
    let stork_slots: Vec<U256> = ids
        .iter()
        .map(|id| entry_slot(*id, U256::from(STORK_VALUES_SLOT)))
        .collect();
    let words = storage.words(stork, &stork_slots)?;
    ensure!(
        words.len() == ids.len(),
        "asked for {} Stork words, got {}",
        ids.len(),
        words.len()
    );
    for (id, word) in ids.into_iter().zip(words) {
        let feed = result.feed_mut(id);
        feed.stork_timestamp_ns = word.as_limbs()[0];
        // The high 192 bits are an int192: an arithmetic shift keeps its sign.
        feed.stork_value = I256::from_raw(word).asr(64);
    }
    for (market, index, mark) in bindings {
        let state = result.market_mut(market);
        state.index_feed = feeds.get(&index).copied();
        state.mark_feed = feeds.get(&mark).copied();
    }
    Ok(result)
}

/// The non-zero `restingGaps` of users `1..=users` in one market (M§4.1). A gap outlives the orders it was
/// written for, so every trading account is read, not only those with an order.
pub fn import_gaps(
    storage: &mut impl Storage,
    slots: &Slots<'_>,
    market: u16,
    users: u32,
) -> eyre::Result<Vec<(u32, Gaps)>> {
    let at = (1..=users)
        .map(|user| {
            slots.gaps(market, user).ok_or_else(|| {
                eyre!("the layout has no restingGaps of market {market} in one word")
            })
        })
        .collect::<eyre::Result<Vec<_>>>()?;
    let words = words(storage, slots.perps_manager, &at)?;
    Ok((1..=users)
        .zip(words)
        .map(|(user, word)| (user, decode_gaps(word)))
        .filter(|(_, gaps)| *gaps != Gaps::default())
        .collect())
}

/// The margin scale of each of `users`, in order (contracts v0.1.32; no older release writes the storage, so it reads
/// 0, the full margin, before).
pub fn import_maker_scales(
    storage: &mut impl Storage,
    ctx: &ImportCtx<'_>,
    users: impl IntoIterator<Item = u32>,
) -> eyre::Result<Vec<u32>> {
    let paths = users.into_iter().map(|user| {
        [
            Step::Member("makers"),
            key(user.into()),
            Step::Member("marginScale"),
        ]
    });
    members(storage, ctx, ctx.perps_manager, TRUSTED_MAKER, paths)?
        .into_iter()
        .map(|scale| narrow(scale, "a trusted maker's marginScale"))
        .collect()
}
