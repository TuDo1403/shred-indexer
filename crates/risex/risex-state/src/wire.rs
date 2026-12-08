//! The snapshot encoding of [`State`], written out in revision 6's field order.
//!
//! bincode writes a struct as its fields in order, and revision 6 interleaves the parts: a shared field, a
//! perps field, a shared one again. Written out here, the order stays the same whatever the fields are grouped
//! in, so the grouping needs no revision bump. At the next bump the grouped structs derive the encoding and
//! this file goes. `touch`, `forgotten` and `user_markets` are not state and are not encoded. Every hash map or
//! set the encoding holds is written in key order (`ordered_map`), so the bytes are a function of the state.
//! `tests/snapshot.rs` pins the bytes, and walks the field names, so a struct here is named like `State`.

use crate::{
    HashMap, HashSet,
    book::Book,
    gaps::GapBook,
    ids::Side,
    limits::{Limits, Token},
    oracle::Oracle,
    perps::{Perps, TakerFill},
    position::Position,
    reduce::Inexact,
    shared::Shared,
    state::{Contracts, FeeTier, Market, State},
    touched::Report,
};
use alloy::primitives::{Address, I256};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::collections::BTreeSet;

/// A map's entries in key order. bincode writes a map as its length and its pairs in the order they come, and a
/// `HashMap` yields them in the order its seed gives, which differs from one process to the next: two equal
/// states would encode to different bytes, and two imports of one block would be "different anchors"
/// (`rise_history::add_anchor` compares bytes). The format is the map's own, so older files decode and the
/// revision does not move. Costs a sort of the references per map.
pub(crate) fn ordered_map<K: Ord + Serialize, V: Serialize, S: Serializer>(
    map: &HashMap<K, V>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    let mut pairs: Vec<_> = map.iter().collect();
    pairs.sort_unstable_by(|a, b| a.0.cmp(b.0));
    serializer.collect_map(pairs)
}

/// [`ordered_map`] for a set.
pub(crate) fn ordered_set<T: Ord + Serialize, S: Serializer>(
    set: &HashSet<T>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    let mut items: Vec<_> = set.iter().collect();
    items.sort_unstable();
    serializer.collect_seq(items)
}

#[derive(Serialize)]
#[serde(rename = "State")]
struct Out<'a> {
    contracts: &'a Contracts,
    #[serde(serialize_with = "ordered_map")]
    markets: &'a HashMap<u16, Market>,
    #[serde(serialize_with = "ordered_map")]
    positions: &'a HashMap<(u16, u32), Position>,
    #[serde(serialize_with = "ordered_map")]
    balances: &'a HashMap<(Address, u32), I256>,
    balance_tokens: &'a BTreeSet<Address>,
    #[serde(serialize_with = "ordered_map")]
    user_ids: &'a HashMap<Address, u32>,
    #[serde(serialize_with = "ordered_map")]
    accounts: &'a HashMap<u32, Address>,
    #[serde(serialize_with = "ordered_map")]
    fee_tiers: &'a HashMap<u32, FeeTier>,
    #[serde(serialize_with = "ordered_map")]
    relayer_fee_tiers: &'a HashMap<Address, FeeTier>,
    #[serde(serialize_with = "ordered_map")]
    market_fee_tiers: &'a HashMap<u16, FeeTier>,
    default_maker_fee: &'a i16,
    default_taker_fee: &'a i16,
    #[serde(serialize_with = "ordered_map")]
    tokens: &'a HashMap<Address, Token>,
    limits: &'a Limits,
    #[serde(serialize_with = "ordered_map")]
    books: &'a HashMap<u16, Book>,
    inexact: &'a Vec<(u16, u32, Inexact)>,
    oracle: &'a Oracle,
    now: &'a u64,
    gaps: &'a GapBook,
    isolated_unknown: &'a BTreeSet<(u16, u32)>,
    own_cancels: &'a Vec<(u16, u32, Side)>,
    taker_fills: &'a Vec<TakerFill>,
    sliced_closes: &'a Vec<(u16, u32)>,
    adjust_removed: &'a Vec<(u16, u64)>,
    opened_markets: &'a Vec<u16>,
}

