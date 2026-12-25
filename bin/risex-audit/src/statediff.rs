//! Two reducer states compared field by field, and the `diff-snapshots` command.
//!
//! The left state is one the reducer carried, the right one a fresh import: what the reducer reported as
//! inexact on the way is excluded and counted, and nothing else is.

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Display,
    path::PathBuf,
};

use alloy::primitives::Address;
use eyre::{WrapErr, ensure};
use risex_dapp::{InexactRow, write_jsonl};
use risex_state::{
    gaps::Gaps,
    reduce::Inexact,
    state::{FeeTier, State},
};
use serde::Serialize;

use crate::{
    diff::{diff_books, diff_gaps, diff_oracle},
    statediff_spot::diff_spot,
};

/// One field on which two states disagree.
#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct StateDiff {
    /// `registry`, `market`, `position`, `balance`, `limits`, `fee`, `maker`, `book`, `gaps`, `oracle` or
    /// `spot`.
    pub area: &'static str,
    /// Which instance: `market 2 user 9`.
    pub key: String,
    /// The field.
    pub field: String,
    /// The left state's value.
    pub left: String,
    /// The right state's value.
    pub right: String,
}

/// How much was compared and how much differs, by area.
#[derive(Debug, Default, Serialize)]
pub struct DiffSummary {
    /// Keys compared: positions, balances, markets, accounts, fee tiers, books, gap entries, oracle
    /// markets, unknown Isolated pairs (`isolatedUnknown`; their differences are under `position`).
    pub compared: BTreeMap<&'static str, u64>,
    /// Fields that differ. An area without a difference has no entry.
    pub different: BTreeMap<&'static str, u64>,
    /// What was left out because the left state's run reported it inexact: positions, balances, isolated
    /// balances and gap entries, the gaps the left state does not know among them.
    pub excluded_inexact: u64,
}

