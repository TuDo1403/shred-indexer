//! A plugin of the tests: a record that is a run of bytes of any length up to a frame, so that a frame is as
//! many words as a test wants and the ring's rules are tried with every size.
#![allow(clippy::unwrap_used, dead_code, missing_docs, unreachable_pub)]

use rise_feed::frame::{Frame, MAX_FRAME};
use rise_plugin::{At, Codec, Malformed, TooLarge};

/// The id of the tests' plugin in a frame's header: not 0, so that a ring is not taken for the first plugin's.
pub const PLUGIN: u8 = 9;

/// A record of the tests' plugin.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Toy(pub Vec<u8>);

impl Codec for Toy {
    const MAX_BYTES: usize = MAX_FRAME - 8;

    fn kind(&self) -> u8 {
        1
    }

    fn encode(&self, out: &mut [u8]) -> Result<usize, TooLarge> {
        let len = 4 + self.0.len();
        if len > Self::MAX_BYTES {
            return Err(TooLarge {
                bytes: len,
                max: Self::MAX_BYTES,
            });
        }
        out[..4].copy_from_slice(&(self.0.len() as u32).to_le_bytes());
        out[4..len].copy_from_slice(&self.0);
        Ok(len)
    }

    fn decode(kind: u8, bytes: &[u8]) -> Result<Self, Malformed> {
        let bad = |why| Malformed { kind, why };
        let (len, rest) = bytes.split_first_chunk::<4>().ok_or(bad("short"))?;
        let (record, padding) = rest
            .split_at_checked(u32::from_le_bytes(*len) as usize)
            .ok_or(bad("short"))?;
        if kind != 1 || padding.len() >= 8 || padding.iter().any(|&b| b != 0) {
            return Err(bad("kind or padding"));
        }
        Ok(Self(record.to_vec()))
    }
}

/// A frame of `words` words (at least two), whose bytes are a function of `seed`.
pub fn record(words: usize, seed: u64) -> Frame<Toy> {
    let len = words * 8 - 12;
    Frame::Record(Toy((0..len)
        .map(|i| (seed.wrapping_mul(31).wrapping_add(i as u64) % 251) as u8)
        .collect()))
}

/// A frame of four words.
pub const fn commit(n: u64) -> Frame<Toy> {
    Frame::Commit {
        at: At {
            block: n,
            tx: (n % 7) as u32,
        },
        wall_ns: n.wrapping_mul(0x9E37_79B9_7F4A_7C15),
    }
}

/// A frame of one word: a header only.
pub const fn one_word() -> Frame<Toy> {
    Frame::Settled
}
