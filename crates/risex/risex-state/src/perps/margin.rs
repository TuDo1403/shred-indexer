//! The contract's margin numbers (M§5), as pure functions of inputs the mirror holds.
//!
//! One [`MarketInput`] per active market of an account gives that market's [`Facts`]; the facts of all
//! markets add up, and [`balances`] turns the total and the stored collateral into the account's balances.
//! Folding an account out of [`crate::state::State`] is the caller's job.

use crate::{
    gaps::Gaps,
    math::{MathError, WAD},
    position::{MarginMode, Position},
    sol::{
        FixedPointMathLib::divWad,
        LibMarginTotals,
        LibPerpsMarginMath::{
            calculateFundingPayment, executionLossReserve, initialMargin, isolatedMarginBalance,
            maintenanceMargin, skewSize, unsettledUsdc,
        },
        LibPerpsRiskResolution::{isInCloseout, isUnhealthy},
    },
};
use alloy::primitives::{I256, U256};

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
    /// The account's margin scale ([`crate::state::State::maker_scale`]); 0 = the full margin.
    pub margin_scale: u32,
    /// Whether the oracle halted trading in the market.
    pub trading_halted: bool,
}

/// The sums of the portfolio fold, the contract's `Totals`.
///
/// @sol src/interfaces/exchanges/perps/engine/extensions/IPerpsAccount.sol:62-71 Totals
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
    /// Initial margin, Cross markets: skew, at the account's margin scale, and reserve included.
    pub im: U256,
    /// Maintenance margin, Cross markets: skew included, at the account's margin scale.
    pub mm: U256,
    /// Maintenance margin of the positions alone, Cross markets, never scaled.
    pub position_mm: U256,
    /// The part of `unsettled` that is profit in markets whose trading is halted: it backs no new risk.
    pub halted_profit: I256,
}

/// The position's leverage in WAD.
///
/// @sol src/libraries/exchanges/perps/engine/record/LibPerpsPosition.sol:39 leverageWad
fn leverage_wad(position: &Position) -> U256 {
    // A `u8` times 1e18 is below 2^68: the contract's checked multiplication cannot revert.
    U256::from(position.leverage) * U256::from(WAD)
}

/// What one market adds to the fold. A Cross market gives funding, unsettled and the three margins; an
/// Isolated one gives usage; both give the pending realized profit.
/// The reserve is computed for every market: with no resting size it is zero, which is the contract's
/// shortcut in `_orderReserve`.
///
/// @sol src/libraries/exchanges/perps/engine/projection/LibDeferredPortfolioProjection.sol:168 addMarket
/// @sol src/libraries/exchanges/perps/engine/projection/LibDeferredPortfolioProjection.sol:246 `_orderReserve`
pub fn market_facts(m: &MarketInput) -> Result<Facts, MathError> {
    let reserve = executionLossReserve(m.gaps, m.buy, m.sell)?;
    let leverage = leverage_wad(&m.position);
    let add = |a: U256, b: U256| a.checked_add(b).ok_or(MathError::Overflow);
    if m.position.margin_mode == MarginMode::Isolated {
        let orders = divWad(m.order_notional, leverage)?;
        return Ok(Facts {
            pnl: m.pnl,
            usage: add(
                add(U256::from(m.position.isolated_balance), orders)?,
                reserve,
            )?,
            ..Facts::default()
        });
    }
    let skew = skewSize(m.position.size, m.buy, m.sell)?;
    let size = U256::from(m.position.size.unsigned_abs());
    let (factor, scale) = (m.maintenance_margin_factor, m.margin_scale);
    let unsettled = unsettledUsdc(&m.position, m.mark)?;
    Ok(Facts {
        pnl: m.pnl,
        funding: calculateFundingPayment(
            m.position.size,
            m.position.last_funding,
            m.accumulated_funding,
        )?,
        unsettled,
        usage: U256::ZERO,
        im: add(initialMargin(skew, m.mark, leverage, scale)?, reserve)?,
        mm: maintenanceMargin(skew, m.mark, factor, scale)?,
        position_mm: maintenanceMargin(size, m.mark, factor, 0)?,
        halted_profit: if m.trading_halted {
            unsettled.max(I256::ZERO)
        } else {
            I256::ZERO
        },
    })
}

/// An account's balances (`LibMarginTotals`, M§5.2).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Balances {
    /// Total collateral: `stored + pnl - funding`.
    pub collateral: I256,
    /// The Cross margin balance: `collateral + unsettled - usage`.
    pub cross_balance: I256,
    /// `max(cross_balance - halted_profit - im, 0)`.
    pub free_cross: U256,
}

/// The balances of an account from its stored collateral (the sum of its token balances, WAD) and the
/// facts of all its active markets.
pub fn balances(stored: I256, total: &Facts) -> Result<Balances, MathError> {
    let cross_balance = LibMarginTotals::crossBalance(total, stored)?;
    let backing = cross_balance
        .checked_sub(total.halted_profit)
        .ok_or(MathError::Overflow)?;
    Ok(Balances {
        collateral: LibMarginTotals::collateral(total, stored)?,
        cross_balance,
        free_cross: LibMarginTotals::freeBalance(total, backing)?,
    })
}

/// One Isolated position's own numbers. Its orders are not counted.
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
    Ok(Isolated {
        balance: isolatedMarginBalance(&m.position, m.mark, m.accumulated_funding)?,
        mm: maintenanceMargin(size, m.mark, m.maintenance_margin_factor, 0)?,
        im: initialMargin(size, m.mark, leverage_wad(&m.position), 0)?,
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
    Ok(if !isUnhealthy(balance, margin)? {
        Health::Healthy
    } else if isInCloseout(balance, margin)? {
        Health::Closeout
    } else {
        Health::Liquidatable
    })
}
