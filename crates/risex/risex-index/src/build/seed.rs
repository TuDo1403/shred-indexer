//! The seed of the builder: the registry inside the log's newest anchor, read into `addr` before the segments.
//!
//! A log that begins after the registrations names accounts only by address, which events alone cannot resolve. The
//! registry only grows, so the newest anchor's holds every address an older one does. It is its own module so that the
//! one decision about an anchor's registry, [`anchor_registry`], is read in one place by the seed and by `index check`
//! (an anchor another reducer wrote is set aside by its header, whatever reads it).

use std::{collections::HashMap, path::Path};

use alloy::primitives::Address;
use rise_history::HistoryError;

use super::{BuildReport, adopt, resolve};
use crate::{Index, IndexError};

/// The block of the log's newest anchor, if it has one. The registry only grows, so the newest anchor's holds
/// every address an older one does. The anchors are listed alone: the stops of `coverage.json` are no concern of the
/// addresses.
///
/// # Errors
/// The anchors directory cannot be read.
pub fn newest_anchor(log: &Path) -> Result<Option<u64>, IndexError> {
    let anchors =
        rise_history::anchor_blocks(log).map_err(|e| IndexError::Anchor(e.to_string()))?;
    Ok(anchors.last().copied())
}

/// What the anchor at `block` gives of its registry.
#[derive(Debug)]
pub enum AnchorRegistry {
    /// Every `(address, user id)` of the registry inside it. A user id is given once and never reused
    /// (`AccountRegistry.getOrRegister`, contracts v0.1.30), so these hold for every later block.
    Read(Vec<(Address, u32)>),
    /// Nothing: its header says another reducer wrote it, which no read changes. It is set aside, as the walkers of the
    /// state ranges set its range aside, and is no failure. The refusal is the engine's, with the other reducer's name.
    SetAside(HistoryError),
}

/// The registry of the anchor at `block`, or its set-aside refusal. The one decision of the seed and of the audit of
/// the address table, which must agree: the header says whether another reducer wrote the anchor before anything of it
/// is read.
///
/// # Errors
/// The anchor cannot be read: it is damaged, or missing.
pub fn anchor_registry(log: &Path, block: u64) -> Result<AnchorRegistry, IndexError> {
    if let Some(refusal) = rise_history::other_reducers_refusal::<risex_dapp::Risex>(log, block) {
        return Ok(AnchorRegistry::SetAside(refusal));
    }
    let path = rise_history::anchor_path(log, block);
    let (_, state) = rise_store::read_compatible::<risex_state::state::State>(
        &path,
        &risex_state::reducer_version(),
    )
    .map_err(|e| IndexError::Anchor(format!("{}: {e}", path.display())))?;
    Ok(AnchorRegistry::Read(
        state.accounts().map(|(user, a)| (a, user)).collect(),
    ))
}

/// Learns the addresses of the newest anchor's registry, once per anchor and handle: the log may begin after the
/// registrations, which events alone then never show. One batch writes the addresses and moves the entries that were
/// pending under them. An anchor that cannot be read costs the timelines those addresses and nothing else: every pass
/// tries it again, and says so each time, at every pass of a builder (`serve`'s and `index`'s alike). The handle
/// remembers the anchor it has read, so the passes of a service that keeps it do not read the snapshot again.
/// An anchor another reducer wrote is set aside by its header, said once per handle, and no failure.
pub(in crate::build) fn seed_from_anchor(
    index: &Index,
    log: &Path,
    report: &mut BuildReport,
) -> Result<(), IndexError> {
    report.anchor_failed = None;
    let newest = match newest_anchor(log) {
        Ok(Some(block)) => block,
        Ok(None) => return Ok(()),
        Err(e) => {
            tracing::warn!(error = %e, "the anchors cannot be listed; addresses come from events only");
            report.anchor_failed = Some(e.to_string());
            return Ok(());
        }
    };
    if index.seeded() == Some(newest) {
        return Ok(());
    }
    // A pass seeds before its inexact pass looks at the ranges, so this is the one that says an anchor another
    // reducer wrote is set aside, with what it costs here: said once through this handle, whichever of the passes
    // meets it first. For an anchor written between the two it is the inexact pass, without the clause.
    let registry = match anchor_registry(log, newest) {
        Ok(AnchorRegistry::Read(registry)) => registry,
        Ok(AnchorRegistry::SetAside(error)) => {
            if index.first_aside(newest) {
                tracing::warn!(
                    anchor = newest,
                    %error,
                    "{}; the addresses of its registry come from events only",
                    rise_history::SET_ASIDE
                );
            }
            return Ok(());
        }
        Err(e) => {
            // Tried again at every pass, because the failure may be a moment's; the cost is one snapshot read per
            // pass while the anchor stays unreadable, and one line. A conflict or a failed write below is not
            // remembered either. A damaged anchor is counted, as the inexact pass's failure is.
            report.anchor_failed = Some(e.to_string());
            tracing::warn!(error = %e, "the newest anchor cannot be read; addresses come from events only");
            return Ok(());
        }
    };
    let mut batch = index.batch();
    let mut known: HashMap<Address, Option<u32>> = HashMap::new();
    let mut learned = 0u64;
    for &(address, user) in &registry {
        match resolve(index, &mut known, address)? {
            None => {
                known.insert(address, Some(user));
                adopt(index, &mut batch, address, user, report)?;
                learned += 1;
            }
            Some(stored) if stored != user => {
                return Err(IndexError::RegistryConflict {
                    address,
                    stored,
                    found: user,
                    origin: format!("the anchor at block {newest}"),
                });
            }
            Some(_) => {}
        }
    }
    if learned > 0 {
        index.write(batch, &[])?;
    }
    index.set_seeded(newest);
    report.seeded += learned;
    tracing::info!(
        anchor = newest,
        addresses = learned,
        "learned addresses from the anchor"
    );
    Ok(())
}
