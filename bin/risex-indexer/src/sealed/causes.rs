use risex_source::Block;
use tracing::info;

use super::SealedSide;
use crate::{
    grid::confirm_grid,
    options::{BookConfigs, Stopped},
};

impl<'a, G: BookConfigs> SealedSide<'a, G> {
    /// Everything in `block`, just applied, that makes the sealed state untrustworthy: logs of tracked
    /// contracts that did not decode, new reducer errors, and grids of new markets the order book does not
    /// confirm. `reported` and `undecodable_before` are the reducer's counts before the block.
    pub(super) async fn causes(
        &mut self,
        block: &Block,
        reported: u64,
        undecodable_before: u64,
    ) -> Vec<Stopped> {
        let mut causes = Vec::new();
        // The logs of tracked contracts that did not decode: the reducer set them aside when it applied the
        // block, and the rows of this block's are the newest ones. It keeps only the most recent
        // `ROWS_KEPT` of every emitter's: when this block alone overflowed them, a tracked one may be gone,
        // and the block's own logs are read again.
        let sealed = &self.reducer;
        let rows = &sealed.undecodable_rows;
        let added = sealed.undecodable - undecodable_before;
        let mut undecodable = Vec::new();
        if added as usize <= rows.len() {
            for row in rows.iter().skip(rows.len() - added as usize) {
                undecodable.push((
                    row.block,
                    row.tx_index,
                    row.tx,
                    row.address,
                    row.error.clone(),
                ));
            }
        } else {
            for tx in &block.txs {
                for log in &tx.logs {
                    if let Err(error) = risex_abi::decode(log) {
                        undecodable.push((
                            block.number,
                            tx.tx_index,
                            tx.tx_hash,
                            log.address,
                            error.to_string(),
                        ));
                    }
                }
            }
        }
        for (block, tx_index, tx_hash, address, error) in undecodable {
            let Some(name) = self.options.tracked.name(&address) else {
                continue;
            };
            self.report.undecodable += 1;
            causes.push(Stopped {
                block,
                tx_index,
                tx_hash,
                cause: format!("a log of {name} ({address}) does not decode: {error}"),
            });
        }
        // The rows of this block's errors are the newest ones.
        let new = ((sealed.errors - reported) as usize).min(sealed.error_rows.len());
        let new = sealed.error_rows.iter().skip(sealed.error_rows.len() - new);
        causes.extend(new.map(|row| Stopped {
            block: row.block,
            tx_index: row.tx_index,
            tx_hash: row.tx,
            cause: row.error.clone(),
        }));
        for &(market, tx_index, tx_hash) in &sealed.opened[self.confirmed..] {
            let Some(grid) = sealed.state.market(market) else {
                continue;
            };
            let grid = (grid.step_size, grid.step_price);
            match confirm_grid(self.books, market, grid, block.hash).await {
                Ok(()) => info!(
                    market,
                    ?grid,
                    block = block.number,
                    "new market, grid confirmed"
                ),
                Err(cause) => {
                    self.report.unconfirmed_grids += 1;
                    causes.push(Stopped {
                        block: block.number,
                        tx_index,
                        tx_hash,
                        cause,
                    });
                }
            }
        }
        self.confirmed = sealed.opened.len();
        causes
    }
}
