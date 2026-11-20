//! The ring: what a reader gets back from a writer, the wrap at every place, every way a reader is refused,
//! and a writer at full speed against readers of several speeds.
#![allow(clippy::expect_used, clippy::unwrap_used)]

use alloy::primitives::{Address, I256, U256};
use risex_feed::{
    Pushed, ReadError, Reader, Writer,
    frame::{Frame, MAX_FRAME, MAX_LEGS},
};
use risex_state::position::MarginMode;
use risex_views::{At, Leg, MarketRow, RiskRecord, Unknown, Update};
use std::{
    fs::OpenOptions,
    io::{Seek, SeekFrom, Write},
    path::PathBuf,
    sync::{
        Arc, Barrier,
        atomic::{
            AtomicBool,
            Ordering::{Acquire, Release},
        },
    },
    thread,
    time::{Duration, Instant},
};

/// The smallest ring, in bytes (the writer rounds up to it).
const SMALL: u64 = 4 * MAX_FRAME as u64;
/// Words of the smallest ring, and the words a frame may be ahead of the counter twice over (`ring.rs`).
const CAP: u64 = SMALL.next_power_of_two() / 8;
const GUARD: u64 = 2 * (MAX_FRAME as u64 / 8);

fn dir() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("updates.ring");
    (dir, path)
}

const fn commit(n: u64) -> Frame {
    Frame::Commit {
        at: At {
            block: n,
            tx: (n % 7) as u32,
        },
        wall_ns: n.wrapping_mul(0x9E37_79B9_7F4A_7C15),
    }
}

fn market(n: u64) -> Frame {
    Frame::Update(Update::Market(MarketRow {
        market: (n % 50) as u16,
        mark: Some(U256::from(n)),
        accumulated_funding: n as i128,
        maintenance_margin_factor: U256::from(n + 1),
        has_book: n.is_multiple_of(2),
    }))
}

fn record(user: u32, legs: usize) -> Frame {
    Frame::Update(Update::Record(RiskRecord {
        user,
        address: Address::repeat_byte(user as u8),
        active: true,
        stored: Some(I256::try_from(i64::from(user)).unwrap()),
        legs: vec![
            Leg {
                market: 1,
                margin_mode: MarginMode::Cross,
                input: Err(Unknown::NoBook),
            };
            legs
        ],
    }))
}

/// One word: a header only.
const fn one_word() -> Frame {
    Frame::Update(Update::Settled)
}

fn push(writer: &mut Writer, frame: &Frame) {
    assert!(matches!(writer.push(frame), Pushed::Written));
}

fn next(reader: &mut Reader) -> Option<Frame> {
    reader.next(&mut Vec::new()).expect("a frame or idle")
}

#[test]
fn what_is_written_is_read_back_in_order() {
    let (_dir, path) = dir();
    let mut writer = Writer::create(&path, SMALL).unwrap();
    let mut reader = Reader::open(&path).unwrap();
    assert_eq!(next(&mut reader), None, "opened before any write");
    let frames: Vec<Frame> = (0..200)
        .map(|n| match n % 4 {
            0 => commit(n),
            1 => market(n),
            2 => record(n as u32, (n % 5) as usize),
            _ => one_word(),
        })
        .collect();
    for frame in &frames {
        push(&mut writer, frame);
    }
    let mut scratch = Vec::new();
    for frame in &frames {
        assert_eq!(reader.next(&mut scratch).unwrap().as_ref(), Some(frame));
    }
    assert_eq!(next(&mut reader), None, "caught up");
    push(&mut writer, &commit(7));
    assert_eq!(next(&mut reader), Some(commit(7)));
}

/// Pushes one-word frames, read as they come, until `room` words are left before the end of the ring.
fn fill_to(room: u64, writer: &mut Writer, reader: &mut Reader, scratch: &mut Vec<u8>) {
    while CAP - writer.written_words() % CAP != room {
        push(writer, &one_word());
        assert_eq!(reader.next(scratch).unwrap(), Some(one_word()));
    }
}

