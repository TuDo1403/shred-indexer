//! The consumer feed (`DESIGN.md`).
#![deny(unsafe_code)]

pub mod frame;
pub mod full;
#[allow(unsafe_code)]
mod map;
mod mirror;
pub mod ring;

pub use mirror::{Mirror, Opened, Step};
pub use ring::{Entry, Pushed, ReadError, Reader, Writer};
