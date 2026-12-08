//! The consumer feed (`DESIGN.md`).
#![deny(unsafe_code)]

pub mod frame;
pub mod full;
#[allow(unsafe_code)]
mod map;
mod mirror;
pub mod ring;
mod tap;

pub use mirror::{Event, Mirror, Opened, Reading, Step};
pub use ring::{Entry, Pushed, ReadError, Reader, Writer};
