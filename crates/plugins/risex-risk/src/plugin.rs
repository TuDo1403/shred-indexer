//! The publisher of the liquidatable monitor: turns what the reducer touched into the updates the shards
//! apply. It runs on the follow loop, reads the state, and pays per transaction only for the accounts the
//! transaction touched: nothing here grows with the number of accounts, except the rare event that has to
//! (a book appearing, a market's grid or maximum leverage changing).

use crate::risk::{MarketTable, RiskRecord, record_with};
use risex_state::{state::State, touched::Touched};
use risex_views::{MarketRow, market_row};

use rise_plugin::{At, Keys, Partition};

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
    /// The share of the accounts this process follows: the others are never noted, folded or published.
    partition: Partition,
    /// The rows last published.
    table: MarketTable,
    shapes: Vec<Option<Shape>>,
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
    /// The first transaction noted since the last flush that had a reducer error.
    suspect: Option<At>,
    /// What the last transaction noted touched, and how many users it named: drained from the state.
    scratch: Touched,
    last_touched: usize,
    /// The users to publish at one flush, reused.
    users: Vec<u32>,
    /// The markets of the record being made, reused.
    markets: Vec<u16>,
    /// How many market rows [`Publisher::flush`] and [`Publisher::time_moved`] compared with the published.
    rows_compared: u64,
}

type Emit<'a> = &'a mut dyn FnMut(Option<usize>, Update);

impl Publisher {
    /// A publisher for this many shards.
    pub fn new(shards: usize) -> Self {
        Self {
            shards,
            partition: Partition::default(),
            table: MarketTable::new(),
            shapes: Vec::new(),
            users_since_seal: Vec::new(),
            markets_since_seal: Vec::new(),
            block: 0,
            noted: Touched::default(),
            any_noted: false,
            suspect: None,
            scratch: Touched::default(),
            last_touched: 0,
            users: Vec::new(),
            markets: Vec::new(),
            rows_compared: 0,
        }
    }

    /// How many market rows were compared with the last published at flushes since the publisher was made
    /// (or started: [`Publisher::start`] begins again).
    pub const fn rows_compared(&self) -> u64 {
        self.rows_compared
    }

    /// The shard that owns `user`: the host's routing, `Keys::worker_of`.
    fn shard_of(&self, user: u32) -> usize {
        Keys::worker_of(u64::from(user), self.shards as u64, self.partition.n()) as usize
    }

    /// Follows the accounts of `partition` only, from now on: for a publisher that is yet to note anything.
    pub const fn follow(&mut self, partition: Partition) {
        self.partition = partition;
    }

    /// The row of `market` as last published.
    pub fn row(&self, market: u16) -> Option<&MarketRow> {
        self.table.get(market)
    }

    /// Everything: a reset, every market's row and the record of every account a full pass lists.
    pub fn start(&mut self, state: &State, emit: Emit<'_>) {
        *self = Self {
            partition: self.partition,
            ..Self::new(self.shards)
        };
        emit(None, Update::Reset);
        self.publish_markets(state, emit);
        let users = active_users(state);
        for user in users {
            self.publish_user(state, user, emit);
        }
        emit(None, Update::Commit);
        self.users_since_seal.clear();
    }

    /// The row of every market, as [`Publisher::start`] publishes them: what a worker sent the last published
    /// rows ([`Publisher::republish`]) is given from the first.
    pub fn publish_markets(&mut self, state: &State, emit: Emit<'_>) {
        let ids: Vec<u16> = state.markets().map(|(id, _)| id).collect();
        for id in ids {
            self.publish_market(state, id, emit);
        }
        // Published as a start's are: nothing since a seal that a rollback would have to publish again.
        self.markets_since_seal.clear();
    }

    /// How many users the last transaction passed to [`Publisher::after_tx`] had touched, repeats included.
    pub const fn last_touched(&self) -> usize {
        self.last_touched
    }

    /// A shard that was reset gets everything again: the last published rows and the record of each account
    /// `owns` names, from the state, the doubt if there is one (a reset shard forgot it), then a commit. The
    /// state is the one the next updates follow.
    pub fn republish(
        &mut self,
        state: &State,
        owns: impl Fn(u32) -> bool,
        suspect: Option<At>,
        emit: Emit<'_>,
    ) {
        for market in 0..=u16::MAX {
            match self.table.get(market) {
                Some(row) => emit(None, Update::Market(*row)),
                None if usize::from(market) >= self.table.len() => break,
                None => {}
            }
        }
        for user in active_users(state) {
            if owns(user) {
                emit(
                    Some(self.shard_of(user)),
                    Update::Record(record_with(state, user, &mut self.markets)),
                );
            }
        }
        if let Some(at) = suspect {
            emit(None, Update::Suspect(at));
        }
        emit(None, Update::Commit);
    }

    /// After one pending transaction: publishes what `state.take_touched()` names. `errors` is whether the
    /// transaction had a reducer error. A batch of one: [`Publisher::note_tx`] and [`Publisher::flush`].
    pub fn after_tx(&mut self, state: &mut State, errors: bool, at: At, emit: Emit<'_>) {
        self.note_tx(state, errors, at);
        self.flush(state, emit);
    }

