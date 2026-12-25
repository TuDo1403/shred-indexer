//! The rows: each invariant, and the function that answers it for one owner.

use std::{collections::BTreeSet, fmt::Debug};

use alloy::primitives::{I256, U256};
use risex_state::{
    HashMap,
    book::{Book, ProjectedChunk},
    sol::LibMathHelper::toWad,
    state::State,
};
use risex_views::{AccountView, account_view, best_ticks, sweep};

use crate::{Cost, Kind, Level, Owner, Rule, Venue, Verdict};

/// Every rule, in the order a pass reports them.
pub const RULES: &[Rule] = &[
    Rule {
        id: "account.equity_not_negative",
        alert: "account_equity_not_negative",
        level: Level::Account,
        kind: Kind::Protocol,
        cost: Cost::Cheap,
        // Counted (the negative-equity gauge and its alert), never paged: the contracts allow it while a position is
        // liquidatable.
        alarm: false,
        // The indexer's own bad-debt check, not a contracts invariant.
        cites: "",
        check: equity_not_negative,
    },
    Rule {
        id: "account.spot_not_negative",
        alert: "account_spot_not_negative",
        level: Level::SpotAccount,
        kind: Kind::Protocol,
        cost: Cost::Cheap,
        alarm: true,
        // The guard of a withdrawal: the contracts have no spot invariant suite at v0.1.33.
        cites: "TokenManager._executeWithdraw: InsufficientBalance",
        check: spot_not_negative,
    },
    Rule {
        id: "book.perps.bid_below_ask",
        alert: "book_perps_bid_below_ask",
        level: Level::Book,
        kind: Kind::Protocol,
        cost: Cost::Full,
        alarm: true,
        cites: "OrderbookInvariants.invariant_best_bid_below_best_ask",
        check: |state, owner| of_venue(state, owner, Venue::Perps, bid_below_ask),
    },
    Rule {
        id: "book.spot.bid_below_ask",
        alert: "book_spot_bid_below_ask",
        level: Level::Book,
        kind: Kind::Protocol,
        cost: Cost::Full,
        alarm: true,
        // The suite runs on perps books; spot has the same order book.
        cites: "OrderbookInvariants.invariant_best_bid_below_best_ask",
        check: |state, owner| of_venue(state, owner, Venue::Spot, bid_below_ask),
    },
    Rule {
        id: "book.perps.totals_match_scratch",
        alert: "book_perps_totals_match_scratch",
        level: Level::Book,
        kind: Kind::Mirror,
        cost: Cost::Full,
        alarm: true,
        cites: "",
        check: |state, owner| of_venue(state, owner, Venue::Perps, totals_match_scratch),
    },
    Rule {
        id: "book.spot.totals_match_scratch",
        alert: "book_spot_totals_match_scratch",
        level: Level::Book,
        kind: Kind::Mirror,
        cost: Cost::Full,
        alarm: true,
        cites: "",
        check: |state, owner| of_venue(state, owner, Venue::Spot, totals_match_scratch),
    },
    Rule {
        id: "market.open_interest_is_positions",
        alert: "market_open_interest_is_positions",
        level: Level::Market,
        kind: Kind::Protocol,
        cost: Cost::Full,
        alarm: true,
        cites: "PositionInvariants.invariant_open_interest_tracks_all_positions",
        check: open_interest_is_positions,
    },
    Rule {
        id: "pool.manager_covers_collateral",
        alert: "pool_manager_covers_collateral",
        level: Level::Pool,
        kind: Kind::Protocol,
        cost: Cost::Full,
        alarm: true,
        cites: "SolvencyInvariants.invariant_usdc_balance_covers_projected_withdrawable",
        check: manager_covers_collateral,
    },
    Rule {
        id: "global.user_markets_superset",
        alert: "global_user_markets_superset",
        level: Level::Global,
        kind: Kind::Mirror,
        cost: Cost::Full,
        alarm: true,
        cites: "",
        check: user_markets_superset,
    },
];

