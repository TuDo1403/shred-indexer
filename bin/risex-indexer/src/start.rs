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

/// How a RISEx state is imported, for the engine's refusal to start.
pub const IMPORT: &str = " with `risex-audit bootstrap`";

/// [`rise_engine::start::nothing_to_start_from`] for RISEx.
pub fn nothing_to_start_from(why: &str) -> String {
    rise_engine::start::nothing_to_start_from(why, IMPORT)
}

/// [`rise_engine::start::refused_to_start_from`] for RISEx: `run --import` imports the state in its place.
pub fn refused_to_start_from(refused: Unusable) -> eyre::Report {
    let remedy = format!(
        "`run --import` imports the chain's state in its place, or import it{IMPORT} and give it as --snapshot"
    );
    rise_engine::start::refused_to_start_from(refused, &remedy)
}

/// [`rise_engine::start::find_start`] for RISEx. It applies no config check: a live start goes through [`locate`]
/// beside it. Its one caller outside the tests is [`crate::import::save_and_start`], which reads back the snapshot it
/// has just written from the state the import made under the config, and requires that it is the start.
pub fn find_start(own: Option<&Path>, log: Option<&Path>) -> eyre::Result<Option<Start>> {
    rise_engine::start::find_start::<Risex>(own, log, LABELS, IMPORT)
}

/// [`rise_engine::start::reach`] for RISEx: the last block the log in `log` gives a state at.
pub fn reach(log: &Path) -> Result<Option<u64>, rise_history::HistoryError> {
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
    rise_engine::start::locate::<Risex>(own, log, LABELS, IMPORT, |state| emitters.fits(state))
}