/// Every frame kind lands on every place near the end of the ring, so that it is padded out or fits exactly
/// or fits with room to spare, and the reader gets each frame whole and in order, keeping up.
#[test]
fn a_wrap_at_every_offset() {
    let (_dir, path) = dir();
    let mut writer = Writer::create(&path, SMALL).unwrap();
    let mut reader = Reader::open(&path).unwrap();
    let mut scratch = Vec::new();
    // Frames of 1, 3, 4, 9, 12 and 38 words.
    let tests = [
        one_word(),
        Frame::Update(Update::Suspect(At { block: 1, tx: 2 })),
        commit(5),
        record(3, 0),
        market(9),
        record(4, 1),
    ];
    let sizes = [1u64, 3, 4, 9, 12, 38];
    let (mut padded, mut exact) = (0, 0);
    for room in 1..=80u64 {
        for (frame, &words) in tests.iter().zip(&sizes) {
            fill_to(room, &mut writer, &mut reader, &mut scratch);
            let before = writer.written_words();
            push(&mut writer, frame);
            // A frame that does not fit is preceded by a filler over the words left.
            let advance = writer.written_words() - before;
            assert_eq!(advance, if words > room { room + words } else { words });
            padded += u64::from(words > room);
            exact += u64::from(words == room);
            assert_eq!(
                reader.next(&mut scratch).unwrap().as_ref(),
                Some(frame),
                "room {room}, {words} words"
            );
            assert_eq!(reader.next(&mut scratch).unwrap(), None);
        }
    }
    // Every pair of (room, frame) was a padded one when the frame is longer, and each frame fitted exactly once.
    assert_eq!((padded, exact), (sizes.iter().map(|w| w - 1).sum(), 6));
}

#[test]
fn too_late_once_the_opening_frames_may_be_overwritten() {
    let (_dir, path) = dir();
    let mut writer = Writer::create(&path, SMALL).unwrap();
    while writer.written_words() < CAP - GUARD {
        push(&mut writer, &one_word());
    }
    assert_eq!(writer.written_words(), CAP - GUARD);
    let mut early = Reader::open(&path).expect("the frames are all still there");
    push(&mut writer, &one_word());
    assert!(matches!(Reader::open(&path), Err(ReadError::TooLate)));
    // The reader that attached in time is lapped now, by one word.
    assert!(matches!(
        early.next(&mut Vec::new()),
        Err(ReadError::Lapped { at: 0, written }) if written == CAP - GUARD + 1
    ));
}

#[test]
fn a_reader_that_keeps_within_the_guard_is_not_lapped_and_one_word_beyond_is() {
    let (_dir, path) = dir();
    let mut writer = Writer::create(&path, SMALL).unwrap();
    let mut reader = Reader::open(&path).unwrap();
    let mut scratch = Vec::new();
    for _ in 0..3 * CAP {
        push(&mut writer, &one_word());
        assert_eq!(reader.next(&mut scratch).unwrap(), Some(one_word()));
    }
    // Now a gap of exactly the most the rule allows.
    for _ in 0..CAP - GUARD {
        push(&mut writer, &one_word());
    }
    assert_eq!(reader.next(&mut scratch).unwrap(), Some(one_word()));
    for _ in 0..2 {
        push(&mut writer, &one_word());
    }
    assert!(matches!(
        reader.next(&mut scratch),
        Err(ReadError::Lapped { .. })
    ));
    // And it stays lapped: no guessing where to go on.
    assert!(matches!(
        reader.next(&mut scratch),
        Err(ReadError::Lapped { .. })
    ));
}

#[test]
fn a_new_run_in_the_same_file_has_a_new_id_and_an_old_reader_stops() {
    let (_dir, path) = dir();
    let mut writer = Writer::create(&path, SMALL).unwrap();
    let mut idle = Reader::open(&path).unwrap();
    let mut reading = Reader::open(&path).unwrap();
    for n in 0..10 {
        push(&mut writer, &commit(n));
    }
    assert_eq!(next(&mut reading), Some(commit(0)));
    let first = writer.run_id();
    assert_eq!(reading.run_id(), first);
    drop(writer);

    let mut again = Writer::create(&path, SMALL).unwrap();
    assert_ne!(again.run_id(), first);
    assert_eq!(again.written_words(), 0);
    // Nothing written yet: the reader that read cannot tell the file is new from its counter going back.
    assert!(matches!(
        reading.next(&mut Vec::new()),
        Err(ReadError::OtherRun)
    ));
    push(&mut again, &commit(99));
    assert!(matches!(
        idle.next(&mut Vec::new()),
        Err(ReadError::OtherRun)
    ));
    let mut fresh = Reader::open(&path).unwrap();
    assert_eq!(next(&mut fresh), Some(commit(99)));
    assert_eq!(fresh.run_id(), again.run_id());
}

