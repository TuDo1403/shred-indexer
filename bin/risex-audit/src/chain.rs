//! Calls to the archive node that every audit command makes: a view call at a block, with retries.

use std::{future::Future, time::Duration};

use alloy::{
    eips::BlockNumberOrTag,
    primitives::{Address, Bytes},
    providers::{Provider, RootProvider},
    sol_types::SolCall,
};
use eyre::{WrapErr, eyre};
use serde_json::json;

/// [`view`] of a call that may revert: `None` when the node answers that the execution reverted.
pub(crate) async fn view_or_revert<C: SolCall>(
    provider: &RootProvider,
    to: Address,
    call: C,
    block: u64,
) -> eyre::Result<Option<C::Return>> {
    let data = call_or_revert(provider, to, &Bytes::from(call.abi_encode()), block)
        .await
        .wrap_err_with(|| format!("{} on {to} at block {block}", C::SIGNATURE))?;
    data.map(|data| {
        C::abi_decode_returns(&data).wrap_err_with(|| format!("decoding {}", C::SIGNATURE))
    })
    .transpose()
}

/// `eth_call` of the encoded call `data` on `to` at the end of `block`, retried: `None` when the node answers
/// that the execution reverted.
pub(crate) async fn call_or_revert(
    provider: &RootProvider,
    to: Address,
    data: &Bytes,
    block: u64,
) -> eyre::Result<Option<Bytes>> {
    let params = (
        json!({ "to": to, "data": data }),
        BlockNumberOrTag::Number(block),
    );
    retry(|| async {
        match provider.raw_request("eth_call".into(), &params).await {
            Ok(data) => Ok(Some(data)),
            Err(e) => match e.as_error_resp() {
                Some(resp) if resp.code == 3 || resp.message.contains("revert") => Ok(None),
                _ => Err(e.into()),
            },
        }
    })
    .await
}

/// `eth_call` of `call` on `to` at the end of `block`. A call that reverts is an error.
pub(crate) async fn view<C: SolCall>(
    provider: &RootProvider,
    to: Address,
    call: C,
    block: u64,
) -> eyre::Result<C::Return> {
    view_or_revert(provider, to, call, block)
        .await?
        .ok_or_else(|| eyre!("{} on {to} at block {block} reverted", C::SIGNATURE))
}

/// Runs `call` again, up to three more times with a growing pause, when it fails: a replay is thousands of
/// requests and the archive node resets a connection now and then.
pub(crate) async fn retry<T, F, Fut>(mut call: F) -> eyre::Result<T>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = eyre::Result<T>>,
{
    let mut failures = 0;
    loop {
        match call().await {
            Ok(value) => return Ok(value),
            Err(e) if failures == 3 => return Err(e),
            Err(_) => {
                failures += 1;
                tokio::time::sleep(Duration::from_millis(500 * failures)).await;
            }
        }
    }
}
