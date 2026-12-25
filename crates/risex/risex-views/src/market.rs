//! One market's prices, funding and book depth.

use alloy::primitives::U256;
use risex_state::{
    book::Book,
    ids::Side,
    oracle::Prices,
    sol::LibTick::toPriceUnchecked,
    state::{Funding, State},
};

/// What a consumer reads of one market.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarketView {
    /// The market.
    pub market: u16,
    /// Index, mark and impact prices. `None` when the market has no mark at the state's block time.
    pub prices: Option<Prices>,
    /// The price of the mark feed alone.
    pub external_mark: Option<U256>,
    /// Accumulated funding, the current rate and when it was written.
    pub funding: Funding,
    /// Open interest, WAD.
    pub open_interest: u128,
    /// Price, WAD, of the highest level with open buy depth. `None` when there is none or no book.
    pub best_bid: Option<U256>,
    /// Price, WAD, of the lowest level with open sell depth.
    pub best_ask: Option<U256>,
}

/// The ticks and open steps of the orders of `side` that takers can still match. An order's side is its
/// own, so a level holding matched orders of one side and resting orders of the other counts once.
// shortcut: scans every order of the book, the per-side index of levels is not mirrored; add one if a
// consumer reads depth on a hot path.
fn open(book: &Book, side: Side) -> impl Iterator<Item = (u32, u32)> + '_ {
    book.orders()
        .filter(move |(id, _)| id.side() == side)
        .filter_map(|(id, order)| Some((order.tick, book.open_steps(id).filter(|open| *open > 0)?)))
}

/// The best bid and the best ask ticks of `book` among the orders takers can still match.
pub fn best_ticks(book: &Book) -> (Option<u32>, Option<u32>) {
    let ticks = |side| open(book, side).map(|(tick, _)| tick);
    (ticks(Side::Buy).max(), ticks(Side::Sell).min())
}

/// The view of `market`. `None` when the state has no such market.
pub fn market_view(state: &State, market: u16) -> Option<MarketView> {
    let config = state.market(market)?;
    let book = state.book(market);
    let (bid, ask) = book.map_or((None, None), best_ticks);
    let price = |tick: Option<u32>| Some(toPriceUnchecked(tick?, book?.step_price()));
    Some(MarketView {
        market,
        prices: state.prices(market),
        external_mark: state.external_mark(market),
        funding: config.funding,
        open_interest: config.open_interest,
        best_bid: price(bid),
        best_ask: price(ask),
    })
}

/// Open size, WAD, on `side` at prices at least as good as `price`, the bound included. `None` when the
/// market has no book.
///
/// @sol src/protocols/order-book/extensions/OrderBookViews.sol:35 getTotalSizeUntilPrice
/// @sol src/libraries/order-book/price-level-queue/LibPriceLevelQueue.sol:639 getTotalSizeUntilPrice
pub fn size_until_price(state: &State, market: u16, side: Side, price: U256) -> Option<U256> {
    let book = state.book(market)?;
    let steps: u64 = open(book, side)
        .filter(|(tick, _)| {
            let at = toPriceUnchecked(*tick, book.step_price());
            match side {
                Side::Buy => at >= price,
                Side::Sell => at <= price,
            }
        })
        .map(|(_, open)| u64::from(open))
        .sum();
    Some(U256::from(steps) * U256::from(book.step_size()))
}
