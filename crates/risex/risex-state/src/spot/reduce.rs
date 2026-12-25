//! The spot events. Each is also a check: a balance event's old balance must be ours, a maker chunk the one the book
//! predicted at the order's rate, a deduction no more than was collected. An error here is a cause to stop, as a perps
//! one is: the state is one, and it is to be discarded whole.

use super::{Spot, SpotMarket, Take};
use crate::{
    book::{
        Book, BookError, Cancelled, Chunk,
        event::{place, whole_steps},
    },
    ids::{RestingOrderId, WideOrderId},
    math::{MathError, signed},
    reduce::{Applied, ReduceError},
    shared::Shared,
    sol::{
        LibMathHelper::toWad, LibOrderBookQuote::quoteMakerFill, LibPerpsFee::tradingFee,
        LibTick::toPriceUnchecked,
    },
};
use alloy::primitives::{Address, U256};
use risex_abi::{RisexEvents, RisexEventsEvents as Ev};

impl Spot {
    /// The spot half of the event table (`State::apply`): what no perps rule took.
    pub(crate) fn apply(
        &mut self,
        shared: &mut Shared,
        emitter: &Address,
        event: &Ev,
    ) -> Result<Applied, ReduceError> {
        let c = shared.contracts;
        match event {
            Ev::PlaceOrder(e) if *emitter == c.orders_manager && e.protocol == c.spot_manager => {
                self.place_order(shared, e)
            }
            Ev::CancelOrder(e) if *emitter == c.orders_manager && e.protocol == c.spot_manager => {
                self.cancel_order(shared, e)
            }
            Ev::SettlementProgressed(e)
                if *emitter == c.orders_manager && e.protocol == c.spot_manager =>
            {
                self.book_op(shared, e.marketId, |book| {
                    book.settlement_progressed(e.finalizedOrders, e.completedSegments)
                })
                .map(applied)
            }
            Ev::OnTakeLevel_0(e) if *emitter == c.spot_manager => self.take_level(shared, e),
            Ev::OnSettleMakerChunk_0(e) if *emitter == c.spot_manager => {
                self.settle_maker_chunk(shared, e)
            }
            Ev::OpenMarket_1(e) if *emitter == c.spot_manager => Ok(self.open_market(e)),
            Ev::BalanceUpdated(e) if *emitter == c.token_manager => self.balance_updated(shared, e),
            // The ledger's own events of a deposit and a withdrawal: no `BalanceUpdated` comes with them.
            Ev::Deposited_0(e) if *emitter == c.token_manager => {
                self.move_balance(shared, &e.account, e.token, e.amount, false)
            }
            Ev::Withdrawn(e) if *emitter == c.token_manager => {
                self.move_balance(shared, &e.account, e.token, e.amount, true)
            }
            // A token of unknown decimals: its first deposit could not be booked.
            Ev::SupportedTokenUpdated(e) if *emitter == c.token_manager && e.isSupported => {
                self.decimals(e.token).map(|_| Applied::Ignored)
            }
            // Already WAD, unlike a withdrawal's token amount.
            Ev::CollectedFees(e) if *emitter == c.fee_manager && e.protocol == c.spot_manager => {
                let collected = self.fees(e.token).checked_add(e.amount);
                self.set_fees(e.token, collected.ok_or(MathError::Overflow)?);
                Ok(Applied::Changed)
            }
            Ev::DeductedFees(e) if *emitter == c.fee_manager && e.protocol == c.spot_manager => {
                self.deduct_fees(e.token, e.amount)
            }
            Ev::WithdrawTradingFees(e)
                if *emitter == c.fee_manager && e.protocol == c.spot_manager =>
            {
                self.deduct_fees(e.token, toWad(e.amount, self.decimals(e.token)?)?)
            }
            // `UpdateMarketConfig_1` changes no token and no step (`LibSpotMarket.update` refuses both).
            _ => Ok(Applied::Ignored),
        }
    }

