//! The format of a frame: what the ring carries, byte for byte.
//!
//! The format is an interface between processes, written by hand so that no library's encoding decides
//! it: little-endian, every field at a fixed place, and a frame is a whole number of 8-byte words.
//!
//! ```text
//! frame   = header payload padding
//! header  = len_words: u32   the frame's words, header and padding included
//!           kind: u8         3 suspect, 4 settled, 5 reset, 6 commit, 7 lost; any other is a record
//!           plugin: u8       whose ring this is; a reader opened for another plugin refuses the frame
//!           zero: [u8; 2]
//! padding = zero bytes up to the next word
//! ```
//!
//! | kind | payload |
//! |---|---|
//! | suspect | block `u64`, tx `u32` |
//! | commit | block `u64`, tx `u32`, wall clock in nanoseconds since the epoch `u64` |
//! | settled, reset, lost | none |
//! | any other | the plugin's [`Codec`]: it is given everything after the header, padding included |
//!
//! Kind 0 is the ring's filler (`ring.rs`), never a frame: [`decode`] refuses it. A record's kind is the
//! codec's and is neither 0 nor one of the kinds above. `decode` refuses a non-zero byte where the format says zero, so
//! two different byte strings never decode to the same frame; a codec keeps that for its payload and padding.

use rise_plugin::{At, Codec};

/// The most bytes a frame takes: every codec's `MAX_BYTES` and the header fit in it. The ring's rule is
/// written in this number.
pub const MAX_FRAME: usize = 59_008;

const HEADER: usize = 8;

/// The kind of the ring's filler word.
pub(crate) const FILLER: u8 = 0;
const SUSPECT: u8 = 3;
const SETTLED: u8 = 4;
const RESET: u8 = 5;
const COMMIT: u8 = 6;
const LOST: u8 = 7;

/// What a frame carries: a record of the plugin, or a marker of the feed itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Frame<R> {
    /// A record of the plugin's stream.
    Record(R),
    /// The state the records come from is not to be trusted from here until [`Frame::Settled`].
    Suspect(At),
    /// The doubt is over.
    Settled,
    /// Forget everything: the records of a full set follow.
    Reset,
    /// The end of the records of one transaction, with where in the stream it is and the writer's wall clock
    /// then, in nanoseconds since the epoch.
    Commit {
        /// The position of the transaction.
        at: At,
        /// The writer's wall clock, so a reader can tell how long ago the commit was.
        wall_ns: u64,
    },
    /// The writer could not publish something (a record its codec refused): a mirror that went on would be
    /// missing it. A reader stops.
    Lost,
}

/// Why a frame was not encoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum EncodeError {
    /// The codec refused the record: it does not fit.
    #[error("the record does not fit a frame")]
    TooLarge,
    /// The codec's kind for the record is one the format keeps for itself.
    #[error("a record's kind may not be 0 or a marker's")]
    Kind,
}

/// Why bytes are not a frame of this reader's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Refused {
    /// Not a frame of this format.
    #[error("not a frame of this format")]
    Malformed,
    /// A frame of another plugin's ring, which is not read as this one's.
    #[error("a frame of another plugin")]
    Plugin,
}

/// The header word of a frame of `words` words, `kind` and `plugin`, as the ring reads it.
pub(crate) fn header_word(words: u32, kind: u8, plugin: u8) -> u64 {
    u64::from(words) | u64::from(kind) << 32 | u64::from(plugin) << 40
}

/// The words, the kind and the plugin a header word names.
pub(crate) const fn split_header(word: u64) -> (u32, u8, u8) {
    (word as u32, (word >> 32) as u8, (word >> 40) as u8)
}

/// Encodes `frame` of `plugin` into the start of `out` and returns its length in bytes, a multiple of 8. Nothing
/// past that length is written, and nothing is allocated.
pub fn encode<R: Codec>(
    frame: &Frame<R>,
    plugin: u8,
    out: &mut [u8; MAX_FRAME],
) -> Result<usize, EncodeError> {
    Ok(match frame {
        Frame::Record(record) => return encode_record(record, plugin, out),
        Frame::Suspect(at) => control(SUSPECT, plugin, &at_bytes(*at), out),
        Frame::Settled => control(SETTLED, plugin, &[], out),
        Frame::Reset => control(RESET, plugin, &[], out),
        &Frame::Commit { at, wall_ns } => encode_commit(at, wall_ns, plugin, out),
        Frame::Lost => encode_lost(plugin, out),
    })
}

