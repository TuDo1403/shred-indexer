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

/// The open segment read into what a timeline needs: its blocks, each account's transactions by the
/// builder's naming rule, and each hash. It grows with the segment: [`Tail::grown`] reads only the blocks
/// written since.
#[derive(Debug, Clone)]
pub(crate) struct Tail {
    pub(crate) first: u64,
    /// The first block not read yet.
    next: u64,
    /// The blocks in the pieces they were read in, `(first block, blocks)` ascending: a piece is shared with
    /// the requests that hold an earlier tail, never copied.
    chunks: Vec<(u64, Blocks)>,
    pub(crate) by_user: HashMap<u32, Vec<(Pos, u8)>>,
    pub(crate) by_hash: HashMap<B256, Pos>,
    pub(crate) pending: HashMap<Address, u64>,
    pub(crate) registered: HashMap<Address, u32>,
}

impl Tail {
    /// The open segment from its first block to `last`.
    pub(crate) fn build(
        reader: &Reader,
        (first, last): (u64, u64),
        lookup: Lookup<'_>,
    ) -> Result<Self, ApiError> {
        let mut tail = Self {
            first,
            next: first,
            chunks: Vec::new(),
            by_user: HashMap::new(),
            by_hash: HashMap::new(),
            pending: HashMap::new(),
            registered: HashMap::new(),
        };
        // Nothing is pending yet, so nothing can be invalidated.
        tail.extend(reader, last, lookup)?;
        Ok(tail)
    }

    /// This tail grown to `last`: the blocks written since are read and added, or, when they cannot be
    /// added (see [`Self::extend`]), the segment is read again from its first block.
    pub(crate) fn grown(
        mut self,
        reader: &Reader,
        last: u64,
        lookup: Lookup<'_>,
    ) -> Result<Self, ApiError> {
        if self.extend(reader, last, lookup)? {
            Ok(self)
        } else {
            Self::build(reader, (self.first, last), lookup)
        }
    }

    /// The blocks that hold `block` and the first block of that piece.
    pub(crate) fn chunk_of(&self, block: u64) -> Option<(Blocks, u64)> {
        let at = self
            .chunks
            .partition_point(|c| c.0 <= block)
            .checked_sub(1)?;
        let (first, blocks) = self.chunks.get(at)?;
        Some((Arc::clone(blocks), *first))
    }