    /// The end of a transaction: a taker level whose `PlaceOrder` never came is an error, and dropped either way.
    pub(crate) fn end_tx(&mut self) -> Option<ReduceError> {
        let dangling = self
            .takes
            .first()
            .map(|take| ReduceError::DanglingTakerFill {
                market: take.market,
                user: take.user,
            });
        self.takes.clear();
        dangling
    }

    /// The decimals of a token, or the error that names it.
    fn decimals(&self, token: Address) -> Result<u8, ReduceError> {
        let known = self.tokens.get(&token).copied();
        known.ok_or(ReduceError::UnknownTokenDecimals(token))
    }

    /// Runs `op` on the market's book and reports whose orders it changed. `None` when an earlier error dropped the
    /// book; a failed `op` drops it, so that one error is reported once.
    fn book_op<T>(
        &mut self,
        shared: &mut Shared,
        market: u16,
        op: impl FnOnce(&mut Book) -> Result<T, BookError>,
    ) -> Result<Option<T>, ReduceError> {
        if !self.markets.contains_key(&market) {
            return Err(ReduceError::UnknownMarket(market));
        }
        let Some(book) = self.books.get_mut(&market) else {
            return Ok(None);
        };
        book.report(shared.touch.on);
        let result = op(book);
        for user in book.drain_noted() {
            shared.touch_spot(user);
        }
        result.map(Some).map_err(|source| {
            self.books.remove(&market);
            ReduceError::Book { market, source }
        })
    }

    fn place_order(
        &mut self,
        shared: &mut Shared,
        e: &RisexEvents::PlaceOrder,
    ) -> Result<Applied, ReduceError> {
        let id = WideOrderId(e.orderId.to());
        let key = (e.marketId, id.owner(), id.side());
        let at = self
            .takes
            .iter()
            .position(|take| (take.market, take.user, take.side) == key);
        let (filled, segments) = at.map_or((0, Vec::new()), |at| {
            let take = self.takes.swap_remove(at);
            (take.steps, take.segments)
        });
        let placed = self.book_op(shared, e.marketId, |book| place(book, e, filled, &segments))?;
        Ok(applied(placed.filter(|changed| *changed)))
    }

    fn cancel_order(
        &mut self,
        shared: &mut Shared,
        e: &RisexEvents::CancelOrder,
    ) -> Result<Applied, ReduceError> {
        let id = WideOrderId(e.orderId.to());
        // An ephemeral id is a dropped remainder: nothing was on the book (Q§2.3).
        if !id.is_resting() {
            return Ok(Applied::Ignored);
        }
        let id = RestingOrderId(id.0 >> 1);
        self.book_op(shared, e.marketId, |book| match book.cancel(id)? {
            Cancelled::Unknown => Err(BookError::UnknownCancel { id }),
            cancelled => Ok(cancelled),
        })
        .map(applied)
    }

    /// One taker level. Its balances settle in the `BalanceUpdated`s before it, so only the book moves here.
    fn take_level(
        &mut self,
        shared: &mut Shared,
        e: &RisexEvents::OnTakeLevel_0,
    ) -> Result<Applied, ReduceError> {
        let (id, tick) = (WideOrderId(e.takerOrderId.to()), e.tickLevel.to());
        let taken = self.book_op(shared, e.marketId, |book| {
            let steps = whole_steps(U256::from(e.matchedSize), book.step_size())?;
            Ok((steps, book.take(tick, steps, 0)?))
        })?;
        let Some((steps, match_seq)) = taken else {
            return Ok(Applied::Ignored);
        };
        let key = (e.marketId, id.owner(), id.side());
        let open = self
            .takes
            .iter_mut()
            .find(|take| (take.market, take.user, take.side) == key);
        if let Some(take) = open {
            take.steps = take.steps.checked_add(steps).ok_or(MathError::Overflow)?;
            take.segments.push((tick, match_seq));
        } else {
            self.takes.push(Take {
                market: e.marketId,
                user: id.owner(),
                side: id.side(),
                steps,
                segments: vec![(tick, match_seq)],
            });
        }
        Ok(Applied::Changed)
    }

