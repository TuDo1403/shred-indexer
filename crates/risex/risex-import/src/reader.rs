//! Reading storage inside the node: a reader contract sent with the call that runs it.
//!
//! `eth_call` takes a state override, which sets the code of an address for that one call and leaves its
//! storage as it is at the block. [`READER_CODE`] set as the code of the contract being read, with the slots
//! as calldata, answers with the words of those slots. Nothing is deployed, no transaction is sent, and the
//! node forgets the code when the call returns. One call carries tens of thousands of slots, where a JSON-RPC
//! batch of `eth_getStorageAt` carries a hundred.

use std::{
    sync::atomic::{AtomicU32, Ordering},
    time::Duration,
};

use alloy::{
    eips::BlockId,
    primitives::{Address, Bytes, U256},
    providers::{Provider, RootProvider},
    transports::{RpcError, TransportErrorKind},
};
use eyre::WrapErr;
use futures_util::{StreamExt, TryStreamExt, stream};
use serde_json::json;

use crate::rpc::{retry, storage_batch};

/// Slots in one call. A cold `SLOAD` costs 2,100 gas (105 million), the calldata 16 gas a byte at most (25.6 million)
/// and the memory the reply grows to about 5 million more: about 136 million in all. A node that caps `eth_call` gas
/// below that, the common 50 million among them, rejects the call, and the route asks for smaller ones.
pub const OVERRIDE_CHUNK: usize = 50_000;
/// The least slots a call carries before the route gives up on overrides and reads by batches.
pub(crate) const OVERRIDE_FLOOR: usize = 1_000;
/// Calls in flight at once. Measured on the archive node: 1 call 36,000 slots/s, 8 calls 203,000, 16 calls
/// 263,000.
pub(crate) const OVERRIDE_CONCURRENT: usize = 16;

/// The reader: for each 32-byte word of the calldata, `SLOAD` it, and return all the results in order.
///
/// ```text
/// 00  PUSH1 0                           i = 0
/// 02  JUMPDEST                          loop:
/// 03  DUP1 CALLDATASIZE GT ISZERO       calldatasize <= i
/// 07  PUSH1 0x15 JUMPI                  then end
/// 0a  DUP1 CALLDATALOAD SLOAD DUP2 MSTORE   mem[i] = sload(calldata[i])
/// 0f  PUSH1 0x20 ADD                    i += 32
/// 12  PUSH1 2 JUMP                      loop
/// 15  JUMPDEST                          end:
/// 16  CALLDATASIZE PUSH1 0 RETURN       return mem[0 .. calldatasize]
/// ```
///
/// It has no `SSTORE`, no call and no `CREATE`: all it can do is read the storage of the address it is set
/// on. A node that ignores the override runs the contract's real code on these bytes instead; the route's
/// spot check against `eth_getStorageAt` is what catches that.
pub const READER_CODE: [u8; 26] = [
    0x60, 0x00, 0x5b, 0x80, 0x36, 0x11, 0x15, 0x60, 0x15, 0x57, 0x80, 0x35, 0x54, 0x81, 0x52, 0x60,
    0x20, 0x01, 0x60, 0x02, 0x56, 0x5b, 0x36, 0x60, 0x00, 0xf3,
];

/// The calldata for `slots`: 32 bytes each, big-endian.
pub fn encode_slots(slots: &[U256]) -> Vec<u8> {
    slots
        .iter()
        .flat_map(|slot| slot.to_be_bytes::<32>())
        .collect()
}

/// An answer that cannot be believed: the wrong length, words that differ from ones read another way, or a block
/// that a reorg replaced. The node will answer the same again, so a caller must not retry it.
#[derive(Debug)]
pub(crate) struct Untrusted(String);

impl std::fmt::Display for Untrusted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Untrusted {}

/// Whether `error`, at any depth of context, is an `Untrusted` answer.
pub fn is_untrusted(error: &eyre::Report) -> bool {
    error.downcast_ref::<Untrusted>().is_some()
}

/// The node does not know the block it was asked about: JSON-RPC code -32001, "block not found". A reorg replaced the
/// block, or the node is a replica that has not seen what another replica of the pool named a moment ago. The reorg
/// does not heal and the lag does, in seconds: [`crate::rpc::retry`] asks again for a few seconds, and what it gives up
/// with is [`Untrusted`].
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub(crate) struct Unknown(String);

