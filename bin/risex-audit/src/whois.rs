//! The `whois` command: the accounts that user ids stand for in a snapshot, and their resting gaps in a market.

use std::{collections::BTreeMap, path::PathBuf};

use alloy::primitives::Address;
use eyre::WrapErr;
use serde::Serialize;

/// Arguments of the `whois` command.
#[derive(Debug, clap::Args)]
pub struct WhoisArgs {
    /// The snapshot to read.
    #[arg(long)]
    pub snapshot: PathBuf,
    /// A market: each user's resting gaps in it are printed too (`null` when the snapshot does not know them).
    #[arg(long)]
    pub market: Option<u16>,
    /// The user ids.
    #[arg(required = true)]
    pub users: Vec<u32>,
}

/// One user as the snapshot knows them.
#[derive(Debug, Serialize)]
pub struct Who {
    /// The registered account.
    pub account: Address,
    /// The resting gaps in the market asked for, as `[bid, ask]`.
    pub gaps: Option<[u128; 2]>,
}

/// Each user id the snapshot knows.
pub fn run(args: &WhoisArgs) -> eyre::Result<BTreeMap<u32, Who>> {
    let (_, state) = risex_store::read::<risex_state::state::State>(
        &args.snapshot,
        &risex_state::reducer_version(),
    )
    .wrap_err_with(|| format!("reading {}", args.snapshot.display()))?;
    Ok(args
        .users
        .iter()
        .filter_map(|&user| {
            let gaps = args
                .market
                .and_then(|market| state.gaps(market, user))
                .map(|g| [g.bid, g.ask]);
            Some((
                user,
                Who {
                    account: state.account(user)?,
                    gaps,
                },
            ))
        })
        .collect())
}
