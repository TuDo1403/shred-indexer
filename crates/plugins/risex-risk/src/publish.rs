//! The publisher of the liquidatable monitor: turns what the reducer touched into the records and rows the
//! workers apply. It runs on the pending thread, reads the state, and pays per transaction only for the accounts
//! the transaction touched: nothing here grows with the number of accounts, except the rare event that has to
//! (a book appearing, a market's grid or maximum leverage changing).

use crate::{
    extract::RiskItem,
    risk::{MarketTable, record_with},
};
use risex_state::{state::State, touched::Touched};
use risex_views::{MarketRow, market_row};

use rise_plugin::Partition;

/// What of a market is not in its row but changes what its holders' records hold: the maximum leverage a
/// position without one takes, the book's grid, and whether there is a book.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Shape {
    max_leverage: u8,
    grid: Option<(u64, u64)>,
}

fn shape_of(state: &State, market: u16) -> Option<Shape> {
    Some(Shape {
        max_leverage: state.market(market)?.max_leverage,
        grid: state
            .book(market)
            .map(|book| (book.step_size(), book.step_price())),
    })
}

/// Publishes the state's changes as the items a worker is sent: a market's row for every worker, an account's
/// record for the one that owns it. The host routes them (`Risk::route`) and owns the doubt, the reset and the
/// commit.
#[derive(Debug, Default)]
pub struct Publisher {
    /// The share of the accounts this process follows: the others are never noted, folded or published.
    partition: Partition,
    /// The rows last published.
    table: MarketTable,
    shapes: Vec<Option<Shape>>,
    /// The state's time at the last comparison of every market's row, if there was one since the last rollback:
    /// the marks are a function of the state's time and the oracle, so while neither has moved since, a
    /// comparison finds nothing.
    compared_at: Option<u64>,
    /// The ids of the markets, ascending, reused.
    ids: Vec<u16>,
    /// What was published since the last seal: a rollback publishes it again from the restored state.
    /// By the block of the transaction that published them: a seal confirms the blocks up to it, and pending
    /// is routinely ahead, so what it published for later blocks must still be published again by a rollback.
    ///
    /// Lists in publishing order, which may repeat an entry that was not the last pushed: a rollback sorts and
    /// removes the repeats, and a seal drops the sealed blocks, so a push is not a tree node.
    users_since_seal: Vec<(u64, u32)>,
    markets_since_seal: Vec<(u64, u16)>,
    /// The block being published.
    block: u64,
    /// What the transactions noted since the last flush touched, and whether any was noted (one that touched nothing
    /// is a note all the same: its flush is a commit).
    noted: Touched,
    any_noted: bool,
    /// How many users the last transaction noted named.
    last_touched: usize,
    /// The users to publish at one flush, reused.
    users: Vec<u32>,
    /// The markets of the record being made, reused.
    markets: Vec<u16>,
    /// How many market rows [`Publisher::flush`] and [`Publisher::time_moved`] compared with the published.
    rows_compared: u64,
    /// How many records and market rows were published at flushes and rollbacks (a full set is not counted).
    records: u64,
    market_rows: u64,
}

impl Publisher {
    /// A publisher that has published nothing.
    pub fn new() -> Self {
        Self::default()
    }

    /// How many market rows were compared with the last published at flushes since the publisher was made.
    pub const fn rows_compared(&self) -> u64 {
        self.rows_compared
    }

    /// How many records were published at flushes and rollbacks.
    pub const fn records(&self) -> u64 {
        self.records
    }

    /// How many market rows were published at flushes and rollbacks.
    pub const fn market_rows(&self) -> u64 {
        self.market_rows
    }

    /// Follows the accounts of `partition` only, from now on: for a publisher that is yet to note anything.
    pub const fn follow(&mut self, partition: Partition) {
        self.partition = partition;
    }

    /// The row of `market` as last published.
    pub fn row(&self, market: u16) -> Option<&MarketRow> {
        self.table.get(market)
    }

    /// Takes the row of every market as published, without sending any: a full set ([`Publisher::republish`])
    /// gives the rows last published, so the first one has to find them here.
    pub fn prime(&mut self, state: &State) {
        self.sorted_markets(state);
        for at in 0..self.ids.len() {
            self.sync_market(state, self.ids[at]);
        }
        self.compared_at = Some(state.now());
        // Nothing since a seal that a rollback would have to publish again.
        self.markets_since_seal.clear();
    }

    /// `self.ids`: the markets of the state, ascending, so that what is published is in an order that does not
    /// depend on the state's hash map.
    fn sorted_markets(&mut self, state: &State) {
        self.ids.clear();
        self.ids.extend(state.markets().map(|(id, _)| id));
        self.ids.sort_unstable();
    }

