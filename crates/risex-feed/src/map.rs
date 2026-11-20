//! A file mapped into memory as a slice of atomic words: the only `unsafe` in the crate.
//!
//! Two processes read and write the same bytes, so every access goes through [`AtomicU64`]: the language
//! defines a load and a store of an atomic from two threads or two processes, and does not define a plain
//! read against a write. This module turns a mapping into `&[AtomicU64]` and offers nothing else: the ring
//! (`ring.rs`) never touches the bytes any other way.
//!
//! What this module needs the world to keep true, and does not check: nobody truncates the file while it is
//! mapped. The writer maps a file it created and sized and holds it open; a reader maps it read-only; neither
//! the writer (it never shrinks a file it maps: a file of another size is replaced by a new one, see
//! `Writer::create`) nor a reader changes its size. An operator who truncates the file under a running
//! process gets a bus error in that process, not a wrong value: the access faults, it does not read other
//! memory. `DESIGN.md` says so to operators.
use memmap2::{MmapOptions, MmapRaw};
use std::{fs::File, io, slice, sync::atomic::AtomicU64};

/// A mapped file, seen as words.
#[derive(Debug)]
pub(crate) struct Map {
    /// A raw mapping: it hands out a pointer, never a `&[u8]` or a `&mut [u8]`, which would claim that
    /// nothing else writes the bytes (or reads them, for the mutable one).
    raw: MmapRaw,
}

impl Map {
    /// Maps the whole of `file` for reading and writing. The file's length must be a multiple of 8 and not 0.
    pub(crate) fn read_write(file: &File) -> io::Result<Self> {
        Self::checked(MmapOptions::new().map_raw(file)?)
    }

    /// Maps the whole of `file` for reading only: a load through the result reads, nothing here writes.
    pub(crate) fn read_only(file: &File) -> io::Result<Self> {
        Self::checked(MmapOptions::new().map_raw_read_only(file)?)
    }

    #[allow(clippy::len_zero)] // `MmapRaw` has a `len` and no `is_empty`
    fn checked(raw: MmapRaw) -> io::Result<Self> {
        if raw.len() == 0 || !raw.len().is_multiple_of(8) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "the file's length is not a whole number of words",
            ));
        }
        Ok(Self { raw })
    }

    /// The mapping's words. Valid as long as `self`, which owns the mapping.
    pub(crate) fn words(&self) -> &[AtomicU64] {
        // SAFETY: the pointer is the start of a mapping of `len` bytes that lives as long as `self.raw`, and
        // the returned slice borrows `self`, so it cannot outlive it. A mapping starts at a page boundary, so
        // the pointer is aligned for `AtomicU64` (8 bytes); `checked` made the length a multiple of 8, so the
        // slice of `len / 8` words ends inside the mapping. The memory is shared with other processes and the
        // writer's other thread, so the only way it is ever accessed is through the atomics this slice is
        // made of: no `&[u8]` or `&mut [u8]` over it exists (the mapping is a `MmapRaw`), and this module is
        // the only code that makes a pointer from it. A `read_only` mapping is only ever loaded from: `Reader`
        // has no store. The file is not truncated while mapped (the module comment), which is what keeps the
        // addressed memory backed.
        unsafe { slice::from_raw_parts(self.raw.as_ptr().cast::<AtomicU64>(), self.raw.len() / 8) }
    }
}
