//! RISEx perps local-state indexer: the library half of the `shred-indexer` binary.

pub mod ahead;
pub mod backfill;
pub mod books;
pub mod drive;
pub mod exact;
pub mod follow;
pub mod latency;
pub mod monitor;
mod pending;
pub mod reducer;
pub mod run;
pub mod scan;
mod sealed;
pub mod start;
mod storage;

/// Writes `rows` to `path` as JSON lines, replacing the file.
pub fn write_jsonl<'a, T: serde::Serialize + 'a>(
    path: &std::path::Path,
    rows: impl IntoIterator<Item = &'a T>,
) -> eyre::Result<()> {
    use eyre::WrapErr;
    use std::io::Write;

    let file =
        std::fs::File::create(path).wrap_err_with(|| format!("creating {}", path.display()))?;
    let mut out = std::io::BufWriter::new(file);
    for row in rows {
        serde_json::to_writer(&mut out, row)?;
        out.write_all(b"\n")?;
    }
    Ok(out.flush()?)
}
