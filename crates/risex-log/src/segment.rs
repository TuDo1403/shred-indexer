//! The segment header and the sealed segment file.
//!
//! Header, little-endian: the magic (`RXLO` open, `RXLS` sealed), `format u16 = 1`, `chain_id u64`,
//! `contracts` as `u8` length and bytes, `tracked` as `u16` count and `[20]` each.
//!
//! Sealed segment: the header, then `first u64`, `last u64`, `raw_len u64`, `body_len u64`, the body (the
//! block records back to back, as one zstd frame), then the keccak256 of everything before it, `[32]`.

use std::{
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
};

use alloy::primitives::{Address, keccak256};

use crate::{LogError, damaged, record::Src};

pub(crate) const OPEN_MAGIC: &[u8; 4] = b"RXLO";
const SEALED_MAGIC: &[u8; 4] = b"RXLS";
const FORMAT: u16 = 1;
/// More than any header and the four counts after it: enough to read a sealed segment's head.
const HEAD_MAX: u64 = 8192;
/// What is reserved for a segment's records, in bodies: the segments on mainnet are ten to eleven times their
/// compressed size, so the reservation fits them in one allocation; a ratio past it only grows the buffer.
const RAW_RESERVE_RATIO: usize = 32;

/// What a segment was written for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Meta {
    /// The chain.
    pub chain_id: u64,
    /// The contracts version the blocks belong to, as a label (at most 255 bytes).
    pub contracts: String,
    /// The contracts whose logs are kept, at most 256; a log stores its contract as an index into this.
    pub tracked: Vec<Address>,
}

impl Meta {
    /// Whether the header can hold this.
    pub(crate) fn check(&self) -> Result<(), String> {
        if self.contracts.len() > usize::from(u8::MAX) {
            return Err("the contracts label is longer than 255 bytes".into());
        }
        if self.tracked.len() > usize::from(u8::MAX) + 1 {
            return Err("more than 256 tracked contracts".into());
        }
        Ok(())
    }

    /// The header bytes. Needs [`Meta::check`] to have passed.
    pub(crate) fn header(&self, magic: &[u8; 4]) -> Vec<u8> {
        let mut out = Vec::with_capacity(17 + self.contracts.len() + 20 * self.tracked.len());
        out.extend_from_slice(magic);
        out.extend_from_slice(&FORMAT.to_le_bytes());
        out.extend_from_slice(&self.chain_id.to_le_bytes());
        out.push(self.contracts.len() as u8);
        out.extend_from_slice(self.contracts.as_bytes());
        out.extend_from_slice(&(self.tracked.len() as u16).to_le_bytes());
        for a in &self.tracked {
            out.extend_from_slice(a.as_slice());
        }
        out
    }

    /// Reads a header from the front of `src`.
    pub(crate) fn parse(magic: &[u8; 4], src: &mut Src<'_>) -> Result<Self, LogError> {
        if src.take(4)? != magic {
            return Err(damaged("not a segment of this kind"));
        }
        let format = src.u16()?;
        if format != FORMAT {
            return Err(damaged(format!(
                "format {format}, this build reads {FORMAT}"
            )));
        }
        let chain_id = src.u64()?;
        let len = usize::from(src.u8()?);
        let contracts = String::from_utf8(src.take(len)?.to_vec())
            .map_err(|_| damaged("the contracts label is not text"))?;
        let count = usize::from(src.u16()?);
        let tracked = (0..count)
            .map(|_| src.address())
            .collect::<Result<_, _>>()?;
        Ok(Self {
            chain_id,
            contracts,
            tracked,
        })
    }
}

/// A segment ending at `u64::MAX` is damage: the readers count past the last block.
fn no_block_after_the_last(last: u64) -> Result<(), LogError> {
    if last == u64::MAX {
        return Err(damaged("a segment that ends at block u64::MAX"));
    }
    Ok(())
}

/// `<first>-<last>.rxl`
pub(crate) fn sealed_name(first: u64, last: u64) -> String {
    format!("{first}-{last}.rxl")
}

/// The range a sealed segment's file name claims, if it is one.
pub(crate) fn parse_sealed_name(name: &str) -> Option<(u64, u64)> {
    let (first, last) = name.strip_suffix(".rxl")?.split_once('-')?;
    Some((first.parse().ok()?, last.parse().ok()?))
}

