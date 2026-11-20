//! The consumer feed (`DESIGN.md`).
#![deny(unsafe_code)]

pub mod frame;
#[allow(unsafe_code)]
mod map;
pub mod ring;

pub use ring::{Pushed, ReadError, Reader, Writer};
