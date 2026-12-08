//! A glue whose monitor is on (`--monitor`, or `risk` named among the plugins) builds risk once, even when `risk`
//! is also among the plugins it was given.
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use std::time::Duration;

use common::{SlowBook, glue, monitor_options, state};
use rise_engine::glue::Glue;
use risex_dapp::Risex;

fn slots(names: &[&str]) -> usize {
    let glue = glue(SlowBook(Duration::ZERO))
        .with_monitor(Some(monitor_options()))
        .with_plugins(names.iter().map(|name| (*name).to_owned()).collect());
    let (mut pending, sealed) = (Risex::new(state()), Risex::new(state()));
    glue.begin(&mut pending, &sealed)
        .unwrap()
        .unwrap()
        .hosted
        .len()
}

#[test]
fn risk_named_among_the_plugins_is_built_once() {
    // `run --plugin risk` (the monitor turns on with it) and `serve`'s `PLUGINS__ENABLED=risk,funding`.
    assert_eq!(slots(&[]), 1);
    assert_eq!(slots(&["risk"]), 1);
    assert_eq!(slots(&["risk", "funding"]), 2);
    assert_eq!(slots(&["funding"]), 2);
}