#[test]
fn a_file_of_another_size_is_replaced_and_its_readers_are_told_not_left_waiting() {
    let (_dir, path) = dir();
    let mut writer = Writer::create(&path, SMALL).unwrap();
    let mut reader = Reader::open(&path).unwrap();
    let mut idle = Reader::open(&path).unwrap();
    push(&mut writer, &commit(1));
    let mut bigger = Writer::create(&path, 4 * SMALL).unwrap();
    push(&mut bigger, &commit(2));
    // The old readers still map the old, whole file (nothing faults), and the old run is retired in it: a
    // reader that had read, and one that had not, are both told, instead of waiting for frames that never come.
    assert!(matches!(
        reader.next(&mut Vec::new()),
        Err(ReadError::OtherRun)
    ));
    assert!(matches!(
        idle.next(&mut Vec::new()),
        Err(ReadError::OtherRun)
    ));
    assert_eq!(next(&mut Reader::open(&path).unwrap()), Some(commit(2)));
}

/// The ring is allocated whole at the start: a ring on a full memory file system is an error then, not a bus
/// error in the run hours later, and the pending thread never takes the first touch of a page.
#[test]
fn a_ring_is_allocated_whole_at_create() {
    use std::os::unix::fs::MetadataExt;
    let (_dir, path) = dir();
    let writer = Writer::create(&path, SMALL).unwrap();
    let meta = std::fs::metadata(&path).unwrap();
    assert!(
        meta.blocks() * 512 >= meta.len(),
        "{} blocks for {} bytes",
        meta.blocks(),
        meta.len()
    );
    drop(writer);
}

/// `--feed` given a file that is not a ring (a snapshot, by a slip) leaves it alone, whatever its size.
#[test]
fn a_file_that_is_not_a_ring_is_never_replaced() {
    let (_dir, path) = dir();
    std::fs::write(&path, b"a state snapshot, not a ring").unwrap();
    assert!(Writer::create(&path, SMALL).is_err());
    assert_eq!(
        std::fs::read(&path).unwrap(),
        b"a state snapshot, not a ring"
    );
    // The same size: a ring-sized file that is not a ring.
    let writer = Writer::create(&path.with_extension("size"), SMALL).unwrap();
    let len = std::fs::metadata(path.with_extension("size"))
        .unwrap()
        .len();
    drop(writer);
    std::fs::write(&path, vec![7u8; len as usize]).unwrap();
    assert!(Writer::create(&path, SMALL).is_err());
    assert!(std::fs::read(&path).unwrap().iter().all(|&b| b == 7));
    // An empty file (a placeholder) and a missing one are fine.
    std::fs::write(&path, b"").unwrap();
    assert!(Writer::create(&path, SMALL).is_ok());
}

fn header_of(path: &PathBuf) -> Vec<u8> {
    std::fs::read(path).unwrap()[..128].to_vec()
}