    /// Reads blocks `next..=to` and adds what they name, as [`Self::build`] names the whole segment: an address
    /// is the user the index says, else the one the segment registers. `Ok(false)`, with nothing changed, when
    /// an address that logs already read name and nothing resolved now resolves, by a new block's registration
    /// or because the index learned it: those logs resolve differently now, so the tail has to be read again
    /// from its first block.
    fn extend(&mut self, reader: &Reader, to: u64, lookup: Lookup<'_>) -> Result<bool, ApiError> {
        // A smaller `to` would push an empty piece and move `next` back; the caller grows only to a later block.
        debug_assert!(to >= self.next, "the tail grows to a block it has read");
        let blocks = reader
            .blocks(self.next, to)
            .collect::<Result<Vec<LoggedBlock>, LogError>>()
            .map_err(internal)?;
        // Each log is decoded once. Registrations are applied first, as the builder applies them: a log earlier
        // in the segment may name an address that a later one registers.
        let (mut fresh, mut txs) = (HashMap::new(), Vec::new());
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
                        fresh.entry(address).or_insert(user);
                    }
                    logs.push(names);
                }
                txs.push((pos, tx.tx_hash, logs));
            }
        }
        let mut named: HashSet<Address> = txs
            .iter()
            .flat_map(|(_, _, logs)| logs.iter().flatten())
            .filter_map(|name| match *name {
                Named::Address(a) => Some(a),
                Named::User(_) => None,
            })
            .collect();
        // The pending addresses are looked up too: the index may have learned one since the logs that name it
        // were read, which no new block shows.
        named.extend(self.pending.keys());
        let named: Vec<Address> = named.into_iter().collect();
        let found = lookup(&named)?;
        if self
            .pending
            .keys()
            .any(|a| fresh.contains_key(a) || found.contains_key(a))
        {
            return Ok(false);
        }
        for (address, user) in fresh {
            self.registered.entry(address).or_insert(user);
        }
        let registered = &self.registered;
        let resolve = |a: Address| -> Result<Option<u32>, ApiError> {
            Ok(found.get(&a).or_else(|| registered.get(&a)).copied())
        };
        let mut touched = HashSet::new();
        for (pos, hash, logs) in &txs {
            self.by_hash.insert(*hash, *pos);
            let accounts = tx_accounts(logs, resolve)?;
            for (user, count) in accounts.counts {
                self.by_user.entry(user).or_default().push((*pos, count));
                touched.insert(user);
            }
            // A transaction counts once for an address, however many of its logs name it.
            let waiting: HashSet<Address> = accounts
                .unresolved
                .into_iter()
                .flat_map(|(_, addresses)| addresses)
                .collect();
            for a in waiting {
                *self.pending.entry(a).or_default() += 1;
            }
        }
        for user in touched {
            if let Some(list) = self.by_user.get_mut(&user) {
                list.sort_unstable_by_key(|e| e.0);
            }
        }
        self.chunks.push((self.next, Arc::new(blocks)));
        self.next = to + 1;
        Ok(true)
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

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use alloy::{primitives::U256, sol_types::SolEvent};
    use rise_log::{LoggedLog, LoggedTx, Meta, OpenSegment};
    use risex_abi::RisexEvents as E;

    use super::*;

    const TRACKED: Address = Address::repeat_byte(0xee);

    const fn addr(n: u8) -> Address {
        Address::repeat_byte(n)
    }

    fn log_of<T: SolEvent>(event: &T) -> LoggedLog {
        let data = event.encode_log_data();
        LoggedLog {
            log_index: 0,
            address: TRACKED,
            topics: data.topics().to_vec(),
            data: data.data.clone(),
        }
    }

    /// A transaction in which `who` deposits, which names `who` by address.
    fn deposit(tx_index: u32, who: Address) -> LoggedTx {
        let event = E::DepositedCollateral {
            payer: who,
            receiver: who,
            token: addr(0x70),
            amount: U256::from(1),
        };
        tx(tx_index, vec![log_of(&event)])
    }

    /// A transaction that registers `who` as `user`.
    fn registration(tx_index: u32, who: Address, user: u32) -> LoggedTx {
        tx(
            tx_index,
            vec![log_of(&E::AccountRegistered {
                account: who,
                userId: user,
            })],
        )
    }

    fn tx(tx_index: u32, logs: Vec<LoggedLog>) -> LoggedTx {
        LoggedTx {
            tx_index,
            tx_hash: B256::repeat_byte(tx_index as u8 + 1),
            from: addr(1),
            logs,
        }
    }

    fn block(number: u64, txs: Vec<LoggedTx>) -> LoggedBlock {
        // A hash that is the block's own, so that two blocks never share a transaction hash.
        let txs = txs
            .into_iter()
            .map(|mut t| {
                t.tx_hash = B256::left_padding_from(&[number as u8, t.tx_index as u8]);
                t
            })
            .collect();
        LoggedBlock {
            number,
            hash: B256::repeat_byte(number as u8),
            timestamp: 1_000 + number,
            txs,
        }
    }

    /// The log of one open segment holding `blocks`, and a reader of it.
    fn log(dir: &std::path::Path, blocks: &[LoggedBlock]) -> Reader {
        let meta = Meta {
            chain_id: 4153,
            contracts: "test".into(),
            tracked: vec![TRACKED],
        };
        let mut open = OpenSegment::open(dir, &meta).unwrap();
        for b in blocks {
            open.append(b).unwrap();
        }
        Reader::open(dir).unwrap()
    }

    /// The index resolves addr(6) to user 6 and knows no other address.
    fn index(addresses: &[Address]) -> Result<HashMap<Address, u32>, ApiError> {
        Ok(addresses
            .iter()
            .filter(|a| **a == addr(6))
            .map(|a| (*a, 6))
            .collect())
    }

    fn numbers(t: &Tail) -> Vec<u64> {
        t.chunks
            .iter()
            .flat_map(|c| c.1.iter().map(|b| b.number))
            .collect()
    }

    fn assert_same(extended: &Tail, rebuilt: &Tail) {
        assert_eq!(numbers(extended), numbers(rebuilt));
        assert_eq!(
            (extended.first, extended.next),
            (rebuilt.first, rebuilt.next)
        );
        assert_eq!(extended.by_user, rebuilt.by_user);
        assert_eq!(extended.by_hash, rebuilt.by_hash);
        assert_eq!(extended.pending, rebuilt.pending);
        assert_eq!(extended.registered, rebuilt.registered);
    }

    /// Blocks 10 and 11: addr(5) and addr(6) deposit, and nothing registers addr(5).
    fn first_blocks() -> Vec<LoggedBlock> {
        (10..=11)
            .map(|n| block(n, vec![deposit(0, addr(5)), deposit(1, addr(6))]))
            .collect()
    }

    #[test]
    fn an_extended_tail_equals_a_rebuilt_one() {
        let dir = tempfile::tempdir().unwrap();
        let reader = log(dir.path(), &first_blocks());
        let tail = Tail::build(&reader, (10, 11), &index).unwrap();
        // Blocks 12 and 13 name the same two addresses, and addr(7) registers as user 7 and deposits.
        let more: Vec<_> = (12..=13)
            .map(|n| {
                block(
                    n,
                    vec![
                        deposit(0, addr(5)),
                        deposit(1, addr(6)),
                        registration(2, addr(7), 7),
                        deposit(3, addr(7)),
                    ],
                )
            })
            .collect();
        let reader = log(dir.path(), &more);
        let extended = tail.grown(&reader, 13, &index).unwrap();
        assert_eq!(
            extended.chunks.len(),
            2,
            "the new blocks were added, not the segment read again"
        );
        assert_same(&extended, &Tail::build(&reader, (10, 13), &index).unwrap());
    }

    #[test]
    fn a_block_that_registers_an_address_older_logs_left_unresolved_makes_the_tail_be_read_again() {
        let dir = tempfile::tempdir().unwrap();
        let reader = log(dir.path(), &first_blocks());
        let tail = Tail::build(&reader, (10, 11), &index).unwrap();
        assert!(
            tail.pending.contains_key(&addr(5)),
            "addr(5) waits for a registration"
        );
        let reader = log(dir.path(), &[block(12, vec![registration(0, addr(5), 5)])]);
        let grown = tail.grown(&reader, 12, &index).unwrap();
        let rebuilt = Tail::build(&reader, (10, 12), &index).unwrap();
        assert_same(&grown, &rebuilt);
        // The older transactions are user 5's now.
        assert_eq!(grown.by_user[&5].len(), 3);
        assert!(grown.pending.is_empty());
    }

    /// [`index`] once it has also learned addr(5), as user 5.
    fn index_knowing_5(addresses: &[Address]) -> Result<HashMap<Address, u32>, ApiError> {
        Ok(addresses
            .iter()
            .filter_map(|a| [(addr(5), 5), (addr(6), 6)].into_iter().find(|e| e.0 == *a))
            .collect())
    }

    #[test]
    fn an_address_the_index_learns_between_two_reads_makes_the_tail_be_read_again() {
        let dir = tempfile::tempdir().unwrap();
        let reader = log(dir.path(), &first_blocks());
        let tail = Tail::build(&reader, (10, 11), &index).unwrap();
        assert!(tail.pending.contains_key(&addr(5)));
        // No block registers or names addr(5): the index learned it, with no change of what it covers.
        let reader = log(dir.path(), &[block(12, vec![deposit(0, addr(6))])]);
        let grown = tail.grown(&reader, 12, &index_knowing_5).unwrap();
        let rebuilt = Tail::build(&reader, (10, 12), &index_knowing_5).unwrap();
        assert_same(&grown, &rebuilt);
        assert_eq!(grown.by_user[&5].len(), 2);
        assert!(grown.pending.is_empty());
    }
}
