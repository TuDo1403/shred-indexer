//! A model of the ring's lapping rule (`src/ring.rs`): a ring of 8 or 16 words, frames of 1 to 3 words, one writer
//! and one reader, interleaved at every store of a word and every load of one. The property: whatever the
//! reader returns is a frame the writer wrote whole, at the place the reader was.
//!
//! The model follows the code step by step (the padding filler, the publish after the last store, the two
//! counter loads of the reader), with memory as one array every step sees in order: it checks the rule, not
//! the machine's reordering, which the fences of `src/ring.rs` are for and `tests/ring.rs` runs on real threads.
//!
//! Two variants must fail, and the tests assert that the checker finds them: the reader without its second
//! check of the counter, and a guard of one largest frame in place of two.
#![allow(clippy::expect_used, clippy::unwrap_used)]

use stateright::{Checker, Model, Property};

/// A word of the ring.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Word {
    Empty,
    /// A frame's first word: its number and its length in words.
    Head {
        seq: u8,
        len: u8,
    },
    /// Another word of frame `seq`.
    Body {
        seq: u8,
        i: u8,
    },
    /// The filler: skip `room` words.
    Pad {
        room: u8,
    },
}

#[derive(Clone, PartialEq, Eq, Hash, Debug)]
struct Push {
    /// The stores still to do, then the publish.
    stores: Vec<(u8, Word)>,
    next: usize,
    published: u8,
}

#[derive(Clone, PartialEq, Eq, Hash, Debug)]
enum Phase {
    Idle,
    /// The counter was loaded as `w0`; the header is next.
    Head {
        w0: u8,
    },
    /// The header and some of the words are copied; `need` is how many words the frame has after the header.
    Copy {
        w0: u8,
        head: Word,
        copied: Vec<Word>,
        need: u8,
        sane: bool,
    },
    /// The copy is done; the counter is to be loaded again.
    Check {
        head: Word,
        copied: Vec<Word>,
        sane: bool,
    },
    /// The reader stopped: lapped or malformed.
    Done,
}

#[derive(Clone, PartialEq, Eq, Hash, Debug)]
struct State {
    mem: Vec<Word>,
    written: u8,
    next_seq: u8,
    push: Option<Push>,
    /// The frames the writer began: (first word of the run, length, number).
    frames: Vec<(u8, u8, u8)>,
    position: u8,
    phase: Phase,
    returned: u8,
    /// A frame was returned that was not the writer's, whole.
    torn: bool,
    /// The reader found a header that makes no sense and was not lapped: with an honest writer that means a
    /// word of the ring was overwritten under it and the second check did not see it.
    malformed: bool,
    lapped: bool,
    crossed_filler: bool,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Act {
    /// The writer begins a frame of this many words.
    Begin(u8),
    /// The writer does its next store, or publishes.
    Write,
    /// The reader does its next load.
    Read,
}

struct Ring {
    /// The words of the ring.
    cap: u8,
    /// The lengths of the frames the writer writes, in order, or `None` for any length of 1 to 3 words, 5 frames.
    lens: Option<Vec<u8>>,
    /// The words a push may reach past the counter, which the reader keeps clear of.
    guard: u8,
    /// Whether the reader checks the counter again after the copy.
    second_check: bool,
}

/// The words of the largest frame.
const M: u8 = 3;

impl Ring {
    const fn lapped(&self, position: u8, written: u8) -> bool {
        written - position > self.cap - self.guard
    }
}

impl Model for Ring {
    type State = State;
    type Action = Act;

    fn init_states(&self) -> Vec<State> {
        vec![State {
            mem: vec![Word::Empty; usize::from(self.cap)],
            written: 0,
            next_seq: 0,
            push: None,
            frames: Vec::new(),
            position: 0,
            phase: Phase::Idle,
            returned: 0,
            torn: false,
            malformed: false,
            lapped: false,
            crossed_filler: false,
        }]
    }

