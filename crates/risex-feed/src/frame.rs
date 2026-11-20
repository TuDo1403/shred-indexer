//! The format of a frame: what the ring carries, byte for byte.
//!
//! The format is an interface between processes, written by hand so that no library's encoding decides
//! it: little-endian, every field at a fixed place, and a frame is a whole number of 8-byte words.
//!
//! ```text
//! frame   = header payload padding
//! header  = len_words: u32   the frame's words, header and padding included
//!           kind: u8         1 record, 2 market, 3 suspect, 4 settled, 5 reset, 6 commit, 7 lost
//!           zero: [u8; 3]
//! padding = zero bytes up to the next word
//! ```
//!
//! An `Option` is a tag byte (0 none, 1 some) and the value at its full width, zero when none. A `Result` of a
//! leg's input is one tag byte (0 ok, 1 to 5 the [`Unknown`] that stands for the error) and the input at its
//! full width, zero when it is an error: every leg has the same size, so a record is as long as its legs.
//! `decode` refuses a non-zero byte where the format says zero, so two different byte strings never decode
//! to the same frame.
//!
//! | kind | payload |
//! |---|---|
//! | record | user `u32`, address `[u8; 20]`, active `u8`, stored (option of `I256`, 33), leg count `u16`, legs |
//! | leg (230) | market `u16`, margin mode `u8`, input tag `u8`, then 226: position (size, quote, last funding as `i128`; leverage `u8`; margin mode `u8`; isolated balance `u128`), pnl `I256`, buy, sell, order notional `U256`, gaps (bid, ask as `u128`) |
//! | market | market `u16`, mark (option of `U256`, 33), accumulated funding `i128`, maintenance factor `U256`, has book `u8` |
//! | suspect | block `u64`, tx `u32` |
//! | commit | block `u64`, tx `u32`, wall clock in nanoseconds since the epoch `u64` |
//! | settled, reset, lost | none |
//!
//! Kind 0 is the ring's filler (`ring.rs`), never a frame: [`decode`] refuses it.

use alloy::primitives::{Address, I256, U256};
use risex_state::{
    gaps::Gaps,
    position::{MarginMode, Position},
};
use risex_views::{At, Leg, LegInput, MarketRow, RiskRecord, Unknown, Update};

/// The most legs a record may have in a frame. An account in more markets than this is not published: the
/// feed says it lost something instead ([`Frame::Lost`]).
pub const MAX_LEGS: usize = 256;

/// The most bytes a frame takes: an upper bound of the largest frame (a record of [`MAX_LEGS`] legs, 58,952
/// bytes), rounded up. The ring's rule is written in this number.
pub const MAX_FRAME: usize = 59_008;

const HEADER: usize = 8;
const RECORD_HEAD: usize = 60;
const LEG: usize = 230;
const LEG_INPUT: usize = LEG - 4;

const _: () =
    assert!(HEADER + RECORD_HEAD + LEG * MAX_LEGS <= MAX_FRAME && MAX_FRAME.is_multiple_of(8));

const RECORD: u8 = 1;
const MARKET: u8 = 2;
const SUSPECT: u8 = 3;
const SETTLED: u8 = 4;
const RESET: u8 = 5;
const COMMIT: u8 = 6;
const LOST: u8 = 7;

/// What a frame carries: one update of the publisher's stream, or a marker of the feed itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Frame {
    /// An update of the publisher's stream, except [`Update::Commit`], which is a [`Frame::Commit`].
    Update(Update),
    /// The end of the updates of one transaction, with where in the stream it is and the writer's wall clock
    /// then, in nanoseconds since the epoch.
    Commit {
        /// The position of the transaction.
        at: At,
        /// The writer's wall clock, so a reader can tell how long ago the commit was.
        wall_ns: u64,
    },
    /// The writer could not publish something (a record with more legs than [`MAX_LEGS`]): a mirror that went
    /// on would be missing an account. A reader stops.
    Lost,
}

