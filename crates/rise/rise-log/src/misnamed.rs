//! Files of a log directory whose name reads as one the writer gives, but is not the name the writer gives.
//!
//! The readers list a sealed segment or an anchor only under the exact name the writer gives it (`7-10.rxl`,
//! `7.snap`): a reader opens a listed file under that name, so a listed range is always a file that is there. A
//! file that reads the same by number alone (`007-010.rxl`, `+7.snap`) is not read. It is not an error either. If
//! the listed files already cover what it claims, it is not needed; if not, what it holds is missing from the log
//! (a segment's range is a gap, which the backfill fills; an anchor's block has no anchor). [`warn_misnamed`]
//! tells the operator, once.

use std::{
    collections::BTreeSet,
    path::PathBuf,
    sync::{Mutex, PoisonError},
};

/// A file that reads as a segment's range or an anchor's block but is not named as the writer names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Misnamed {
    /// The file.
    pub path: PathBuf,
    /// The name the writer gives what the file claims to be.
    pub right: String,
    /// Whether the listed files already cover what this one claims: the range of a segment, in the sealed segments
    /// and the open file's blocks (a rename would add a second, overlapping segment, or replace the one of that
    /// name), the one block of an anchor (a rename would replace it). The file is then to be removed, not renamed.
    pub held: bool,
}

/// Says of each file in `files`, found in the directory `dir` of a log directory (`segments`, `anchors`), that it is
/// not read, and what to do: remove it when the listed files already cover what it claims, else rename it to the
/// right name (what it holds is missing from the log until then). Every listing calls it with what it found, so no opener has to. A
/// file is said once for the life of the process, however often the log is listed (an API refresh every two
/// seconds, an index builder's pass every minute), and again only when its advice changes. Returns how many files
/// it said just now.
pub fn warn_misnamed(dir: &str, files: &[Misnamed]) -> usize {
    if files.is_empty() {
        return 0;
    }
    // Keyed by the advice as well as the file: a backfill that writes the right name after a first "rename it"
    // makes that advice wrong, and a rename then would replace the file the backfill wrote.
    static SAID: Mutex<BTreeSet<(PathBuf, bool)>> = Mutex::new(BTreeSet::new());
    let mut said = SAID.lock().unwrap_or_else(PoisonError::into_inner);
    let mut new = 0;
    for Misnamed { path, right, held } in files {
        if !said.insert((path.clone(), *held)) {
            continue;
        }
        new += 1;
        let path = path.display();
        if *held {
            tracing::warn!(
                dir,
                %path,
                right,
                "a misnamed file is not read, and the listed files already cover what it claims: remove this one"
            );
        } else {
            tracing::warn!(
                dir,
                %path,
                right,
                "a misnamed file is not read, so what it holds is missing: rename it to the right name"
            );
        }
    }
    new
}