    /// Notes what the transaction just applied to `state` touched, and publishes nothing: [`Publisher::flush`]
    /// folds each account noted since the last flush once, from the state as it is then. Every transaction of
    /// a batch is of one block, and the caller flushes before the block's time moves, before a seal and before
    /// a rollback.
    pub fn note_tx(&mut self, state: &mut State, errors: bool, at: At) {
        // Taken out and put back so that the drained lists and the ones noted from them are two borrows.
        let mut scratch = std::mem::take(&mut self.scratch);
        state.take_touched_into(&mut scratch);
        self.note_touched(&scratch, errors, at);
        self.scratch = scratch;
    }

    /// [`Publisher::note_tx`] for a caller that drained what the transaction touched itself.
    pub fn note_touched(&mut self, touched: &Touched, errors: bool, at: At) {
        debug_assert!(
            !self.any_noted || self.block == at.block,
            "a batch of notes spans two blocks"
        );
        self.last_touched = touched.users.len();
        self.block = at.block;
        if errors {
            self.suspect.get_or_insert(at);
        }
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

    /// Publishes what was noted since the last flush, from the state as it is now: a doubt first if a
    /// transaction had a reducer error, the rows of the markets whose prices or shared factors changed, the
    /// record of every account touched (once, however many transactions touched it), and a commit. Nothing
    /// when nothing was noted. A change that appears and disappears inside the batch is not reported, which
    /// is right because the consumer is told the state at the boundary.
    pub fn flush(&mut self, state: &State, emit: Emit<'_>) {
        if !self.any_noted {
            return;
        }
        if let Some(at) = self.suspect.take() {
            emit(None, Update::Suspect(at));
        }
        let mut users = std::mem::take(&mut self.users);
        users.clear();
        users.extend_from_slice(&self.noted.users);
        // The block's time moves every market's mark, and an oracle written as a whole names no market: look at
        // all of them. A feed write names the markets bound to it.
        if self.noted.oracle {
            for (market, _) in state.markets() {
                self.publish_checked(state, market, &mut users, emit);
            }
        } else {
            // A batch names a market many times.
            self.noted.markets.sort_unstable();
            self.noted.markets.dedup();
            for at in 0..self.noted.markets.len() {
                self.publish_checked(state, self.noted.markets[at], &mut users, emit);
            }
        }
        self.publish_users(state, &mut users, emit);
        self.users = users;
        self.noted.users.clear();
        self.noted.markets.clear();
        self.noted.oracle = false;
        self.any_noted = false;
        emit(None, Update::Commit);
    }

    /// The pending state's time moved without a transaction: a seal of a block that had none.
    pub fn time_moved(&mut self, state: &State, emit: Emit<'_>) {
        debug_assert!(!self.any_noted, "the time moves with notes not flushed");
        // In release the note is published first, as the caller should have done (free when none is noted).
        self.flush(state, emit);
        let mut users = std::mem::take(&mut self.users);
        users.clear();
        for (market, _) in state.markets() {
            self.publish_checked(state, market, &mut users, emit);
        }
        self.publish_users(state, &mut users, emit);
        self.users = users;
        emit(None, Update::Commit);
    }

    /// A block was sealed: nothing published before it need be published again by a rollback.
    pub fn sealed(&mut self, block: u64) {
        self.users_since_seal.retain(|&(at, _)| at > block);
        self.markets_since_seal.retain(|&(at, _)| at > block);
    }

    /// The state is not to be trusted from `at` (a cause only the sealed side saw): until a
    /// [`Update::Settled`], which nothing may send.
    pub fn suspect(&mut self, at: At, emit: Emit<'_>) {
        emit(None, Update::Suspect(at));
        emit(None, Update::Commit);
    }

    /// The doubt about the pending state is over: the sealed block agreed with it.
    pub fn settled(&mut self, emit: Emit<'_>) {
        emit(None, Update::Settled);
        emit(None, Update::Commit);
    }

    /// Pending was replaced by sealed. Publishes again, from the restored state, what was published since the
    /// last seal, then tells the shards the doubt is over.
    pub fn rolled_back(&mut self, state: &State, emit: Emit<'_>) {
        let mut markets: Vec<u16> = std::mem::take(&mut self.markets_since_seal)
            .into_iter()
            .map(|(_, market)| market)
            .collect();
        let mut users: Vec<u32> = std::mem::take(&mut self.users_since_seal)
            .into_iter()
            .map(|(_, user)| user)
            .collect();
        // What was noted and not flushed was never published: the shards hold its accounts as they were before
        // it, which is what the restored state holds unless it differs, and then it is published as the rest.
        users.append(&mut self.noted.users);
        markets.append(&mut self.noted.markets);
        if std::mem::take(&mut self.noted.oracle) {
            markets.extend(state.markets().map(|(market, _)| market));
        }
        self.any_noted = false;
        self.suspect = None;
        // Ascending and once each, as the sets this was before.
        markets.sort_unstable();
        markets.dedup();
        users.sort_unstable();
        users.dedup();
        for market in markets {
            self.publish_market(state, market, emit);
        }
        for user in users {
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
        self.rows_compared += 1;
        let before = self.shape(market);
        self.publish_market(state, market, emit);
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
            if self.markets_since_seal.last() != Some(&(self.block, market)) {
                self.markets_since_seal.push((self.block, market));
            }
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
        // The holders of a market whose shape changed are every account's, not only the noted ones.
        if !self.partition.owns(u64::from(user)) {
            return;
        }
        if self.users_since_seal.last() != Some(&(self.block, user)) {
            self.users_since_seal.push((self.block, user));
        }
        emit(
            Some(self.shard_of(user)),
            Update::Record(record_with(state, user, &mut self.markets)),
        );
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
