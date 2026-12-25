//! The spot protocol's part of the state, from the storage of its contracts: what `risex_state::spot` holds, and
//! nothing the events after the block do not keep up to date.

use crate::{
    book::{book_headers, import_books},
    import::{ImportCtx, Storage, members, narrow, words},
    state::{BootstrapCtx, listed_tokens, slot},
};
use alloy::primitives::{Address, U256};
use eyre::{WrapErr, ensure};
use risex_layout::{
    decode::decode_balance,
    locate::Step,
    ns::{FEE, SPOT_MARKET, TOKEN, key},
};
use risex_state::spot::{Spot, SpotMarket};
use serde::Serialize;

/// Set in every spot market's id.
///
/// @sol src/libraries/misc/LibMarketId.sol:26 toSpot
const SPOT_BIT: u16 = 0x8000;

/// What the import read of spot.
#[derive(Debug, Default, Serialize)]
pub struct SpotReport {
    /// Markets imported, each with its book.
    pub markets: u16,
    /// Orders resting in those books.
    pub orders: u64,
    /// Non-zero balances, of every token.
    pub balances: u64,
}

/// Reads the markets with their books, the balances of `tokens` and the trading fees collected in them.
///
/// Unlike a perps market, one without its book fails the import: what an account can withdraw is read from the books,
/// and no fill event would tell it instead.
pub(crate) fn import_spot(
    storage: &mut impl Storage,
    ctx: &BootstrapCtx<'_>,
    tokens: &[(Address, u8)],
    users: u32,
) -> eyre::Result<(Spot, SpotReport)> {
    let c = &ctx.contracts;
    // Its books are in the same contract as the perps ones, under its own address.
    let import = &ImportCtx {
        perps_manager: c.spot_manager,
        ..ctx.import
    };
    let mut spot = Spot::new(tokens.iter().copied());
    let mut report = SpotReport::default();
    let known = |token: &Address| tokens.iter().any(|(known, _)| known == token);
    for token in listed_tokens(storage, import, c.token_manager)? {
        ensure!(
            known(&token),
            "the token manager lists token {token}, which the config's [spot_tokens] does not: its decimals are a \
             config release"
        );
    }

    let count = [[Step::Member("totalMarkets")]];
    let count = members(storage, import, c.spot_manager, SPOT_MARKET, count)?[0];
    let count: u16 = narrow(count, "the spot manager's totalMarkets")?;
    ensure!(
        count < SPOT_BIT,
        "{count} spot markets: more than an id can name"
    );
    let ids: Vec<u16> = (1..=count).map(|index| SPOT_BIT | index).collect();
    const CONFIG: [&str; 4] = ["baseToken", "quoteToken", "stepSize", "stepPrice"];
    let paths = ids.iter().flat_map(|id| {
        CONFIG.map(|name| {
            [
                Step::Member("spotMarketConfig"),
                key((*id).into()),
                Step::Member(name),
            ]
        })
    });
    let configs = members(storage, import, c.spot_manager, SPOT_MARKET, paths)?;
    let headers = book_headers(storage, import, &ids)?;
    for (config, header) in configs.chunks_exact(CONFIG.len()).zip(&headers) {
        let id = header.market;
        // The market's config is the grid the fills are priced on, the book's the one they are matched on.
        ensure!(
            (header.step_size, header.step_price) == (config[2], config[3]),
            "spot market {id}: its book's grid, {} by {}, is not its config's, {} by {}",
            header.step_size,
            header.step_price,
            config[2],
            config[3]
        );
    }
    let books = import_books(storage, import, users, &headers)?;
    for ((id, book), config) in books.into_iter().zip(configs.chunks_exact(CONFIG.len())) {
        let [base, quote] = [config[0], config[1]].map(|word| Address::from_word(word.into()));
        for token in [base, quote] {
            ensure!(
                known(&token),
                "spot market {id} trades token {token}, which the config's [spot_tokens] does not name"
            );
        }
        let book = book.wrap_err_with(|| format!("the book of spot market {id}"))?;
        report.markets += 1;
        report.orders += book.orders().count() as u64;
        spot.set_market(id, SpotMarket { base, quote }, book);
    }

    for (token, _) in tokens {
        let of = Step::Key(token.into_word());
        let slots = (1..=users)
            .map(|user| {
                slot(
                    import,
                    TOKEN,
                    &[Step::Member("balance"), of, key(user.into())],
                )
            })
            .collect::<eyre::Result<Vec<U256>>>()?;
        let balances = words(storage, c.token_manager, &slots)?;
        for (user, word) in (1..=users)
            .zip(balances)
            .filter(|(_, word)| !word.is_zero())
        {
            report.balances += 1;
            spot.set_balance(*token, user, decode_balance(word));
        }
    }
    let fees = tokens.iter().map(|(token, _)| {
        [
            Step::Scope(c.spot_manager),
            Step::Member("feeBalances"),
            Step::Key(token.into_word()),
            Step::Member("totalCollected"),
        ]
    });
    let fees = members(storage, import, c.fee_manager, FEE, fees)?;
    for ((token, _), collected) in tokens.iter().zip(fees).filter(|(_, fees)| !fees.is_zero()) {
        spot.set_fees(*token, collected);
    }
    Ok((spot, report))
}
