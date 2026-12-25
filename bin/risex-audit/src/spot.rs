//! The spot numbers of a snapshot against the contracts' views at its block, and each token's holdings against what is
//! owed in it.

use std::{collections::BTreeMap, path::PathBuf};

use alloy::{
    eips::BlockId,
    primitives::{Address, I256, U256},
    providers::RootProvider,
    sol,
    sol_types::SolCall,
};
use eyre::{OptionExt, WrapErr, ensure, eyre};
use risex_dapp::write_jsonl;
use risex_import::{import::Storage, state::Patient};
use risex_layout::{
    layout::Layout,
    locate::{Step, locate},
    ns::{SPOT_ACCOUNT, key},
    roots::Roots,
};
use risex_state::{
    sol::LibMathHelper::toWad,
    spot::{Spot, SpotAmounts},
    state::{Contracts, State},
};
use serde::Serialize;

use crate::{
    chain::view,
    ctx::ChainArgs,
    views::{Call3, answer, call, multicall},
};

sol! {
    function getStoredBalanceByUserId(uint32 userId, address token) external view returns (int256);
    function getTotalLockedBalanceByUserId(uint32 userId, address token) external view returns (uint256);
    function getProjectedBalanceByUserId(uint32 userId, address token) external view returns (int256);
    function getProjectedAvailableBalanceByUserId(uint32 userId, address token) external view returns (int256);
    function getTotalFeesCollected(address protocol, address token) external view returns (uint256);
    function getNextBuilderId() external view returns (uint16);
    function getBuilderFeesAccumulatedByProtocol(address protocol, uint16 builderId, address token)
        external view returns (uint256);
    function balanceOf(address holder) external view returns (uint256);
}

/// Arguments of the `spot` command.
#[derive(Debug, clap::Args)]
pub struct SpotArgs {
    /// The tracked contracts, the storage files and the node to read from.
    #[command(flatten)]
    pub chain: ChainArgs,
    /// The snapshot whose spot numbers are compared, at its own block.
    #[arg(long)]
    pub snapshot: PathBuf,
    /// Directory for `spot.jsonl` (the differing numbers) and `report.json`.
    #[arg(long)]
    pub out: PathBuf,
}

/// One number that differs. Values are decimal, WAD.
#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct SpotRow {
    /// Which instance: `user 9 token 0x..`, with ` market 32770` for a market's own lock.
    pub key: String,
    /// The view, or the storage member.
    pub field: &'static str,
    /// Ours.
    pub local: String,
    /// The contract's; `reverted` when it gave none.
    pub chain: String,
}

/// What a token's holder keeps and what it owes, WAD. Each side is exact, so a surplus is tokens someone sent in.
#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct Holdings {
    /// The token manager's own balance of the token.
    pub held: String,
    /// The accounts' balances, their pending maker fills settled.
    pub balances: String,
    /// The trading fees collected and those the pending fills will pay.
    pub fees: String,
    /// The builders' fees not claimed.
    pub builder_fees: String,
    /// `held` less the rest. Negative: the token is short.
    pub surplus: String,
}

/// What the `spot` command found.
#[derive(Debug, Default, Serialize)]
pub struct SpotReport {
    /// The snapshot's block.
    pub block: u64,
    /// Accounts compared: every registered one.
    pub accounts: u64,
    /// Of those, with a balance or a lock of ours.
    pub accounts_with_spot: u64,
    /// Accounts with a maker fill still to be settled.
    pub accounts_pending: u64,
    /// Accounts whose amounts could not be computed: not compared.
    pub accounts_failed: u64,
    /// Numbers compared.
    pub numbers_compared: u64,
    /// Of those, different.
    pub numbers_different: u64,
    /// Each token's holdings.
    pub holdings: BTreeMap<Address, Holdings>,
    /// Tokens whose holdings are less than what is owed.
    pub tokens_short: u64,
    /// Calls that failed inside a batch and were asked again alone.
    pub calls_asked_alone: u64,
}

impl SpotReport {
    /// Whether the command must exit with 1.
    pub const fn failed(&self) -> bool {
        self.numbers_different != 0
            || self.tokens_short != 0
            || self.accounts_failed != 0
            || self.accounts_with_spot == 0
    }
}

/// One number of ours with the call that asks the contract for it.
struct Asked {
    row: SpotRow,
    call: Call3,
    decode: fn(&[u8]) -> eyre::Result<String>,
}