    /// A maker chunk: it must be the one the book predicted, at the order's rate. Its balances settle in the
    /// `BalanceUpdated`s before it.
    ///
    /// @sol src/libraries/exchanges/spot/LibSpotSettlement.sol:51 computeFee
    fn settle_maker_chunk(
        &mut self,
        shared: &mut Shared,
        e: &RisexEvents::OnSettleMakerChunk_0,
    ) -> Result<Applied, ReduceError> {
        let (market, maker) = (e.marketId, RestingOrderId(e.makerOrderId.to()));
        let (tick, size) = (e.tickLevel.to(), U256::from(e.claimSize));
        let settled = self.book_op(shared, market, |book| {
            let chunk = book.settle_chunk(Chunk {
                maker,
                tick,
                steps: whole_steps(size, book.step_size())?,
                funding: 0,
                fee_ppm: 0,
                fully_claimed: e.makerFullyClaimed,
            })?;
            Ok((chunk.fee_ppm, book.step_price()))
        })?;
        let Some((rate, step_price)) = settled else {
            return Ok(Applied::Ignored);
        };
        let quote = quoteMakerFill(maker.side(), size, toPriceUnchecked(tick, step_price))?;
        let mirrored = tradingFee(quote, i32::from(rate))?;
        if mirrored != e.makerFee {
            self.books.remove(&market);
            return Err(ReduceError::ChunkFee {
                market,
                maker,
                mirrored,
                event: e.makerFee,
            });
        }
        Ok(Applied::Changed)
    }

    /// A market opened after the seed. The event's steps are the book config's own (`LibSpotMarket.add` copies them), so
    /// nothing is left to confirm, unlike a perps market (`State::opened_markets`).
    fn open_market(&mut self, e: &RisexEvents::OpenMarket_1) -> Applied {
        if self.markets.contains_key(&e.marketId) {
            return Applied::Ignored;
        }
        let market = SpotMarket {
            base: e.config.baseToken,
            quote: e.config.quoteToken,
        };
        let book = Book::new(e.config.stepSize, e.config.stepPrice, 0);
        self.set_market(e.marketId, market, book);
        Applied::Changed
    }

    /// Every balance a trade moves. The event says what the balance was, so a missed one is found at the next.
    fn balance_updated(
        &mut self,
        shared: &mut Shared,
        e: &RisexEvents::BalanceUpdated,
    ) -> Result<Applied, ReduceError> {
        let user = shared.user_or_err(&e.account)?;
        let mirrored = self.balance(e.token, user);
        shared.touch_spot(user);
        // Written before the check, so that one missed event is reported once.
        self.set_balance(e.token, user, e.newBalance);
        if mirrored != e.oldBalance {
            return Err(ReduceError::SpotBalance {
                token: e.token,
                user,
                mirrored,
                event: e.oldBalance,
            });
        }
        Ok(Applied::Changed)
    }

    /// A deposit or withdrawal: the token amount, scaled to WAD.
    fn move_balance(
        &mut self,
        shared: &mut Shared,
        account: &Address,
        token: Address,
        raw: U256,
        debit: bool,
    ) -> Result<Applied, ReduceError> {
        let user = shared.user_or_err(account)?;
        let amount = signed(toWad(raw, self.decimals(token)?)?)?;
        let balance = self.balance(token, user);
        let moved = if debit {
            balance.checked_sub(amount)
        } else {
            balance.checked_add(amount)
        };
        shared.touch_spot(user);
        self.set_balance(token, user, moved.ok_or(MathError::Overflow)?);
        Ok(Applied::Changed)
    }

    /// Takes `amount`, WAD, from the fees collected: the contract holds at least what it gives back.
    fn deduct_fees(&mut self, token: Address, amount: U256) -> Result<Applied, ReduceError> {
        let mirrored = self.fees(token);
        let left = mirrored.checked_sub(amount).ok_or(ReduceError::SpotFees {
            token,
            mirrored,
            event: amount,
        })?;
        self.set_fees(token, left);
        Ok(Applied::Changed)
    }
}

/// What a book step that ran, or did not for want of a book, did.
fn applied<T>(step: Option<T>) -> Applied {
    step.map_or(Applied::Ignored, |_| Applied::Changed)
}
