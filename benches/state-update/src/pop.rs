//! The neutral population: JSON lines of markets, accounts, legs and resting orders, written once from the
//! indexer's state and read by the liquidator's loader and by the Go benchmark.
//!
//! Numbers wider than 64 bits are decimal strings. The records are the whole contract between the three
//! programs: nothing else about the population is shared.

use std::{
    collections::BTreeSet,
    fs::File,
    io::{BufRead, BufReader, BufWriter, Write},
    path::Path,
};

use alloy_primitives::{Address, I256};
use risex_state::{position::Position, state::State};
use risex_views::sweep;
use serde::{Deserialize, Serialize};

/// One line.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Rec {
    /// What the file is.
    Meta { block: u64, scale: u32 },
    /// A market: the maintenance margin divisor, the grid, the accumulated funding, the mark before the
    /// price transaction.
    Market {
        id: u16,
        mm_factor: String,
        max_leverage: u8,
        step_size: u64,
        step_price: u64,
        funding: String,
        mark: Option<String>,
    },
    /// A registered account. `stored` is the sum of its token balances in USDC, WAD, when it has a balance
    /// or a leg (the accounts the indexer's full pass lists); `pnl` is the realized PnL its pending maker
    /// fills project; `legs` is how many active markets it has.
    Account {
        user: u32,
        owner: String,
        stored: Option<String>,
        pnl: String,
        legs: u32,
    },
    /// One active market of an account: its projected position, leverage resolved, and its stored gaps.
    Leg {
        user: u32,
        market: u16,
        size: String,
        quote: String,
        last_funding: String,
        leverage: u8,
        margin_mode: u8,
        isolated_balance: String,
        gap_bid: String,
        gap_ask: String,
    },
    /// A stored position with no size that still carries a margin mode or leverage the account set, and that is
    /// not an active leg: the next fill into it opens the position in that mode. Only the Go service needs it
    /// (it keeps the mode on the position row); the liquidator reads legs from `getActiveMarkets` and skips it.
    EmptyLeg {
        user: u32,
        market: u16,
        last_funding: String,
        leverage: u8,
        margin_mode: u8,
    },
    /// A resting order: what is still open, at its limit price.
    Order {
        user: u32,
        market: u16,
        id: u64,
        side: u8,
        tick: u32,
        open_steps: u32,
        seq: u16,
        reduce_only: bool,
        fee_ppm: i16,
        price: String,
        size: String,
    },
}

/// Distance between a user id and its copies. Checked against the largest id before use.
const OFFSET: u32 = 1 << 26;

/// The address of the owner of a copy.
pub fn fake_owner(user: u32) -> Address {
    Address::left_padding_from(&(u64::from(user) | 1 << 40).to_be_bytes())
}

/// Users with a stored position, and those positions with their leverage resolved.
fn stored_positions(state: &State) -> (BTreeSet<u32>, Vec<((u16, u32), Position)>) {
    let positions: Vec<_> = state
        .positions()
        .filter(|(_, p)| p.size != 0)
        .map(|((market, user), p)| {
            let mut p = *p;
            if p.leverage == 0 {
                p.leverage = state.market(market).map_or(0, |m| m.max_leverage);
            }
            ((market, user), p)
        })
        .collect();
    let users = positions.iter().map(|((_, user), _)| *user).collect();
    (users, positions)
}

/// `state` with every account that holds a position copied `k - 1` times under new ids: its stored
/// positions, collateral and gaps; no resting orders and no pending fills. This is the earlier two-way
/// harness's replication, so that the figures stay comparable with the liquidator's at the older commit.
pub fn scaled(state: &State, k: u32) -> State {
    let (users, positions) = stored_positions(state);
    let tokens: Vec<Address> = state.balance_tokens().collect();
    let max_user = state.accounts().map(|(u, _)| u).max().unwrap_or(0);
    assert!(
        max_user < OFFSET && k <= 32,
        "user ids do not fit the copies"
    );
    let mut out = state.clone();
    for j in 1..k {
        for &((market, user), p) in &positions {
            let copy = user + j * OFFSET;
            out.set_position(market, copy, p);
            if let Some(gaps) = state.gaps(market, user) {
                out.seed_gaps(market, copy, gaps);
            }
        }
        for &user in &users {
            let copy = user + j * OFFSET;
            for &token in &tokens {
                let balance = state.balance(token, user);
                if !balance.is_zero() {
                    out.set_balance(token, copy, balance);
                }
            }
            out.register(fake_owner(copy), copy);
        }
    }
    out
}