    /// How many users the last transaction passed to [`Publisher::note_touched`] had touched, repeats included.
    pub const fn last_touched(&self) -> usize {
        self.last_touched
    }

    /// A worker that was reset gets everything again: the last published rows and the record of each account
    /// `owns` names, from the state, which is the one the next items follow.
    pub fn republish(
        &mut self,
        state: &State,
        owns: impl Fn(u32) -> bool,
        out: &mut Vec<RiskItem>,
    ) {
        out.extend(self.table.rows().copied().map(RiskItem::Market));
        for user in active_users(state) {
            if owns(user) {
                out.push(RiskItem::Record(record_with(
                    state,
                    user,
                    &mut self.markets,
                )));
            }
        }
    }

    /// Notes what a transaction of `block`, just applied to the state, touched, and publishes nothing:
    /// [`Publisher::flush`] folds each account noted since the last flush once, from the state as it is then.
    /// Every transaction of a batch is of one block, and the caller flushes before the block's time moves,
    /// before a seal and before a rollback.
    pub fn note_touched(&mut self, touched: &Touched, block: u64) {
        debug_assert!(
            !self.any_noted || self.block == block,
            "a batch of notes spans two blocks"
        );
        self.last_touched = touched.users.len();
        self.block = block;
        // The whole is the common case and needs no test of a key.
        if self.partition.n() == 1 {
            self.noted.users.extend_from_slice(&touched.users);
        } else {
            let partition = self.partition;
            let owned = touched
                .users
                .iter()
                .copied()
                .filter(|&user| partition.owns(u64::from(user)));
            self.noted.users.extend(owned);
        }
        self.noted.markets.extend_from_slice(&touched.markets);
        self.noted.oracle |= touched.oracle;
        self.any_noted = true;
    }

    /// Publishes what was noted since the last flush, from the state as it is now: the rows of the markets whose
    /// prices or shared factors changed, then the record of every account touched (once, however many
    /// transactions touched it). Nothing when nothing was noted. A change that appears and disappears inside the
    /// batch is not reported, which is right because the consumer is told the state at the boundary.
    pub fn flush(&mut self, state: &State, out: &mut Vec<RiskItem>) {
        if !self.any_noted {
            return;
        }
        let mut users = std::mem::take(&mut self.users);
        users.clear();
        users.extend_from_slice(&self.noted.users);
        // The block's time moves every market's mark, and an oracle written as a whole names no market: look at
        // all of them. A feed write names the markets bound to it.
        if self.noted.oracle {
            self.compare_all(state, &mut users, out);
        } else {
            // A batch names a market many times.
            self.noted.markets.sort_unstable();
            self.noted.markets.dedup();
            for at in 0..self.noted.markets.len() {
                self.publish_checked(state, self.noted.markets[at], &mut users, out);
            }
        }
        self.publish_users(state, &mut users, out);
        self.users = users;
        self.noted.users.clear();
        self.noted.markets.clear();
        self.noted.oracle = false;
        self.any_noted = false;
    }

    /// The pending state's time moved, or is about to be sealed: the marks of every market are looked at, as are
    /// the accounts of any market whose shape changed, unless the first transaction of the block already did at
    /// this time. What was noted and not flushed is published first, as the caller should have done (free when
    /// none is noted).
    pub fn time_moved(&mut self, state: &State, out: &mut Vec<RiskItem>) {
        debug_assert!(!self.any_noted, "the time moves with notes not flushed");
        self.flush(state, out);
        if self.compared_at == Some(state.now()) {
            return;
        }
        let mut users = std::mem::take(&mut self.users);
        users.clear();
        self.compare_all(state, &mut users, out);
        self.publish_users(state, &mut users, out);
        self.users = users;
    }

    /// Compares the row of every market with the last published, and adds to `users` the holders of those whose
    /// shape changed.
    fn compare_all(&mut self, state: &State, users: &mut Vec<u32>, out: &mut Vec<RiskItem>) {
        self.sorted_markets(state);
        for at in 0..self.ids.len() {
            self.publish_checked(state, self.ids[at], users, out);
        }
        self.compared_at = Some(state.now());
    }

    /// A block was sealed: nothing published before it need be published again by a rollback.
    pub fn sealed(&mut self, block: u64) {
        self.users_since_seal.retain(|&(at, _)| at > block);
        self.markets_since_seal.retain(|&(at, _)| at > block);
    }

