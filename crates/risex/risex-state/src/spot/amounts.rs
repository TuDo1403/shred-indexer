//! What an account holds and what its resting orders lock, by token: the numbers of the contracts' spot views.
//!
//! The locks are derived, not held. The contracts accept only a grid on which a step's quote is a whole number of the
//! fee's units (`LibPriceLevelQueue.requireExactConfig`), so nothing here is rounded and an order's lock is its steps
//! times the lock of one: the contract's running sum, whatever the order of its additions and releases.

use super::Spot;
use crate::{
    book::{Book, BookError},
    ids::Side,
    math::{MathError, signed},
    reduce::ReduceError,
    sol::{LibOrderBookQuote::quoteMakerFill, LibPerpsFee::tradingFee, LibTick::toPriceUnchecked},
};
use alloy::primitives::{Address, I256, U256};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// One token of an account, WAD.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub struct SpotAmounts {
    /// The balance the ledger stores, without the maker fills still to be settled.
    pub stored: I256,
    /// `getProjectedBalanceByUserId`: the stored balance with those fills.
    pub balance: I256,
    /// `getTotalLockedBalanceByUserId`: what the open part of its resting orders locks, over every market. The view
    /// counts a pending fill as settled, in spite of its name; what is stored is [`Spot::stored_lock`].
    pub locked: U256,
    /// `getProjectedAvailableBalanceByUserId`: `balance` less `locked`.
    pub available: I256,
    /// The maker fees those fills will pay, already off `balance` and in no collected fee yet; negative for rebates.
    pub pending_fee: I256,
}

/// Base and quote of a market, WAD.
type Pair = (U256, U256);

impl Spot {
    /// What the contract stores as locked for an account in one market, `(base, quote)`: every step of its orders not
    /// yet settled. A fill releases its part only when the maker's chunk is settled.
    ///
    /// @sol src/libraries/exchanges/spot/LibSpotHooks.sol:34 onAddToBook
    /// @sol src/libraries/exchanges/spot/LibSpotHooks.sol:73 onRemoveFromBook
    pub fn stored_lock(&self, market: u16, user: u32) -> Result<Pair, ReduceError> {
        let book = self.held_book(market)?;
        let mut locked = (U256::ZERO, U256::ZERO);
        for (id, order) in book.user_orders(user) {
            let steps = order
                .queued()
                .checked_sub(order.claimed)
                .ok_or(MathError::Overflow)?;
            add(
                &mut locked,
                lock(book, id.side(), order.tick, steps, order.fee_ppm)?,
            )?;
        }
        Ok(locked)
    }

    /// Every token the account has a balance or a lock in, ascending address, as the contract's projected views give
    /// it: each pending maker chunk counts as settled.
    ///
    /// @sol src/libraries/exchanges/spot/LibSpotDeferredProjection.sol:106 getProjectedBalanceAndTotalLocked
    /// @sol src/libraries/exchanges/spot/LibSpotDeferredProjection.sol:152 _computeMarketTokenProjection
    pub fn amounts(&self, user: u32) -> Result<BTreeMap<Address, SpotAmounts>, ReduceError> {
        let mut tokens = BTreeMap::<Address, SpotAmounts>::new();
        for token in self.tokens.keys() {
            let stored = self.balance(*token, user);
            let balance = stored;
            tokens.insert(
                *token,
                SpotAmounts {
                    stored,
                    balance,
                    ..SpotAmounts::default()
                },
            );
        }
        for (id, market) in &self.markets {
            let book = self.held_book(*id)?;
            let mut open = (U256::ZERO, U256::ZERO);
            for (order, stored) in book.user_orders(user) {
                let steps = book.open_steps(order).unwrap_or_default();
                add(
                    &mut open,
                    lock(book, order.side(), stored.tick, steps, stored.fee_ppm)?,
                )?;
            }
            let mut moved = (I256::ZERO, I256::ZERO);
            let mut fees = I256::ZERO;
            let chunks = book.projected_chunks_in(user);
            for chunk in chunks.map_err(|source| ReduceError::Book {
                market: *id,
                source,
            })? {
                let (size, quote) = sizes(book, chunk.side, chunk.tick, chunk.steps)?;
                let fee = tradingFee(quote, i32::from(chunk.fee_ppm))?;
                let (base, quote) = match chunk.side {
                    Side::Buy => (signed(size)?, -signed(quote)?),
                    Side::Sell => (-signed(size)?, signed(quote)?),
                };
                moved.0 = moved.0.checked_add(base).ok_or(MathError::Overflow)?;
                let quote = quote.checked_sub(fee).ok_or(MathError::Overflow)?;
                moved.1 = moved.1.checked_add(quote).ok_or(MathError::Overflow)?;
                fees = fees.checked_add(fee).ok_or(MathError::Overflow)?;
            }
            for (token, moved, open, fee) in [
                (market.base, moved.0, open.0, I256::ZERO),
                (market.quote, moved.1, open.1, fees),
            ] {
                let of = tokens.entry(token).or_default();
                of.balance = of.balance.checked_add(moved).ok_or(MathError::Overflow)?;
                of.locked = of.locked.checked_add(open).ok_or(MathError::Overflow)?;
                of.pending_fee = of.pending_fee.checked_add(fee).ok_or(MathError::Overflow)?;
            }
        }
        for of in tokens.values_mut() {
            let locked = signed(of.locked)?;
            of.available = of.balance.checked_sub(locked).ok_or(MathError::Overflow)?;
        }
        tokens.retain(|_, of| *of != SpotAmounts::default());
        Ok(tokens)
    }

    /// The market's book, or the error that says why there is none.
    fn held_book(&self, market: u16) -> Result<&Book, ReduceError> {
        if !self.markets.contains_key(&market) {
            return Err(ReduceError::UnknownMarket(market));
        }
        self.books.get(&market).ok_or(ReduceError::Book {
            market,
            source: BookError::Inconsistent("an earlier error dropped the book"),
        })
    }
}

/// The base and quote of `steps` steps of a maker order at `tick`.
fn sizes(book: &Book, side: Side, tick: u32, steps: u32) -> Result<Pair, MathError> {
    let size = U256::from(steps) * U256::from(book.step_size());
    let quote = quoteMakerFill(side, size, toPriceUnchecked(tick, book.step_price()))?;
    Ok((size, quote))
}

/// What `steps` steps of a resting order lock, `(base, quote)`: a sell its base, a buy its quote and the maker fee it
/// will pay. A rebate locks nothing.
fn lock(book: &Book, side: Side, tick: u32, steps: u32, rate: i16) -> Result<Pair, MathError> {
    let (size, quote) = sizes(book, side, tick, steps)?;
    match side {
        Side::Sell => Ok((size, U256::ZERO)),
        Side::Buy => {
            let fee = tradingFee(quote, i32::from(rate.max(0)))?;
            let locked = quote.checked_add(fee.into_raw());
            Ok((U256::ZERO, locked.ok_or(MathError::Overflow)?))
        }
    }
}

fn add(to: &mut Pair, more: Pair) -> Result<(), MathError> {
    to.0 = to.0.checked_add(more.0).ok_or(MathError::Overflow)?;
    to.1 = to.1.checked_add(more.1).ok_or(MathError::Overflow)?;
    Ok(())
}
