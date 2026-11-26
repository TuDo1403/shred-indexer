//! The open segment, read once into what a timeline needs.

use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

use alloy::primitives::{Address, B256};
use rise_log::{LogError, LoggedBlock, Reader};
use risex_index::{Named, Pos, decode_log, tx_accounts};

use crate::{ApiError, PageQuery, cache::Blocks, source::internal};

/// Looks up the users of addresses in the index. The caller takes the index lock for the one call, so reading
/// a segment holds nobody up.
pub(crate) type Lookup<'a> = &'a dyn Fn(&[Address]) -> Result<HashMap<Address, u32>, ApiError>;

/// The open segment, read once into what a timeline needs: its blocks, each account's transactions by the
/// builder's naming rule, and each hash.
#[derive(Debug)]
pub(crate) struct Tail {
    pub(crate) first: u64,
    pub(crate) blocks: Blocks,
    pub(crate) by_user: HashMap<u32, Vec<(Pos, u8)>>,
    pub(crate) by_hash: HashMap<B256, Pos>,
    pub(crate) pending: HashMap<Address, u64>,
    pub(crate) registered: HashMap<Address, u32>,
}

impl Tail {
    pub(crate) fn build(
        reader: &Reader,
        (first, last): (u64, u64),
        lookup: Lookup<'_>,
    ) -> Result<Self, ApiError> {
        let blocks = reader
            .blocks(first, last)
            .collect::<Result<Vec<LoggedBlock>, LogError>>()
            .map_err(internal)?;
        // Each log is decoded once. Registrations are applied first, as the builder applies them: a log earlier
        // in the segment may name an address that a later one registers.
        let (mut registered, mut txs) = (HashMap::new(), Vec::new());
        for block in &blocks {
            let number = u32::try_from(block.number).map_err(|_| internal("block number"))?;
            for tx in &block.txs {
                let pos = Pos {
                    block: number,
                    tx: u16::try_from(tx.tx_index).map_err(|_| internal("transaction index"))?,
                };
                let mut logs = Vec::with_capacity(tx.logs.len());
                for log in &tx.logs {
                    let (names, registration) = decode_log(log).unwrap_or_default();
                    if let Some((address, user)) = registration {
                        registered.entry(address).or_insert(user);
                    }
                    logs.push(names);
                }
                txs.push((pos, tx.tx_hash, logs));
            }
        }
        let named: Vec<Address> = txs
            .iter()
            .flat_map(|(_, _, logs)| logs.iter().flatten())
            .filter_map(|name| match *name {
                Named::Address(a) => Some(a),
                Named::User(_) => None,
            })
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        let found = lookup(&named)?;
        let resolve = |a: Address| -> Result<Option<u32>, ApiError> {
            Ok(found.get(&a).or_else(|| registered.get(&a)).copied())
        };
        let mut by_user: HashMap<u32, Vec<(Pos, u8)>> = HashMap::new();
        let mut by_hash = HashMap::new();
        let mut pending: HashMap<Address, u64> = HashMap::new();
        for (pos, hash, logs) in &txs {
            by_hash.insert(*hash, *pos);
            let accounts = tx_accounts(logs, resolve)?;
            for (user, count) in accounts.counts {
                by_user.entry(user).or_default().push((*pos, count));
            }
            // A transaction counts once for an address, however many of its logs name it.
            let waiting: HashSet<Address> = accounts
                .unresolved
                .into_iter()
                .flat_map(|(_, addresses)| addresses)
                .collect();
            for a in waiting {
                *pending.entry(a).or_default() += 1;
            }
        }
        for list in by_user.values_mut() {
            list.sort_unstable_by_key(|e| e.0);
        }
        Ok(Self {
            first,
            blocks: Arc::new(blocks),
            by_user,
            by_hash,
            pending,
            registered,
        })
    }
}

/// The tail's transactions of `user` inside `blocks`, strictly after the cursor in the order asked for.
pub(crate) fn from_tail(
    tail: &Tail,
    user: u32,
    (from, to): (u64, u64),
    q: &PageQuery,
    room: usize,
) -> Vec<(Pos, u8)> {
    let Some(list) = tail.by_user.get(&user) else {
        return Vec::new();
    };
    let wanted = |e: &&(Pos, u8)| {
        let block = u64::from(e.0.block);
        from <= block
            && block <= to
            && q.cursor
                .is_none_or(|c| if q.newest_first { e.0 < c } else { e.0 > c })
    };
    if q.newest_first {
        list.iter()
            .rev()
            .filter(wanted)
            .take(room)
            .copied()
            .collect()
    } else {
        list.iter().filter(wanted).take(room).copied().collect()
    }
}
