//! A model of how a reader takes an entry of the block index while the writer overwrites it (`src/ring.rs`,
//! "The block index"): one slot, which holds entry 1 and is overwritten by entries 2 and 3, one reader, the
//! two interleaved at every store of a word and every load of one. Entry `n` is the block word `n`, the position
//! `10 n` and the doubt `100 n`, so a mix of two entries is visible. The property: an entry the reader takes is
//! whole.
//!
//! The model follows the code step by step (the block word is stored as busy first, the position and the doubt
//! next, the block word last; the reader reads the block word, the two others, and the block word again) with
//! memory as one array every step sees in order: it checks the rule, not the machine's reordering, which the
//! fences of `src/ring.rs` are for.
//!
//! Two variants must fail, and the tests assert that the checker finds them: the reader without its second read
//! of the block word, and a writer that does not store busy first.
#![allow(clippy::expect_used, clippy::unwrap_used)]

use stateright::{Checker, Model, Property};

const BUSY: u16 = u16::MAX;

#[derive(Clone, PartialEq, Eq, Hash, Debug)]
struct State {
    /// The slot: block word, position, doubt.
    slot: [u16; 3],
    /// The entry the writer is on (2 and 3 overwrite), and the step of it: 0 busy, 1 position, 2 doubt, 3 block.
    entry: u16,
    step: u16,
    /// What the reader loaded: the block word, the position, the doubt; how many loads it did.
    seen: [u16; 3],
    loads: u16,
    /// What the reader took, if it did.
    taken: Option<[u16; 3]>,
}

struct Index {
    /// Whether the reader reads the block word again before taking the entry.
    second_read: bool,
    /// Whether the writer stores busy in the block word before the rest.
    busy_first: bool,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Act {
    Write,
    Read,
}

impl Index {
    /// The loads the reader does: block, position, doubt and, with the second read, block again.
    const fn loads(&self) -> u16 {
        if self.second_read { 4 } else { 3 }
    }
}

impl Model for Index {
    type State = State;
    type Action = Act;

    fn init_states(&self) -> Vec<State> {
        vec![State {
            slot: [1, 10, 100],
            entry: 2,
            step: 0,
            seen: [0; 3],
            loads: 0,
            taken: None,
        }]
    }

    fn actions(&self, state: &State, actions: &mut Vec<Act>) {
        if state.entry <= 3 {
            actions.push(Act::Write);
        }
        if state.taken.is_none() && state.loads != u16::MAX {
            actions.push(Act::Read);
        }
    }

    fn next_state(&self, last: &State, action: Act) -> Option<State> {
        let mut state = last.clone();
        match action {
            Act::Write => {
                let n = state.entry;
                // Without the busy store the writer's first step is the position's.
                let step = if self.busy_first {
                    state.step
                } else {
                    state.step + 1
                };
                match step {
                    0 => state.slot[0] = BUSY,
                    1 => state.slot[1] = 10 * n,
                    2 => state.slot[2] = 100 * n,
                    _ => state.slot[0] = n,
                }
                if step == 3 {
                    state.entry += 1;
                    state.step = 0;
                } else {
                    state.step += 1;
                }
            }
            Act::Read => {
                match state.loads {
                    0 => state.seen[0] = state.slot[0],
                    1 => state.seen[1] = state.slot[1],
                    2 => state.seen[2] = state.slot[2],
                    _ => {}
                }
                state.loads += 1;
                if state.loads == self.loads() {
                    let again = if self.second_read {
                        state.slot[0]
                    } else {
                        state.seen[0]
                    };
                    // The code's rule: the block word read twice is the same and is not busy.
                    if state.seen[0] == again && again != BUSY {
                        state.taken = Some(state.seen);
                    } else {
                        // Torn: the reader looks again (a new pass is a new model run, not this one).
                        state.loads = u16::MAX;
                    }
                }
            }
        }
        Some(state)
    }

    fn properties(&self) -> Vec<Property<Self>> {
        vec![
            Property::always("whole", |_: &Self, s: &State| {
                s.taken.is_none_or(|[block, position, doubt]| {
                    position == 10 * block && doubt == 100 * block
                })
            }),
            Property::sometimes("an entry is taken", |_: &Self, s: &State| s.taken.is_some()),
            Property::sometimes("a torn read is refused", |_: &Self, s: &State| {
                s.loads == u16::MAX
            }),
        ]
    }
}

fn check(index: Index) -> impl Checker<Index> {
    index.checker().spawn_bfs().join()
}

#[test]
fn an_entry_taken_is_whole_in_every_interleaving() {
    let checker = check(Index {
        second_read: true,
        busy_first: true,
    });
    println!(
        "{} states, depth {}",
        checker.unique_state_count(),
        checker.max_depth()
    );
    assert!(checker.discovery("whole").is_none());
    assert!(checker.discovery("an entry is taken").is_some());
    assert!(checker.discovery("a torn read is refused").is_some());
}

#[test]
fn without_the_second_read_a_torn_entry_is_taken() {
    let checker = check(Index {
        second_read: false,
        busy_first: true,
    });
    assert!(
        checker.discovery("whole").is_some(),
        "the checker must find the interleaving that mixes two entries"
    );
}

#[test]
fn without_busy_first_a_torn_entry_is_taken() {
    let checker = check(Index {
        second_read: true,
        busy_first: false,
    });
    assert!(
        checker.discovery("whole").is_some(),
        "the checker must find the interleaving that mixes two entries"
    );
}
