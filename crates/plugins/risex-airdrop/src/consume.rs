//! The off-thread half: each user's balance summed over the blocks, and at the end the amounts, the tree and its files.

use std::{
    collections::HashMap,
    fs::{self, File},
    io::{self, BufWriter, Write},
    path::Path,
};

use alloy::primitives::{Address, U256, U512};
use rise_plugin::{Effects, Frame, Worker};
use serde_json::json;

use crate::{extract::AirdropRecord, merkle::Tree};

/// What the worker keeps of a user.
#[derive(Debug)]
struct Held {
    account: Option<Address>,
    /// The balance at the end of the latest block that changed it.
    balance: U256,
    /// The block `balance` is the balance of from; every block before it is in `sum`.
    since: u64,
    /// The balances of the blocks before `since`, added. A `U512`: a balance is below 2^255 and a range is below 2^64
    /// blocks, so the sum cannot overflow it.
    sum: U512,
}

/// Every user's balances, block by block. A user's balance is added in when it changes (the blocks it held the one
/// before), not in every block, so a block costs what changed in it. It holds every user, since `Route::All` sends it
/// every record: it relies on being the plugin's only worker.
#[derive(Debug, Default)]
pub struct AirdropWorker {
    /// The block of the first `Time`: the range begins there.
    first: Option<u64>,
    /// The block of the latest `Time`: the range ends there.
    last: u64,
    /// What came since the latest `Time`: the balances the next block ended with.
    pending: Vec<AirdropRecord>,
    users: HashMap<u32, Held>,
}

impl AirdropWorker {
    /// The amounts as of the latest block: each user's balances of every block of the range, added and divided by the
    /// number of blocks, rounded down, in the order of the addresses. A user with no account, or with an amount of
    /// zero, is not in it.
    pub fn amounts(&self) -> Vec<(Address, U256)> {
        let Some(first) = self.first else {
            return Vec::new();
        };
        let blocks = U512::from(self.last - first + 1);
        let mut amounts: Vec<_> = self
            .users
            .values()
            .filter_map(|held| {
                let held_to_the_end =
                    U512::from(held.balance) * U512::from(self.last + 1 - held.since);
                // The average of balances below 2^255 is below 2^255: it never saturates.
                let amount = U256::saturating_from((held.sum + held_to_the_end) / blocks);
                (!amount.is_zero()).then_some((held.account?, amount))
            })
            .collect();
        amounts.sort_unstable_by_key(|(address, _)| *address);
        amounts
    }
}

impl Worker for AirdropWorker {
    type Record = AirdropRecord;
    /// The airdrop writes its files at the end, and no rows.
    type Output = ();

    fn on(&mut self, frame: Frame<AirdropRecord>, _: &mut Effects<()>) {
        match frame {
            Frame::Record(record) => self.pending.push(record),
            Frame::Time { block, .. } => {
                self.first.get_or_insert(block);
                self.last = block;
                // What came before this time is what this block ended with. A user seen for the first time held
                // nothing before: `since` is this block, so nothing is added for the blocks it was not here.
                for record in self.pending.drain(..) {
                    let held = self.users.entry(record.user).or_insert(Held {
                        account: None,
                        balance: U256::ZERO,
                        since: block,
                        sum: U512::ZERO,
                    });
                    held.sum += U512::from(held.balance) * U512::from(block - held.since);
                    held.balance = record.balance;
                    held.since = block;
                    held.account = record.account.or(held.account);
                }
            }
            Frame::Reset => *self = Self::default(),
            // A replay has no doubt to settle: its state is exact, or the replay ends.
            Frame::Suspect(_) | Frame::Settled | Frame::Commit(_) => {}
        }
    }

    /// `proofs.jsonl`, a line for each user by address, then `root.json`: the root is written last, so that a root
    /// is never there without its proofs.
    fn finish(&mut self, out: &Path) -> io::Result<()> {
        let amounts = self.amounts();
        let Some(tree) = Tree::new(amounts.iter().copied()) else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "no user held any of the token over the range: there is no tree to commit to",
            ));
        };
        let mut proofs = BufWriter::new(File::create(out.join("proofs.jsonl"))?);
        let mut total = U512::ZERO;
        for &(address, amount) in &amounts {
            total += U512::from(amount);
            let proof = tree.proof(address, amount).ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    "the tree lost a leaf it was built of",
                )
            })?;
            // Amounts are decimal strings: they are uint256, which a JSON number does not hold.
            let line = json!({
                "address": format!("{address:#x}"),
                "amount": amount.to_string(),
                "proof": proof.iter().map(|node| format!("{node:#x}")).collect::<Vec<_>>(),
            });
            serde_json::to_writer(&mut proofs, &line)?;
            proofs.write_all(b"\n")?;
        }
        proofs.flush()?;
        let root = json!({
            "root": format!("{:#x}", tree.root()),
            "total": total.to_string(),
            "count": amounts.len(),
        });
        fs::write(out.join("root.json"), serde_json::to_string_pretty(&root)?)
    }
}