#[test]
fn a_file_that_is_not_a_ring_of_this_version_is_refused() {
    let (_dir, path) = dir();
    let writer = Writer::create(&path, SMALL).unwrap();
    drop(writer);
    let patch = |at: u64, bytes: &[u8]| {
        let mut file = OpenOptions::new().write(true).open(&path).unwrap();
        file.seek(SeekFrom::Start(at)).unwrap();
        file.write_all(bytes).unwrap();
    };
    let good = header_of(&path);
    assert_eq!(&good[..8], b"RISEFEED");
    patch(0, b"RISEFEEX");
    assert!(matches!(Reader::open(&path), Err(ReadError::Unsupported)));
    patch(0, b"RISEFEED");
    patch(8, &3u64.to_le_bytes());
    assert!(matches!(Reader::open(&path), Err(ReadError::Unsupported)));
    patch(8, &2u64.to_le_bytes());
    patch(16, &(CAP + 8).to_le_bytes());
    assert!(
        matches!(Reader::open(&path), Err(ReadError::Malformed)),
        "a capacity that is no power of two"
    );
    patch(16, &(CAP * 2).to_le_bytes());
    assert!(
        matches!(Reader::open(&path), Err(ReadError::Malformed)),
        "a capacity the file does not have"
    );
    patch(16, &CAP.to_le_bytes());
    assert!(Reader::open(&path).is_ok(), "put back");
    std::fs::write(&path, b"short").unwrap();
    assert!(matches!(
        Reader::open(&path),
        Err(ReadError::Malformed | ReadError::Io(_))
    ));
    assert!(matches!(
        Reader::open(&path.with_extension("none")),
        Err(ReadError::Io(_))
    ));
}

#[test]
fn a_frame_too_large_leaves_a_lost_marker_and_every_reader_stops_there() {
    let (_dir, path) = dir();
    let mut writer = Writer::create(&path, SMALL).unwrap();
    let mut reader = Reader::open(&path).unwrap();
    push(&mut writer, &commit(1));
    let mut scratch = Vec::new();
    assert_eq!(writer.push(&record(1, MAX_LEGS + 1)), Pushed::TooLarge);
    push(&mut writer, &commit(2));
    assert_eq!(reader.next(&mut scratch).unwrap(), Some(commit(1)));
    assert!(matches!(reader.next(&mut scratch), Err(ReadError::Lost)));
    // It does not go past: the frame after the marker is not for a reader that missed an account.
    assert!(matches!(reader.next(&mut scratch), Err(ReadError::Lost)));
    let mut late = Reader::open(&path).unwrap();
    assert_eq!(next(&mut late), Some(commit(1)));
    assert!(matches!(late.next(&mut scratch), Err(ReadError::Lost)));
}

/// What a writer thread publishes: frame `n` is a function of `n` alone, so a reader can check each frame it
/// gets against its own count, and a torn or out-of-order frame is a different frame.
struct Source {
    templates: Vec<RiskRecord>,
}

impl Source {
    fn new() -> Self {
        let templates = (0..16)
            .map(|k| {
                let Frame::Update(Update::Record(mut record)) =
                    record(0, if k == 0 { 40 } else { k % 6 })
                else {
                    unreachable!()
                };
                for (i, leg) in record.legs.iter_mut().enumerate() {
                    leg.market = (k * 1000 + i) as u16;
                }
                record
            })
            .collect();
        Self { templates }
    }

    /// Frame `n`: every sixty-fourth a record built from a template with `n` in it, the rest commits that carry a
    /// checksum of `n`.
    fn frame(&self, n: u64) -> Frame {
        if n.is_multiple_of(64) {
            let mut record = self.templates[(n / 64 % 16) as usize].clone();
            record.user = n as u32;
            record.stored = Some(I256::try_from(n as i64 ^ 0x5555).unwrap());
            Frame::Update(Update::Record(record))
        } else {
            commit(n)
        }
    }
}

/// What a reader does after each frame.
type Pause = Box<dyn Fn(u64) + Send>;

enum End {
    Lapped,
    Stopped,
}

/// Reads until told to stop or lapped, checking every frame against `Source`; (frames read, how it ended).
fn follow(
    mut reader: Reader,
    source: &Source,
    stop: &AtomicBool,
    pause: impl Fn(u64),
) -> (u64, End) {
    let mut scratch = Vec::new();
    let mut count = 0u64;
    loop {
        // Read before the frame is asked for: a `None` after the writer is done is a reader that is caught up.
        let writer_done = stop.load(Acquire);
        match reader.next(&mut scratch) {
            Ok(Some(frame)) => {
                assert_eq!(
                    frame,
                    source.frame(count),
                    "frame {count} is whole and in its place"
                );
                count += 1;
                pause(count);
            }
            Ok(None) if writer_done => return (count, End::Stopped),
            Ok(None) => std::hint::spin_loop(),
            Err(ReadError::Lapped { .. }) => return (count, End::Lapped),
            Err(other) => panic!("a reader of a healthy ring got {other:?} at frame {count}"),
        }
    }
}

