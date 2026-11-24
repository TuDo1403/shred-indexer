//! Market 21's delist on mainnet, replayed: blocks 27,529,171 to 27,529,360 from an import of 27,529,170. The
//! range holds the delist (27,529,181) and the settlement of its 35 positions (27,529,353).
//!
//! The log directory is too large for git (an anchor of about 4.5 MB and the blocks), so it lives under the
//! git-ignored `recordings/delist-27529170`; `docs/audit/2026-11-release-v0.1.31.md` says how it is made. The
//! test passes, saying so, when it is absent.
#![allow(missing_docs, clippy::unwrap_used)]

use std::path::Path;

use alloy::primitives::U256;
use risex_history::History;

/// Market 21's settlement price: both impact prices, written by the delist.
const SETTLEMENT: u128 = 744_326_747_909_999_000_000;

#[test]
fn the_delist_range_replays_without_a_reducer_error() {
    let dir = Path::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../recordings/delist-27529170"
    ));
    if !dir.exists() {
        eprintln!("{} is absent: nothing replayed", dir.display());
        return;
    }
    let end = History::open(dir)
        .unwrap()
        .state_at(27_529_360, None)
        .unwrap();
    assert_eq!(end.from, 27_529_170, "replayed from the anchor");
    let state = end.state;
    assert!(state.oracle().market(21).unwrap().delisted);
    let p = U256::from(SETTLEMENT);
    let prices = state.prices(21).unwrap();
    assert_eq!(
        (prices.index, prices.mark, prices.bid, prices.ask),
        (p, p, p, p)
    );
    // Every position of the market was settled.
    assert_eq!(state.market(21).unwrap().open_interest, 0);
    assert!(
        state
            .positions()
            .all(|((market, _), position)| market != 21 || position.size == 0)
    );
}
