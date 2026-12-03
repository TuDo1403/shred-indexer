//! The engine's start functions bound to the RISEx reducer and to the contracts labels of its log.

use std::path::Path;

use risex_config::Emitters;
use risex_dapp::Risex;
use risex_dapp::history::LABELS;
use risex_state::state::State;

pub use rise_engine::start::{StartFrom, Unusable};

/// The state a RISEx run starts from.
pub type Start = rise_engine::start::Start<State>;

/// What [`locate`] found.
pub type Located = rise_engine::start::Located<State>;

/// What `run` says to do when it has no state to use: import the chain's state with `risex-audit bootstrap`, after
/// `block` when the log's state is the one refused, and give it as `--snapshot`. After it, and not at it: a snapshot at
/// the log's last block ties the log, and is the start but no anchor, so the old config's range would run on through
/// the run's blocks; one past it is registered as an anchor. `serve` has no such flag, and says its own way.
fn remedy(block: Option<u64>) -> String {
    let at = block.map_or_else(String::new, |block| format!(" after block {block}"));
    format!("import the chain's state with `risex-audit bootstrap`{at} and give it as --snapshot")
}

/// [`rise_engine::start::nothing_to_start_from`] for RISEx.
pub(crate) fn nothing_to_start_from(why: &str) -> String {
    rise_engine::start::nothing_to_start_from(why, &remedy(None))
}

/// [`rise_engine::start::refused_to_start_from`] for RISEx: `run --import` imports the state in its place.
pub(crate) fn refused_to_start_from(refused: Unusable) -> eyre::Report {
    let block = match &refused {
        Unusable::Config {
            own: false, block, ..
        } => Some(*block),
        _ => None,
    };
    let with_import = format!(
        "`run --import` imports the chain's state in its place, or {}",
        remedy(block)
    );
    rise_engine::start::refused_to_start_from(refused, &with_import)
}

/// [`rise_engine::start::find_start`] for RISEx. It applies no config check: a live start goes through [`locate`]
/// beside it. Its one caller outside the tests is [`crate::import::save_and_start`], which reads back the snapshot it
/// has just written from the state the import made under the config, and requires that it is the start.
pub fn find_start(own: Option<&Path>, log: Option<&Path>) -> eyre::Result<Option<Start>> {
    rise_engine::start::find_start::<Risex>(own, log, LABELS, &remedy(None))
}

/// [`rise_engine::start::reach`] for RISEx: the last block the log in `log` gives a state at.
pub(crate) fn reach(log: &Path) -> Result<Option<u64>, rise_history::HistoryError> {
    rise_engine::start::reach::<Risex>(log, LABELS)
}

/// [`rise_engine::start::locate`] for RISEx, as `run` starts: a state that was not imported under `emitters` (see
/// [`Emitters::fits`]) is no state to start from: the own snapshot is set aside when it is read, as another reducer's
/// is, and the log's state when it is chosen.
pub fn locate(
    own: Option<&Path>,
    log: Option<&Path>,
    emitters: &Emitters,
) -> eyre::Result<Located> {
    rise_engine::start::locate::<Risex>(own, log, LABELS, &remedy(None), |state| {
        emitters.fits(state)
    })
}
