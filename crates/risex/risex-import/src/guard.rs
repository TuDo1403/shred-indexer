//! What an import is allowed to read: the block's contracts version must be one the layout files read, and every
//! tracked proxy must run an implementation `config/versions.toml` lists for it.
//!
//! Every whole-state import calls [`check_import_block`] before `import_state`, through
//! `state::check_and_import_state`: a layout generated from another release reads the wrong slots without an
//! error, and an upgrade that happened while nothing was following leaves no `Upgraded` log to stop on.
//! `import_state` itself stays unguarded, and so do the partial reads of `risex-audit replay` (books, gaps and the
//! oracle at one block).

use alloy::primitives::{Address, B256, U256, uint};
use eyre::{bail, eyre};
use risex_config::{Emitters, Versions};
use risex_layout::layout::Layout;

use crate::import::Storage;

/// The EIP-1967 slot a proxy keeps its implementation's address in.
pub(crate) const IMPLEMENTATION_SLOT: U256 =
    uint!(0x360894a13ba1a3210667c828492db98dca3e2076cc3735a920a3ca505d382bbc_U256);

/// Refuses an import at `block` unless `versions` holds a reducer entry for it whose `layout` is the tag of the
/// loaded `layout` files, and every tracked proxy runs an implementation that entry lists: see
/// `check_implementations`. The errors name what disagrees.
pub fn check_import_block(
    storage: &mut impl Storage,
    (emitters, versions, layout): (&Emitters, &Versions, &Layout),
    block: u64,
) -> eyre::Result<()> {
    let version = versions
        .at(block)
        .ok_or_else(|| eyre!("block {block} is before the first entry of config/versions.toml"))?;
    if !version.reducer {
        bail!(
            "block {block} is in `{}`, which has no reducer: there is no state to import",
            version.contracts
        );
    }
    let wanted = version.layout.as_deref().ok_or_else(|| {
        eyre!(
            "config/versions.toml names no `layout` for `{}`, which holds block {block}",
            version.contracts
        )
    })?;
    match layout.source() {
        Some(have) if have == wanted => {}
        have => bail!(
            "block {block} is in `{}`, read by the layout `{wanted}`; the layout files are {}",
            version.contracts,
            have.map_or(
                "of no known release (no SOURCE beside them)".into(),
                |tag| format!("`{tag}`")
            )
        ),
    }
    check_implementations(storage, emitters, versions, block)
}

/// Refuses an import of a chain whose tracked proxies run an implementation `versions` does not list at
/// `block`. A run stops on the `Upgraded` log of an upgrade it follows; this is the check for one that happened
/// while nothing was following, read once at the start.
pub(crate) fn check_implementations(
    storage: &mut impl Storage,
    emitters: &Emitters,
    versions: &Versions,
    block: u64,
) -> eyre::Result<()> {
    for proxy in emitters.addresses() {
        // A collateral token is not a contract of ours, and Circle's proxy keeps its implementation elsewhere.
        if emitters.is_token(&proxy) {
            continue;
        }
        let name = emitters.name(&proxy).unwrap_or("an unnamed emitter");
        let word = storage.words(proxy, &[IMPLEMENTATION_SLOT])?;
        let word = word
            .first()
            .ok_or_else(|| eyre!("no implementation word for {name}"))?;
        let implementation = Address::from_word(B256::from(*word));
        if !versions.known_implementation(block, name, implementation) {
            bail!(
                "at block {block} {name} runs {implementation}, which config/versions.toml does not list"
            );
        }
    }
    Ok(())
}
