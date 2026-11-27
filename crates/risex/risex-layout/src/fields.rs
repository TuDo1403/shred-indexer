//! The slots of the fields of one account or one market that the reducer holds: where a storage word that
//! sets them is kept. Each is `None` when the layout files do not reach the field.
//!
//! The importer reads the fields by these paths, so do `risex-dapp`'s exact settling and the audit's replay.

use alloy::primitives::{Address, U256};

use crate::{
    layout::Layout,
    locate::{Location, Step, locate},
    ns::{PERPS_MARKET, TOKEN, TRADING_ACCOUNT, key},
    roots::Roots,
};

/// The layout files and the two contracts the fields live in.
#[derive(Debug, Clone, Copy)]
pub struct Slots<'a> {
    /// The namespace roots.
    pub roots: &'a Roots,
    /// The storage layout.
    pub layout: &'a Layout,
    /// Holds positions, resting gaps and the markets.
    pub perps_manager: Address,
    /// Holds the collateral balances.
    pub collateral_manager: Address,
}

impl Slots<'_> {
    /// One member of an account's trading record in a market, `member` being a path below `tradingAccountByMarketId`
    /// (`[Step::Member("position"), Step::Member("size")]`): where it lives in its word, which the word accessors below
    /// do not say.
    pub fn account(&self, market: u16, user: u32, member: &[Step<'_>]) -> Option<Location> {
        let mut path = vec![
            Step::Member("tradingAccountByMarketId"),
            key(market.into()),
            key(user.into()),
        ];
        path.extend_from_slice(member);
        locate(self.roots, self.layout, TRADING_ACCOUNT, &path)
    }

    /// The two words of an account's position (size and quote, then funding snapshot, leverage, margin mode and
    /// isolated balance), in the order `decode_position` takes them.
    pub fn position(&self, market: u16, user: u32) -> Option<[U256; 2]> {
        let word = |member| {
            let path = [Step::Member("position"), Step::Member(member)];
            self.account(market, user, &path).map(|at| at.slot)
        };
        Some([word("size")?, word("lastFundingPayment")?])
    }

    /// The slot of the second position word alone (funding snapshot, leverage, margin mode, isolated balance): the one
    /// that is set for every account that ever had a leverage or a funding settlement.
    pub fn position_funding(&self, market: u16, user: u32) -> Option<U256> {
        let path = [Step::Member("position"), Step::Member("lastFundingPayment")];
        self.account(market, user, &path).map(|at| at.slot)
    }

    /// The word holding an account's resting gaps, both sides: `None` also when the two sides are in different
    /// words, which the decoder would not read.
    pub fn gaps(&self, market: u16, user: u32) -> Option<U256> {
        let side = |side| {
            let path = [Step::Member("restingGaps"), Step::Member(side)];
            self.account(market, user, &path).map(|at| at.slot)
        };
        let bid = side("bid")?;
        (side("ask")? == bid).then_some(bid)
    }

    /// The balance of `user` in `token`, kept by the collateral manager.
    pub fn balance(&self, token: Address, user: u32) -> Option<Location> {
        let path = [
            Step::Member("balance"),
            Step::Key(token.into_word()),
            key(user.into()),
        ];
        locate(self.roots, self.layout, TOKEN, &path)
    }

    /// One member of a market's record, `member` being a path below `marketById`, kept by the perps manager.
    pub fn market_member(&self, market: u16, member: &[Step<'_>]) -> Option<Location> {
        let mut path = vec![Step::Member("marketById"), key(market.into())];
        path.extend_from_slice(member);
        locate(self.roots, self.layout, PERPS_MARKET, &path)
    }

    /// The three words `decode_market` reads, in its order: the market config's quote token, its step size and the
    /// open interest. All kept by the perps manager.
    pub fn market(&self, market: u16) -> Option<[U256; 3]> {
        let word = |member: &[Step<'_>]| self.market_member(market, member).map(|at| at.slot);
        Some([
            word(&[Step::Member("config"), Step::Member("quote")])?,
            word(&[Step::Member("config"), Step::Member("stepSize")])?,
            word(&[Step::Member("openInterest")])?,
        ])
    }

    /// The open interest of `market`, kept by the perps manager.
    pub fn open_interest(&self, market: u16) -> Option<Location> {
        self.market_member(market, &[Step::Member("openInterest")])
    }
}
