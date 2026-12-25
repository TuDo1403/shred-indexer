//! The spot part of a comparison of two states ([`crate::statediff`]).

use std::{collections::BTreeSet, fmt::Display};

use alloy::primitives::Address;
use risex_state::{spot::Spot, state::State};

use crate::diff::diff_books;

/// Hands every spot field of the two states to `field(area, key, name, left, right)`, which keeps those that differ,
/// and returns how many keys were compared. A state that does not follow spot differs from one that does by that alone.
pub(crate) fn diff_spot(
    left: &State,
    right: &State,
    field: &mut impl FnMut(&'static str, &str, &str, &dyn Display, &dyn Display),
) -> usize {
    let mut field =
        |key: &str, name: &str, a: &dyn Display, b: &dyn Display| field("spot", key, name, a, b);
    let (Some(a), Some(b)) = (left.spot(), right.spot()) else {
        let follows = |s: &State| s.spot().is_some();
        field("spot", "followed", &follows(left), &follows(right));
        return 0;
    };
    let both = [a, b];

    let tokens: BTreeSet<Address> = both
        .iter()
        .flat_map(|s| s.tokens().map(|(t, _)| t))
        .collect();
    for token in &tokens {
        let key = format!("token {token}");
        let decimals = |s: &Spot| format!("{:?}", s.tokens().find(|(t, _)| t == token));
        field(&key, "decimals", &decimals(a), &decimals(b));
        field(&key, "fees", &a.fees(*token), &b.fees(*token));
    }

    let markets: BTreeSet<u16> = both
        .iter()
        .flat_map(|s| s.markets().map(|(id, _)| id))
        .collect();
    for &id in &markets {
        let key = format!("market {id}");
        let config = |s: &Spot| format!("{:?}", s.markets().find(|(market, _)| *market == id));
        field(&key, "market", &config(a), &config(b));
        let (Some(x), Some(y)) = (a.book(id), b.book(id)) else {
            let held = |s: &Spot| s.book(id).is_some();
            field(&key, "book held", &held(a), &held(b));
            continue;
        };
        for diff in diff_books(id, x, y) {
            let order = diff
                .order
                .map_or(String::new(), |order| format!(" {order}"));
            let key = format!("market {id} tick {}{order}", diff.tick);
            field(&key, diff.field, &diff.mirrored, &diff.storage);
        }
    }

    let balances: BTreeSet<(Address, u32)> = both
        .iter()
        .flat_map(|s| s.balances().map(|(key, _)| key))
        .collect();
    for &(token, user) in &balances {
        let key = format!("token {token} user {user}");
        field(
            &key,
            "balance",
            &a.balance(token, user),
            &b.balance(token, user),
        );
    }
    tokens.len() + markets.len() + balances.len()
}