/// `error` as the importer's error, for a read of `block`:
///
/// - [`Unknown`] when the node does not know a block given by hash (reth words a block a reorg replaced so, both
///   for `eth_getStorageAt` and for `eth_call`, and the latter says "canonical" too);
/// - [`Untrusted`] when it says the hash "is not currently canonical" (geth and erigon): asking again cannot help;
/// - the error itself otherwise.
pub(crate) fn rpc_error(error: RpcError<TransportErrorKind>, block: BlockId) -> eyre::Report {
    let RpcError::ErrorResp(payload) = &error else {
        return error.into();
    };
    let message = payload.message.to_ascii_lowercase();
    if payload.code == -32001
        && message.contains("block not found")
        && matches!(block, BlockId::Hash(_))
    {
        Unknown(format!("block {block} is unknown to the node: {payload}")).into()
    } else if message.contains("canonical") {
        Untrusted(format!(
            "block {block} is no longer on the canonical chain: {payload}"
        ))
        .into()
    } else {
        error.into()
    }
}

/// [`rpc_error`] for a batch of `eth_getStorageAt`, where a node that has no such method (-32601) or takes no
/// block as an object (-32602, no EIP-1898) will say the same again: [`Untrusted`].
pub(crate) fn batch_error(error: RpcError<TransportErrorKind>, block: BlockId) -> eyre::Report {
    match &error {
        RpcError::ErrorResp(payload) if matches!(payload.code, -32601 | -32602) => {
            Untrusted(format!("the node cannot read block {block}: {payload}")).into()
        }
        _ => rpc_error(error, block),
    }
}

/// What [`crate::rpc::retry`] gives up with: a block the node still does not know after its pauses is the reorg's.
pub(crate) fn given_up(error: eyre::Report) -> eyre::Report {
    if error.is::<Unknown>() {
        Untrusted(format!(
            "{error}: asked again for a few seconds, so a reorg replaced it"
        ))
        .into()
    } else {
        error
    }
}

/// The `expected` words of a reply. Fails (`Untrusted`) unless the reply is exactly 32 bytes a word: a
/// short or long reply is not an answer, whatever it starts with.
pub fn decode_words(bytes: &[u8], expected: usize) -> eyre::Result<Vec<U256>> {
    if bytes.len() != 32 * expected {
        return Err(Untrusted(format!(
            "expected {} bytes ({expected} words), got {}",
            32 * expected,
            bytes.len()
        ))
        .into());
    }
    Ok(bytes
        .chunks_exact(32)
        .map(|word| U256::from_be_slice(word))
        .collect())
}

/// What a pass over the slots came to: the words, or the node's refusal (a JSON-RPC error answer: it is the node's
/// limit that is in the way, and smaller calls, or none, may get past it).
#[derive(Debug)]
pub(crate) enum Outcome {
    Read(Vec<U256>),
    Rejected(String),
}

/// What one call came to.
enum Answer {
    Reply(Bytes),
    Rejected(String),
}

/// A call the node refused, as the error that stops a pass.
#[derive(Debug)]
struct Refused(String);

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Refused {}

/// How long a refused call waits before it is asked once more. A rate limit or a busy node answers with a
/// JSON-RPC error too, and must not read as a limit of the call's size.
const REFUSED_PAUSE: Duration = Duration::from_millis(500);

/// One `eth_call` of the reader on `slots` of `contract` at `block`. A JSON-RPC error answer is
/// [`Answer::Rejected`]; a lost connection is an error.
async fn read_chunk(
    provider: &RootProvider,
    (contract, block): (Address, BlockId),
    slots: &[U256],
) -> eyre::Result<Answer> {
    let call = json!({"to": contract, "data": Bytes::from(encode_slots(slots))});
    let overrides = json!({ format!("{contract:#x}"): {"code": Bytes::from_static(&READER_CODE)} });
    let reply = provider
        .client()
        .request::<_, Bytes>("eth_call", (call, block, overrides))
        .await;
    match reply {
        Ok(bytes) => Ok(Answer::Reply(bytes)),
        Err(error @ RpcError::ErrorResp(_)) => match rpc_error(error, block) {
            gone if is_untrusted(&gone) || gone.is::<Unknown>() => Err(gone),
            other => Ok(Answer::Rejected(format!("{other:#}"))),
        },
        // A proxy in front of the node saying no to this call: a body that is too large (413), a method or
        // a field it does not pass. Smaller calls, or none, may get past it; trying again as it is will not.
        Err(RpcError::Transport(TransportErrorKind::HttpError(http))) if refused(http.status) => {
            Ok(Answer::Rejected(format!("HTTP {}", http.status)))
        }
        Err(error) => Err(error.into()),
    }
}

/// Whether an HTTP status is a refusal of the request itself: any 4xx but "try later" (408 timeout, 429 rate
/// limit). A 5xx and a lost connection are the node's trouble and are tried again.
const fn refused(status: u16) -> bool {
    status >= 400 && status < 500 && status != 408 && status != 429
}

