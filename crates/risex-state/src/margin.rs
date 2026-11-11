//! The contract's margin numbers (M§5), as pure functions of inputs the mirror holds.
//!
//! One [`MarketInput`] per active market of an account gives that market's [`Facts`]; the facts of all
//! markets add up, and [`balances`] turns the total and the stored collateral into the account's balances.
//! Folding an account out of [`crate::state::State`] is the caller's job.

use crate::{
    gaps::Gaps,
    math::{
        MathError, WAD, div_wad, full_mul_div_up, funding_payment, mul_wad, mul_wad_up, s_mul_wad,
    },
    position::{MarginMode, Position},
};
use alloy::primitives::{I256, U256};

/// `CLOSEOUT_MARGIN_FACTOR` (`LibConstant.sol:58`): not exactly two thirds.
pub const CLOSEOUT_MARGIN_FACTOR: u128 = 666_666_666_666_666_666;

/// One market of an account, as the portfolio fold loads it (M§5.1).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct MarketInput {
    /// The projected position: pending chunks applied, leverage already the effective one.
    pub position: Position,
    /// What the pending chunks realize.
    pub pnl: I256,
    /// Effective resting buy size, WAD, reduce-only orders included (M§4.6).
    pub buy: U256,
    /// Effective resting sell size, WAD.
    pub sell: U256,
    /// Sum over the ordinary open orders of `floor(open size * price / 1e18)` (M§5.7).
    pub order_notional: U256,
    /// The stored resting gaps.
    pub gaps: Gaps,
    /// The market's mark price.
    pub mark: U256,
    /// The market's accumulated funding.
    pub accumulated_funding: i128,
    /// The market's maintenance-margin divisor, WAD.
    pub maintenance_margin_factor: U256,
}

/// The sums of the portfolio fold (`IPerpsAccount.sol:62-70`).
#[derive(Default, Clone, Copy, PartialEq, Eq, Debug)]
pub struct Facts {
    /// Realized by the pending chunks, all markets.
    pub pnl: I256,
    /// Funding owed, Cross markets.
    pub funding: I256,
    /// Unrealized profit at the mark, Cross markets.
    pub unsettled: I256,
    /// Collateral earmarked by Isolated markets.
    pub usage: U256,
    /// Initial margin, Cross markets: skew and reserve included.
    pub im: U256,
    /// Maintenance margin, Cross markets: skew included.
    pub mm: U256,
    /// Maintenance margin of the positions alone, Cross markets.
    pub position_mm: U256,
}

fn signed(x: U256) -> Result<I256, MathError> {
    I256::try_from(x).map_err(|_| MathError::Overflow)
}

fn add(a: U256, b: U256) -> Result<U256, MathError> {
    a.checked_add(b).ok_or(MathError::Overflow)
}

fn s_add(a: I256, b: I256) -> Result<I256, MathError> {
    a.checked_add(b).ok_or(MathError::Overflow)
}

fn s_sub(a: I256, b: I256) -> Result<I256, MathError> {
    a.checked_sub(b).ok_or(MathError::Overflow)
}

/// `skewSize`: `max(|size + buy|, |size - sell|)`, the larger exposure if one side's orders all fill.
pub fn skew(size: i128, buy: U256, sell: U256) -> Result<U256, MathError> {
    let size = I256::unchecked_from(size);
    let long = s_add(size, signed(buy)?)?.unsigned_abs();
    let short = s_sub(size, signed(sell)?)?.unsigned_abs();
    Ok(long.max(short))
}

/// The execution-loss reserve: `ceil(gap.bid * buy / 1e18) + ceil(gap.ask * sell / 1e18)`.
pub fn reserve(gaps: Gaps, buy: U256, sell: U256) -> Result<U256, MathError> {
    add(
        mul_wad_up(U256::from(gaps.bid), buy)?,
        mul_wad_up(U256::from(gaps.ask), sell)?,
    )
}

fn leverage_wad(position: &Position) -> U256 {
    U256::from(position.leverage) * U256::from(WAD)
}

fn unsettled(m: &MarketInput) -> Result<I256, MathError> {
    s_add(
        s_mul_wad(I256::unchecked_from(m.position.size), signed(m.mark)?)?,
        I256::unchecked_from(m.position.quote),
    )
}

fn funding(m: &MarketInput) -> Result<I256, MathError> {
    funding_payment(
        m.position.size,
        m.position.last_funding,
        m.accumulated_funding,
    )
}

