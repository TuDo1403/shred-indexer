//! The guard for a child process: dropped, it kills and reaps the child; waited for, it gives the output back.
#![allow(missing_docs, clippy::unwrap_used)]

use std::process::{Command, Stdio};

use risex_testkit::child::Reaped;

#[test]
fn a_dropped_guard_kills_and_reaps_its_child() {
    let child = Reaped::new(Command::new("sleep").arg("30").spawn().unwrap());
    let pid = child.id().to_string();
    drop(child);
    // A process that is gone, and not a zombie waiting to be waited on, is one `kill -0` cannot find.
    let found = Command::new("kill").args(["-0", &pid]).status().unwrap();
    assert!(!found.success());
}

#[test]
fn a_child_waited_for_gives_its_output_and_is_not_killed() {
    let child = Reaped::new(
        Command::new("echo")
            .arg("done")
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    assert_eq!(output.stdout, b"done\n");
}