    /// Pending was replaced by sealed. Publishes again, from the restored state, what was published since the
    /// last seal.
    pub fn rolled_back(&mut self, state: &State, out: &mut Vec<RiskItem>) {
        let mut markets: Vec<u16> = std::mem::take(&mut self.markets_since_seal)
            .into_iter()
            .map(|(_, market)| market)
            .collect();
        let mut users: Vec<u32> = std::mem::take(&mut self.users_since_seal)
            .into_iter()
            .map(|(_, user)| user)
            .collect();
        // What was noted and not flushed was never published: the workers hold its accounts as they were before
        // it, which is what the restored state holds unless it differs, and then it is published as the rest.
        users.append(&mut self.noted.users);
        markets.append(&mut self.noted.markets);
        if std::mem::take(&mut self.noted.oracle) {
            markets.extend(state.markets().map(|(market, _)| market));
        }
        self.any_noted = false;
        // The restored state is another time and oracle than the one last compared.
        self.compared_at = None;
        // Ascending and once each, as the sets this was before.
        markets.sort_unstable();
        markets.dedup();
        users.sort_unstable();
        users.dedup();
        for market in markets {
            self.publish_market(state, market, out);
        }
        for user in users {
            self.publish_user(state, user, out);
        }
        // Pending is the sealed state now: nothing is left that a later rollback would have to undo.
        self.users_since_seal.clear();
        self.markets_since_seal.clear();
    }

    /// Publishes the row of `market` if it differs from the last published and, for a market whose shape
    /// changed or whose book appeared, adds to `users` every account that has a leg in it.
    fn publish_checked(
        &mut self,
        state: &State,
        market: u16,
        users: &mut Vec<u32>,
        out: &mut Vec<RiskItem>,
    ) {
        self.rows_compared += 1;
        let before = self.shape(market);
        self.publish_market(state, market, out);
        // A record holds the maximum leverage and the grid in what it folded. When the book goes, every leg
        // of the market is unknown by its row alone; when it comes back, the records are stale.
        let after = self.shape(market);
        if after != before && after.is_some_and(|shape| shape.grid.is_some()) {
            holders_into(state, market, users);
        }
    }

    fn shape(&self, market: u16) -> Option<Shape> {
        self.shapes.get(usize::from(market)).copied().flatten()
    }

    /// Takes `market`'s row and shape from the state; the row when it differs from the last published, which is
    /// then the one published.
    fn sync_market(&mut self, state: &State, market: u16) -> Option<MarketRow> {
        let row = market_row(state, market)?;
        if let Some(shape) = shape_of(state, market)
            && self.shape(market) != Some(shape)
        {
            let at = usize::from(market);
            if self.shapes.len() <= at {
                self.shapes.resize(at + 1, None);
            }
            self.shapes[at] = Some(shape);
        }
        if self.table.get(market) == Some(&row) {
            return None;
        }
        self.table.set(row);
        if self.markets_since_seal.last() != Some(&(self.block, market)) {
            self.markets_since_seal.push((self.block, market));
        }
        Some(row)
    }

    fn publish_market(&mut self, state: &State, market: u16, out: &mut Vec<RiskItem>) {
        if let Some(row) = self.sync_market(state, market) {
            self.market_rows += 1;
            out.push(RiskItem::Market(row));
        }
    }

    fn publish_users(&mut self, state: &State, users: &mut Vec<u32>, out: &mut Vec<RiskItem>) {
        users.sort_unstable();
        users.dedup();
        for &user in users.iter() {
            self.publish_user(state, user, out);
        }
    }

    fn publish_user(&mut self, state: &State, user: u32, out: &mut Vec<RiskItem>) {
        // The holders of a market whose shape changed are every account's, not only the noted ones.
        if !self.partition.owns(u64::from(user)) {
            return;
        }
        if self.users_since_seal.last() != Some(&(self.block, user)) {
            self.users_since_seal.push((self.block, user));
        }
        self.records += 1;
        out.push(RiskItem::Record(record_with(
            state,
            user,
            &mut self.markets,
        )));
    }
}

/// Adds to `users` those with a position with a size in `market`, or an order in its book.
fn holders_into(state: &State, market: u16, users: &mut Vec<u32>) {
    users.extend(
        state
            .positions()
            .filter(|((m, _), position)| *m == market && position.size != 0)
            .map(|((_, user), _)| user),
    );
    if let Some(book) = state.book(market) {
        users.extend(book.orders().map(|(id, _)| id.owner()));
    }
}

/// The accounts a full pass lists: with a non-zero balance, a position with a size, or an order. Ascending.
fn active_users(state: &State) -> Vec<u32> {
    let mut users: Vec<u32> = state
        .balances()
        .filter(|(_, balance)| !balance.is_zero())
        .map(|((_, user), _)| user)
        .collect();
    users.extend(
        state
            .positions()
            .filter(|(_, position)| position.size != 0)
            .map(|((_, user), _)| user),
    );
    for (_, book) in state.books() {
        users.extend(book.orders().map(|(id, _)| id.owner()));
    }
    users.sort_unstable();
    users.dedup();
    users
}
