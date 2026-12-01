//! The lock a writer holds on the files it writes: an operating-system lock on a file, released when the
//! process ends however it ends, so a file a dead process left blocks nobody.

use std::{
    fs::{self, File, OpenOptions, TryLockError},
    io,
    path::{Path, PathBuf},
};

/// Why a lock could not be taken.
#[derive(Debug, thiserror::Error)]
pub enum LockError {
    /// Another process (or another holder in this one) has it.
    #[error("{0} is held by another process: one writer at a time")]
    Held(PathBuf),
    /// The file could not be made or locked.
    #[error("locking {path}: {source}")]
    Io {
        /// The lock file.
        path: PathBuf,
        /// What failed.
        source: io::Error,
    },
}

/// Takes `<path>.lock`, beside the snapshot at `path`, never waiting. A lock excludes only the processes that name the
/// same file, so every writer of a snapshot path takes this one: two writers of a path would each rename a whole
/// file, and the older state could rename over the newer.
pub fn lock_snapshot(path: &Path) -> Result<FileLock, LockError> {
    let mut lock = path.as_os_str().to_owned();
    lock.push(".lock");
    FileLock::acquire(Path::new(&lock))
}

/// An exclusive lock on the file at the path given to [`FileLock::acquire`], held until it is dropped.
#[derive(Debug)]
pub struct FileLock {
    /// Open for as long as the lock is: closing it releases the lock.
    _held: File,
}

impl FileLock {
    /// Takes the lock on `path`, making the file (and its directory) if need be. Never waits.
    pub fn acquire(path: &Path) -> Result<Self, LockError> {
        Self::take(path, false)
    }

    /// [`Self::acquire`], but waits for the holder to let go: for a lock held briefly around a read and a
    /// rewrite, not for one held for a process's life.
    pub fn wait(path: &Path) -> Result<Self, LockError> {
        Self::take(path, true)
    }

    fn take(path: &Path, wait: bool) -> Result<Self, LockError> {
        let io = |source| LockError::Io {
            path: path.to_path_buf(),
            source,
        };
        if let Some(dir) = path.parent().filter(|dir| !dir.as_os_str().is_empty()) {
            fs::create_dir_all(dir).map_err(io)?;
        }
        let file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(path)
            .map_err(io)?;
        if wait {
            file.lock().map_err(io)?;
            return Ok(Self { _held: file });
        }
        match file.try_lock() {
            Ok(()) => Ok(Self { _held: file }),
            Err(TryLockError::WouldBlock) => Err(LockError::Held(path.to_path_buf())),
            Err(TryLockError::Error(error)) => Err(io(error)),
        }
    }
}
