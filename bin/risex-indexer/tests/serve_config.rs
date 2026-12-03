//! `shred-indexer serve` takes its settings from the environment: a variable that is required and unset, or set
//! to a value that does not parse, ends the start with an error that names it, before anything else happens.
//! The mapping of each variable onto what `run` gets is a unit test beside `serve_cmd.rs`, which can see `run`'s
//! arguments.
#![allow(clippy::unwrap_used, missing_docs)]

use std::process::{Command, Output};

use risex_testkit::child::Reaped;

/// The binary with only `vars` in its environment, so that nothing of the machine running the test leaks in.
/// Nothing listens on port 1: a start that got past its settings fails on the node, which the tests rule out.
fn serve(vars: &[(&str, &str)], args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_shred-indexer"))
        .current_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
        .env_clear()
        .envs(vars.iter().copied())
        .arg("serve")
        .args(args)
        .output()
        .unwrap()
}

const URLS: [(&str, &str); 2] = [
    ("RPC__HTTP_URL", "http://127.0.0.1:1"),
    ("RPC__WS_URL", "ws://127.0.0.1:1"),
];

/// The start failed, and its error names `name` and says nothing of the node.
fn refused_naming(output: &Output, name: &str) {
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{stderr}");
    assert!(stderr.contains(name), "wanted {name} named: {stderr}");
    assert!(!stderr.contains("eth_chainId"), "{stderr}");
}

#[test]
fn an_unset_required_variable_is_named() {
    refused_naming(&serve(&[URLS[1]], &[]), "RPC__HTTP_URL");
    refused_naming(&serve(&[URLS[0]], &[]), "RPC__WS_URL");
}

#[test]
fn an_invalid_value_is_named_and_never_replaced_by_a_default() {
    for (name, value) in [
        ("MONITOR__SHARDS", "0"),
        ("MONITOR__SHARDS", "257"),
        ("PARTITION", "2/2"),
        ("PARTITION", "1/0"),
        ("PARTITION", "1"),
        ("FEED__SIZE_MB", "abc"),
        ("FEED__SIZE_MB", "0"),
        ("FEED__PATH", ""),
        ("APP_ENV", "testnet"),
        ("APP_ENV", ""),
        ("MONITOR__ENABLED", "yes"),
        ("INDEX__ENABLED", "1"),
        ("RECOVERY__REIMPORT", "on"),
        ("RECOVERY__REIMPORTS_PER_DAY", "-1"),
        ("DATA__DIR", ""),
        ("LISTEN__METRICS", "9090"),
        ("API__LISTEN", "localhost"),
        ("RPC__HTTP_URL", "not a url"),
        ("RUST_LOG", "info,[=x"),
        ("RUST_LOG", ""),
    ] {
        let mut vars = URLS.to_vec();
        vars.retain(|(set, _)| *set != name);
        vars.push((name, value));
        refused_naming(&serve(&vars, &[]), name);
    }
}

#[test]
fn an_unknown_environment_says_what_an_environment_needs() {
    let mut vars = URLS.to_vec();
    vars.push(("APP_ENV", "testnet"));
    let output = serve(&vars, &[]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("mainnet") && stderr.contains("config/testnet.toml"),
        "{stderr}"
    );
}

#[test]
fn a_feed_without_the_monitor_is_refused_naming_both() {
    let mut vars = URLS.to_vec();
    vars.push(("FEED__PATH", "/tmp/updates.ring"));
    vars.push(("MONITOR__ENABLED", "false"));
    let output = serve(&vars, &[]);
    refused_naming(&output, "FEED__PATH");
    refused_naming(&output, "MONITOR__ENABLED");
}

/// clap's order: a flag on the command line wins over the variable, which is then not read at all, so an invalid
/// value behind a flag is no error. The start then fails on the unknown environment, which proves it got past
/// the shards.
#[test]
fn a_flag_overrides_its_variable() {
    let mut vars = URLS.to_vec();
    vars.push(("MONITOR__SHARDS", "0"));
    vars.push(("APP_ENV", "testnet"));
    let output = serve(&vars, &["--monitor-shards", "2"]);
    refused_naming(&output, "APP_ENV");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!stderr.contains("MONITOR__SHARDS"), "{stderr}");
}

/// SIGTERM ends the process while it waits for a node that accepts and never answers: no phase is exempt from the
/// grace period, the first one included.
#[test]
fn sigterm_ends_the_start_that_waits_for_a_hung_node() {
    let node = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", node.local_addr().unwrap());
    // Accepts and holds every connection open without a word.
    std::thread::spawn(move || {
        let held: Vec<_> = node.incoming().flatten().collect();
        drop(held);
    });
    let data = tempfile::tempdir().unwrap();
    // Killed if the test fails before it waits: the child holds the test's output.
    let mut child = Reaped::new(
        Command::new(env!("CARGO_BIN_EXE_shred-indexer"))
            .current_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
            .env_clear()
            .env("RPC__HTTP_URL", &url)
            .env("RPC__WS_URL", "ws://127.0.0.1:1")
            .env("DATA__DIR", data.path())
            .env("LISTEN__METRICS", "127.0.0.1:0")
            .arg("serve")
            .spawn()
            .unwrap(),
    );
    // `serve` installs its signal handler and then takes the snapshot's lock, so the lock file is there once a signal
    // would be caught; one before it would end the process by default, which is not what is under test. A deadline and
    // not a fixed wait: a host under load may start the child late.
    let lock = data.path().join("state.snap.lock");
    let by = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while !lock.exists() {
        assert!(child.try_wait().unwrap().is_none(), "ended by itself");
        assert!(std::time::Instant::now() < by, "never took its lock");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(child.try_wait().unwrap().is_none(), "ended by itself");
    Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .unwrap();
    let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        assert!(
            std::time::Instant::now() < until,
            "still waiting for the node"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    };
    assert!(status.success(), "{status:?}");
}

/// A variable of `serve`'s sections, or one that starts with `PARTITION`, that `serve` does not know is a misspelling,
/// and a misspelling must not be a default: the start refuses it, naming it.
#[test]
fn a_misspelt_variable_is_refused_naming_it() {
    for name in [
        "INDEX__ENABLE",
        "RECOVERY__REIMPORT_PER_DAY",
        "MONITOR__SHARD",
        "API__LISTENS",
        "PARTITIONS",
        "PARTITION__K",
    ] {
        let mut vars = URLS.to_vec();
        vars.push((name, "1"));
        refused_naming(&serve(&vars, &[]), name);
    }
}
