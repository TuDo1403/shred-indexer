//! The `drop-books` command: a snapshot without the order books of its busiest markets.
//!
//! A market without a book is where the reducer marks what events alone do not determine (a taker through
//! zero, a resting gap). Running the indexer from such a snapshot makes those marks on purpose, so that what
//! settles them can be checked against a fresh import.

use std::path::PathBuf;

use eyre::WrapErr;
use risex_state::state::State;

/// Arguments of the `drop-books` command.
#[derive(Debug, clap::Args)]
pub struct DropBooksArgs {
    /// The snapshot to start from.
    #[arg(long)]
    pub snapshot: PathBuf,
    /// How many markets lose their book: those with the most open interest; at least 1.
    #[arg(long, value_parser = clap::builder::RangedU64ValueParser::<usize>::new().range(1..))]
    pub largest: usize,
    /// Where the snapshot without those books is written, as of the same block.
    #[arg(long)]
    pub out: PathBuf,
}

/// Removes the books of the `largest` markets by open interest, and returns their ids in that order.
pub fn drop_largest(state: &mut State, largest: usize) -> Vec<u16> {
    let mut markets: Vec<(u16, u128)> = state
        .markets()
        .filter(|(id, _)| state.book(*id).is_some())
        .map(|(id, market)| (id, market.open_interest))
        .collect();
    // Ties by id, so the choice does not depend on the order the state lists its markets in.
    markets.sort_by_key(|&(id, open_interest)| (std::cmp::Reverse(open_interest), id));
    let dropped: Vec<u16> = markets
        .into_iter()
        .take(largest)
        .map(|(id, _)| id)
        .collect();
    for id in &dropped {
        state.take_book(*id);
    }
    dropped
}

/// Runs the `drop-books` command and returns the markets that lost their book.
pub fn run(args: &DropBooksArgs) -> eyre::Result<Vec<u16>> {
    let _lock = rise_store::lock_snapshot(&args.out)?;
    let (header, mut state) =
        rise_store::read::<State>(&args.snapshot, &risex_state::reducer_version())
            .wrap_err_with(|| format!("reading {}", args.snapshot.display()))?;
    let dropped = drop_largest(&mut state, args.largest);
    rise_store::write(
        &args.out,
        &risex_state::reducer_version(),
        header.chain_id,
        header.block,
        header.block_hash,
        header.timestamp,
        &state,
    )?;
    Ok(dropped)
}

#[cfg(test)]
mod tests {
    use alloy::primitives::{Address, U256};
    use risex_state::{
        book::Book,
        state::{Contracts, Funding, Market, State},
    };

    use super::drop_largest;

    fn market(open_interest: u128) -> Market {
        Market {
            step_size: 1,
            step_price: 1,
            max_leverage: 20,
            maintenance_margin_factor: U256::ZERO,
            quote_token: Address::ZERO,
            open_interest,
            funding: Funding::default(),
        }
    }

    #[test]
    fn the_markets_with_the_most_open_interest_lose_their_books() {
        let c = Address::repeat_byte;
        let mut state = State::new(Contracts {
            perps_manager: c(1),
            orders_manager: c(2),
            collateral_manager: c(3),
            collateral_limit_keeper: c(9),
            fee_manager: c(4),
            funding: c(5),
            account_registry: c(6),
            oracle: c(7),
            stork: c(8),
        });
        for (id, open_interest) in [(1, 10), (2, 30), (3, 20), (4, 30)] {
            state.set_market(id, market(open_interest));
            state.set_book(id, Book::new(1, 1, 0));
        }
        // Two markets are tied at 30: the lower id goes first.
        assert_eq!(drop_largest(&mut state, 2), [2, 4]);
        assert!(state.book(2).is_none() && state.book(4).is_none());
        assert!(state.book(1).is_some() && state.book(3).is_some());
        assert_eq!(drop_largest(&mut state, 9), [3, 1]);
    }
}
