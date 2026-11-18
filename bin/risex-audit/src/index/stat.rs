use std::fmt::Debug;

use risex_index::{TABLES, Table};
use serde::Serialize;

use super::{StatArgs, open};

const COVERED: [(&str, Table); 4] = [
    ("acct", Table::Acct),
    ("txh", Table::Txh),
    ("kind", Table::Kind),
    ("inex", Table::Inex),
];

/// A table's coverage.
#[derive(Debug, Serialize)]
pub struct CoverageRow {
    /// The table.
    pub table: &'static str,
    /// The inclusive block ranges it answers for.
    pub ranges: Vec<(u64, u64)>,
    /// The builder version that wrote them.
    pub version: Option<u32>,
}

/// A table's size.
#[derive(Debug, Serialize)]
pub struct TableRow {
    /// The table.
    pub table: &'static str,
    /// Entries.
    pub entries: u64,
    /// Bytes of its files on disk.
    pub disk_bytes: u64,
}

/// Result of `index stat`.
#[derive(Debug, Serialize)]
pub struct StatReport {
    /// Coverage of the tables that have one.
    pub coverage: Vec<CoverageRow>,
    /// Entries and bytes of every table; `pend` holds the entries still waiting for a user id.
    pub tables: Vec<TableRow>,
    /// Blocks `acct` covers.
    pub covered_blocks: u64,
    /// Bytes of all files on disk.
    pub disk_bytes: u64,
    /// `disk_bytes` over `covered_blocks`.
    pub bytes_per_block: f64,
}

/// `index stat`.
pub fn stat(args: &StatArgs) -> eyre::Result<StatReport> {
    let index = open(&args.log)?;
    let mut coverage = Vec::new();
    for (table, t) in COVERED {
        coverage.push(CoverageRow {
            table,
            ranges: index.coverage(t)?,
            version: index.stored_version(t)?,
        });
    }
    let mut tables = Vec::new();
    for table in TABLES {
        let mut entries = 0;
        index.visit(table, |_, _| entries += 1)?;
        tables.push(TableRow {
            table,
            entries,
            disk_bytes: index.disk_bytes(table)?,
        });
    }
    let covered_blocks = index
        .coverage(Table::Acct)?
        .iter()
        .map(|r| r.1 - r.0 + 1)
        .sum();
    let disk_bytes = tables.iter().map(|t| t.disk_bytes).sum();
    Ok(StatReport {
        coverage,
        tables,
        covered_blocks,
        disk_bytes,
        bytes_per_block: if covered_blocks == 0 {
            0.0
        } else {
            disk_bytes as f64 / covered_blocks as f64
        },
    })
}
