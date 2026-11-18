//! Every account's view in one pass over the state.

use crate::HashMap;
use std::collections::{BTreeMap, BTreeSet};

use risex_state::{book::ProjectedChunk, margin::Health, state::State};

use crate::account::{AccountView, fold_with};

/// The view of every account that has a position with a size, an order or a collateral balance, in
/// ascending user id. (A pending chunk belongs to an order the book still holds.) An account whose only
/// trace is an order in a market without a book is not found.
///
/// One pass over the positions, the balances and each book's orders finds every account's active
/// markets, and each book's pending fills are projected once, not once per account.
pub fn sweep(state: &State) -> Vec<AccountView> {
    let mut active: BTreeMap<u32, BTreeSet<u16>> = BTreeMap::new();
    for ((_, user), balance) in state.balances() {
        if !balance.is_zero() {
            active.entry(user).or_default();
        }
    }
    for ((market, user), position) in state.positions() {
        if position.size != 0 {
            active.entry(user).or_default().insert(market);
        }
    }
    // Per market: the pending chunks of each maker, or `None` when the book's fills cannot be projected.
    let mut pending: HashMap<u16, Option<HashMap<u32, Vec<ProjectedChunk>>>> = HashMap::default();
    for (market, book) in state.books() {
        for (id, _) in book.orders() {
            active.entry(id.owner()).or_default().insert(market);
        }
        let by_maker = book.projected_fills().ok().map(|fills| {
            let mut by_maker: HashMap<u32, Vec<ProjectedChunk>> = HashMap::default();
            for (maker, chunk) in fills {
                by_maker.entry(maker.owner()).or_default().push(chunk);
            }
            by_maker
        });
        pending.insert(market, by_maker);
    }
    // Whether an account rests orders in a market without a book is unknown: it is a leg of every account.
    let bookless: Vec<u16> = state
        .markets()
        .map(|(id, _)| id)
        .filter(|&id| state.book(id).is_none())
        .collect();
    active
        .into_iter()
        .map(|(user, mut markets)| {
            markets.extend(&bookless);
            let markets: Vec<u16> = markets.into_iter().collect();
            fold_with(
                state,
                user,
                &markets,
                |market, _| {
                    let by_maker = pending.get(&market)?.as_ref()?;
                    Some(by_maker.get(&user).map_or(&[][..], Vec::as_slice))
                },
                false,
            )
        })
        .collect()
}

/// The accounts of a sweep that are not healthy: `(user, market, health)`, the market `None` for the
/// account's Cross balance and `Some` for an Isolated position.
pub fn unhealthy(views: &[AccountView]) -> Vec<(u32, Option<u16>, Health)> {
    let mut rows = Vec::new();
    for view in views {
        let cross = view.cross_health.map(|health| (None, health));
        let isolated = view
            .markets
            .iter()
            .filter_map(|leg| Some((Some(leg.market), leg.isolated_health?)));
        for (market, health) in cross.into_iter().chain(isolated) {
            if health != Health::Healthy {
                rows.push((view.user, market, health));
            }
        }
    }
    rows
}