/// `C`'s answer as text.
fn text<C: SolCall>(data: &[u8]) -> eyre::Result<String>
where
    C::Return: ToString,
{
    let value = C::abi_decode_returns(data);
    Ok(value
        .wrap_err_with(|| format!("decoding {}", C::SIGNATURE))?
        .to_string())
}

fn ask<C: SolCall>(key: &str, local: impl ToString, target: Address, request: &C) -> Asked
where
    C::Return: ToString,
{
    Asked {
        row: SpotRow {
            key: key.to_owned(),
            field: C::SIGNATURE,
            local: local.to_string(),
            chain: String::new(),
        },
        call: call(target, request),
        decode: text::<C>,
    }
}

/// What each view must answer for one account. The two `Locked` views count a pending fill as settled, as the
/// projected ones do and in spite of their names: the stored locks are read from storage ([`stored_locks`]).
fn account_calls(
    spot: &Spot,
    (spot_manager, token_manager): (Address, Address),
    user: u32,
    amounts: &BTreeMap<Address, SpotAmounts>,
) -> Vec<Asked> {
    let views = spot.tokens().flat_map(|(token, _)| {
        let of = amounts.get(&token).copied().unwrap_or_default();
        let key = &format!("user {user} token {token}");
        [
            ask(
                key,
                of.stored,
                token_manager,
                &getStoredBalanceByUserIdCall {
                    userId: user,
                    token,
                },
            ),
            ask(
                key,
                of.locked,
                spot_manager,
                &getTotalLockedBalanceByUserIdCall {
                    userId: user,
                    token,
                },
            ),
            ask(
                key,
                of.balance,
                spot_manager,
                &getProjectedBalanceByUserIdCall {
                    userId: user,
                    token,
                },
            ),
            ask(
                key,
                of.available,
                spot_manager,
                &getProjectedAvailableBalanceByUserIdCall {
                    userId: user,
                    token,
                },
            ),
        ]
    });
    views.collect()
}

/// One lock of ours and the slot of the spot manager that must hold it.
struct Lock {
    key: String,
    field: &'static str,
    slot: U256,
    local: U256,
}

/// The locks the account's resting orders imply, by market and in total, for every token.
fn stored_locks(
    spot: &Spot,
    (roots, layout): (&Roots, &Layout),
    user: u32,
) -> eyre::Result<Vec<Lock>> {
    let lock = |path: &[Step<'_>], key: String, field, local| {
        let at = locate(roots, layout, SPOT_ACCOUNT, path);
        let slot = at.ok_or_else(|| eyre!("the layout has no {field}"))?.slot;
        Ok::<_, eyre::Report>(Lock {
            key,
            field,
            slot,
            local,
        })
    };
    let of = key(user.into());
    let mut locks = Vec::new();
    let mut total: BTreeMap<Address, U256> = spot.tokens().map(|(t, _)| (t, U256::ZERO)).collect();
    for (id, market) in spot.markets() {
        let (base, quote) = spot.stored_lock(id, user)?;
        for (token, locked) in [(market.base, base), (market.quote, quote)] {
            *total.entry(token).or_default() += locked;
            let path = [
                Step::Member("lockedBalance"),
                key(id.into()),
                of,
                Step::Key(token.into_word()),
            ];
            let name = format!("user {user} token {token} market {id}");
            locks.push(lock(&path, name, "lockedBalance", locked)?);
        }
    }
    for (token, locked) in total {
        let path = [
            Step::Member("totalLockedBalance"),
            of,
            Step::Key(token.into_word()),
        ];
        locks.push(lock(
            &path,
            format!("user {user} token {token}"),
            "totalLockedBalance",
            locked,
        )?);
    }
    Ok(locks)
}

/// Whether what is held covers what is owed. `None` past the 256 bits.
pub fn holdings(
    held: U256,
    balances: I256,
    fees: I256,
    builder_fees: U256,
) -> Option<(Holdings, bool)> {
    let signed = |value: U256| I256::try_from(value).ok();
    let owed = balances
        .checked_add(fees)?
        .checked_add(signed(builder_fees)?)?;
    let surplus = signed(held)?.checked_sub(owed)?;
    let of = Holdings {
        held: held.to_string(),
        balances: balances.to_string(),
        fees: fees.to_string(),
        builder_fees: builder_fees.to_string(),
        surplus: surplus.to_string(),
    };
    Some((of, surplus.is_negative()))
}

