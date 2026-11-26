//! The engine's start functions bound to the RISEx reducer and to the contracts labels of its log.

use std::path::Path;

use risex_dapp::Risex;
use risex_dapp::history::LABELS;
use risex_state::state::State;

pub use rise_engine::start::StartFrom;

/// The state a RISEx run starts from.
pub type Start = rise_engine::start::Start<State>;

/// How a RISEx state is imported, for the engine's refusal to start.
pub const IMPORT: &str = " with `risex-audit bootstrap`";

/// [`rise_engine::start::nothing_to_start_from`] for RISEx.
pub fn nothing_to_start_from(why: &str) -> String {
    rise_engine::start::nothing_to_start_from(why, IMPORT)
}

/// [`rise_engine::start::find_start`] for RISEx.
pub fn find_start(own: Option<&Path>, log: Option<&Path>) -> eyre::Result<Option<Start>> {
    rise_engine::start::find_start::<Risex>(own, log, LABELS, IMPORT)
}

/// [`rise_engine::start::choose_start`] for RISEx.
pub fn choose_start(own: Option<&Path>, log: Option<&Path>) -> eyre::Result<Start> {
    rise_engine::start::choose_start::<Risex>(own, log, LABELS, IMPORT)
}
