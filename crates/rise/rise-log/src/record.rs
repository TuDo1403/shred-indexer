//! One block as the log holds it, and its byte layout (little-endian).
//!
//! `number u64`, `hash [32]`, `timestamp u64`, `txs u32`; per transaction `tx_index u32`, `tx_hash [32]`,
//! `from [20]`, `logs u16`; per log `log_index u32`, `address u8` (its index in the segment's tracked list),
//! `topics u8`, each topic `[32]`, `data_len u32`, the data.
//!
//! A record is self-delimiting, so sealed segments hold them back to back.

use std::num::TryFromIntError;

use alloy::primitives::{Address, B256, Bytes, Log};
use rise_source::{Block, TxLogs};

use crate::{LogError, damaged};

/// One block as the log holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoggedBlock {
    /// Block number.
    pub number: u64,
    /// Block hash.
    pub hash: B256,
    /// Block timestamp, seconds.
    pub timestamp: u64,
    /// The transactions that have at least one log of a tracked contract, in block order.
    pub txs: Vec<LoggedTx>,
}

/// A transaction with at least one log of a tracked contract.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoggedTx {
    /// Position of the transaction in its block.
    pub tx_index: u32,
    /// Hash of the transaction.
    pub tx_hash: B256,
    /// The transaction's sender.
    pub from: Address,
    /// Its logs of tracked contracts, in emission order.
    pub logs: Vec<LoggedLog>,
}

/// A log as the chain gave it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoggedLog {
    /// The chain's index of the log in its block.
    pub log_index: u32,
    /// The emitting contract.
    pub address: Address,
    /// Topics, up to four.
    pub topics: Vec<B256>,
    /// Data.
    pub data: Bytes,
}

/// The chain index of `tx`'s first stored log, if the stored logs are consecutive from it; 0 if not.
fn first_log_index(tx: &LoggedTx) -> u32 {
    let Some(first) = tx.logs.first().map(|l| l.log_index) else {
        return 0;
    };
    let consecutive = tx.logs.iter().enumerate().all(|(i, l)| {
        u32::try_from(i).ok().and_then(|i| first.checked_add(i)) == Some(l.log_index)
    });
    if consecutive { first } else { 0 }
}

impl LoggedBlock {
    /// Keeps the logs whose address is in `tracked`, and the transactions that have one. A block left with
    /// no transaction is still a block: its hash and timestamp are kept so that coverage has no hole.
    pub fn from_block(block: &Block, tracked: &[Address]) -> Self {
        let txs = block
            .txs
            .iter()
            .filter_map(|tx| {
                let logs: Vec<_> = tx
                    .logs
                    .iter()
                    .enumerate()
                    .filter(|(_, log)| tracked.contains(&log.address))
                    .map(|(i, log)| LoggedLog {
                        // shortcut: past u32::MAX the index saturates; no chain has a block of 2^32 logs, and
                        // the source parsers refuse such an index, so only a block built by hand gets here.
                        log_index: tx
                            .first_log_index
                            .saturating_add(u32::try_from(i).unwrap_or(u32::MAX)),
                        address: log.address,
                        topics: log.data.topics().to_vec(),
                        data: log.data.data.clone(),
                    })
                    .collect();
                (!logs.is_empty()).then(|| LoggedTx {
                    tx_index: tx.tx_index,
                    tx_hash: tx.tx_hash,
                    from: tx.from,
                    logs,
                })
            })
            .collect();
        Self {
            number: block.number,
            hash: block.hash,
            timestamp: block.timestamp,
            txs,
        }
    }

    /// The reducer's input: the stored transactions in order, each with its stored logs. A transaction's
    /// `first_log_index` is the chain index of its first stored log when the stored logs are consecutive, as
    /// `TxLogs` promises, and 0 ("not carried") when an untracked log sat between them and was not kept.
    /// A replay that drops the record after this moves its topics and data instead of copying them.
    pub fn into_block(self) -> Block {
        Block {
            number: self.number,
            hash: self.hash,
            parent_hash: None,
            timestamp: self.timestamp,
            txs: self
                .txs
                .into_iter()
                .map(|tx| TxLogs {
                    tx_index: tx.tx_index,
                    tx_hash: tx.tx_hash,
                    from: tx.from,
                    first_log_index: first_log_index(&tx),
                    logs: tx
                        .logs
                        .into_iter()
                        .map(|l| Log::new_unchecked(l.address, l.topics, l.data))
                        .collect(),
                })
                .collect(),
        }
    }

