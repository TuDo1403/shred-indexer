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
/// `reach` when a log is given (its last state block), and give it as `--snapshot`. After it, and not at it: a snapshot
/// at the log's last block lies in the last range, which an anchor of another config may start, and is refused like one
/// below it; one past it lies in no range and is registered as an anchor. `serve` has no such flag, and says its own
/// way.
fn remedy(reach: Option<u64>) -> String {
    let after = reach.map_or_else(String::new, |block| format!(" after block {block}"));
    format!(
        "import the chain's state with `risex-audit bootstrap`{after} and give it as --snapshot"
    )
}

/// What [`find_start`] says to do when it cannot read back the snapshot an import has just written. That file is the
/// process's own and a moment old, so the cause is its disk or its path, and importing again or handing in another
/// snapshot would not mend it; and `serve` imports too, where `run`'s `--snapshot` is no setting, so none is named.
fn read_back_remedy(_reach: Option<u64>) -> String {
    "the import wrote that snapshot a moment ago: look at its file and the disk it is on".to_owned()
}

/// [`rise_engine::start::nothing_to_start_from`] for RISEx.
pub(crate) fn nothing_to_start_from(why: &str) -> String {
    rise_engine::start::nothing_to_start_from(why, &remedy(None))
}

/// [`rise_engine::start::refused_to_start_from`] for RISEx: `run --import` imports the state in its place, and the
/// state to give it comes after `reach`, the log's last state block when there is a log.
pub(crate) fn refused_to_start_from(refused: Unusable, reach: Option<u64>) -> eyre::Report {
    let with_import = format!(
        "`run --import` imports the chain's state in its place, or {}",
        remedy(reach)
    );
    rise_engine::start::refused_to_start_from(refused, &with_import)
}

/// [`rise_engine::start::find_start`] for RISEx. It applies no config check: a live start goes through [`locate`]
/// beside it. Its one caller outside the tests is [`crate::import::save_and_start`], which reads back the snapshot it
/// has just written from the state the import made under the config, and requires that it is the start; what an error
/// of it says to do is `read_back_remedy`, the same for `run` and `serve`.
pub fn find_start(own: Option<&Path>, log: Option<&Path>) -> eyre::Result<Option<Start>> {
    rise_engine::start::find_start::<Risex>(own, log, LABELS, read_back_remedy)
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
    rise_engine::start::locate::<Risex>(own, log, LABELS, remedy, |state| emitters.fits(state))
}
