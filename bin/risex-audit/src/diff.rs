//! Differences between what the reducer carried and what the chain holds: gaps, oracle, order book.

use std::collections::{BTreeMap, BTreeSet};

use risex_state::{
    book::Book,
    gaps::{GapBook, Gaps},
    ids::RestingOrderId,
    oracle::Oracle,
};
use serde::Serialize;

/// One account whose mirrored resting gaps differ from storage, as `(bid, ask)`.
#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct GapDiff {
    /// The market.
    pub market: u16,
    /// The account.
    pub user: u32,
    /// The mirror's gaps.
    pub mirrored: (u128, u128),
    /// The gaps in storage; zero when storage holds none.
    pub stored: (u128, u128),
}

/// The accounts of one market whose mirrored gaps differ from `stored`, the market's non-zero gaps in
/// storage. An account whose gaps the mirror reports as unknown is not a difference: it was reported when
/// it became unknown.
pub fn diff_gaps(market: u16, mirrored: &GapBook, stored: &[(u32, Gaps)]) -> Vec<GapDiff> {
    let stored: BTreeMap<u32, Gaps> = stored.iter().copied().collect();
    let users: BTreeSet<u32> = mirrored
        .entries()
        .filter(|((m, _), _)| *m == market)
        .map(|((_, user), _)| user)
        .chain(stored.keys().copied())
        .collect();
    users
        .into_iter()
        .filter_map(|user| {
            let held = mirrored.get(market, user)?;
            let in_storage = stored.get(&user).copied().unwrap_or_default();
            (held != in_storage).then_some(GapDiff {
                market,
                user,
                mirrored: (held.bid, held.ask),
                stored: (in_storage.bid, in_storage.ask),
            })
        })
        .collect()
}

/// One part of the mirrored oracle that differs from the oracle imported from storage.
#[derive(Debug, Serialize)]
pub(crate) struct OracleDiff {
    /// `market 3` or `feed 0x…`.
    pub(crate) what: String,
    pub(crate) mirrored: String,
    pub(crate) storage: String,
}

/// Field differences between the mirrored oracle and the imported one, for markets `0..=markets` (a mirror
/// takes any id an event names, 0 too) and the feeds storage binds them to, and the markets one side has
/// seeded and the other has not.
pub(crate) fn diff_oracle(mirrored: &Oracle, imported: &Oracle, markets: u16) -> Vec<OracleDiff> {
    let mut out = Vec::new();
    let mut feeds = BTreeSet::new();
    for market in 0..=markets {
        let of = |oracle: &Oracle| oracle.market(market).copied().unwrap_or_default();
        let (a, b) = (of(mirrored), of(imported));
        if a != b {
            out.push(OracleDiff {
                what: format!("market {market}"),
                mirrored: format!("{a:?}"),
                storage: format!("{b:?}"),
            });
        }
        // Whether a market has a mark live depends on it, not on a field: equal values that the mirror never
        // saw seeded give no mark where the import's give one.
        let (seeded_a, seeded_b) = (mirrored.is_seeded(market), imported.is_seeded(market));
        if seeded_a != seeded_b {
            out.push(OracleDiff {
                what: format!("market {market} seeded"),
                mirrored: seeded_a.to_string(),
                storage: seeded_b.to_string(),
            });
        }
        feeds.extend([b.index_feed, b.mark_feed].into_iter().flatten());
    }
    for id in feeds {
        let (a, b) = (mirrored.feed(&id), imported.feed(&id));
        if a != b {
            out.push(OracleDiff {
                what: format!("feed {id}"),
                mirrored: format!("{a:?}"),
                storage: format!("{b:?}"),
            });
        }
    }
    out
}

/// One field on which a mirrored book and the book imported from storage disagree.
#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct BookDiff {
    /// The market.
    pub market: u16,
    /// The level, or the order's level. 0 for a field of the book itself.
    pub tick: u32,
    /// What inside the level the field belongs to: an order id, `entry 3`, `segment 12`. `None` for a field
    /// of the level or the book.
    pub order: Option<String>,
    /// The field, by its storage name.
    pub field: &'static str,
    /// The mirror's value.
    pub mirrored: String,
    /// The value in storage.
    pub storage: String,
}

