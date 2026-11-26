//! The network side of the importer: [`RpcStorage`], the [`Storage`] that reads a node, by `eth_call` with a
//! code override (`reader.rs`) or by `eth_getStorageAt` batches, and `retry`, which both routes use.

use std::{
    collections::HashMap,
    future::Future,
    sync::atomic::{AtomicU32, Ordering},
    time::Duration,
};

use alloy::{
    eips::BlockId,
    primitives::{Address, U256},
    providers::{Provider, RootProvider},
    rpc::client::BatchRequest,
};
use eyre::WrapErr;
use futures_util::{StreamExt, TryStreamExt, future::try_join_all, stream};
use tracing::{info, warn};
use url::Url;

use crate::{
    guard::IMPLEMENTATION_SLOT,
    import::Storage,
    reader::{self, OVERRIDE_CHUNK, OVERRIDE_CONCURRENT, OVERRIDE_FLOOR, Outcome},
};

/// `eth_getStorageAt` calls sent as one JSON-RPC batch.
const BATCH: usize = 100;
/// Batches in flight at once. A book is tens of thousands of slots, most of them user bitmaps. The archive
/// node answers a batch in about two seconds whatever the load, so throughput is this over two per second
/// (measured at 8, 32 and 64).
const CONCURRENT_BATCHES: usize = 32;
/// A batch the node has not answered in this long has failed, and is tried again. The HTTP client has no
/// timeout of its own: a node that accepts the connection and never answers would otherwise hold the whole
/// import, and a service's start, for good. A batch takes about two seconds.
const BATCH_TIMEOUT: Duration = Duration::from_secs(60);
/// A read of fewer slots than this goes by batches even on [`Route::Override`]: that many slots are one wave
/// of batches, one round trip, and an override call and its spot check are two.
const OVERRIDE_MIN: usize = BATCH * CONCURRENT_BATCHES;
/// Words of a contract that are set, remembered from earlier reads to check later override reads against.
const KNOWN_WORDS: usize = 2;

/// Runs `call` again, up to three more times with a growing pause (3 s in all), when it fails: a replay is thousands
/// of requests and the archive node resets a connection now and then. An `reader::Untrusted` answer is returned at
/// once, as the node would give the same again; a block the node does not know is asked again like any error and,
/// when the pauses are spent, is `Untrusted` too (a reorg). Each error that is retried is logged with its attempt.
pub async fn retry<T, F, Fut>(mut call: F) -> eyre::Result<T>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = eyre::Result<T>>,
{
    let mut failures = 0;
    loop {
        match call().await {
            Ok(value) => return Ok(value),
            Err(e) if reader::is_untrusted(&e) => return Err(e),
            Err(e) if failures == 3 => return Err(reader::given_up(e)),
            Err(e) => {
                failures += 1;
                warn!(attempt = failures, error = %format!("{e:#}"), "storage request failed, trying again");
                tokio::time::sleep(Duration::from_millis(500 * failures)).await;
            }
        }
    }
}

/// One JSON-RPC batch of `eth_getStorageAt` for `slots` of `contract` at `block`, cut off after `limit` and tried
/// again on a failure. Each attempt is one HTTP request, counted in `requests`.
pub(crate) async fn storage_batch(
    provider: &RootProvider,
    (contract, block): (Address, BlockId),
    slots: &[U256],
    (limit, requests): (Duration, &AtomicU32),
) -> eyre::Result<Vec<U256>> {
    retry(|| async {
        requests.fetch_add(1, Ordering::Relaxed);
        let read = async {
            let mut batch = BatchRequest::new(provider.client());
            let calls = slots
                .iter()
                .map(|slot| batch.add_call::<_, U256>("eth_getStorageAt", &(contract, slot, block)))
                .collect::<Result<Vec<_>, _>>()?;
            batch.send().await?;
            try_join_all(calls)
                .await
                .map_err(|e| reader::batch_error(e, block))
        };
        tokio::time::timeout(limit, read)
            .await
            .wrap_err_with(|| format!("no answer within {limit:?}"))?
    })
    .await
}

/// `eth_getStorageAt` at one block, in JSON-RPC batches of 100. A block given by hash is read as EIP-1898 asks
/// (`requireCanonical`), so a block that a reorg replaces fails the import instead of mixing two states.
///
/// The trait is synchronous, so each batch blocks the calling thread: use it from a multi-threaded tokio
/// runtime only.
#[derive(Debug)]
pub struct RpcStorage {
    provider: RootProvider,
    block: BlockId,
    requests: AtomicU32,
    batch_timeout: Duration,
    route: Route,
    chunk: usize,
    announced: bool,
    known: HashMap<Address, Vec<(U256, U256)>>,
}

/// How [`RpcStorage`] reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    /// Through `eth_call` with a code override (`reader.rs`): tens of thousands of slots a call. A node that
    /// rejects it gets smaller calls, and then [`Route::Batches`].
    Override,
    /// `eth_getStorageAt` in JSON-RPC batches of 100, the route that needs nothing of the node.
    Batches,
}

