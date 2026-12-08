//! The reader half of the store: a `RocksDB` secondary instance that opens beside the writer and follows it.
//!
//! A secondary starts from the writer's table files and replays the writer's write-ahead log into its own memory,
//! so an open costs the log the writer still keeps. The writer caps that log (`MAX_WAL_BYTES` in `store.rs`). In a
//! pass over `mainnet-r6` stopped after 20, 30 and 45 s an open took 1.1 to 1.3 s and 570 MB to 1.3 GB (263 to 575
//! MB of log kept without the cap), and 0.13 to 0.31 s and 292 to 675 MB (68 to 128 MB kept with it; medians of three
//! opens of a store whose writer had stopped); with no log to replay it takes 0.03 s and 70 MB. The 33 reopens of a
//! reader that followed three whole passes while the writer ran took 193 ms at the median and 678 ms at the longest:
//! the cap bounds the log replayed, not the time. The reader follows by reading the log's new records, until the
//! writer's set of table files changes (a flush or a compaction) or the store is built again: then it opens again, and
//! [`Index::reopened`] does that without replacing the reader it is called on, so that a service opens the new one
//! while requests use the old.

use std::{
    path::{Path, PathBuf},
    sync::{
        Mutex,
        atomic::{AtomicU32, AtomicU64, Ordering},
    },
};

use rocksdb::{DB, LogLevel, Options};

use super::{Index, IndexError, families};
use crate::BUILDER_VERSION;

/// What a reader needs to follow the writer.
#[derive(Debug)]
pub(super) struct Follower {
    /// The writer's directory.
    primary: PathBuf,
    /// The reader's own directory, removed on drop.
    own: PathBuf,
    /// The writer's table files as of the last open: when the set changes, the writer flushed or compacted.
    files: Vec<std::ffi::OsString>,
    /// `RocksDB`'s `IDENTITY` of the store as of the last open: a store deleted and built again has another.
    identity: Vec<u8>,
}

/// The file `RocksDB` writes at the start of creating a store, after its `LOG` and `LOCK` and before its manifest and
/// tables: a directory that has it holds a store or one being created, and a reader needs it before it can open one.
const IDENTITY: &str = "IDENTITY";