/// Why a frame was not encoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum EncodeError {
    /// A record with more than [`MAX_LEGS`] legs.
    #[error("a record of more than {MAX_LEGS} legs does not fit a frame")]
    TooLarge,
    /// [`Update::Commit`] is written as [`Frame::Commit`], which carries the position and the clock.
    #[error("an Update::Commit is written as a Frame::Commit")]
    Commit,
}

/// Bytes that are not a frame of this format.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("not a frame of this format")]
pub struct Malformed;

/// The header word of a frame of `words` words and `kind`, as the ring reads it.
pub(crate) fn header_word(words: u32, kind: u8) -> u64 {
    u64::from(words) | u64::from(kind) << 32
}

/// The words and the kind a header word names.
pub(crate) const fn split_header(word: u64) -> (u32, u8) {
    (word as u32, (word >> 32) as u8)
}

/// Encodes `frame` into the start of `out` and returns its length in bytes, a multiple of 8. Nothing past that
/// length is written, and nothing is allocated.
pub fn encode(frame: &Frame, out: &mut [u8; MAX_FRAME]) -> Result<usize, EncodeError> {
    match frame {
        Frame::Update(update) => encode_update(update, out),
        &Frame::Commit { at, wall_ns } => Ok(encode_commit(at, wall_ns, out)),
        Frame::Lost => Ok(encode_lost(out)),
    }
}

/// [`encode`] of `Frame::Update(update.clone())`, without the clone.
pub fn encode_update(update: &Update, out: &mut [u8; MAX_FRAME]) -> Result<usize, EncodeError> {
    let mut put = Put::new(out);
    let kind = match update {
        Update::Record(record) => {
            if record.legs.len() > MAX_LEGS {
                return Err(EncodeError::TooLarge);
            }
            put.record(record);
            RECORD
        }
        Update::Market(row) => {
            put.market(row);
            MARKET
        }
        Update::Suspect(at) => {
            put.at(*at);
            SUSPECT
        }
        Update::Settled => SETTLED,
        Update::Reset => RESET,
        Update::Commit => return Err(EncodeError::Commit),
    };
    Ok(put.finish(kind))
}

/// [`encode`] of a [`Frame::Commit`].
pub fn encode_commit(at: At, wall_ns: u64, out: &mut [u8; MAX_FRAME]) -> usize {
    let mut put = Put::new(out);
    put.at(at);
    put.bytes(&wall_ns.to_le_bytes());
    put.finish(COMMIT)
}

/// [`encode`] of a [`Frame::Lost`].
pub fn encode_lost(out: &mut [u8; MAX_FRAME]) -> usize {
    Put::new(out).finish(LOST)
}

/// A cursor over the output.
struct Put<'a> {
    out: &'a mut [u8; MAX_FRAME],
    at: usize,
}

impl<'a> Put<'a> {
    const fn new(out: &'a mut [u8; MAX_FRAME]) -> Self {
        Self { out, at: HEADER }
    }

    /// Writes the padding and the header; the length in bytes.
    fn finish(self, kind: u8) -> usize {
        let end = self.at.next_multiple_of(8);
        self.out[self.at..end].fill(0);
        let words = (end / 8) as u32;
        self.out[..8].copy_from_slice(&header_word(words, kind).to_le_bytes());
        end
    }

    fn bytes(&mut self, bytes: &[u8]) {
        self.out[self.at..self.at + bytes.len()].copy_from_slice(bytes);
        self.at += bytes.len();
    }

    fn zeros(&mut self, n: usize) {
        self.out[self.at..self.at + n].fill(0);
        self.at += n;
    }

    fn flag(&mut self, flag: bool) {
        self.bytes(&[u8::from(flag)]);
    }

    fn at(&mut self, at: At) {
        self.bytes(&at.block.to_le_bytes());
        self.bytes(&at.tx.to_le_bytes());
    }

    fn u256(&mut self, value: U256) {
        self.bytes(&value.to_le_bytes::<32>());
    }

