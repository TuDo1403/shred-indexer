//! The open segment, read once into what a timeline needs.

use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

use alloy::primitives::{Address, B256};
use risex_abi::decode_raw;
use risex_index::{Index, Named, Pos, named, registers};
use risex_log::{LogError, LoggedBlock, Reader};

use crate::{
    ApiError, PageQuery,
    cache::Blocks,
    source::{index_error, internal},
};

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
        index: &Index,
        (first, last): (u64, u64),
    ) -> Result<Self, ApiError> {
        let blocks = reader
            .blocks(first, last)
            .collect::<Result<Vec<LoggedBlock>, LogError>>()
            .map_err(internal)?;
        // Registrations first, as the builder applies them: a log earlier in the segment may name an address
        // that a later one registers.
        let mut registered = HashMap::new();
        for log in blocks.iter().flat_map(|b| &b.txs).flat_map(|t| &t.logs) {
            if let Some((address, user)) = decode_raw(&log.topics, &log.data)
                .ok()
                .as_ref()
                .and_then(registers)
            {
                registered.entry(address).or_insert(user);
            }
        }
        let mut known: HashMap<Address, Option<u32>> = HashMap::new();
        let mut resolve = |a: Address| -> Result<Option<u32>, ApiError> {
            if let Some(user) = known.get(&a) {
                return Ok(*user);
            }
            let user = match index.user_of(a).map_err(index_error)? {
                Some(user) => Some(user),
                None => registered.get(&a).copied(),
            };
            known.insert(a, user);
            Ok(user)
        };
        let mut by_user: HashMap<u32, Vec<(Pos, u8)>> = HashMap::new();
        let mut by_hash = HashMap::new();
        let mut pending: HashMap<Address, u64> = HashMap::new();
        for block in &blocks {
            let number = u32::try_from(block.number).map_err(|_| internal("block number"))?;
            for tx in &block.txs {
                let pos = Pos {
                    block: number,
                    tx: u16::try_from(tx.tx_index).map_err(|_| internal("transaction index"))?,
                };
                by_hash.insert(tx.tx_hash, pos);
                let (mut counts, mut waiting): (HashMap<u32, u16>, HashSet<Address>) =
                    (HashMap::new(), HashSet::new());
                for log in &tx.logs {
                    let mut names = Vec::new();
                    if let Ok(event) = decode_raw(&log.topics, &log.data) {
                        named(&event, &mut names);
                    }
                    let mut users = Vec::new();
                    for name in names {
                        match name {
                            Named::User(user) => users.push(user),
                            Named::Address(a) => match resolve(a)? {
                                Some(user) => users.push(user),
                                None => {
                                    waiting.insert(a);
                                }
                            },
                        }
                    }
                    // A log that names one account twice counts once.
                    users.sort_unstable();
                    users.dedup();
                    for user in users {
                        *counts.entry(user).or_default() += 1;
                    }
                }
                for (user, count) in counts {
                    by_user
                        .entry(user)
                        .or_default()
                        .push((pos, u8::try_from(count).unwrap_or(u8::MAX)));
                }
                for a in waiting {
                    *pending.entry(a).or_default() += 1;
                }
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
