//! A mirror over the ring holds what an in-process shard fed the same updates holds: the same units after
//! every block, and the same changes at every commit, the opening set's included.
#![allow(clippy::expect_used, clippy::unwrap_used)]

use rise_feed::{Mirror, Step, Writer, frame::Frame};
use rise_plugin::At;
use risex_risk::{RING_ID, RiskItem, RiskOut, RiskWorker, mirror_worker};
use risex_state::state::State;
use risex_views::{Change, Publisher, Shard, Update};

/// A publisher feeding one in-process shard and a ring, the way the monitor does: each emission once.
struct Harness {
    publisher: Publisher,
    shard: Shard,
    writer: Writer,
    /// The changes the in-process shard made at each commit.
    commits: Vec<(At, Vec<Change>)>,
    /// The users whose records were emitted since the last commit, and for each commit those of it.
    users: Vec<u32>,
    touched: Vec<(At, Vec<u32>)>,
    at: At,
    clock: u64,
}

impl Harness {
    fn emit(&mut self, update: Update) {
        if matches!(update, Update::Commit) {
            self.clock += 1;
            self.writer.push_commit(self.at, self.clock);
        } else {
            match &update {
                Update::Record(record) => {
                    self.writer.push_record(&RiskItem::Record(record.clone()));
                    self.users.push(record.user);
                }
                Update::Market(row) => {
                    self.writer.push_record(&RiskItem::Market(*row));
                }
                Update::Suspect(at) => {
                    self.writer.push(&Frame::<RiskItem>::Suspect(*at));
                }
                Update::Settled => {
                    self.writer.push(&Frame::<RiskItem>::Settled);
                }
                Update::Reset => {
                    self.writer.push(&Frame::<RiskItem>::Reset);
                }
                Update::Commit => unreachable!("a commit is written above"),
            }
        }
        let mut changes = Vec::new();
        self.shard.apply(update.clone(), &mut changes);
        if matches!(update, Update::Commit) {
            self.commits.push((self.at, changes));
            self.touched
                .push((self.at, std::mem::take(&mut self.users)));
        }
    }
}

/// What the mirror made of the ring, to compare with the harness.
fn drain(
    mirror: &mut Mirror<RiskWorker>,
    commits: &mut Vec<(At, Vec<Change>)>,
    touched: &mut Vec<(At, Vec<u32>)>,
) -> usize {
    let (mut applied, mut users) = (0, Vec::new());
    loop {
        match mirror
            .step_seen(|item| users.extend(item.user()))
            .expect("a healthy ring")
        {
            Step::Idle => return applied,
            Step::Applied => applied += 1,
            Step::Committed { at, wall_ns, out } => {
                assert!(wall_ns > 0);
                let changes = out.iter().filter_map(|row| match row {
                    RiskOut::Change { change, .. } => Some(*change),
                    RiskOut::Unit { .. } => None,
                });
                commits.push((at, changes.collect()));
                touched.push((at, std::mem::take(&mut users)));
                applied += 1;
            }
        }
    }
}

fn start(state: &mut State, path: &std::path::Path) -> Harness {
    state.report_touched(true);
    state.take_touched();
    Harness {
        publisher: Publisher::new(1),
        shard: Shard::new(),
        writer: Writer::create(path, 4 << 20, RING_ID).unwrap(),
        commits: Vec::new(),
        users: Vec::new(),
        touched: Vec::new(),
        at: At { block: 0, tx: 0 },
        clock: 0,
    }
}

/// Publishes the opening set and `blocks` blocks of the fixture, with the marks of every market pushed to a
/// percentage of their start before the opening set (`opening`) and after every tenth block (`pushes`), so
/// that units cross the line in both directions; the mirror is compared after every block. Returns how many
/// changes the commits had in all.
fn run(blocks: usize, opening: u64, pushes: &[u64]) -> usize {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("updates.ring");
    let (mut state, all) = risex_testkit::replay_fixture(100);
    let ids: Vec<u16> = state.markets().map(|(id, _)| id).collect();
    for &id in &ids {
        risex_testkit::scale_mark(&mut state, id, opening, 100);
    }
    let mut percent = opening;
    let mut harness = start(&mut state, &path);
    let mut mirror = Mirror::open(&path, RING_ID, mirror_worker(false)).unwrap();
    // Publishes the opening set.
    let mut publisher = std::mem::replace(&mut harness.publisher, Publisher::new(1));
    publisher.start(&state, &mut |_, update| harness.emit(update));
    harness.publisher = publisher;

    let (mut seen, mut users) = (Vec::new(), Vec::new());
    drain(&mut mirror, &mut seen, &mut users);
    assert_eq!(
        seen, harness.commits,
        "the opening set and its commit, with the changes a fresh shard makes"
    );
    assert_eq!(mirror.worker().shard().units(), harness.shard.units());
    let opening_changes = harness.commits[0].1.len();
    if opening < 100 {
        assert!(
            opening_changes > 0,
            "marks at {opening} %: the opening commit reports every unhealthy unit"
        );
    }

    let mut pushed = 0;
    for (b, block) in all.iter().take(blocks).enumerate() {
        state.begin_block(block.timestamp);
        let mut publisher = std::mem::replace(&mut harness.publisher, Publisher::new(1));
        if block.txs.is_empty() {
            harness.at = At {
                block: block.number,
                tx: 0,
            };
            publisher.time_moved(&state, &mut |_, update| harness.emit(update));
        }
        for (t, tx) in block.txs.iter().enumerate() {
            let report = state.apply_tx(&tx.logs);
            state.opened_markets();
            state.take_inexact();
            harness.at = At {
                block: block.number,
                tx: t as u32,
            };
            publisher.after_tx(
                &mut state,
                !report.is_clean(),
                harness.at,
                &mut |_, update| {
                    harness.emit(update);
                },
            );
        }
        publisher.sealed(block.number);
        if b % 10 == 9 && pushed < pushes.len() {
            for &id in &ids {
                risex_testkit::scale_mark(&mut state, id, pushes[pushed], percent);
            }
            percent = pushes[pushed];
            pushed += 1;
            harness.at = At {
                block: block.number,
                tx: u32::MAX,
            };
            publisher.after_tx(&mut state, false, harness.at, &mut |_, update| {
                harness.emit(update)
            });
        }
        harness.publisher = publisher;
        drain(&mut mirror, &mut seen, &mut users);
        assert_eq!(
            mirror.worker().shard().units(),
            harness.shard.units(),
            "block {}",
            block.number
        );
    }
    assert_eq!(seen, harness.commits, "the changes of every commit");
    assert_eq!(
        users, harness.touched,
        "the users whose records each commit carried"
    );
    assert!(users.iter().any(|(_, users)| !users.is_empty()));
    for user in 0..2000u32 {
        assert_eq!(
            mirror.worker().shard().record(user),
            harness.shard.record(user),
            "record {user}"
        );
    }
    harness
        .commits
        .iter()
        .map(|(_, changes)| changes.len())
        .sum()
}

#[test]
fn a_mirror_equals_the_in_process_shard_after_every_block() {
    let changes = run(40, 100, &[90, 70, 50, 100]);
    assert!(
        changes > 0,
        "the marks were pushed down and up: units changed"
    );
}

#[test]
fn an_opening_set_of_marks_that_are_already_low_reports_every_unhealthy_unit() {
    run(5, 60, &[]);
}
