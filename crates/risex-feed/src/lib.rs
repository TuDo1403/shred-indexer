//! The consumer feed (`DESIGN.md`).
#![deny(unsafe_code)]

pub mod frame;
#[allow(unsafe_code)]
mod map;
mod mirror;
pub mod ring;

pub use mirror::{Mirror, Step};
pub use ring::{Entry, Pushed, ReadError, Reader, Writer};