/// What one market adds to the fold. A Cross market gives funding, unsettled and the three margins; an
/// Isolated one gives usage; both give the pending realized profit.
pub fn market_facts(m: &MarketInput) -> Result<Facts, MathError> {
    let reserve = reserve(m.gaps, m.buy, m.sell)?;
    let leverage = leverage_wad(&m.position);
    if m.position.margin_mode == MarginMode::Isolated {
        let orders = div_wad(m.order_notional, leverage)?;
        return Ok(Facts {
            pnl: m.pnl,
            usage: add(
                add(U256::from(m.position.isolated_balance), orders)?,
                reserve,
            )?,
            ..Facts::default()
        });
    }
    let skew = skew(m.position.size, m.buy, m.sell)?;
    let size = U256::from(m.position.size.unsigned_abs());
    Ok(Facts {
        pnl: m.pnl,
        funding: funding(m)?,
        unsettled: unsettled(m)?,
        usage: U256::ZERO,
        im: add(full_mul_div_up(skew, m.mark, leverage)?, reserve)?,
        mm: full_mul_div_up(skew, m.mark, m.maintenance_margin_factor)?,
        position_mm: full_mul_div_up(size, m.mark, m.maintenance_margin_factor)?,
    })
}

impl Facts {
    /// Adds another market's facts.
    pub fn add(&mut self, other: &Self) -> Result<(), MathError> {
        *self = Self {
            pnl: s_add(self.pnl, other.pnl)?,
            funding: s_add(self.funding, other.funding)?,
            unsettled: s_add(self.unsettled, other.unsettled)?,
            usage: add(self.usage, other.usage)?,
            im: add(self.im, other.im)?,
            mm: add(self.mm, other.mm)?,
            position_mm: add(self.position_mm, other.position_mm)?,
        };
        Ok(())
    }
}

/// An account's balances (`LibMarginTotals`, M§5.2).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Balances {
    /// Total collateral: `stored + pnl - funding`.
    pub collateral: I256,
    /// The Cross margin balance: `collateral + unsettled - usage`.
    pub cross_balance: I256,
    /// `max(cross_balance - im, 0)`.
    pub free_cross: U256,
}

/// The balances of an account from its stored collateral (the sum of its token balances, WAD) and the
/// facts of all its active markets.
pub fn balances(stored: I256, total: &Facts) -> Result<Balances, MathError> {
    let collateral = s_sub(s_add(stored, total.pnl)?, total.funding)?;
    let cross_balance = s_sub(s_add(collateral, total.unsettled)?, signed(total.usage)?)?;
    let free = s_sub(cross_balance, signed(total.im)?)?;
    Ok(Balances {
        collateral,
        cross_balance,
        free_cross: if free.is_negative() {
            U256::ZERO
        } else {
            free.into_raw()
        },
    })
}

/// One Isolated position's own numbers (`LibPerpsMarginMath.sol:202-258`). Its orders are not counted.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Isolated {
    /// `isolatedUsdcBalance + unrealized profit - funding owed`.
    pub balance: I256,
    /// `ceil(|size| * mark / maintenanceMarginFactor)`.
    pub mm: U256,
    /// `ceil(|size| * mark / leverage)`.
    pub im: U256,
}

/// The balance and margins of the position of `m`, read as an Isolated one.
pub fn isolated(m: &MarketInput) -> Result<Isolated, MathError> {
    let size = U256::from(m.position.size.unsigned_abs());
    let balance = s_add(
        I256::unchecked_from(m.position.isolated_balance),
        unsettled(m)?,
    )?;
    Ok(Isolated {
        balance: s_sub(balance, funding(m)?)?,
        mm: full_mul_div_up(size, m.mark, m.maintenance_margin_factor)?,
        im: full_mul_div_up(size, m.mark, leverage_wad(&m.position))?,
    })
}

/// Where a balance stands against its gate margin (M§5.4).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Health {
    /// `balance >= margin`.
    Healthy,
    /// Below the margin and above the closeout threshold: `liquidate()` accepts it.
    Liquidatable,
    /// At or below `margin * CLOSEOUT_MARGIN_FACTOR`: a takeover, not a liquidation.
    Closeout,
}

/// The liquidation predicate. For a Cross position: the account's Cross balance against its `mm`. For an
/// Isolated one: that position's balance against its own `mm`.
pub fn health(balance: I256, margin: U256) -> Result<Health, MathError> {
    if balance >= signed(margin)? {
        return Ok(Health::Healthy);
    }
    let closeout = signed(mul_wad(margin, U256::from(CLOSEOUT_MARGIN_FACTOR))?)?;
    Ok(if balance <= closeout {
        Health::Closeout
    } else {
        Health::Liquidatable
    })
}
