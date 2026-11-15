//! The publisher of the liquidatable monitor: turns what the reducer touched into the updates the shards
//! apply. It runs on the follow loop, reads the state, and pays per transaction only for the accounts the
//! transaction touched: nothing here grows with the number of accounts, except the rare event that has to
//! (a book appearing, a market's grid or maximum leverage changing).

use crate::risk::{MarketRow, MarketTable, RiskRecord, market_row, record};
use risex_state::{state::State, touched::Touched};
use std::collections::BTreeSet;

/// A position in the transaction stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct At {
    /// The block.
    pub block: u64,
    /// The transaction's index in it.
    pub tx: u32,
}

/// What a shard is told.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Update {
    /// An account's inputs; to the account's shard.
    Record(RiskRecord),
    /// A market's shared values; to every shard.
    Market(MarketRow),
    /// The state the updates come from had a reducer error at this transaction and is not to be trusted
    /// until [`Update::Settled`]; to every shard.
    Suspect(At),
    /// The doubt is over: the pending state was put right; to every shard.
    Settled,
    /// Forget everything: a full publish follows; to every shard.
    Reset,
    /// The end of the updates of one transaction (or of a start, or of a rollback's republish): a shard checks
    /// what changed now, not between two updates of one transaction; to every shard.
    Commit,
}

/// The shard that owns `user`.
pub const fn shard_of(user: u32, shards: usize) -> usize {
    user as usize % shards
}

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

/// Publishes the state's changes. `emit(None, update)` is for every shard.
#[derive(Debug)]
pub struct Publisher {
    shards: usize,
    /// The rows last published.
    table: MarketTable,
    shapes: Vec<Option<Shape>>,
    /// What was published since the last seal: a rollback publishes it again from the restored state.
    /// By the block of the transaction that published them: a seal confirms the blocks up to it, and pending
    /// is routinely ahead, so what it published for later blocks must still be published again by a rollback.
    users_since_seal: BTreeSet<(u64, u32)>,
    markets_since_seal: BTreeSet<(u64, u16)>,
    /// The block being published.
    block: u64,
    touched: Touched,
    /// The users to publish after one transaction, reused.
    users: Vec<u32>,
}

type Emit<'a> = &'a mut dyn FnMut(Option<usize>, Update);

impl Publisher {
    /// A publisher for this many shards.
    pub fn new(shards: usize) -> Self {
        Self {
            shards,
            table: MarketTable::new(),
            shapes: Vec::new(),
            users_since_seal: BTreeSet::new(),
            markets_since_seal: BTreeSet::new(),
            block: 0,
            touched: Touched::default(),
            users: Vec::new(),
        }
    }

    /// Everything: a reset, every market's row and the record of every account a full pass lists.
    pub fn start(&mut self, state: &State, emit: Emit<'_>) {
        *self = Self::new(self.shards);
        emit(None, Update::Reset);
        let ids: Vec<u16> = state.markets().map(|(id, _)| id).collect();
        for id in ids {
            self.publish_market(state, id, emit);
        }
        let users = active_users(state);
        for user in users {
            self.publish_user(state, user, emit);
        }
        emit(None, Update::Commit);
        self.users_since_seal.clear();
        self.markets_since_seal.clear();
    }

    /// How many users the last transaction passed to [`Publisher::after_tx`] had touched, repeats included.
    pub const fn last_touched(&self) -> usize {
        self.touched.users.len()
    }

    /// A shard that was reset gets everything again: the last published rows and the record of each of its
    /// accounts, from the state, then a commit. The state is the one the next updates follow.
    pub fn republish(&mut self, state: &State, shard: usize, emit: Emit<'_>) {
        for market in 0..=u16::MAX {
            match self.table.get(market) {
                Some(row) => emit(Some(shard), Update::Market(*row)),
                None if usize::from(market) >= self.table.len() => break,
                None => {}
            }
        }
        for user in active_users(state) {
            if shard_of(user, self.shards) == shard {
                emit(Some(shard), Update::Record(record(state, user)));
            }
        }
        emit(Some(shard), Update::Commit);
    }

    /// After one pending transaction: publishes what `state.take_touched()` names. `errors` is whether the
    /// transaction had a reducer error.
    pub fn after_tx(&mut self, state: &mut State, errors: bool, at: At, emit: Emit<'_>) {
        state.take_touched_into(&mut self.touched);
        self.block = at.block;
        if errors {
            emit(None, Update::Suspect(at));
        }
        let mut users = std::mem::take(&mut self.users);
        users.clear();
        users.extend_from_slice(&self.touched.users);
        // A feed names no market and the block's time moves every market's mark: look at all of them.
        if self.touched.oracle {
            for (market, _) in state.markets() {
                self.publish_checked(state, market, &mut users, emit);
            }
        } else {
            for at in 0..self.touched.markets.len() {
                self.publish_checked(state, self.touched.markets[at], &mut users, emit);
            }
        }
        self.publish_users(state, &mut users, emit);
        self.users = users;
        emit(None, Update::Commit);
    }