/// Our numbers with where the contracts keep theirs.
#[derive(Default)]
struct Ours {
    asked: Vec<Asked>,
    locks: Vec<Lock>,
    /// By token: the balances with the pending fills settled, and the fees those fills will pay.
    owed: BTreeMap<Address, (I256, I256)>,
}

/// The numbers of every registered account and the fees of every token. Every account: one our state gives nothing in
/// spot must have nothing on the chain too.
fn gather(
    state: &State,
    spot: &Spot,
    c: &Contracts,
    files: (&Roots, &Layout),
    report: &mut SpotReport,
) -> eyre::Result<Ours> {
    let mut ours = Ours::default();
    let mut users: Vec<u32> = state.accounts().map(|(user, _)| user).collect();
    users.sort_unstable();
    for user in users {
        report.accounts += 1;
        let amounts = spot.amounts(user).map_err(eyre::Report::from);
        let (amounts, locks) = match amounts.and_then(|a| Ok((a, stored_locks(spot, files, user)?)))
        {
            Ok(found) => found,
            Err(why) => {
                eprintln!("user {user}: spot amounts not computed: {why:#}");
                report.accounts_failed += 1;
                continue;
            }
        };
        ours.locks.extend(locks);
        let managers = (c.spot_manager, c.token_manager);
        ours.asked
            .extend(account_calls(spot, managers, user, &amounts));
        report.accounts_with_spot += u64::from(!amounts.is_empty());
        report.accounts_pending += u64::from(amounts.values().any(|of| of.balance != of.stored));
        for (token, of) in amounts {
            let (balances, fees) = ours.owed.entry(token).or_default();
            let sum = balances.checked_add(of.balance);
            *balances = sum.ok_or_eyre("the balances overflow")?;
            let sum = fees.checked_add(of.pending_fee);
            *fees = sum.ok_or_eyre("the fees overflow")?;
        }
    }
    for (token, _) in spot.tokens() {
        let protocol = c.spot_manager;
        let request = getTotalFeesCollectedCall { protocol, token };
        let key = format!("token {token}");
        let asked = ask(&key, spot.fees(token), c.fee_manager, &request);
        ours.asked.push(asked);
    }
    Ok(ours)
}

/// The numbers that differ from the contracts' views and from the words `storage` holds.
async fn compare(
    (provider, block): (&RootProvider, u64),
    storage: &mut impl Storage,
    spot_manager: Address,
    ours: Ours,
    report: &mut SpotReport,
) -> eyre::Result<Vec<SpotRow>> {
    let Ours { asked, locks, .. } = ours;
    report.numbers_compared = (asked.len() + locks.len()) as u64;
    let calls: Vec<Call3> = asked.iter().map(|asked| asked.call.clone()).collect();
    let (answers, asked_alone) = multicall(provider, block, &calls).await?;
    report.calls_asked_alone = asked_alone;
    let mut rows = Vec::new();
    for (
        Asked {
            mut row, decode, ..
        },
        data,
    ) in asked.into_iter().zip(&answers)
    {
        let chain = data.as_ref().map(|data| decode(data)).transpose()?;
        row.chain = chain.unwrap_or_else(|| "reverted".to_owned());
        if row.chain != row.local {
            rows.push(row);
        }
    }
    let slots: Vec<U256> = locks.iter().map(|lock| lock.slot).collect();
    let words = storage.words(spot_manager, &slots)?;
    ensure!(
        words.len() == slots.len(),
        "asked for {} words, got {}",
        slots.len(),
        words.len()
    );
    for (lock, word) in locks.into_iter().zip(words) {
        if lock.local != word {
            rows.push(SpotRow {
                key: lock.key,
                field: lock.field,
                local: lock.local.to_string(),
                chain: word.to_string(),
            });
        }
    }
    report.numbers_different = rows.len() as u64;
    Ok(rows)
}

