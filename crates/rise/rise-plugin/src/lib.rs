//! The seam between the engine and a dapp.
//!
//! A [`Dapp`] is a reducer: a state and the rows it derives from logs. A [`Plugin`] is a step on the pending
//! thread: it notes what each transaction touched and, at a flush, extracts records from the state. Records
//! travel as [`Frame`]s to the plugin's [`Worker`], off the hot path, which raises [`Effects`]. A record that
//! goes to the shared-memory feed implements [`Codec`].
//! Pure: no I/O, no async, no clock.

mod dapp;
mod effects;
mod keys;
mod options;
mod plugin;
mod tap;

pub use dapp::{Applied, At, Dapp};
pub use effects::{Alert, Effects, Intent, Severity};
pub use keys::{Keys, Partition};
pub use options::{option, options};
pub use plugin::{Codec, Frame, Malformed, Plugin, Route, TooLarge, TxView, Worker};
pub use tap::{FullSet, Tap, Written};