/// The account does not owe more than it holds: neither its Cross balance nor an Isolated position's own balance
/// is below zero. Settled collateral alone is not the test: it is below zero for a healthy account whose open
/// positions' unsettled value covers it.
fn equity_not_negative(state: &State, owner: Owner) -> Verdict {
    let Owner::Account(user) = owner else {
        return Verdict::Unknown;
    };
    let view = account_view(state, user);
    let Some(balances) = view.balances else {
        return Verdict::Unknown;
    };
    if balances.cross_balance.is_negative() {
        return Verdict::Broken(format!("cross balance {}", balances.cross_balance));
    }
    for leg in &view.markets {
        if let Some(own) = leg.isolated
            && own.balance.is_negative()
        {
            let detail = format!("isolated balance {} in market {}", own.balance, leg.market);
            return Verdict::Broken(detail);
        }
    }
    Verdict::Holds
}

/// No spot token of the account is below zero as available: what is stored, with the pending fills and less the locks
/// of the resting orders. The stored balance is not asked, because the contracts let it stay below zero while the
/// proceeds of a fill wait for their chunk (`ITokenManager.updateTradingBalanceByUserId`). A state that does not follow
/// spot holds nothing to break it.
fn spot_not_negative(state: &State, owner: Owner) -> Verdict {
    let Owner::Account(user) = owner else {
        return Verdict::Unknown;
    };
    let Some(spot) = state.spot() else {
        return Verdict::Holds;
    };
    let Ok(amounts) = spot.amounts(user) else {
        return Verdict::Unknown;
    };
    for (token, of) in amounts {
        if of.available.is_negative() {
            let (stored, available) = (of.stored, of.available);
            let detail = format!("token {token}: stored {stored}, available {available}");
            return Verdict::Broken(detail);
        }
    }
    Verdict::Holds
}

/// `check` on the book `owner` names, for a rule about `venue`: a book of the other venue holds, the rule says
/// nothing of it.
fn of_venue(state: &State, owner: Owner, venue: Venue, check: fn(&Book) -> Verdict) -> Verdict {
    let Owner::Book(of, market) = owner else {
        return Verdict::Unknown;
    };
    if of != venue {
        return Verdict::Holds;
    }
    let book = match venue {
        Venue::Perps => state.book(market),
        Venue::Spot => state.spot().and_then(|spot| spot.book(market)),
    };
    book.map_or(Verdict::Unknown, check)
}

fn bid_below_ask(book: &Book) -> Verdict {
    match best_ticks(book) {
        (Some(bid), Some(ask)) if bid >= ask => {
            Verdict::Broken(format!("best bid tick {bid}, best ask tick {ask}"))
        }
        _ => Verdict::Holds,
    }
}

/// `running` is a value the state keeps as it changes, `scratch` the same computed anew.
fn agree<T: PartialEq + Debug>(running: &T, scratch: &T) -> Verdict {
    if running == scratch {
        Verdict::Holds
    } else {
        Verdict::Broken(format!("kept {running:?}, computed {scratch:?}"))
    }
}

/// For each user with an order: the book's running totals and its view of the pending chunks are what a walk
/// gives.
fn totals_match_scratch(book: &Book) -> Verdict {
    // One walk for all users: `projected_chunks_from_scratch` would walk the pending levels once per user.
    let Ok(fills) = book.projected_fills() else {
        return Verdict::Unknown;
    };
    let mut walked = HashMap::<u32, Vec<ProjectedChunk>>::default();
    for (maker, chunk) in fills {
        walked.entry(maker.owner()).or_default().push(chunk);
    }
    let users: BTreeSet<u32> = book.orders().map(|(id, _)| id.owner()).collect();
    for user in users {
        let Ok(totals) = book.resting_totals_from_scratch(user) else {
            return Verdict::Unknown;
        };
        // `None`: the running totals could not be kept exactly, and their readers walk the orders.
        let kept = book.resting_totals(user).unwrap_or(totals);
        let chunks = walked.get(&user).map_or(&[][..], Vec::as_slice);
        let running = (kept, book.projected_chunks_in(user));
        if let Verdict::Broken(by) = agree(&running, &(totals, Ok(chunks))) {
            return Verdict::Broken(format!("user {user}: {by}"));
        }
    }
    Verdict::Holds
}