impl RpcStorage {
    /// Storage of the chain behind `rpc` as of the end of `block`, read through [`Route::Override`]. Give a block
    /// by hash with [`BlockId::hash_canonical`] when a reorg must fail the read; a number is read as the node
    /// sees it at each request.
    pub fn new(rpc: Url, block: BlockId) -> Self {
        Self {
            provider: RootProvider::<alloy::network::Ethereum>::new_http(rpc),
            block,
            requests: AtomicU32::new(0),
            batch_timeout: BATCH_TIMEOUT,
            route: Route::Override,
            chunk: OVERRIDE_CHUNK,
            announced: false,
            known: HashMap::new(),
        }
    }

    /// The same, reading by `route`.
    #[must_use]
    pub const fn with_route(mut self, route: Route) -> Self {
        self.route = route;
        self
    }

    /// The route in use now: [`Route::Batches`] after the node has rejected overrides.
    pub const fn route(&self) -> Route {
        self.route
    }

    /// Slots an override call carries now: [`OVERRIDE_CHUNK`], or fewer after the node rejected a call.
    pub const fn chunk(&self) -> usize {
        self.chunk
    }

    /// The same, with a batch given up on after `timeout` instead of `BATCH_TIMEOUT`.
    #[must_use]
    pub const fn with_batch_timeout(mut self, timeout: Duration) -> Self {
        self.batch_timeout = timeout;
        self
    }

    /// HTTP requests sent so far, retries included.
    pub fn requests(&self) -> u32 {
        self.requests.load(Ordering::Relaxed)
    }
}

impl Storage for RpcStorage {
    fn words(&mut self, contract: Address, slots: &[U256]) -> eyre::Result<Vec<U256>> {
        let by_override =
            |this: &Self| this.route == Route::Override && slots.len() >= OVERRIDE_MIN;
        // A node that runs the reader over empty storage answers zeros, which only a word known to be set can tell
        // from a chunk that is truly zero. Every contract read is a proxy, and its implementation slot is set: it is
        // the known word when no earlier read has found one.
        if by_override(self) && self.known.get(&contract).is_none_or(Vec::is_empty) {
            let word = self.words_by_batches(contract, &[IMPLEMENTATION_SLOT])?;
            self.remember(contract, &[IMPLEMENTATION_SLOT], &word);
        }
        while by_override(self) {
            if !self.announced {
                self.announced = true;
                info!(
                    chunk = self.chunk,
                    "reading storage through eth_call overrides"
                );
            }
            // Spread over the calls in flight, but not below one wave of batches a call.
            let wave = self
                .chunk
                .min(slots.len().div_ceil(OVERRIDE_CONCURRENT).max(OVERRIDE_MIN));
            let (provider, block, sizing) =
                (&self.provider, self.block, (wave, self.batch_timeout));
            let known = self.known.get(&contract).map_or(&[][..], Vec::as_slice);
            let read = tokio::task::block_in_place(|| {
                tokio::runtime::Handle::current().block_on(reader::read_words(
                    provider,
                    (contract, block),
                    slots,
                    (sizing, known),
                    &self.requests,
                ))
            })
            .wrap_err_with(|| format!("storage of {contract} at block {block}"))?;
            match read {
                Outcome::Read(words) => {
                    self.remember(contract, slots, &words);
                    return Ok(words);
                }
                Outcome::Rejected(message) if wave > OVERRIDE_FLOOR => {
                    self.chunk = (wave / 2).max(OVERRIDE_FLOOR);
                    info!(chunk = self.chunk, %message, "the node rejected an override read: trying fewer slots a call");
                }
                Outcome::Rejected(message) => {
                    warn!(%message, "the node rejects eth_call overrides: reading storage by batches");
                    self.route = Route::Batches;
                }
            }
        }
        let words = self.words_by_batches(contract, slots)?;
        self.remember(contract, slots, &words);
        Ok(words)
    }
}

impl RpcStorage {
    /// Keeps the first words of `contract` that are set, read by either route, up to [`KNOWN_WORDS`]: an
    /// override read asks for them again with every call and they must come back the same (the block is one).
    fn remember(&mut self, contract: Address, slots: &[U256], words: &[U256]) {
        let known = self.known.entry(contract).or_default();
        for (slot, word) in slots.iter().zip(words).filter(|(_, word)| !word.is_zero()) {
            if known.len() >= KNOWN_WORDS {
                break;
            }
            if !known.iter().any(|(kept, _)| kept == slot) {
                known.push((*slot, *word));
            }
        }
    }

    /// The words by `eth_getStorageAt` in batches of [`BATCH`], [`CONCURRENT_BATCHES`] at a time.
    fn words_by_batches(&self, contract: Address, slots: &[U256]) -> eyre::Result<Vec<U256>> {
        let block = self.block;
        let (provider, limit, requests) = (&self.provider, self.batch_timeout, &self.requests);
        // `buffered` keeps the batches, and so the words, in slot order.
        let batches = stream::iter(slots.chunks(BATCH))
            .map(|chunk| storage_batch(provider, (contract, block), chunk, (limit, requests)))
            .buffered(CONCURRENT_BATCHES)
            .try_collect::<Vec<_>>();
        let fetched =
            tokio::task::block_in_place(|| tokio::runtime::Handle::current().block_on(batches))
                .wrap_err_with(|| format!("storage of {contract} at block {}", self.block))?;
        Ok(fetched.into_iter().flatten().collect())
    }
}