    /// [`Self::into_block`] for a record that is kept: the logs are copied.
    pub fn to_block(&self) -> Block {
        Block {
            number: self.number,
            hash: self.hash,
            parent_hash: None,
            timestamp: self.timestamp,
            txs: self
                .txs
                .iter()
                .map(|tx| TxLogs {
                    tx_index: tx.tx_index,
                    tx_hash: tx.tx_hash,
                    from: tx.from,
                    first_log_index: first_log_index(tx),
                    logs: tx
                        .logs
                        .iter()
                        .map(|l| Log::new_unchecked(l.address, l.topics.clone(), l.data.clone()))
                        .collect(),
                })
                .collect(),
        }
    }
}

fn too_big(what: &'static str) -> impl FnOnce(TryFromIntError) -> LogError {
    move |_| LogError::Unencodable(format!("too many {what}"))
}

/// Appends the record of `block` to `out`. A log whose address is not in `tracked`, or a count the layout
/// cannot hold, is refused and leaves `out` as it was.
pub fn encode(block: &LoggedBlock, tracked: &[Address], out: &mut Vec<u8>) -> Result<(), LogError> {
    let start = out.len();
    let result = encode_into(block, tracked, out);
    if result.is_err() {
        out.truncate(start);
    }
    result
}

fn encode_into(
    block: &LoggedBlock,
    tracked: &[Address],
    out: &mut Vec<u8>,
) -> Result<(), LogError> {
    // The segments count on a block having a successor.
    if block.number == u64::MAX {
        return Err(LogError::Unencodable("block number u64::MAX".into()));
    }
    out.extend_from_slice(&block.number.to_le_bytes());
    out.extend_from_slice(block.hash.as_slice());
    out.extend_from_slice(&block.timestamp.to_le_bytes());
    out.extend_from_slice(
        &u32::try_from(block.txs.len())
            .map_err(too_big("transactions"))?
            .to_le_bytes(),
    );
    for tx in &block.txs {
        out.extend_from_slice(&tx.tx_index.to_le_bytes());
        out.extend_from_slice(tx.tx_hash.as_slice());
        out.extend_from_slice(tx.from.as_slice());
        out.extend_from_slice(
            &u16::try_from(tx.logs.len())
                .map_err(too_big("logs in a transaction"))?
                .to_le_bytes(),
        );
        for log in &tx.logs {
            let address = tracked
                .iter()
                .position(|a| *a == log.address)
                .and_then(|i| u8::try_from(i).ok())
                .ok_or_else(|| {
                    LogError::Unencodable(format!("{} is not a tracked contract", log.address))
                })?;
            out.extend_from_slice(&log.log_index.to_le_bytes());
            out.push(address);
            out.push(u8::try_from(log.topics.len()).map_err(too_big("topics"))?);
            for topic in &log.topics {
                out.extend_from_slice(topic.as_slice());
            }
            out.extend_from_slice(
                &u32::try_from(log.data.len())
                    .map_err(too_big("bytes of data"))?
                    .to_le_bytes(),
            );
            out.extend_from_slice(&log.data);
        }
    }
    Ok(())
}

/// A cursor over bytes that fails, not panics, when they run out.
pub(crate) struct Src<'a>(&'a [u8]);

impl<'a> Src<'a> {
    pub(crate) const fn new(bytes: &'a [u8]) -> Self {
        Self(bytes)
    }

    pub(crate) const fn remaining(&self) -> usize {
        self.0.len()
    }

