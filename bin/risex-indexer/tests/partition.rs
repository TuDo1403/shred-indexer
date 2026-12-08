//! `--partition` reaches the host: the glue hands the plugins the share of the route keys the run follows, and
//! follows every key when it is not told.
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use std::time::Duration;

use common::{SlowBook, glue, monitor_options, state};
use rise_engine::glue::Glue;
use rise_plugin::Partition;
use risex_dapp::Risex;

#[test]
fn the_glue_hands_the_plugins_the_partition_the_run_follows() {
    let begun = |told: Option<Partition>| {
        let mut glue = glue(SlowBook(Duration::ZERO)).with_monitor(Some(monitor_options()));
        if let Some(partition) = told {
            glue = glue.with_partition(partition);
        }
        let (mut pending, sealed) = (Risex::new(state()), Risex::new(state()));
        glue.begin(&mut pending, &sealed)
            .unwrap()
            .unwrap()
            .options
            .partition
    };
    assert_eq!(begun(None), Partition::default());
    let second = "1/2".parse().unwrap();
    assert_eq!(begun(Some(second)), second);
}