/// Reads again, by `eth_getStorageAt` in one batch, the first slot, the last, and the first two whose word is
/// not zero, and fails if any differs from what the override read. A node that ignores the override runs the
/// contract's own code on the slots as calldata, and what it answers must not be taken for words.
async fn spot_check(
    provider: &RootProvider,
    at: (Address, BlockId),
    (slots, words): (&[U256], &[U256]),
    (limit, requests): (Duration, &AtomicU32),
) -> eyre::Result<()> {
    let mut picks = vec![0, slots.len() - 1];
    picks.extend(
        words
            .iter()
            .enumerate()
            .filter(|(_, word)| !word.is_zero())
            .map(|(i, _)| i)
            .take(2),
    );
    picks.sort_unstable();
    picks.dedup();
    let asked: Vec<U256> = picks.iter().map(|&i| slots[i]).collect();
    let direct = storage_batch(provider, at, &asked, (limit, requests)).await?;
    for (&i, direct) in picks.iter().zip(direct) {
        if words[i] != direct {
            return Err(Untrusted(format!(
                "the eth_call override read of {:#x} at block {} disagrees with \
                 eth_getStorageAt at slot {:#x}: {:#x} against {direct:#x}",
                at.0, at.1, slots[i], words[i]
            ))
            .into());
        }
    }
    Ok(())
}

/// Fails ([`Untrusted`]) unless the words at the end of a reply, those of `known` slots appended to the call,
/// are the words known from earlier reads. A node that runs the reader over empty storage answers zeros
/// that the spot check cannot tell from a chunk that is truly zero; a word known to be set can.
fn check_known(
    (contract, block): (Address, BlockId),
    (words, asked): (&[U256], usize),
    known: &[(U256, U256)],
) -> eyre::Result<()> {
    for ((slot, word), read) in known.iter().zip(&words[asked..]) {
        if word != read {
            return Err(Untrusted(format!(
                "the eth_call override read of {contract:#x} at block {block} disagrees with a word read \
                 earlier at slot {slot:#x}: {read:#x} against {word:#x}"
            ))
            .into());
        }
    }
    Ok(())
}

/// Reads `slots` of `contract` at `block` in calls of `chunk` slots, [`OVERRIDE_CONCURRENT`] at a time, the
/// words in slot order. Each call is cut off after `limit` and tried again on a lost connection, and checked
/// by [`spot_check`]; `requests` counts the HTTP requests sent. `Outcome::Rejected` when the node refused a call.
pub(crate) async fn read_words(
    provider: &RootProvider,
    at: (Address, BlockId),
    slots: &[U256],
    ((chunk, limit), known): ((usize, Duration), &[(U256, U256)]),
    requests: &AtomicU32,
) -> eyre::Result<Outcome> {
    let parts = stream::iter(slots.chunks(chunk))
        .map(|part| async move {
            // The slots of words known from before ride at the end of every call, and must come back as they were.
            let asked: Vec<U256> = part
                .iter()
                .copied()
                .chain(known.iter().map(|(slot, _)| *slot))
                .collect();
            let call = || {
                retry(|| async {
                    requests.fetch_add(1, Ordering::Relaxed);
                    tokio::time::timeout(limit, read_chunk(provider, at, &asked))
                        .await
                        .wrap_err_with(|| format!("no answer within {limit:?}"))?
                })
            };
            let mut answer = call().await?;
            if matches!(answer, Answer::Rejected(_)) {
                tokio::time::sleep(REFUSED_PAUSE).await;
                answer = call().await?;
            }
            let bytes = match answer {
                Answer::Reply(bytes) => bytes,
                Answer::Rejected(message) => return Err(Refused(message).into()),
            };
            // Decoded here and not inside the retried call: a reply of the wrong length would come again.
            let mut words = decode_words(&bytes, asked.len())?;
            check_known(at, (&words, part.len()), known)?;
            words.truncate(part.len());
            spot_check(provider, at, (part, &words), (limit, requests)).await?;
            eyre::Ok(words)
        })
        // `buffered` keeps the calls, and so the words, in slot order.
        .buffered(OVERRIDE_CONCURRENT)
        .try_collect::<Vec<_>>()
        .await;
    // The first refused call ends the pass: the rest would be refused too, and are not worth their requests.
    match parts {
        Ok(parts) => Ok(Outcome::Read(parts.into_iter().flatten().collect())),
        Err(error) => match error.downcast::<Refused>() {
            Ok(Refused(message)) => Ok(Outcome::Rejected(message)),
            Err(error) => Err(error),
        },
    }
}
