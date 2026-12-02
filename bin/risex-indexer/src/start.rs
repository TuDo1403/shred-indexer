//! The engine's start functions bound to the RISEx reducer and to the contracts labels of its log.

use std::path::Path;

use risex_config::Emitters;
use risex_dapp::Risex;
use risex_dapp::history::LABELS;
use risex_state::state::State;

use rise_engine::start::only_fitting;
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

/// [`rise_engine::start::find_start`] for RISEx. It applies no config check: a live start goes through [`locate`]
/// beside it. This serves the tests and [`crate::import::save_and_start`], whose import under the config fits by
/// construction.
pub fn find_start(own: Option<&Path>, log: Option<&Path>) -> eyre::Result<Option<Start>> {
    rise_engine::start::find_start::<Risex>(own, log, LABELS, IMPORT)
}

/// [`rise_engine::start::locate`] for RISEx, as `run` starts: a state that was not imported under `emitters` (see
/// [`Emitters::fits`]) is no state to start from, and is refused as another reducer's is.
pub fn locate(
    own: Option<&Path>,
    log: Option<&Path>,
    emitters: &Emitters,
) -> eyre::Result<Located> {
    let located = rise_engine::start::locate::<Risex>(own, log, LABELS, IMPORT)?;
    Ok(only_fitting(located, |state| emitters.fits(state)))
}