    fn i256(&mut self, value: I256) {
        self.bytes(&value.to_le_bytes::<32>());
    }

    fn market(&mut self, row: &MarketRow) {
        self.bytes(&row.market.to_le_bytes());
        match row.mark {
            Some(mark) => {
                self.flag(true);
                self.u256(mark);
            }
            None => self.zeros(33),
        }
        self.bytes(&row.accumulated_funding.to_le_bytes());
        self.u256(row.maintenance_margin_factor);
        self.flag(row.has_book);
    }

    fn record(&mut self, record: &RiskRecord) {
        self.bytes(&record.user.to_le_bytes());
        self.bytes(record.address.as_slice());
        self.flag(record.active);
        match record.stored {
            Some(stored) => {
                self.flag(true);
                self.i256(stored);
            }
            None => self.zeros(33),
        }
        self.bytes(&(record.legs.len() as u16).to_le_bytes());
        for leg in &record.legs {
            self.leg(leg);
        }
    }

    fn leg(&mut self, leg: &Leg) {
        self.bytes(&leg.market.to_le_bytes());
        self.bytes(&[leg.margin_mode as u8]);
        match &leg.input {
            Ok(input) => {
                self.bytes(&[0]);
                self.input(input);
            }
            Err(unknown) => {
                self.bytes(&[unknown_tag(*unknown)]);
                self.zeros(LEG_INPUT);
            }
        }
    }

    fn input(&mut self, input: &LegInput) {
        let position = &input.position;
        self.bytes(&position.size.to_le_bytes());
        self.bytes(&position.quote.to_le_bytes());
        self.bytes(&position.last_funding.to_le_bytes());
        self.bytes(&[position.leverage, position.margin_mode as u8]);
        self.bytes(&position.isolated_balance.to_le_bytes());
        self.i256(input.pnl);
        self.u256(input.buy);
        self.u256(input.sell);
        self.u256(input.order_notional);
        self.bytes(&input.gaps.bid.to_le_bytes());
        self.bytes(&input.gaps.ask.to_le_bytes());
    }
}

const fn unknown_tag(unknown: Unknown) -> u8 {
    match unknown {
        Unknown::NoMark => 1,
        Unknown::NoBook => 2,
        Unknown::NoGaps => 3,
        Unknown::Projection => 4,
        Unknown::Credit => 5,
    }
}

/// Decodes one frame; `bytes` is exactly the frame, its length the header's `len_words` times 8. Refuses
/// anything that [`encode`] would not have written.
pub fn decode(bytes: &[u8]) -> Result<Frame, Malformed> {
    let mut get = Get(bytes);
    let (words, kind) = split_header(u64::from_le_bytes(get.array()?));
    if words as usize * 8 != bytes.len() || get.take(0).is_err() {
        return Err(Malformed);
    }
    // The header's three bytes after the kind are zero.
    if bytes[5..8].iter().any(|&b| b != 0) {
        return Err(Malformed);
    }
    let frame = match kind {
        RECORD => Frame::Update(Update::Record(get.record()?)),
        MARKET => Frame::Update(Update::Market(get.market()?)),
        SUSPECT => Frame::Update(Update::Suspect(get.at()?)),
        SETTLED => Frame::Update(Update::Settled),
        RESET => Frame::Update(Update::Reset),
        COMMIT => Frame::Commit {
            at: get.at()?,
            wall_ns: u64::from_le_bytes(get.array()?),
        },
        LOST => Frame::Lost,
        _ => return Err(Malformed),
    };
    // What is left is the padding to the next word.
    if get.0.len() >= 8 || get.0.iter().any(|&b| b != 0) {
        return Err(Malformed);
    }
    Ok(frame)
}

/// A cursor over the input.
struct Get<'a>(&'a [u8]);

