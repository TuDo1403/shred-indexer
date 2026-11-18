//! The slots of the fields of one account or one market that the reducer holds: where a storage word that
//! sets them is kept. Each is `None` when the layout files do not reach the field.
//!
//! The paths are those the audit's `verify` (`verify/seed.rs`) and `import_gaps` read the fields by.

use alloy::primitives::{Address, B256, U256};

use crate::{
    layout::Layout,
    locate::{Location, Step, locate},
    roots::Roots,
};

const TRADING_ACCOUNT: &str = "risex.storage.perps.market.TradingAccount";
const PERPS_MARKET: &str = "risex.storage.perps.market.PerpsMarket";
const TOKEN: &str = "risex.storage.shared.token.Token";

/// A mapping key `n` as a locate step: the key word is `n` as a 256-bit number.
fn key(n: u64) -> Step<'static> {
    Step::Key(B256::from(U256::from(n)))
}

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
    /// One member of an account's trading record in a market, `member` being a path below `tradingAccountByMarketId`.
    fn account(&self, market: u16, user: u32, member: &[Step<'_>]) -> Option<Location> {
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

    /// The open interest of `market`, kept by the perps manager.
    pub fn open_interest(&self, market: u16) -> Option<Location> {
        let path = [
            Step::Member("marketById"),
            key(market.into()),
            Step::Member("openInterest"),
        ];
        locate(self.roots, self.layout, PERPS_MARKET, &path)
    }
}
