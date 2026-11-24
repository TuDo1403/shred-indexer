//! The values of `--on-error`.

use rise_engine::run::OnError;

/// What a run does when the sealed state can no longer be trusted: the flag's values for [`OnError`].
#[derive(Debug, Clone, Copy, Default, clap::ValueEnum)]
pub(crate) enum OnErrorArg {
    /// End the run at once, without writing the state.
    #[default]
    Stop,
    /// Record it and go on: a verification run has to see everything that goes wrong.
    Continue,
}

impl From<OnErrorArg> for OnError {
    fn from(arg: OnErrorArg) -> Self {
        match arg {
            OnErrorArg::Stop => Self::Stop,
            OnErrorArg::Continue => Self::Continue,
        }
    }
}