impl Get<'_> {
    fn take(&mut self, n: usize) -> Result<&[u8], Malformed> {
        let (head, rest) = self.0.split_at_checked(n).ok_or(Malformed)?;
        self.0 = rest;
        Ok(head)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N], Malformed> {
        self.take(N)?.try_into().map_err(|_| Malformed)
    }

    fn byte(&mut self) -> Result<u8, Malformed> {
        Ok(self.array::<1>()?[0])
    }

    fn flag(&mut self) -> Result<bool, Malformed> {
        match self.byte()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(Malformed),
        }
    }

    fn zeros(&mut self, n: usize) -> Result<(), Malformed> {
        if self.take(n)?.iter().all(|&b| b == 0) {
            Ok(())
        } else {
            Err(Malformed)
        }
    }

    fn at(&mut self) -> Result<At, Malformed> {
        Ok(At {
            block: u64::from_le_bytes(self.array()?),
            tx: u32::from_le_bytes(self.array()?),
        })
    }

    fn u256(&mut self) -> Result<U256, Malformed> {
        Ok(U256::from_le_bytes(self.array::<32>()?))
    }

    fn i256(&mut self) -> Result<I256, Malformed> {
        Ok(I256::from_le_bytes(self.array::<32>()?))
    }

    fn mode(&mut self) -> Result<MarginMode, Malformed> {
        match self.byte()? {
            0 => Ok(MarginMode::Cross),
            1 => Ok(MarginMode::Isolated),
            _ => Err(Malformed),
        }
    }

    fn market(&mut self) -> Result<MarketRow, Malformed> {
        Ok(MarketRow {
            market: u16::from_le_bytes(self.array()?),
            mark: if self.flag()? {
                Some(self.u256()?)
            } else {
                self.zeros(32)?;
                None
            },
            accumulated_funding: i128::from_le_bytes(self.array()?),
            maintenance_margin_factor: self.u256()?,
            has_book: self.flag()?,
        })
    }

    fn record(&mut self) -> Result<RiskRecord, Malformed> {
        let user = u32::from_le_bytes(self.array()?);
        let address = Address::from(self.array::<20>()?);
        let active = self.flag()?;
        let stored = if self.flag()? {
            Some(self.i256()?)
        } else {
            self.zeros(32)?;
            None
        };
        let count = usize::from(u16::from_le_bytes(self.array()?));
        if count > MAX_LEGS {
            return Err(Malformed);
        }
        let mut legs = Vec::with_capacity(count);
        for _ in 0..count {
            legs.push(self.leg()?);
        }
        Ok(RiskRecord {
            user,
            address,
            active,
            stored,
            legs,
        })
    }

    fn leg(&mut self) -> Result<Leg, Malformed> {
        let market = u16::from_le_bytes(self.array()?);
        let margin_mode = self.mode()?;
        let input = match self.byte()? {
            0 => Ok(self.input()?),
            tag @ 1..=5 => {
                self.zeros(LEG_INPUT)?;
                Err(match tag {
                    1 => Unknown::NoMark,
                    2 => Unknown::NoBook,
                    3 => Unknown::NoGaps,
                    4 => Unknown::Projection,
                    _ => Unknown::Credit,
                })
            }
            _ => return Err(Malformed),
        };
        Ok(Leg {
            market,
            margin_mode,
            input,
        })
    }

    fn input(&mut self) -> Result<LegInput, Malformed> {
        let position = Position {
            size: i128::from_le_bytes(self.array()?),
            quote: i128::from_le_bytes(self.array()?),
            last_funding: i128::from_le_bytes(self.array()?),
            leverage: self.byte()?,
            margin_mode: self.mode()?,
            isolated_balance: u128::from_le_bytes(self.array()?),
        };
        Ok(LegInput {
            position,
            pnl: self.i256()?,
            buy: self.u256()?,
            sell: self.u256()?,
            order_notional: self.u256()?,
            gaps: Gaps {
                bid: u128::from_le_bytes(self.array()?),
                ask: u128::from_le_bytes(self.array()?),
            },
        })
    }
}