/// [`encode`] of `Frame::Record(record.clone())`, without the clone.
pub(crate) fn encode_record<R: Codec>(
    record: &R,
    plugin: u8,
    out: &mut [u8; MAX_FRAME],
) -> Result<usize, EncodeError> {
    const {
        assert!(
            (HEADER + R::MAX_BYTES).next_multiple_of(8) <= MAX_FRAME,
            "a codec's largest record does not fit a frame"
        );
    }
    let kind = record.kind();
    if kind == FILLER || (SUSPECT..=LOST).contains(&kind) {
        return Err(EncodeError::Kind);
    }
    let len = record
        .encode(&mut out[HEADER..HEADER + R::MAX_BYTES])
        .map_err(|_| EncodeError::TooLarge)?;
    if len > R::MAX_BYTES {
        return Err(EncodeError::TooLarge);
    }
    Ok(seal(kind, plugin, HEADER + len, out))
}

/// [`encode`] of a [`Frame::Commit`].
pub(crate) fn encode_commit(at: At, wall_ns: u64, plugin: u8, out: &mut [u8; MAX_FRAME]) -> usize {
    let mut payload = [0; 20];
    payload[..12].copy_from_slice(&at_bytes(at));
    payload[12..].copy_from_slice(&wall_ns.to_le_bytes());
    control(COMMIT, plugin, &payload, out)
}

/// [`encode`] of a [`Frame::Lost`].
pub(crate) fn encode_lost(plugin: u8, out: &mut [u8; MAX_FRAME]) -> usize {
    control(LOST, plugin, &[], out)
}

fn at_bytes(at: At) -> [u8; 12] {
    let mut bytes = [0; 12];
    bytes[..8].copy_from_slice(&at.block.to_le_bytes());
    bytes[8..].copy_from_slice(&at.tx.to_le_bytes());
    bytes
}

fn control(kind: u8, plugin: u8, payload: &[u8], out: &mut [u8; MAX_FRAME]) -> usize {
    out[HEADER..HEADER + payload.len()].copy_from_slice(payload);
    seal(kind, plugin, HEADER + payload.len(), out)
}

/// Writes the padding after the `end` bytes of a frame and its header; the length in bytes.
fn seal(kind: u8, plugin: u8, end: usize, out: &mut [u8; MAX_FRAME]) -> usize {
    let padded = end.next_multiple_of(8);
    out[end..padded].fill(0);
    let words = (padded / 8) as u32;
    out[..HEADER].copy_from_slice(&header_word(words, kind, plugin).to_le_bytes());
    padded
}

/// Decodes one frame of `plugin`'s ring; `bytes` is exactly the frame, its length the header's `len_words` times
/// 8. Refuses anything that [`encode`] would not have written, and a frame of another plugin.
pub fn decode<R: Codec>(bytes: &[u8], plugin: u8) -> Result<Frame<R>, Refused> {
    let (head, payload) = take::<HEADER>(bytes)?;
    let (words, kind, id) = split_header(u64::from_le_bytes(head));
    if words as usize * 8 != bytes.len() || head[6..] != [0, 0] {
        return Err(Refused::Malformed);
    }
    if id != plugin {
        return Err(Refused::Plugin);
    }
    let frame = match kind {
        SUSPECT => {
            let (at, rest) = take_at(payload)?;
            padding(rest)?;
            Frame::Suspect(at)
        }
        COMMIT => {
            let (at, rest) = take_at(payload)?;
            let (wall, rest) = take::<8>(rest)?;
            padding(rest)?;
            Frame::Commit {
                at,
                wall_ns: u64::from_le_bytes(wall),
            }
        }
        SETTLED | RESET | LOST => {
            padding(payload)?;
            match kind {
                SETTLED => Frame::Settled,
                RESET => Frame::Reset,
                _ => Frame::Lost,
            }
        }
        FILLER => return Err(Refused::Malformed),
        _ => Frame::Record(R::decode(kind, payload).map_err(|_| Refused::Malformed)?),
    };
    Ok(frame)
}

fn take<const N: usize>(bytes: &[u8]) -> Result<([u8; N], &[u8]), Refused> {
    let (head, rest) = bytes.split_first_chunk::<N>().ok_or(Refused::Malformed)?;
    Ok((*head, rest))
}

fn take_at(bytes: &[u8]) -> Result<(At, &[u8]), Refused> {
    let (block, rest) = take::<8>(bytes)?;
    let (tx, rest) = take::<4>(rest)?;
    Ok((
        At {
            block: u64::from_le_bytes(block),
            tx: u32::from_le_bytes(tx),
        },
        rest,
    ))
}

/// What is left after a payload is the padding to the next word: fewer than eight bytes, all zero.
fn padding(rest: &[u8]) -> Result<(), Refused> {
    if rest.len() >= 8 || rest.iter().any(|&b| b != 0) {
        return Err(Refused::Malformed);
    }
    Ok(())
}
