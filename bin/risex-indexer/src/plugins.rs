//! The plugins this binary can run: the names `--plugin` takes (`PLUGINS__ENABLED` for `serve`), one row each.
//!
//! A name only says which plugin a run has. How a plugin is set up stays in its own flags (a plugin's options
//! are not parsed here), and what builds it is `RisexGlue::begin`.

use std::path::Path;

use rise_engine::glue::Plugins;
use risex_dapp::Risex;

use crate::monitor::MonitorOptions;

/// One plugin the binary can run.
#[derive(Debug)]
pub struct Entry {
    /// What `--plugin` takes.
    pub name: &'static str,
    /// The flags that set it up, for the message that refuses `name:key=value`.
    pub flags: &'static str,
}

/// The plugins, one line each.
pub const TABLE: &[Entry] = &[Entry {
    name: "risk",
    flags: "--shards, --monitor-batch, --monitor-queue, --monitor-out, --monitor-no-wake and --feed",
}];

/// `--plugin`'s parser: a name in [`TABLE`], which is returned. A message that says what is wrong otherwise.
pub fn parse(spec: &str) -> Result<String, String> {
    let (name, options) = spec
        .split_once(':')
        .map_or((spec, None), |(name, options)| (name, Some(options)));
    let Some(entry) = TABLE.iter().find(|entry| entry.name == name) else {
        let names: Vec<_> = TABLE.iter().map(|entry| entry.name).collect();
        return Err(format!(
            "unknown plugin {name:?}: the plugins are {}",
            names.join(", ")
        ));
    };
    if let Some(options) = options {
        return Err(format!(
            "{} takes no options here ({options:?}): its settings are the flags {}",
            entry.name, entry.flags
        ));
    }
    Ok(name.to_owned())
}

/// Whether `name` is among the plugins a run was given.
pub fn enabled(given: &[String], name: &str) -> bool {
    given.iter().any(|given| given == name)
}

/// Whether the risk plugin is on: `--monitor` (`monitor`), or the name among the `given` plugins.
pub fn risk_on(monitor: bool, given: &[String]) -> bool {
    monitor || enabled(given, "risk")
}

/// The plugins of a replay, each as a run with no flags has it: risk is one worker, batches of 32 and the wake
/// filter on, as `run`'s flags default, and no feed. What a plugin writes it writes under `out`, as its live run
/// writes it: risk's changes are the lines of `out/verdicts.jsonl`.
pub fn for_replay(given: &[String], out: &Path) -> eyre::Result<Plugins<Risex>> {
    eyre::ensure!(
        enabled(given, "risk"),
        "a replay needs a plugin: --plugin risk"
    );
    MonitorOptions {
        shards: 1,
        wake: true,
        queue: 1_024,
        shard_queue: 65_536,
        batch: 32,
        out: Some(out.join("verdicts.jsonl")),
        hold: None,
        shard_hold: None,
        feed: None,
    }
    .plugins()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::{enabled, parse};

    #[test]
    fn a_name_in_the_table_is_taken_and_anything_else_says_what_is_known() {
        assert_eq!(parse("risk"), Ok("risk".to_owned()));
        let unknown = parse("funding").unwrap_err();
        assert!(
            unknown.contains("funding") && unknown.contains("risk"),
            "{unknown}"
        );
        // Risk's options are its flags: the message names them.
        let options = parse("risk:shards=2").unwrap_err();
        assert!(
            options.contains("--shards") && options.contains("--monitor-out"),
            "{options}"
        );
        assert!(parse("risk:").is_err());
    }

    #[test]
    fn a_plugin_is_enabled_when_given() {
        assert!(enabled(&["risk".to_owned()], "risk"));
        assert!(!enabled(&[], "risk"));
    }
}