/// What the token manager holds of a token against the balances and fees `owed` in it, the builders' fees included.
async fn token_holdings(
    (provider, block): (&RootProvider, u64),
    c: &Contracts,
    (token, decimals): (Address, u8),
    (balances, fees): (I256, I256),
) -> eyre::Result<(Holdings, bool)> {
    let holder = c.token_manager;
    let mut calls = vec![call(token, &balanceOfCall { holder })];
    // The id is the last one given, in spite of the view's name: `registerBuilder` adds one first.
    let builders = view(provider, c.fee_manager, getNextBuilderIdCall {}, block).await?;
    calls.extend((1..=builders).map(|id| {
        let request = getBuilderFeesAccumulatedByProtocolCall {
            protocol: c.spot_manager,
            builderId: id,
            token,
        };
        call(c.fee_manager, &request)
    }));
    let (answers, _) = multicall(provider, block, &calls).await?;
    let held = answer::<balanceOfCall>(answers[0].as_ref())?.ok_or_eyre("balanceOf reverted")?;
    let mut builder_fees = U256::ZERO;
    for data in &answers[1..] {
        let of = answer::<getBuilderFeesAccumulatedByProtocolCall>(data.as_ref())?;
        let sum = builder_fees.checked_add(of.ok_or_eyre("a builder's fees reverted")?);
        builder_fees = sum.ok_or_eyre("the builder fees overflow")?;
    }
    holdings(toWad(held, decimals)?, balances, fees, builder_fees)
        .ok_or_eyre("the holdings overflow")
}

/// Runs the `spot` command. `Ok(false)` when the report [`SpotReport::failed`].
pub async fn run(args: SpotArgs) -> eyre::Result<bool> {
    let (emitters, roots, layout) = args.chain.load()?;
    let c = emitters.contracts()?;
    let (header, state) = crate::ctx::read_snapshot(&args.snapshot)?;
    let named = |why: &str| eyre!("{}: {why}", args.snapshot.display());
    emitters.fits(&state).map_err(|why| named(&why))?;
    let spot = state
        .spot()
        .ok_or_else(|| named("the state does not follow spot"))?;
    crate::ctx::make_dir(&args.out)?;
    let provider = RootProvider::<alloy::network::Ethereum>::new_http(args.chain.rpc.clone());
    let at = (&provider, header.block);
    let mut report = SpotReport {
        block: header.block,
        ..SpotReport::default()
    };

    let mut ours = gather(&state, spot, &c, (&roots, &layout), &mut report)?;
    let owed = std::mem::take(&mut ours.owed);
    let mut storage = Patient::new(args.chain.rpc, BlockId::hash_canonical(header.block_hash));
    let rows = compare(at, &mut storage, c.spot_manager, ours, &mut report).await?;
    for (token, decimals) in spot.tokens() {
        let (balances, pending) = owed.get(&token).copied().unwrap_or_default();
        let collected = I256::try_from(spot.fees(token)).wrap_err("the collected fees")?;
        let fees = collected
            .checked_add(pending)
            .ok_or_eyre("the fees overflow")?;
        let (of, short) = token_holdings(at, &c, (token, decimals), (balances, fees)).await?;
        report.tokens_short += u64::from(short);
        report.holdings.insert(token, of);
    }

    write_jsonl(&args.out.join("spot.jsonl"), &rows)?;
    let text = serde_json::to_string_pretty(&report)?;
    std::fs::write(args.out.join("report.json"), &text)?;
    println!("{text}");
    Ok(!report.failed())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn holdings_are_short_only_below_what_is_owed() {
        let u = U256::from::<u64>;
        let i = |n: i64| I256::try_from(n).unwrap();
        // 70 of balances, 25 of fees less a rebate of 5 still to be paid, 10 of builder fees.
        let surplus = |held| holdings(u(held), i(70), i(20), u(10)).unwrap();
        let (of, short) = surplus(100);
        assert_eq!((of.surplus.as_str(), short), ("0", false));
        assert_eq!(
            (surplus(103).0.surplus.as_str(), surplus(103).1),
            ("3", false)
        );
        assert_eq!(
            (surplus(99).0.surplus.as_str(), surplus(99).1),
            ("-1", true)
        );
        assert!(holdings(U256::MAX, i(0), i(0), u(0)).is_none());
    }

    #[test]
    fn a_report_passes_only_when_something_was_held_and_nothing_differs() {
        let good = || SpotReport {
            accounts_with_spot: 1,
            ..SpotReport::default()
        };
        assert!(!good().failed());
        assert!(SpotReport::default().failed());
        assert!(
            SpotReport {
                numbers_different: 1,
                ..good()
            }
            .failed()
        );
        assert!(
            SpotReport {
                tokens_short: 1,
                ..good()
            }
            .failed()
        );
        assert!(
            SpotReport {
                accounts_failed: 1,
                ..good()
            }
            .failed()
        );
    }
}