/// Makes the creation or removal of an entry in `dir` durable.
pub(crate) fn sync_dir(dir: &Path) -> Result<(), LogError> {
    File::open(dir)?.sync_all()?;
    Ok(())
}

/// A sealed segment's head: what is known without reading its body.
pub(crate) struct Head {
    pub(crate) meta: Meta,
    pub(crate) first: u64,
    pub(crate) last: u64,
}

/// Reads a sealed segment's head from the start of its file. Does not verify the checksum; [`read_sealed`]
/// does, before anything is returned from the body.
pub(crate) fn read_head(path: &Path) -> Result<Head, LogError> {
    let mut prefix = Vec::new();
    File::open(path)?.take(HEAD_MAX).read_to_end(&mut prefix)?;
    let parse = || -> Result<Head, LogError> {
        let mut src = Src::new(&prefix);
        let meta = Meta::parse(SEALED_MAGIC, &mut src)?;
        let (first, last) = (src.u64()?, src.u64()?);
        no_block_after_the_last(last)?;
        Ok(Head { meta, first, last })
    };
    parse().map_err(|e| e.at(path))
}

/// Writes `<dir>/segments/<first>-<last>.rxl`: a temporary file, synced, renamed into place, and the
/// rename made durable.
pub(crate) fn write_sealed(
    dir: &Path,
    meta: &Meta,
    (first, last): (u64, u64),
    raw_len: u64,
    body: &[u8],
) -> Result<PathBuf, LogError> {
    let mut bytes = meta.header(SEALED_MAGIC);
    for n in [first, last, raw_len, body.len() as u64] {
        bytes.extend_from_slice(&n.to_le_bytes());
    }
    bytes.extend_from_slice(body);
    let check = keccak256(&bytes);
    bytes.extend_from_slice(check.as_slice());

    let segments = dir.join(crate::SEGMENTS_DIR);
    let path = segments.join(sealed_name(first, last));
    let tmp = path.with_extension("rxl.tmp");
    let mut file = File::create(&tmp)?;
    file.write_all(&bytes)?;
    file.sync_all()?;
    fs::rename(&tmp, &path)?;
    sync_dir(&segments)?;
    Ok(path)
}

/// Reads a whole sealed segment, verifies it, and returns its head and its decompressed records. Any
/// damage is an error naming the file.
pub(crate) fn read_sealed(path: &Path) -> Result<(Head, Vec<u8>), LogError> {
    let bytes = fs::read(path)?;
    let parse = || -> Result<(Head, Vec<u8>), LogError> {
        let split = bytes
            .len()
            .checked_sub(32)
            .ok_or_else(|| damaged("shorter than its checksum"))?;
        let (data, check) = bytes.split_at(split);
        if keccak256(data).as_slice() != check {
            return Err(damaged("the checksum does not match"));
        }
        let mut src = Src::new(data);
        let meta = Meta::parse(SEALED_MAGIC, &mut src)?;
        let (first, last) = (src.u64()?, src.u64()?);
        no_block_after_the_last(last)?;
        let raw_len =
            usize::try_from(src.u64()?).map_err(|_| damaged("the raw length does not fit"))?;
        let body_len =
            usize::try_from(src.u64()?).map_err(|_| damaged("the body length does not fit"))?;
        if body_len != src.remaining() {
            return Err(damaged("the body length does not match the file"));
        }
        let body = src.take(body_len)?;
        // The file's `raw_len` is a limit on what is read, not a size to reserve: a file that claims
        // terabytes and holds a few bytes would otherwise ask for them. Output past the limit is cut off and
        // fails the length check below.
        let mut raw = Vec::with_capacity(raw_len.min(body.len().saturating_mul(RAW_RESERVE_RATIO)));
        zstd::stream::read::Decoder::new(body)
            .and_then(|decoder| {
                decoder
                    .take((raw_len as u64).saturating_add(1))
                    .read_to_end(&mut raw)
            })
            .map_err(|e| damaged(format!("zstd: {e}")))?;
        if raw.len() != raw_len {
            return Err(damaged("the body does not decompress to its raw length"));
        }
        Ok((Head { meta, first, last }, raw))
    };
    parse().map_err(|e| e.at(path))
}