fn tier(tier: FeeTier) -> [(&'static str, String); 4] {
    [
        ("maker.feeBps", tier.maker.fee_ppm.to_string()),
        ("maker.isSet", tier.maker.is_set.to_string()),
        ("taker.feeBps", tier.taker.fee_ppm.to_string()),
        ("taker.isSet", tier.taker.is_set.to_string()),
    ]
}

/// Every field on which `left` and `right` differ, by area and key, and the counts.
///
/// `inexact` is what the left state's run reported. Exactly what each report spoils is excluded, and
/// counted: a `TakerFlip` the position and its owner's balances, an `IsolatedMakerCredit` the position's
/// isolated balance (only that earmark is wrong), either of them the pair's unknown mark too (the reducer
/// marks the balance unknown where it reports it), a `RestingGap` the account's gaps in that market. A gap
/// the left state does not know is excluded and counted the same way, reported or not. A key only one
/// side holds is compared with the default the other side reads for it, so a position that is all zero
/// on the side that has it is no difference. The oracle is compared for every market either side holds, and
/// the Isolated balances unknown (`State::isolated_unknowns`) must be the same pairs on both sides.
#[expect(
    clippy::too_many_lines,
    reason = "long before the limit was set; splitting it is left for a later change (docs/audit/2026-11-refactor.md)"
)]
pub fn diff_states(
    left: &State,
    right: &State,
    inexact: &[(u16, u32, Inexact)],
) -> (Vec<StateDiff>, DiffSummary) {
    let mut diffs = Vec::new();
    let mut summary = DiffSummary::default();
    let mut field =
        |area: &'static str, key: &str, field: &str, a: &dyn Display, b: &dyn Display| {
            let (left, right) = (a.to_string(), b.to_string());
            if left != right {
                diffs.push(StateDiff {
                    area,
                    key: key.to_owned(),
                    field: field.to_owned(),
                    left,
                    right,
                });
            }
        };
    let presence = |held: bool| if held { "present" } else { "absent" };
    let mut compared = |area: &'static str, keys: usize| {
        *summary.compared.entry(area).or_default() += keys as u64;
    };
    let both = [left, right];

    let users: BTreeSet<u32> = both
        .iter()
        .flat_map(|s| s.accounts().map(|(user, _)| user))
        .collect();
    compared("registry", users.len());
    for user in users {
        let of = |s: &State| s.account(user).map_or("none".to_owned(), |a| a.to_string());
        field(
            "registry",
            &format!("user {user}"),
            "account",
            &of(left),
            &of(right),
        );
    }

    let markets: BTreeSet<u16> = both
        .iter()
        .flat_map(|s| s.markets().map(|(id, _)| id))
        .collect();
    compared("market", markets.len());
    for &id in &markets {
        let key = format!("market {id}");
        let (Some(a), Some(b)) = (left.market(id), right.market(id)) else {
            let held = |s: &State| presence(s.market(id).is_some());
            field("market", &key, "market", &held(left), &held(right));
            continue;
        };
        field("market", &key, "stepSize", &a.step_size, &b.step_size);
        field("market", &key, "stepPrice", &a.step_price, &b.step_price);
        field(
            "market",
            &key,
            "maxLeverage",
            &a.max_leverage,
            &b.max_leverage,
        );
        field(
            "market",
            &key,
            "maintenanceMarginFactor",
            &a.maintenance_margin_factor,
            &b.maintenance_margin_factor,
        );
        field("market", &key, "quote", &a.quote_token, &b.quote_token);
        field(
            "market",
            &key,
            "openInterest",
            &a.open_interest,
            &b.open_interest,
        );
        let (fa, fb) = (a.funding, b.funding);
        field(
            "market",
            &key,
            "funding.accumulated",
            &fa.accumulated,
            &fb.accumulated,
        );
        field(
            "market",
            &key,
            "funding.currentFundingRate",
            &fa.current_rate,
            &fb.current_rate,
        );
        field(
            "market",
            &key,
            "funding.lastUpdatedAt",
            &fa.last_updated_at,
            &fb.last_updated_at,
        );
    }

    let mut excluded_pairs = BTreeSet::new();
    let mut excluded_users = BTreeSet::new();
    let mut excluded_isolated = BTreeSet::new();
    let mut excluded_gaps = BTreeSet::new();
    for &(market, user, why) in inexact {
        match why {
            Inexact::TakerFlip => {
                excluded_pairs.insert((market, user));
                excluded_users.insert(user);
            }
            Inexact::IsolatedMakerCredit => {
                excluded_isolated.insert((market, user));
            }
            Inexact::RestingGap => {
                excluded_gaps.insert((market, user));
            }
        }
    }
    let mut excluded = 0;

    let positions: BTreeSet<(u16, u32)> = both
        .iter()
        .flat_map(|s| s.positions().map(|(key, _)| key))
        .collect();
    let kept: Vec<(u16, u32)> = positions
        .iter()
        .copied()
        .filter(|key| !excluded_pairs.contains(key))
        .collect();
    excluded += positions.len() - kept.len();
    compared("position", kept.len());
    for (market, user) in kept {
        let key = format!("market {market} user {user}");
        let (a, b) = (left.position(market, user), right.position(market, user));
        field("position", &key, "size", &a.size, &b.size);
        field("position", &key, "quote", &a.quote, &b.quote);
        field(
            "position",
            &key,
            "lastFundingPayment",
            &a.last_funding,
            &b.last_funding,
        );
        field("position", &key, "leverage", &a.leverage, &b.leverage);
        field(
            "position",
            &key,
            "marginMode",
            &(a.margin_mode as u8),
            &(b.margin_mode as u8),
        );
        if excluded_isolated.contains(&(market, user)) {
            excluded += 1;
        } else {
            field(
                "position",
                &key,
                "isolatedUsdcBalance",
                &a.isolated_balance,
                &b.isolated_balance,
            );
        }
    }

    // The Isolated balances a side does not know: the same pairs must be unknown on both sides. The reducer
    // marks a pair unknown where it reports it, and an import never does, so a reported pair is excluded.
    let unknown: BTreeSet<(u16, u32)> = both.iter().flat_map(|s| s.isolated_unknowns()).collect();
    let mut unknown_compared = 0;
    for (market, user) in unknown {
        if excluded_isolated.contains(&(market, user)) || excluded_pairs.contains(&(market, user)) {
            excluded += 1;
            continue;
        }
        unknown_compared += 1;
        field(
            "position",
            &format!("market {market} user {user}"),
            "isolatedUnknown",
            &left.isolated_unknown(market, user),
            &right.isolated_unknown(market, user),
        );
    }
    compared("isolatedUnknown", unknown_compared);

    let balances: BTreeSet<(Address, u32)> = both
        .iter()
        .flat_map(|s| s.balances().map(|(key, _)| key))
        .collect();
    let kept: Vec<(Address, u32)> = balances
        .iter()
        .copied()
        .filter(|(_, user)| !excluded_users.contains(user))
        .collect();
    excluded += balances.len() - kept.len();
    compared("balance", kept.len());
    for (token, user) in kept {
        let key = format!("token {token} user {user}");
        field(
            "balance",
            &key,
            "balance",
            &left.balance(token, user),
            &right.balance(token, user),
        );
    }

    // The manager's limits: the keeper's policy, the global bucket as configured, the balance of each token.
    let (a, b) = (left.limit_policy(), right.limit_policy());
    field(
        "limits",
        "policy",
        "tokenCapBps",
        &a.token_cap_bps,
        &b.token_cap_bps,
    );
    field(
        "limits",
        "policy",
        "globalCapBps",
        &a.global_cap_bps,
        &b.global_cap_bps,
    );
    field(
        "limits",
        "policy",
        "tokenWindowBlocks",
        &a.token_window_blocks,
        &b.token_window_blocks,
    );
    field(
        "limits",
        "policy",
        "globalWindowBlocks",
        &a.global_window_blocks,
        &b.global_window_blocks,
    );
    let bucket = |s: &State| {
        s.global_bucket()
            .map_or("unknown".to_owned(), |b| format!("{b:?}"))
    };
    field(
        "limits",
        "global bucket",
        "config",
        &bucket(left),
        &bucket(right),
    );
    let tokens: BTreeSet<Address> = both.iter().flat_map(|s| s.manager_tokens()).collect();
    compared("limits", tokens.len() + 2);
    for token in tokens {
        let held = |s: &State| {
            s.manager_balance(&token)
                .map_or("none".to_owned(), |b| b.to_string())
        };
        field(
            "limits",
            &format!("token {token}"),
            "managerBalance",
            &held(left),
            &held(right),
        );
        let listed = |s: &State| format!("{:?}", s.token_supported(&token));
        field(
            "limits",
            &format!("token {token}"),
            "supported",
            &listed(left),
            &listed(right),
        );
    }

    let (a, b) = (left.default_fees(), right.default_fees());
    field("fee", "protocol", "defaultMakerFee", &a.0, &b.0);
    field("fee", "protocol", "defaultTakerFee", &a.1, &b.1);
    let mut tiers = |key: String, a: FeeTier, b: FeeTier| {
        for ((name, a), (_, b)) in tier(a).into_iter().zip(tier(b)) {
            field("fee", &key, name, &a, &b);
        }
    };
    let keys: BTreeSet<u16> = both
        .iter()
        .flat_map(|s| s.market_fee_tiers().map(|(market, _)| market))
        .collect();
    let mut fee_keys = keys.len();
    for market in keys {
        tiers(
            format!("market {market}"),
            left.market_fee_tier(market),
            right.market_fee_tier(market),
        );
    }
    let keys: BTreeSet<u32> = both
        .iter()
        .flat_map(|s| s.fee_tiers().map(|(user, _)| user))
        .collect();
    fee_keys += keys.len();
    for user in keys {
        tiers(
            format!("user {user}"),
            left.fee_tier(user),
            right.fee_tier(user),
        );
    }
    let keys: BTreeSet<Address> = both
        .iter()
        .flat_map(|s| s.relayer_fee_tiers().map(|(relayer, _)| relayer))
        .collect();
    fee_keys += keys.len();
    for relayer in keys {
        tiers(
            format!("relayer {relayer}"),
            left.relayer_fee_tier(&relayer),
            right.relayer_fee_tier(&relayer),
        );
    }
    let keys: BTreeSet<u16> = both
        .iter()
        .flat_map(|s| s.growth_discounts().map(|(market, _)| market))
        .collect();
    fee_keys += keys.len();
    for market in keys {
        field(
            "fee",
            &format!("market {market}"),
            "growthDiscountBps",
            &left.growth_discount(market),
            &right.growth_discount(market),
        );
    }
    compared("fee", fee_keys + 1);

    // The rules of contracts v0.1.32: each trusted maker's margin scale, and whether a partial reduce releases.
    let makers: BTreeSet<u32> = both
        .iter()
        .flat_map(|s| s.maker_scales().map(|(user, _)| user))
        .collect();
    compared("maker", makers.len() + 1);
    for user in makers {
        field(
            "maker",
            &format!("user {user}"),
            "marginScale",
            &left.maker_scale(user),
            &right.maker_scale(user),
        );
    }
    field(
        "maker",
        "protocol",
        "isolatedRelease",
        &left.isolated_release(),
        &right.isolated_release(),
    );

    compared("spot", diff_spot(left, right, &mut field));

    let books: BTreeSet<u16> = both
        .iter()
        .flat_map(|s| s.books().map(|(market, _)| market))
        .collect();
    compared("book", books.len());
    for market in books {
        let (Some(a), Some(b)) = (left.book(market), right.book(market)) else {
            let held = |s: &State| presence(s.book(market).is_some());
            field(
                "book",
                &format!("market {market}"),
                "book",
                &held(left),
                &held(right),
            );
            continue;
        };
        for diff in diff_books(market, a, b) {
            let order = diff
                .order
                .map_or(String::new(), |order| format!(" {order}"));
            let key = format!("market {market} tick {}{order}", diff.tick);
            field("book", &key, diff.field, &diff.mirrored, &diff.storage);
        }
    }

    // An account whose gaps were reported, or that the left state does not know, is not compared.
    let gap_markets: BTreeSet<u16> = both
        .iter()
        .flat_map(|s| s.gap_book().entries().map(|((market, _), _)| market))
        .collect();
    let mut gap_keys = 0;
    for market in gap_markets {
        let stored: Vec<(u32, Gaps)> = right
            .gap_book()
            .entries()
            .filter(|((m, _), _)| *m == market)
            .map(|((_, user), gaps)| (user, gaps))
            .collect();
        let users: BTreeSet<u32> = left
            .gap_book()
            .entries()
            .filter(|((m, _), _)| *m == market)
            .map(|((_, user), _)| user)
            .chain(stored.iter().map(|(user, _)| *user))
            .collect();
        let skipped: BTreeSet<u32> = users
            .iter()
            .copied()
            .filter(|&user| {
                excluded_gaps.contains(&(market, user)) || left.gaps(market, user).is_none()
            })
            .collect();
        excluded += skipped.len();
        gap_keys += users.len() - skipped.len();
        let diffs = diff_gaps(market, left.gap_book(), &stored);
        for diff in diffs.iter().filter(|diff| !skipped.contains(&diff.user)) {
            let key = format!("market {market} user {}", diff.user);
            field(
                "gaps",
                &key,
                "restingGaps",
                &format!("{:?}", diff.mirrored),
                &format!("{:?}", diff.stored),
            );
        }
    }
    compared("gaps", gap_keys);

    // Every market either side's oracle holds, 0 included: the oracle has markets the perps do not. An id
    // neither holds reads as the default on both sides, equal by definition, so it is not counted.
    let held: BTreeSet<u16> = both.iter().flat_map(|s| s.oracle().market_ids()).collect();
    compared("oracle", held.len());
    let last = held.last().copied().unwrap_or(0);
    for diff in diff_oracle(left.oracle(), right.oracle(), last) {
        field(
            "oracle",
            "oracle",
            &diff.what,
            &diff.mirrored,
            &diff.storage,
        );
    }

    summary.excluded_inexact = excluded as u64;
    for diff in &diffs {
        *summary.different.entry(diff.area).or_default() += 1;
    }
    (diffs, summary)
}