    fn actions(&self, state: &State, actions: &mut Vec<Act>) {
        if state.push.is_none() {
            match &self.lens {
                None if state.next_seq < 5 => actions.extend((1..=M).map(Act::Begin)),
                Some(lens) => actions.extend(
                    lens.get(usize::from(state.next_seq))
                        .map(|&len| Act::Begin(len)),
                ),
                None => {}
            }
        }
        if state.push.is_some() {
            actions.push(Act::Write);
        }
        if state.phase != Phase::Done {
            actions.push(Act::Read);
        }
    }

    fn next_state(&self, last: &State, action: Act) -> Option<State> {
        let mut s = last.clone();
        match action {
            Act::Begin(len) => {
                let seq = s.next_seq;
                s.next_seq += 1;
                let at = s.written % self.cap;
                let room = self.cap - at;
                let (start, mut stores) = if len > room {
                    (at, vec![(at, Word::Pad { room })])
                } else {
                    (at, Vec::new())
                };
                let (first, published) = if len > room {
                    (0, s.written + room + len)
                } else {
                    (start, s.written + len)
                };
                stores.push((first, Word::Head { seq, len }));
                stores.extend((1..len).map(|i| (first + i, Word::Body { seq, i })));
                s.frames.push((published - len, len, seq));
                s.push = Some(Push {
                    stores,
                    next: 0,
                    published,
                });
            }
            Act::Write => {
                let push = s.push.as_mut()?;
                if let Some(&(at, word)) = push.stores.get(push.next) {
                    s.mem[usize::from(at)] = word;
                    push.next += 1;
                } else {
                    s.written = push.published;
                    s.push = None;
                }
            }
            Act::Read => self.read(&mut s)?,
        }
        Some(s)
    }

