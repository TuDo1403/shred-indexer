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
use std::{
    fs::File,
    io, slice,
    sync::atomic::{AtomicU64, Ordering},
};

/// A mapped file, seen as words.
#[derive(Debug)]
pub(crate) struct Map {
    /// A raw mapping: it hands out a pointer, never a `&[u8]` or a `&mut [u8]`, which would claim that
    /// nothing else writes the bytes (or reads them, for the mutable one).
    raw: MmapRaw,
    /// Whether the kernel made the pages writable at the mapping.
    populated: bool,
}

impl Map {
    /// Maps the whole of `file` for reading and writing. The file's length must be a multiple of 8 and not 0.
    ///
    /// With `populate`, on Linux the pages are made writable now (`MADV_POPULATE_WRITE`, kernel 5.14 and later):
    /// else the writer's first store to each page, on the pending thread, is a page fault, over the whole first lap
    /// of the ring and again in a ring that was reused. A caller that stores a word or two does not ask.
    /// `MAP_POPULATE` does not do it: it maps a shared file's pages read-only, and each first store still faults. An
    /// older kernel refuses the advice and the faults stay; [`Map::populated`] says which happened, and nothing
    /// else changes.
    #[cfg_attr(not(target_os = "linux"), allow(unused_variables))]
    pub(crate) fn read_write(file: &File, populate: bool) -> io::Result<Self> {
        let raw = MmapOptions::new().map_raw(file)?;
        #[cfg(target_os = "linux")]
        let populated = populate && raw.advise(memmap2::Advice::PopulateWrite).is_ok();
        #[cfg(not(target_os = "linux"))]
        let populated = false;
        Self::checked(raw, populated)
    }

    /// Whether the pages were made writable at the mapping, so that no store faults.
    pub(crate) const fn populated(&self) -> bool {
        self.populated
    }

    #[allow(clippy::len_zero)] // `MmapRaw` has a `len` and no `is_empty`
    fn checked(raw: MmapRaw, populated: bool) -> io::Result<Self> {
        if raw.len() == 0 || !raw.len().is_multiple_of(8) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "the file's length is not a whole number of words",
            ));
        }
        Ok(Self { raw, populated })
    }

    /// The mapping's words. Valid as long as `self`, which owns the mapping.
    pub(crate) fn words(&self) -> &[AtomicU64] {
        // SAFETY: the pointer is the start of a mapping of `len` bytes that lives as long as `self.raw`, and
        // the returned slice borrows `self`, so it cannot outlive it. A mapping starts at a page boundary, so
        // the pointer is aligned for `AtomicU64` (8 bytes); `checked` made the length a multiple of 8, so the
        // slice of `len / 8` words ends inside the mapping. The memory is shared with other processes and the
        // writer's other thread, so the only way it is ever accessed is through the atomics this slice is
        // made of: no `&[u8]` or `&mut [u8]` over it exists (the mapping is a `MmapRaw`), and this module is
        // the only code that makes a pointer from it. This is a read-write mapping (`ReadOnly` is the other kind and
        // does not make a slice). The file is not truncated while mapped (the module comment), which is what keeps
        // the addressed memory backed.
        unsafe { slice::from_raw_parts(self.raw.as_ptr().cast::<AtomicU64>(), self.raw.len() / 8) }
    }
}

/// A file mapped for reading only (`PROT_READ`), offering nothing but relaxed loads of one word.
///
/// The language defines on read-only memory only relaxed atomic loads of at most 8 bytes; any other ordering is
/// not guaranteed there. So this type has no slice and no store: a caller that needs an acquire load takes a
/// relaxed one and then `fence(Acquire)`, which is the same synchronisation, as the reader does.
#[derive(Debug)]
pub(crate) struct ReadOnly {
    raw: MmapRaw,
}

impl ReadOnly {
    /// Maps the whole of `file`. The file's length must be a multiple of 8 and not 0.
    pub(crate) fn open(file: &File) -> io::Result<Self> {
        let raw = MmapOptions::new().map_raw_read_only(file)?;
        if raw.len() == 0 || !raw.len().is_multiple_of(8) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "the file's length is not a whole number of words",
            ));
        }
        Ok(Self { raw })
    }

    /// The words in the mapping.
    pub(crate) fn len(&self) -> usize {
        self.raw.len() / 8
    }

    /// Word `index`, loaded relaxed; `None` past the end.
    pub(crate) fn load(&self, index: usize) -> Option<u64> {
        if index >= self.len() {
            return None;
        }
        // SAFETY: `index` is inside the mapping, which lives as long as `self.raw` and starts at a page boundary
        // (so every word is 8-byte aligned). The access is a relaxed load of 8 bytes through an `AtomicU64`,
        // the one access the language defines on read-only memory, and the only access this type makes: no
        // reference to the bytes exists and nothing is stored. The memory is written by another process only
        // through atomics. The file is not truncated while mapped (the module comment).
        Some(unsafe { &*self.raw.as_ptr().cast::<AtomicU64>().add(index) }.load(Ordering::Relaxed))
    }
}