/// A writer thread at full speed for two seconds and readers of four speeds. The one rule: whatever a reader
/// returns is whole and in order; that a reader that falls behind learns it is for the assertions below.
#[test]
fn a_writer_at_full_speed_and_readers_of_several_speeds() {
    let (_dir, path) = dir();
    let mut writer = Writer::create(&path, 4 << 20).unwrap();
    let source = Arc::new(Source::new());
    let stop = Arc::new(AtomicBool::new(false));
    let start = Arc::new(Barrier::new(5));
    let speeds: [(&str, Pause); 4] = [
        ("spinning", Box::new(|_| {})),
        ("another spinning", Box::new(|_| {})),
        (
            "1 ms a frame",
            Box::new(|_| thread::sleep(Duration::from_millis(1))),
        ),
        (
            "50 ms a thousand frames",
            Box::new(|n| {
                if n % 1000 == 0 {
                    thread::sleep(Duration::from_millis(50));
                }
            }),
        ),
    ];
    let readers: Vec<_> = speeds
        .into_iter()
        .map(|(name, pause)| {
            let (path, source, stop, start) =
                (path.clone(), source.clone(), stop.clone(), start.clone());
            thread::spawn(move || {
                // Attached before the first frame: each reader has the opening frames.
                let reader = Reader::open(&path).unwrap();
                start.wait();
                (name, follow(reader, &source, &stop, pause))
            })
        })
        .collect();
    start.wait();
    let began = Instant::now();
    let mut n = 0u64;
    while began.elapsed() < Duration::from_secs(2) {
        for _ in 0..256 {
            push(&mut writer, &source.frame(n));
            n += 1;
        }
    }
    stop.store(true, Release);
    println!(
        "the writer pushed {n} frames, {} words, in {:.2?}",
        writer.written_words(),
        began.elapsed()
    );
    let mut lapped = Vec::new();
    for reader in readers {
        let (name, (count, end)) = reader.join().unwrap();
        let ended = match end {
            End::Lapped => "lapped",
            End::Stopped => "caught up",
        };
        println!("reader {name:>26}: {count} frames whole and in order, then {ended}");
        assert!(count > 0, "{name} read nothing");
        if matches!(end, End::Lapped) {
            lapped.push(name);
        }
    }
    assert!(
        lapped.contains(&"1 ms a frame"),
        "a reader at 1 ms a frame cannot keep up"
    );
    assert!(
        lapped.contains(&"50 ms a thousand frames"),
        "nor one that sleeps 50 ms a thousand frames"
    );
}

/// The writer of the monitor is nowhere near full speed: paced at 100,000 frames a second, a spinning reader
/// gets every one of them, none lapped.
#[test]
fn a_paced_writer_and_a_spinning_reader_lose_nothing() {
    let (_dir, path) = dir();
    let mut writer = Writer::create(&path, SMALL).unwrap();
    let source = Arc::new(Source::new());
    let stop = Arc::new(AtomicBool::new(false));
    let reader = Reader::open(&path).unwrap();
    let follower = {
        let (source, stop) = (source.clone(), stop.clone());
        thread::spawn(move || follow(reader, &source, &stop, |_| {}))
    };
    let began = Instant::now();
    let mut n = 0u64;
    while began.elapsed() < Duration::from_secs(1) {
        // 100 frames a millisecond.
        let due = began + Duration::from_millis(n / 100);
        while Instant::now() < due {
            std::hint::spin_loop();
        }
        for _ in 0..100 {
            push(&mut writer, &source.frame(n));
            n += 1;
        }
    }
    stop.store(true, Release);
    let (count, end) = follower.join().unwrap();
    println!("paced: the writer pushed {n} frames; the spinning reader read {count}");
    assert!(
        matches!(end, End::Stopped),
        "the spinning reader was lapped at {count} of {n}"
    );
    assert_eq!(count, n);
}