/// Field-by-field differences of two books of one market; empty when equal. The book's own fields come
/// first, then the levels by tick, then the orders by id.
#[expect(
    clippy::too_many_lines,
    reason = "long before the limit was set; splitting it is left for a later change (docs/audit/2026-11-refactor.md)"
)]
pub fn diff_books(market: u16, mirrored: &Book, imported: &Book) -> Vec<BookDiff> {
    let mut out = Vec::new();
    let mut field = |tick, order: Option<String>, field, mirrored: String, storage: String| {
        if mirrored != storage {
            out.push(BookDiff {
                market,
                tick,
                order,
                field,
                mirrored,
                storage,
            });
        }
    };
    let presence = |held: bool| if held { "present" } else { "absent" }.to_owned();
    macro_rules! same {
        ($tick:expr, $order:expr, $name:expr, $a:expr, $b:expr) => {
            field($tick, $order, $name, $a.to_string(), $b.to_string())
        };
    }

    same!(
        0,
        None,
        "config.stepSize",
        mirrored.step_size(),
        imported.step_size()
    );
    same!(
        0,
        None,
        "config.stepPrice",
        mirrored.step_price(),
        imported.step_price()
    );
    same!(
        0,
        None,
        "nextMatchSeq",
        mirrored.next_match_seq(),
        imported.next_match_seq()
    );

    let ticks: BTreeSet<u32> = mirrored
        .levels()
        .chain(imported.levels())
        .map(|(tick, _)| tick)
        .collect();
    for tick in ticks {
        let (Some(a), Some(b)) = (mirrored.level(tick), imported.level(tick)) else {
            let held = |book: &Book| presence(book.level(tick).is_some());
            field(tick, None, "level", held(mirrored), held(imported));
            continue;
        };
        same!(
            tick,
            None,
            "orderIds.length",
            a.entries.len(),
            b.entries.len()
        );
        for (index, (x, y)) in a.entries.iter().zip(&b.entries).enumerate() {
            let entry = Some(format!("entry {index}"));
            field(
                tick,
                entry,
                "orderIds",
                format!("{x:#x}"),
                format!("{y:#x}"),
            );
        }
        same!(tick, None, "totalClaimableSteps", a.claimable, b.claimable);
        same!(tick, None, "totalSettledSteps", a.settled, b.settled);
        same!(tick, None, "segmentHead", a.segment_head, b.segment_head);
        let tail = |level: &risex_state::book::Level| {
            u64::from(level.segment_head) + level.segments.len() as u64
        };
        same!(tick, None, "segmentTail", tail(a), tail(b));
        same!(
            tick,
            None,
            "segmentOffset",
            a.segment_offset,
            b.segment_offset
        );
        for (n, (x, y)) in a.segments.iter().zip(&b.segments).enumerate() {
            let segment = || Some(format!("segment {}", u64::from(a.segment_head) + n as u64));
            same!(
                tick,
                segment(),
                "segment.sizeSteps",
                x.size_steps,
                y.size_steps
            );
            same!(
                tick,
                segment(),
                "segment.matchSeq",
                x.match_seq,
                y.match_seq
            );
            same!(
                tick,
                segment(),
                "segment.fundingSnapshotX128",
                x.funding,
                y.funding
            );
            field(
                tick,
                segment(),
                "segment.takerFeeBps",
                format!("{:?}", x.taker_fee_ppm),
                format!("{:?}", y.taker_fee_ppm),
            );
        }
    }

    let ids: BTreeSet<u64> = mirrored
        .orders()
        .chain(imported.orders())
        .map(|(id, _)| id.0)
        .collect();
    for id in ids {
        let name = || Some(format!("{id:#x}"));
        let (a, b) = (
            mirrored.order(RestingOrderId(id)),
            imported.order(RestingOrderId(id)),
        );
        let (Some(x), Some(y)) = (a, b) else {
            let tick = a.or(b).map_or(0, |order| order.tick);
            field(
                tick,
                name(),
                "order",
                presence(a.is_some()),
                presence(b.is_some()),
            );
            continue;
        };
        same!(x.tick, name(), "sizeSteps", x.size_steps, y.size_steps);
        same!(
            x.tick,
            name(),
            "filledSteps",
            x.filled_steps,
            y.filled_steps
        );
        same!(x.tick, name(), "claimedSteps", x.claimed, y.claimed);
        same!(x.tick, name(), "feeBps", x.fee_ppm, y.fee_ppm);
        same!(x.tick, name(), "tick", x.tick, y.tick);
        same!(x.tick, name(), "seqId", x.seq_id, y.seq_id);
        same!(x.tick, name(), "reduceOnly", x.reduce_only, y.reduce_only);
    }
    out
}