/// Writes `state` as a population.
pub fn write(path: &Path, state: &State, block: u64, scale: u32) -> std::io::Result<()> {
    let mut out = BufWriter::new(File::create(path)?);
    let mut put = |rec: Rec| -> std::io::Result<()> {
        serde_json::to_writer(&mut out, &rec)?;
        out.write_all(b"\n")
    };
    put(Rec::Meta { block, scale })?;
    for (id, m) in state.markets() {
        put(Rec::Market {
            id,
            mm_factor: m.maintenance_margin_factor.to_string(),
            max_leverage: m.max_leverage,
            step_size: m.step_size,
            step_price: m.step_price,
            funding: m.funding.accumulated.to_string(),
            mark: state.prices(id).map(|p| p.mark.to_string()),
        })?;
    }
    let views = sweep(state);
    let mut written = BTreeSet::new();
    for (user, owner) in state.accounts() {
        let view = views
            .binary_search_by_key(&user, |v| v.user)
            .ok()
            .map(|i| &views[i]);
        let (mut pnl, mut legs) = (I256::ZERO, 0u32);
        for leg in view.iter().flat_map(|v| &v.markets) {
            if active(state, user, leg.market) {
                legs += 1;
                pnl += leg.facts.map_or(I256::ZERO, |f| f.pnl);
            }
        }
        put(Rec::Account {
            user,
            owner: owner.to_string(),
            stored: view.map(|v| v.stored.unwrap_or_default().to_string()),
            pnl: pnl.to_string(),
            legs,
        })?;
        written.insert(user);
    }
    for view in &views {
        assert!(
            written.contains(&view.user),
            "a view without a registry row"
        );
        for leg in &view.markets {
            if !active(state, view.user, leg.market) {
                continue;
            }
            let p = &leg.position;
            let gaps = state.gaps(leg.market, view.user).unwrap_or_default();
            put(Rec::Leg {
                user: view.user,
                market: leg.market,
                size: p.size.to_string(),
                quote: p.quote.to_string(),
                last_funding: p.last_funding.to_string(),
                leverage: p.leverage,
                margin_mode: p.margin_mode as u8,
                isolated_balance: p.isolated_balance.to_string(),
                gap_bid: gaps.bid.to_string(),
                gap_ask: gaps.ask.to_string(),
            })?;
        }
    }
    for ((market, user), p) in state.positions() {
        if p.size == 0
            && (p.margin_mode as u8 != 0 || p.leverage != 0)
            && !active(state, user, market)
            && written.contains(&user)
        {
            put(Rec::EmptyLeg {
                user,
                market,
                last_funding: p.last_funding.to_string(),
                leverage: p.leverage,
                margin_mode: p.margin_mode as u8,
            })?;
        }
    }
    for (market, book) in state.books() {
        for (id, order) in book.orders() {
            let open = book.open_steps(id).unwrap_or(0);
            let (step_size, step_price) =
                (u128::from(book.step_size()), u128::from(book.step_price()));
            put(Rec::Order {
                user: id.owner(),
                market,
                id: id.0,
                side: id.side() as u8,
                tick: order.tick,
                open_steps: open,
                seq: order.seq_id,
                reduce_only: order.reduce_only,
                fee_ppm: order.fee_ppm,
                price: (u128::from(order.tick) * step_price).to_string(),
                size: (u128::from(open) * step_size).to_string(),
            })?;
        }
    }
    out.flush()
}

/// `isActiveMarket`: a stored size or an open order. A leg the sweep lists only because the market has no
/// book mirror is not one.
fn active(state: &State, user: u32, market: u16) -> bool {
    state.position(market, user).size != 0
        || state
            .book(market)
            .is_some_and(|book| book.user_orders(user).next().is_some())
}

/// Reads a population.
pub fn read(path: &Path) -> Vec<Rec> {
    BufReader::new(File::open(path).expect("population file"))
        .lines()
        .map(|line| serde_json::from_str(&line.expect("line")).expect("record"))
        .collect()
}