    pub(crate) fn take(&mut self, n: usize) -> Result<&'a [u8], LogError> {
        if self.0.len() < n {
            return Err(damaged(format!("{n} bytes wanted, {} left", self.0.len())));
        }
        let (head, rest) = self.0.split_at(n);
        self.0 = rest;
        Ok(head)
    }

    pub(crate) fn u8(&mut self) -> Result<u8, LogError> {
        Ok(self.take(1)?[0])
    }

    pub(crate) fn u16(&mut self) -> Result<u16, LogError> {
        Ok(u16::from_le_bytes(self.array()?))
    }

    pub(crate) fn u32(&mut self) -> Result<u32, LogError> {
        Ok(u32::from_le_bytes(self.array()?))
    }

    pub(crate) fn u64(&mut self) -> Result<u64, LogError> {
        Ok(u64::from_le_bytes(self.array()?))
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N], LogError> {
        let mut a = [0; N];
        a.copy_from_slice(self.take(N)?);
        Ok(a)
    }

    pub(crate) fn b256(&mut self) -> Result<B256, LogError> {
        Ok(B256::from(self.array::<32>()?))
    }

    pub(crate) fn address(&mut self) -> Result<Address, LogError> {
        Ok(Address::from(self.array::<20>()?))
    }
}

/// The smallest a transaction and a log can be, to bound what a damaged count may reserve.
const MIN_TX: usize = 4 + 32 + 20 + 2;
const MIN_LOG: usize = 4 + 1 + 1 + 4;

/// Reads one record from the front of `src`.
pub(crate) fn decode_one(src: &mut Src<'_>, tracked: &[Address]) -> Result<LoggedBlock, LogError> {
    let number = src.u64()?;
    let hash = src.b256()?;
    let timestamp = src.u64()?;
    let txs = src.u32()? as usize;
    let mut out = Vec::with_capacity(txs.min(src.remaining() / MIN_TX));
    for _ in 0..txs {
        let tx_index = src.u32()?;
        let tx_hash = src.b256()?;
        let from = src.address()?;
        let logs = usize::from(src.u16()?);
        let mut list = Vec::with_capacity(logs.min(src.remaining() / MIN_LOG));
        for _ in 0..logs {
            let log_index = src.u32()?;
            let i = usize::from(src.u8()?);
            let address = *tracked.get(i).ok_or_else(|| {
                damaged(format!(
                    "a log names tracked contract {i} of {}",
                    tracked.len()
                ))
            })?;
            let topics = (0..src.u8()?)
                .map(|_| src.b256())
                .collect::<Result<Vec<_>, _>>()?;
            let len = src.u32()? as usize;
            let data = Bytes::copy_from_slice(src.take(len)?);
            list.push(LoggedLog {
                log_index,
                address,
                topics,
                data,
            });
        }
        out.push(LoggedTx {
            tx_index,
            tx_hash,
            from,
            logs: list,
        });
    }
    Ok(LoggedBlock {
        number,
        hash,
        timestamp,
        txs: out,
    })
}

/// Moves `src` past one record and returns its block number, building nothing: the walk of [`decode_one`]
/// that keeps no field. It does not look up a log's contract: a sealed segment's records are walked only
/// after its checksum has been verified.
pub(crate) fn skip_one(src: &mut Src<'_>) -> Result<u64, LogError> {
    let number = src.u64()?;
    src.take(32 + 8)?; // hash, timestamp
    for _ in 0..src.u32()? {
        src.take(4 + 32 + 20)?; // tx_index, tx_hash, from
        for _ in 0..src.u16()? {
            src.take(4 + 1)?; // log_index, contract
            let topics = usize::from(src.u8()?);
            src.take(topics * 32)?;
            let len = src.u32()? as usize;
            src.take(len)?;
        }
    }
    Ok(number)
}

/// Reads the record in `bytes`, which must hold exactly one. A record cut short, or with bytes left over,
/// is damaged: it is never returned as a shorter block.
pub fn decode(bytes: &[u8], tracked: &[Address]) -> Result<LoggedBlock, LogError> {
    let mut src = Src::new(bytes);
    let block = decode_one(&mut src, tracked)?;
    if src.remaining() > 0 {
        return Err(damaged(format!(
            "{} bytes after the record",
            src.remaining()
        )));
    }
    Ok(block)
}