#[derive(Deserialize)]
#[serde(rename = "State")]
struct In {
    contracts: Contracts,
    markets: HashMap<u16, Market>,
    positions: HashMap<(u16, u32), Position>,
    balances: HashMap<(Address, u32), I256>,
    balance_tokens: BTreeSet<Address>,
    user_ids: HashMap<Address, u32>,
    accounts: HashMap<u32, Address>,
    fee_tiers: HashMap<u32, FeeTier>,
    relayer_fee_tiers: HashMap<Address, FeeTier>,
    market_fee_tiers: HashMap<u16, FeeTier>,
    default_maker_fee: i16,
    default_taker_fee: i16,
    tokens: HashMap<Address, Token>,
    limits: Limits,
    books: HashMap<u16, Book>,
    inexact: Vec<(u16, u32, Inexact)>,
    oracle: Oracle,
    now: u64,
    gaps: GapBook,
    isolated_unknown: BTreeSet<(u16, u32)>,
    own_cancels: Vec<(u16, u32, Side)>,
    taker_fills: Vec<TakerFill>,
    sliced_closes: Vec<(u16, u32)>,
    adjust_removed: Vec<(u16, u64)>,
    opened_markets: Vec<u16>,
}

impl Serialize for State {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        Out {
            contracts: &self.shared.contracts,
            markets: &self.perps.markets,
            positions: &self.perps.positions,
            balances: &self.shared.balances,
            balance_tokens: &self.shared.balance_tokens,
            user_ids: &self.shared.user_ids,
            accounts: &self.shared.accounts,
            fee_tiers: &self.perps.fee_tiers,
            relayer_fee_tiers: &self.perps.relayer_fee_tiers,
            market_fee_tiers: &self.perps.market_fee_tiers,
            default_maker_fee: &self.perps.default_maker_fee,
            default_taker_fee: &self.perps.default_taker_fee,
            tokens: &self.shared.tokens,
            limits: &self.shared.limits,
            books: &self.perps.books,
            inexact: &self.perps.inexact,
            oracle: &self.shared.oracle,
            now: &self.shared.now,
            gaps: &self.perps.gaps,
            isolated_unknown: &self.perps.isolated_unknown,
            own_cancels: &self.perps.own_cancels,
            taker_fills: &self.perps.taker_fills,
            sliced_closes: &self.perps.sliced_closes,
            adjust_removed: &self.perps.adjust_removed,
            opened_markets: &self.perps.opened_markets,
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for State {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = In::deserialize(deserializer)?;
        Ok(Self {
            shared: Shared {
                contracts: s.contracts,
                now: s.now,
                oracle: s.oracle,
                user_ids: s.user_ids,
                accounts: s.accounts,
                balances: s.balances,
                balance_tokens: s.balance_tokens,
                tokens: s.tokens,
                limits: s.limits,
                touch: Report::default(),
            },
            perps: Perps {
                markets: s.markets,
                positions: s.positions,
                fee_tiers: s.fee_tiers,
                relayer_fee_tiers: s.relayer_fee_tiers,
                market_fee_tiers: s.market_fee_tiers,
                default_maker_fee: s.default_maker_fee,
                default_taker_fee: s.default_taker_fee,
                books: s.books,
                inexact: s.inexact,
                gaps: s.gaps,
                isolated_unknown: s.isolated_unknown,
                own_cancels: s.own_cancels,
                taker_fills: s.taker_fills,
                sliced_closes: s.sliced_closes,
                adjust_removed: s.adjust_removed,
                opened_markets: s.opened_markets,
                forgotten: Report::default(),
                user_markets: Default::default(),
            },
        })
    }
}