/// Arguments of the `diff-snapshots` command.
#[derive(Debug, clap::Args)]
pub struct DiffArgs {
    /// The snapshot of the state the reducer carried.
    pub left: PathBuf,
    /// The snapshot of the fresh import at the same block.
    pub right: PathBuf,
    /// `inexact.jsonl` of the run that produced the left snapshot.
    #[arg(long)]
    pub inexact: Option<PathBuf>,
    /// Where the differences are written, one JSON object per line.
    #[arg(long)]
    pub out: PathBuf,
}

/// Runs the `diff-snapshots` command: writes the differences and prints the summary. `Ok(false)` when
/// anything differs.
pub fn run(args: &DiffArgs) -> eyre::Result<bool> {
    let (left_header, left) = crate::ctx::read_snapshot(&args.left)?;
    let (right_header, right) = crate::ctx::read_snapshot(&args.right)?;
    ensure!(
        (left_header.chain_id, left_header.block) == (right_header.chain_id, right_header.block),
        "the snapshots are of different blocks: {} and {}",
        left_header.block,
        right_header.block
    );
    ensure!(
        left_header.block_hash == right_header.block_hash,
        "the snapshots are of different blocks {}: {} and {}",
        left_header.block,
        left_header.block_hash,
        right_header.block_hash
    );
    let mut rows: Vec<InexactRow> = Vec::new();
    if let Some(path) = &args.inexact {
        let text = std::fs::read_to_string(path)
            .wrap_err_with(|| format!("reading {}", path.display()))?;
        for line in text.lines().filter(|line| !line.trim().is_empty()) {
            rows.push(serde_json::from_str(line).wrap_err("parsing an inexact row")?);
        }
    }
    let pairs: Vec<_> = rows
        .iter()
        .map(|row| (row.market, row.user, row.reason))
        .collect();
    let mut by_reason: BTreeMap<&str, u64> = BTreeMap::new();
    for row in &rows {
        *by_reason.entry(row.reason.name()).or_default() += 1;
    }
    let (diffs, summary) = diff_states(&left, &right, &pairs);
    write_jsonl(&args.out, &diffs)?;
    println!(
        "{}",
        serde_json::to_string_pretty(&serde_json::json!({
            "block": left_header.block,
            "inexact_reports": by_reason,
            "compared": summary.compared,
            "different": summary.different,
            "excluded_inexact": summary.excluded_inexact,
        }))?
    );
    Ok(diffs.is_empty())
}