/// The market's open interest is the sum of its positions' sizes, longs and shorts both.
fn open_interest_is_positions(state: &State, owner: Owner) -> Verdict {
    let Owner::Market(market) = owner else {
        return Verdict::Unknown;
    };
    let Some(config) = state.market(market) else {
        return Verdict::Unknown;
    };
    // shortcut: walks every position once per market; sum all markets in one pass if the full pass gets too slow.
    let sum = state
        .positions()
        .filter(|((of, _), _)| *of == market)
        .try_fold(0u128, |sum, (_, position)| {
            sum.checked_add(position.size.unsigned_abs())
        });
    match sum {
        None => Verdict::Unknown,
        Some(sum) if sum == config.open_interest => Verdict::Holds,
        Some(sum) => {
            let open_interest = config.open_interest;
            Verdict::Broken(format!("open interest {open_interest}, positions {sum}"))
        }
    }
}

/// What the collateral manager holds of a token covers what the accounts can withdraw of it. Stored balances are
/// not that sum: a close credits the winner at once, and the loss stays in the other side's open position.
fn manager_covers_collateral(state: &State, owner: Owner) -> Verdict {
    let Owner::Pool(token) = owner else {
        return Verdict::Unknown;
    };
    let (Some(held), Some(decimals)) =
        (state.manager_balance(&token), state.token_decimals(&token))
    else {
        return Verdict::Unknown;
    };
    let Ok(held) = toWad(held, decimals) else {
        return Verdict::Unknown;
    };
    // Every term is zero or more, so the known ones alone can break the rule. A sum that saturates is above any
    // balance.
    let (mut owed, mut unknown) = (U256::ZERO, false);
    let mut add = |term: Option<U256>| match term {
        Some(term) => owed = owed.saturating_add(term),
        None => unknown = true,
    };
    if state
        .markets()
        .any(|(_, market)| market.quote_token == token)
    {
        sweep(state).iter().map(withdrawable).for_each(&mut add);
    } else {
        state
            .balances()
            .filter(|((of, _), _)| *of == token)
            .for_each(|(_, balance)| add(Some(balance.max(I256::ZERO).into_raw())));
    }
    if owed > held {
        Verdict::Broken(format!("withdrawable {owed}, manager holds {held}"))
    } else if unknown {
        Verdict::Unknown
    } else {
        Verdict::Holds
    }
}

/// What an account can withdraw, `max(0, min(collateral - isolated usage, free Cross margin))`. `None` where the
/// view cannot say.
///
/// @sol src/libraries/collateral/LibCollateralValuation.sol `withdrawable` (v0.1.33)
fn withdrawable(view: &AccountView) -> Option<U256> {
    let (balances, total) = (view.balances?, view.total?);
    let cross = balances
        .collateral
        .checked_sub(I256::try_from(total.usage).ok()?)?;
    Some(if cross.is_negative() {
        U256::ZERO
    } else {
        cross.into_raw().min(balances.free_cross)
    })
}

/// `market` is in the account's list of markets.
fn listed(markets: &[u16], user: u32, market: u16) -> Verdict {
    if markets.contains(&market) {
        Verdict::Holds
    } else {
        Verdict::Broken(format!("user {user}: market {market} not in {markets:?}"))
    }
}

/// [`State::user_markets`] has every market in which the account has a position or a resting order.
fn user_markets_superset(state: &State, owner: Owner) -> Verdict {
    let Owner::Global = owner else {
        return Verdict::Unknown;
    };
    let positions = state.positions().filter(|(_, position)| position.size != 0);
    let orders = state
        .books()
        .flat_map(|(market, book)| book.orders().map(move |(id, _)| (market, id.owner())));
    for (market, user) in positions.map(|(key, _)| key).chain(orders) {
        let verdict = listed(state.user_markets(user), user, market);
        if verdict != Verdict::Holds {
            return verdict;
        }
    }
    Verdict::Holds
}

#[cfg(test)]
mod tests {
    use super::*;

    // No public call makes a state disagree with itself, so the comparisons are tested on two values.
    #[test]
    fn two_values_that_disagree_break_a_mirror_rule() {
        assert_eq!(agree(&1, &1), Verdict::Holds);
        assert!(matches!(agree(&1, &2), Verdict::Broken(_)));
        assert_eq!(listed(&[1, 3], 7, 3), Verdict::Holds);
        assert!(matches!(listed(&[1, 3], 7, 2), Verdict::Broken(_)));
    }
}