/// A directory of its own for a reader's bookkeeping, inside the writer's.
fn secondary_dir(primary: &Path) -> PathBuf {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    primary.join(format!(
        "secondary-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ))
}

fn open_secondary(primary: &Path, own: &Path) -> Result<DB, IndexError> {
    let mut o = Options::default();
    // A secondary keeps every file open: it is told nothing when the writer's compaction removes one.
    o.set_max_open_files(-1);
    // Every catch-up logs a line at the information level, the API refresher catches up every 2 s, and nothing rolls
    // the reader's `LOG`: it would grow for as long as the writer's files stand still. Warnings and errors still go in.
    o.set_log_level(LogLevel::Warn);
    let db = DB::open_cf_descriptors_as_secondary(&o, primary, own, families(primary));
    if db.is_err() {
        // `RocksDB` made `own` before it failed, and no `Index` exists to remove it on drop: a process that retries an
        // open would collect one directory per try.
        let _ = std::fs::remove_dir_all(own);
    }
    Ok(db?)
}

/// The names of the writer's table files, sorted. An entry that cannot be read is the disk's error: a list that
/// lacks a file the writer has would hide the flush or compaction that made it, and the reader would go on reading
/// what it had replayed over what the writer wrote.
fn table_files(dir: &Path) -> Result<Vec<std::ffi::OsString>, IndexError> {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let name = entry?.file_name();
        if name.to_str().is_some_and(|n| n.ends_with(".sst")) {
            files.push(name);
        }
    }
    files.sort();
    Ok(files)
}

impl Index {
    /// Whether `dir` holds what `RocksDB` writes at the start of creating a store, by one stat and nothing opened or
    /// read. It is true from then on, so [`Self::open_read_only`] can still fail while the writer finishes creating
    /// the store (its manifest and its tables), or when the store is damaged: a caller that waits for one retries it.
    /// `Ok(false)` when nothing is found there; any other error of looking is the disk's, and is never "no store yet".
    /// An `IDENTITY` that is there and is not a file is `Ok(false)` too: a caller that waits keeps waiting, and the
    /// writer that creates the store at that path fails loudly on it (`RocksDB` cannot rename a file over a directory).
    pub fn exists(dir: &Path) -> std::io::Result<bool> {
        match std::fs::metadata(dir.join(IDENTITY)) {
            Ok(meta) => Ok(meta.is_file()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error),
        }
    }

    /// Opens the store in `dir` for reading only, beside a writer in this or another process. The store must
    /// exist ([`Self::exists`]). Call [`Self::refresh`] to see what the writer has written since.
    pub fn open_read_only(dir: &Path) -> Result<Self, IndexError> {
        let own = secondary_dir(dir);
        let (files, identity) = (table_files(dir)?, std::fs::read(dir.join(IDENTITY))?);
        let db = open_secondary(dir, &own)?;
        Ok(Self {
            db,
            version: BUILDER_VERSION,
            secondary: Some(Follower {
                primary: dir.to_path_buf(),
                own,
                files,
                identity,
            }),
            seeded: AtomicU64::new(u64::MAX),
            aside: Mutex::default(),
        })
    }

    /// A reader catches up with the writer; for the writer it does nothing.
    ///
    /// A reader keeps what it replayed from the writer's log in its own memory, and a value there hides a
    /// newer one that the writer has since flushed to a file: a key written again, such as a table's coverage,
    /// would read as it was. So when the writer's set of files has changed, or the store was deleted and built
    /// again, the reader opens the store again (38 ms on a store of 211 MB when the writer has flushed everything; the
    /// log the writer keeps is replayed too: 0.13 to 0.31 s once the writer had stopped, up to 0.68 s while it ran, see
    /// the module comment), and otherwise only reads the log. If the files move between its two looks (`reopened`'s and
    /// `catch_up`'s) it leaves the reader as it was, and the next refresh opens it again: a caller of this is a refresh
    /// behind at any time.
    pub fn refresh(&mut self) -> Result<(), IndexError> {
        match self.reopened()? {
            Some(next) => *self = next,
            None => self.catch_up()?,
        }
        Ok(())
    }

    /// The new reader that [`Self::refresh`] would put in this one's place, or `None` when the writer's files stand
    /// as they were (and for a writer). It takes `&self` and changes nothing here, because opening the store again
    /// replays the writer's log, which is what takes long: a caller that shares the reader opens the new one while
    /// others use this one, and replaces it (and only then) under exclusion. A failure leaves this reader as it was.
    pub fn reopened(&self) -> Result<Option<Self>, IndexError> {
        match &self.secondary {
            Some(follower) if !follower.stands()? => {
                Self::open_read_only(&follower.primary).map(Some)
            }
            _ => Ok(None),
        }
    }

    /// Reads what the writer has logged since, in place: the part of [`Self::refresh`] for files that stand. It takes
    /// `&mut self` because it changes what every read sees, so a reader that is shared has no read in progress. The
    /// writer's files are looked at again here, as the exclusion this takes may have waited for requests while the
    /// writer flushed: a reader caught up past a flush would read what it replayed over what the flush made, so it
    /// is left as it is, for the next [`Self::refresh`] to open again.
    pub fn catch_up(&mut self) -> Result<(), IndexError> {
        if let Some(follower) = &self.secondary
            && follower.stands()?
        {
            self.db.try_catch_up_with_primary()?;
        }
        Ok(())
    }
}

impl Follower {
    /// Whether the writer's table files are those of the last open and its store is the same one.
    fn stands(&self) -> Result<bool, IndexError> {
        Ok(table_files(&self.primary)? == self.files
            && std::fs::read(self.primary.join(IDENTITY))? == self.identity)
    }
}

impl Drop for Index {
    fn drop(&mut self) {
        if let Some(follower) = &self.secondary {
            // Best effort: a leftover directory is only bookkeeping of a reader that is gone.
            let _ = std::fs::remove_dir_all(&follower.own);
        }
    }
}
