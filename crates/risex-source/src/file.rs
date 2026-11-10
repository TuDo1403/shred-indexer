//! Replays recorded blocks from a directory of `<number>.json` envelopes.

use std::{io::ErrorKind, path::PathBuf};

use crate::{Block, BlockSource, SourceError, parse_envelope};

/// Reads blocks from `<dir>/<number>.json`.
#[derive(Debug, Clone)]
pub struct FileSource {
    dir: PathBuf,
}

impl FileSource {
    /// A source over the recordings in `dir`.
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }
}

impl BlockSource for FileSource {
    // Blocking file reads on purpose: this source exists for tests and offline scans, never the live path.
    async fn block(&mut self, number: u64) -> Result<Block, SourceError> {
        match std::fs::read(self.dir.join(format!("{number}.json"))) {
            Ok(json) => parse_envelope(number, &json),
            Err(e) if e.kind() == ErrorKind::NotFound => Err(SourceError::NotYetAvailable(number)),
            Err(e) => Err(SourceError::Transport(e.to_string())),
        }
    }
}