    /// The pending state's time moved without a transaction: a seal of a block that had none.
    pub fn time_moved(&mut self, state: &State, emit: Emit<'_>) {
        let mut users = Vec::new();
        for (market, _) in state.markets() {
            self.publish_checked(state, market, &mut users, emit);
        }
        self.publish_users(state, &mut users, emit);
        emit(None, Update::Commit);
    }

    /// A block was sealed: nothing published before it need be published again by a rollback.
    pub fn sealed(&mut self, block: u64) {
        self.users_since_seal.retain(|&(at, _)| at > block);
        self.markets_since_seal.retain(|&(at, _)| at > block);
    }

    /// The doubt about the pending state is over: the sealed block agreed with it.
    pub fn settled(&mut self, emit: Emit<'_>) {
        emit(None, Update::Settled);
        emit(None, Update::Commit);
    }

    /// Pending was replaced by sealed. Publishes again, from the restored state, what was published since the
    /// last seal, then tells the shards the doubt is over.
    pub fn rolled_back(&mut self, state: &State, emit: Emit<'_>) {
        let markets = std::mem::take(&mut self.markets_since_seal);
        let users = std::mem::take(&mut self.users_since_seal);
        for market in markets
            .into_iter()
            .map(|(_, market)| market)
            .collect::<BTreeSet<_>>()
        {
            self.publish_market(state, market, emit);
        }
        for user in users
            .into_iter()
            .map(|(_, user)| user)
            .collect::<BTreeSet<_>>()
        {
            self.publish_user(state, user, emit);
        }
        // Pending is the sealed state now: nothing is left that a later rollback would have to undo.
        self.users_since_seal.clear();
        self.markets_since_seal.clear();
        emit(None, Update::Settled);
        emit(None, Update::Commit);
    }

    /// Publishes the row of `market` if it differs from the last published and, for a market whose shape
    /// changed or whose book appeared, adds to `users` every account that has a leg in it.
    fn publish_checked(
        &mut self,
        state: &State,
        market: u16,
        users: &mut Vec<u32>,
        emit: Emit<'_>,
    ) {
        let before = self.shape(market);
        self.publish_market(state, market, emit);
        // A record holds the maximum leverage and the grid in what it folded. When the book goes, every leg
        // of the market is unknown by its row alone; when it comes back, the records are stale.
        let after = self.shape(market);
        if after != before && after.is_some_and(|shape| shape.grid.is_some()) {
            users.extend(holders_of(state, market));
        }
    }

    fn shape(&self, market: u16) -> Option<Shape> {
        self.shapes.get(usize::from(market)).copied().flatten()
    }

    fn publish_market(&mut self, state: &State, market: u16, emit: Emit<'_>) {
        let Some(row) = market_row(state, market) else {
            return;
        };
        if let Some(shape) = shape_of(state, market)
            && self.shape(market) != Some(shape)
        {
            let at = usize::from(market);
            if self.shapes.len() <= at {
                self.shapes.resize(at + 1, None);
            }
            self.shapes[at] = Some(shape);
        }
        if self.table.get(market) != Some(&row) {
            self.table.set(row);
            self.markets_since_seal.insert((self.block, market));
            emit(None, Update::Market(row));
        }
    }

    fn publish_users(&mut self, state: &State, users: &mut Vec<u32>, emit: Emit<'_>) {
        users.sort_unstable();
        users.dedup();
        for &user in users.iter() {
            self.publish_user(state, user, emit);
        }
    }

    fn publish_user(&mut self, state: &State, user: u32, emit: Emit<'_>) {
        self.users_since_seal.insert((self.block, user));
        emit(
            Some(shard_of(user, self.shards)),
            Update::Record(record(state, user)),
        );
    }
}

/// The users with a position with a size in `market`, or an order in its book.
fn holders_of(state: &State, market: u16) -> Vec<u32> {
    let mut users: Vec<u32> = state
        .positions()
        .filter(|((m, _), position)| *m == market && position.size != 0)
        .map(|((_, user), _)| user)
        .collect();
    if let Some(book) = state.book(market) {
        users.extend(book.orders().map(|(id, _)| id.owner()));
    }
    users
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
