//! The `shreds` commands: do the storage words a shred carries equal the state the reducer builds?
//!
//! `record` writes the text frames of the shred stream to a file in arrival order. `check` applies the
//! recorded shreds to a snapshot and, after each shred, compares the fields its events name with the words
//! the shred lists: the position (both slots), the resting gaps, every collateral balance of the accounts
//! named, and the open interest. A word is the value after the whole shred, so the comparison is made once
//! per shred, not per transaction.
//!
//! Two things are looked for. A listed word that differs from the state is a `different` row. A field the
//! reducer changed during the shred whose slot the shred does not list is an `unlisted` row: the premise of
//! the exact settling from storage (a shred lists every slot of a tracked contract that it wrote) fails there.
//! A row whose account carries an inexact mark is flagged `marked`: the reducer already says it is not exact.
//!
//! The fields compared are those the shred's events name (`Entities`, as `verify` seeds them); a listed slot
//! of the perps or the collateral manager that none of those fields reaches is counted in
//! `slots_not_attributed`, so what is not covered shows.

mod checking;
mod frame;
mod recording;

pub use checking::{CheckArgs, CheckReport, DiffRow, check};
pub use recording::{Ended, RecordArgs, RecordReport, record};

/// The file `record` writes and `check` reads, inside the frames directory.
const FRAMES: &str = "frames.jsonl";

/// The `shreds` subcommands.
#[derive(Debug, clap::Subcommand)]
pub enum ShredsCommand {
    /// Record the stream's frames in arrival order; exits with 1, after writing what it recorded, when the stream
    /// closes, fails or sends no text frame for 10 s before `--seconds` is up, when it recorded no shred, and when
    /// it wrote a frame `shreds check` cannot read: a line that is not JSON (a frame with a newline is several
    /// lines), or JSON whose `params.result` is not a shred.
    Record(RecordArgs),
    /// Apply recorded shreds to a snapshot and compare their storage words with the reducer's fields; exits
    /// with 1 when a word differs or a changed field is not listed, and when part of the recording was left
    /// unchecked: an error, an undecodable log or an unparsed frame, an unlocated field, an early stop or nothing compared.
    Check(CheckArgs),
}