    fn properties(&self) -> Vec<Property<Self>> {
        vec![
            Property::always("whole", |_: &Self, s: &State| !s.torn && !s.malformed),
            Property::sometimes("a frame is returned", |_: &Self, s: &State| s.returned > 0),
            Property::sometimes("two frames are returned", |_: &Self, s: &State| {
                s.returned > 1
            }),
            Property::sometimes("the reader is lapped", |_: &Self, s: &State| s.lapped),
            Property::sometimes("a filler is crossed", |_: &Self, s: &State| {
                s.crossed_filler
            }),
        ]
    }
}

impl Ring {
    /// The reader's next load. `None` when it has nothing to do (the counter has not moved).
    fn read(&self, s: &mut State) -> Option<()> {
        let at = s.position % self.cap;
        match std::mem::replace(&mut s.phase, Phase::Done) {
            Phase::Idle => {
                let w0 = s.written;
                if w0 == s.position {
                    s.phase = Phase::Idle;
                    return None;
                }
                if self.lapped(s.position, w0) {
                    s.lapped = true;
                } else {
                    s.phase = Phase::Head { w0 };
                }
            }
            Phase::Head { w0 } => {
                let head = s.mem[usize::from(at)];
                let (len, filler) = match head {
                    Word::Head { len, .. } => (len, false),
                    Word::Pad { room } => (room, true),
                    _ => (0, false),
                };
                let sane = (1..=M).contains(&len) && at + len <= self.cap && s.position + len <= w0;
                s.phase = if sane && !filler && len > 1 {
                    Phase::Copy {
                        w0,
                        head,
                        copied: Vec::new(),
                        need: len - 1,
                        sane,
                    }
                } else {
                    Phase::Check {
                        head,
                        copied: Vec::new(),
                        sane,
                    }
                };
            }
            Phase::Copy {
                w0,
                head,
                mut copied,
                need,
                sane,
            } => {
                copied.push(s.mem[usize::from(at) + 1 + copied.len()]);
                s.phase = if copied.len() == usize::from(need) {
                    Phase::Check { head, copied, sane }
                } else {
                    Phase::Copy {
                        w0,
                        head,
                        copied,
                        need,
                        sane,
                    }
                };
            }
            Phase::Check { head, copied, sane } => {
                let w1 = s.written;
                if self.second_check && self.lapped(s.position, w1) {
                    s.lapped = true;
                    return Some(());
                }
                if !sane {
                    s.malformed = true;
                    return Some(());
                }
                match head {
                    Word::Pad { room } => {
                        s.position += room;
                        s.crossed_filler = true;
                        // The same counter as the header was read under: the loop goes on from there.
                        s.phase = Phase::Head {
                            w0: w1.max(s.position),
                        };
                    }
                    Word::Head { seq, len } => {
                        let whole = s.frames.iter().any(|&(start, flen, fseq)| {
                            start == s.position
                                && flen == len
                                && fseq == seq
                                && copied.iter().enumerate().all(|(i, w)| {
                                    *w == Word::Body {
                                        seq,
                                        i: i as u8 + 1,
                                    }
                                })
                        });
                        s.torn |= !whole;
                        s.position += len;
                        s.returned += 1;
                        s.phase = Phase::Idle;
                    }
                    _ => unreachable!("a header that is sane is a head or a filler"),
                }
            }
            Phase::Done => return None,
        }
        Some(())
    }
}

fn check(ring: Ring) -> impl Checker<Ring> {
    ring.checker().spawn_bfs().join()
}

fn ring(cap: u8, lens: Option<&[u8]>, guard: u8, second_check: bool) -> Ring {
    Ring {
        cap,
        lens: lens.map(<[u8]>::to_vec),
        guard,
        second_check,
    }
}

/// Frame lengths that go round a ring of 16 words with a filler in it, and some that do not.
const PATTERNS: [&[u8]; 4] = [
    &[3, 3, 3, 3, 3, 3, 3, 3],
    &[1, 3, 2, 3, 3, 3, 2, 3, 3],
    &[2, 3, 3, 3, 3, 3, 3, 3],
    // The counter is at word 15 and the reader at word 2 when a frame of 3 pads one word and lands on words 0 to 2.
    &[2, 3, 3, 3, 3, 1, 3, 3],
];

/// With 8 words and a guard of 6 a reader is never within reach of a filler (it may be 2 words behind and a
/// push that pads advances 3 or more): the rule holds, and says so by never crossing one. 16 words can.
#[test]
fn the_rule_holds_in_every_interleaving_of_a_ring_of_8_words() {
    let checker = check(ring(8, None, 2 * M, true));
    println!(
        "8 words, any lengths: {} states, depth {}",
        checker.unique_state_count(),
        checker.max_depth()
    );
    assert!(checker.discovery("whole").is_none());
    for name in [
        "a frame is returned",
        "two frames are returned",
        "the reader is lapped",
    ] {
        assert!(checker.discovery(name).is_some(), "{name}");
    }
}

#[test]
fn the_rule_holds_in_every_interleaving_of_a_ring_of_16_words() {
    let mut crossed = false;
    for lens in PATTERNS {
        let checker = check(ring(16, Some(lens), 2 * M, true));
        println!(
            "16 words, lengths {lens:?}: {} states, depth {}",
            checker.unique_state_count(),
            checker.max_depth()
        );
        assert!(checker.discovery("whole").is_none(), "{lens:?}");
        assert!(
            checker.discovery("a frame is returned").is_some(),
            "{lens:?}"
        );
        crossed |= checker.discovery("a filler is crossed").is_some();
    }
    // The coverage: some pattern has the reader cross a filler and still return what comes after it.
    assert!(crossed, "no pattern crossed a filler");
}

#[test]
fn without_the_second_check_a_torn_frame_is_returned() {
    let checker = check(ring(8, None, 2 * M, false));
    let found = checker.discovery("whole");
    assert!(
        found.is_some(),
        "the checker must find the interleaving that tears a frame (8 words)"
    );
    println!(
        "8 words without the second check: {} steps to a torn frame",
        found.unwrap().into_actions().len()
    );
    let checker = check(ring(16, Some(PATTERNS[0]), 2 * M, false));
    assert!(checker.discovery("whole").is_some(), "and in 16 words");
}

#[test]
fn a_guard_of_one_frame_is_not_enough_for_a_push_that_pads() {
    let checker = check(ring(16, Some(PATTERNS[3]), M, true));
    assert!(
        checker.discovery("whole").is_some(),
        "a push reaches up to a filler and a frame past the counter: one frame of guard is short"
    );
}
