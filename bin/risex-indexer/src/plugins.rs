//! The plugins this binary can run: the names `--plugin` takes (`PLUGINS__ENABLED` for `serve`), one row each.
//!
//! A row is how a plugin's options are checked and how it is built. Risk's settings are flags of their own
//! (`--shards`, `--monitor-*`, `--feed`), so a `--plugin risk:key=value` is refused and says so; a plugin with
//! `key=value` options checks them in its row's `options` and is handed them, as typed, by its `build`. What each
//! row builds is the plugin's slot, which the host runs.

use std::path::Path;

use rise_engine::{
    glue::Plugins,
    host::{BATCH, HostOptions, Hosted, Slot, one_worker},
};
use rise_plugin::{Partition, Plugin};
use risex_airdrop::Airdrop;
use risex_dapp::Risex;
use risex_delist::Delist;
use risex_drift::Drift;
use risex_funding::Funding;
use risex_limits::Limits;
use risex_risk::Risk;
use risex_stale::Stale;

use crate::monitor::{DEFAULT_SHARDS, DEFAULT_WAKE, MONITOR_QUEUE, MonitorOptions, SHARD_QUEUE};

/// Makes a plugin's slot for a run. `options` is what followed `name:` in its `--plugin`, as typed, which its
/// `options` accepted. `risk` is the run's flags that are risk's, `None` when risk is off: only risk reads them.
pub type Build = fn(
    options: Option<&str>,
    risk: Option<&MonitorOptions>,
) -> eyre::Result<Box<dyn Hosted<Risex>>>;

/// One plugin the binary can run.
#[derive(Debug)]
pub struct Entry {
    /// What `--plugin` takes.
    pub name: &'static str,
    /// Reads what follows `name:` in `--plugin name:key=value,...`; the message that refuses it otherwise.
    pub options: fn(&str) -> Result<(), String>,
    /// Makes the plugin's slot for a run.
    pub build: Build,
    /// Whether the plugin runs in a replay only: `run` and `serve` refuse it, naming it.
    pub replay_only: bool,
}

/// The liquidatable monitor.
pub const RISK: Entry = Entry {
    name: <Risk as Plugin<Risex>>::NAME,
    options: |options| {
        Err(format!(
            "risk takes no options here ({options:?}): its settings are the flags --shards, --monitor-batch, \
             --monitor-queue, --monitor-out, --monitor-no-wake and --feed"
        ))
    },
    build: |_, risk| {
        risk.ok_or_else(|| eyre::eyre!("risk is on and has no settings"))?
            .slot()
    },
    replay_only: false,
};

/// The slot of a plugin that `made` says how it was refused, if it was, naming `P::NAME`: one worker, the options
/// every plugin here runs with.
fn slot<P: Plugin<Risex>>(made: Result<P, String>) -> eyre::Result<Box<dyn Hosted<Risex>>>
where
    P::Record: Clone,
{
    let plugin = made.map_err(|why| eyre::eyre!("{}: {why}", P::NAME))?;
    Ok(Box::new(Slot::<Risex, P>::new(plugin, one_worker())))
}

/// The funding keeper: one worker, which raises a few intents an hour and writes no rows.
pub const FUNDING: Entry = Entry {
    name: <Funding as Plugin<Risex>>::NAME,
    options: |options| Err(format!("funding takes no options ({options:?})")),
    build: |_, _| slot(Ok(Funding::default())),
    replay_only: false,
};

/// The limit keeper: one worker, which raises an intent when the manager's TVL has moved past a set share and writes no
/// rows.
pub const LIMITS: Entry = Entry {
    name: <Limits as Plugin<Risex>>::NAME,
    options: |options| Limits::from_options(Some(options)).map(drop),
    build: |options, _| slot(Limits::from_options(options)),
    replay_only: false,
};

/// The Stork staleness alert: one worker, which raises an alert per feed that has gone stale.
pub const STALE: Entry = Entry {
    name: <Stale as Plugin<Risex>>::NAME,
    options: |options| Stale::from_options(Some(options)).map(drop),
    build: |options, _| slot(Stale::from_options(options)),
    replay_only: false,
};

/// The book-drift alert: one worker, which raises an alert per market whose impact mid keeps away from its index.
pub const DRIFT: Entry = Entry {
    name: <Drift as Plugin<Risex>>::NAME,
    options: |options| Drift::from_options(Some(options)).map(drop),
    build: |options, _| slot(Drift::from_options(options)),
    replay_only: false,
};

/// The delist keeper: one worker, which raises the intents to settle what is left in a delisted market, in batches.
pub const DELIST: Entry = Entry {
    name: <Delist as Plugin<Risex>>::NAME,
    options: |options| Delist::from_options(Some(options)).map(drop),
    build: |options, _| slot(Delist::from_options(options)),
    replay_only: false,
};

/// The airdrop: one worker, which averages each user's balance of a token over the replay's range and writes the
/// Merkle tree of the amounts when it ends. A live run has no end to average to, so only a replay takes it.
pub const AIRDROP: Entry = Entry {
    name: <Airdrop as Plugin<Risex>>::NAME,
    options: |options| Airdrop::from_options(Some(options)).map(drop),
    build: |options, _| slot(Airdrop::from_options(options)),
    replay_only: true,
};

/// The plugins, one line each, in the order the host runs them.
pub const TABLE: &[Entry] = &[RISK, FUNDING, LIMITS, STALE, DRIFT, DELIST, AIRDROP];

/// A `--plugin` as typed, `name` or `name:options`, in its two parts.
fn split(spec: &str) -> (&str, Option<&str>) {
    spec.split_once(':')
        .map_or((spec, None), |(name, options)| (name, Some(options)))
}

/// `--plugin`'s parser for a replay: a name in [`TABLE`] with options its row accepts, which is returned as typed, for
/// the row's `build`. A message that says what is wrong otherwise.
pub fn parse(spec: &str) -> Result<String, String> {
    check(spec, false)
}

/// [`parse`] for a live run (`run`, `serve`): a plugin that runs in a replay only is refused, naming it, before its
/// options are read, and the message for an unknown name lists the plugins a live run takes, not that one.
pub fn parse_live(spec: &str) -> Result<String, String> {
    let (name, _) = split(spec);
    if TABLE
        .iter()
        .any(|entry| entry.name == name && entry.replay_only)
    {
        return Err(format!(
            "{name} is replay-only: run it with `shred-indexer replay --plugin {name}:...`, not live"
        ));
    }
    check(spec, true)
}

/// [`parse`] and [`parse_live`]: `live` leaves the replay-only rows out of the names a message offers.
fn check(spec: &str, live: bool) -> Result<String, String> {
    let (name, options) = split(spec);
    let offered = || TABLE.iter().filter(|entry| !(live && entry.replay_only));
    let Some(entry) = offered().find(|entry| entry.name == name) else {
        // `stale,max_age_s=5`: the options of a plugin follow its name after a `:`, and a comma ends the spec.
        if let Some((head, _)) = name.split_once(',')
            && offered().any(|entry| entry.name == head)
        {
            return Err(format!(
                "{name:?} is not a plugin: the options of {head} follow its name after a ':', as {head}:key=value"
            ));
        }
        let names: Vec<_> = offered().map(|entry| entry.name).collect();
        return Err(format!(
            "unknown plugin {name:?}: the plugins are {}",
            names.join(", ")
        ));
    };
    if let Some(options) = options {
        (entry.options)(options)?;
    }
    Ok(spec.to_owned())
}

/// `PLUGINS__ENABLED`'s text split into `--plugin` specs. Options hold commas (`drift:raise_bps=100,clear_bps=50`), so
/// a comma ends a plugin only where the next token starts one: a token is an option of the plugin before it when it is
/// `key=value` and its key holds no `:`. A plugin's name holds neither `=` nor `:`, and an option always holds `=`, so
/// `risk,funding` is two plugins and `stale:max_age_s=5,drift` is two too.
fn split_list(list: &str) -> Result<Vec<String>, String> {
    let mut specs: Vec<String> = Vec::new();
    if list.is_empty() {
        return Ok(specs);
    }
    for token in list.split(',') {
        if token
            .split_once('=')
            .is_some_and(|(key, _)| !key.contains(':'))
        {
            let Some(last) = specs.last_mut() else {
                return Err(format!("the option {token:?} follows no plugin"));
            };
            last.push(',');
            last.push_str(token);
        } else {
            specs.push(token.to_owned());
        }
    }
    Ok(specs)
}

/// `PLUGINS__ENABLED`'s parser: the plugins of a comma-separated list (`split_list`), each as [`parse_live`] takes it.
pub fn parse_list(list: &str) -> Result<Vec<String>, String> {
    let specs = split_list(list)?;
    specs
        .iter()
        .try_for_each(|spec| parse_live(spec).map(drop))?;
    Ok(specs)
}

/// Whether `entry` is among the plugins a run was given.
pub fn enabled(given: &[String], entry: &Entry) -> bool {
    given.iter().any(|given| split(given).0 == entry.name)
}

/// Whether the risk plugin is on: `--monitor` (`monitor`), or the name among the `given` plugins.
pub fn risk_on(monitor: bool, given: &[String]) -> bool {
    monitor || enabled(given, &RISK)
}

/// The slots of the rows of `table` that `given` names, in the table's order. A plugin named twice is refused: which
/// of the two option strings the run would use is not a thing to leave to the order of the flags.
fn build_from(
    table: &[Entry],
    given: &[String],
    risk: Option<&MonitorOptions>,
) -> eyre::Result<Vec<Box<dyn Hosted<Risex>>>> {
    for (at, spec) in given.iter().enumerate() {
        let name = split(spec).0;
        eyre::ensure!(
            given[..at].iter().all(|before| split(before).0 != name),
            "{name} is given twice: one --plugin {name} carries all its options"
        );
    }
    table
        .iter()
        .filter_map(|entry| {
            let (_, options) = given
                .iter()
                .map(|given| split(given))
                .find(|(name, _)| *name == entry.name)?;
            Some((entry.build)(options, risk))
        })
        .collect()
}

/// The plugins `given` names, built in the table's order with the host's options; `None` when it
/// names none. `risk` is the run's flags that are risk's.
pub fn plugins(
    given: &[String],
    risk: Option<&MonitorOptions>,
) -> eyre::Result<Option<Plugins<Risex>>> {
    let hosted = build_from(TABLE, given, risk)?;
    Ok((!hosted.is_empty()).then(|| Plugins {
        hosted,
        options: HostOptions {
            batch: risk.map_or(BATCH, |risk| risk.batch),
            effects: None,
            block: 0,
            lossless: false,
            partition: Partition::default(),
        },
    }))
}

/// The plugins of a replay, each as a run with no flags has it: risk is [`DEFAULT_SHARDS`] shards, batches of 32 and
/// the wake filter on ([`DEFAULT_WAKE`]), as `run`'s flags default, and no feed. What a plugin writes it writes under
/// `out`, as its live run writes it: risk's changes are the lines of `out/verdicts.jsonl`.
pub fn for_replay(given: &[String], out: &Path) -> eyre::Result<Plugins<Risex>> {
    let risk = MonitorOptions {
        shards: DEFAULT_SHARDS,
        wake: DEFAULT_WAKE,
        queue: MONITOR_QUEUE,
        shard_queue: SHARD_QUEUE,
        batch: BATCH,
        out: Some(out.join("verdicts.jsonl")),
        hold: None,
        shard_hold: None,
        feed: None,
    };
    plugins(given, Some(&risk))?
        .ok_or_else(|| eyre::eyre!("a replay needs a plugin: --plugin NAME"))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::{Entry, FUNDING, RISK, TABLE, build_from, enabled, parse, parse_list, plugins};

    /// A comma ends a plugin only where the next token is not `key=value`: a plugin's options hold commas.
    #[test]
    fn a_list_keeps_the_commas_inside_a_plugins_options() {
        let list = |text| parse_list(text).unwrap();
        assert_eq!(list("risk,funding"), ["risk", "funding"]);
        assert_eq!(list(""), Vec::<String>::new());
        let spec = |text: &str| parse_list(text).unwrap_err();
        assert!(spec("shards=2").contains("follows no plugin"));
        assert!(spec("risk,,funding").contains("unknown plugin"));
        assert!(spec("risk,nothing").contains("nothing"));
    }

    /// A name with options is told from an option by its `:`.
    #[test]
    fn a_token_with_a_name_and_options_starts_a_plugin() {
        assert_eq!(
            super::split_list("a:x=1,y=2,b,c:z=3").unwrap(),
            ["a:x=1,y=2", "b", "c:z=3"]
        );
        assert_eq!(
            super::split_list("a:x=1,b:y=2").unwrap(),
            ["a:x=1", "b:y=2"]
        );
        assert_eq!(super::split_list("a,b").unwrap(), ["a", "b"]);
    }

    #[test]
    fn a_name_in_the_table_is_taken_and_anything_else_says_what_is_known() {
        assert_eq!(parse("risk"), Ok("risk".to_owned()));
        assert_eq!(parse("funding"), Ok("funding".to_owned()));
        let unknown = parse("nothing").unwrap_err();
        assert!(
            unknown.contains("nothing")
                && unknown.contains("risk")
                && unknown.contains("funding")
                && unknown.contains("stale")
                && unknown.contains("drift")
                && unknown.contains("delist")
                && unknown.contains("limits")
                && unknown.contains("airdrop"),
            "{unknown}"
        );
        // Risk's options are its flags: the message names them.
        let options = parse("risk:shards=2").unwrap_err();
        assert!(
            options.contains("--shards") && options.contains("--monitor-out"),
            "{options}"
        );
        assert!(parse("risk:").is_err());
        let comma = parse("stale,max_age_s=5").unwrap_err();
        assert!(
            comma.contains("after a ':'") && comma.contains("stale:key=value"),
            "{comma}"
        );
        assert!(parse("funding:every=1").unwrap_err().contains("funding"));
    }

    /// A row that takes options is handed them as typed, once, whatever the other rows are given.
    #[test]
    fn a_rows_options_reach_its_constructor() {
        const SETS: Entry = Entry {
            name: "sets",
            options: |_| Ok(()),
            build: |options, _| Err(eyre::eyre!("built with {options:?}")),
            replay_only: false,
        };
        let built = |given: &[&str]| {
            let given: Vec<String> = given.iter().map(|spec| (*spec).to_owned()).collect();
            build_from(&[SETS], &given, None)
                .err()
                .map(|e| e.to_string())
        };
        assert_eq!(
            built(&["sets:a=1,b=2"]).as_deref(),
            Some("built with Some(\"a=1,b=2\")")
        );
        assert_eq!(built(&["sets"]).as_deref(), Some("built with None"));
        // A plugin named twice is refused; one that is not given is not built.
        assert_eq!(
            built(&["sets:x=1", "sets:y=2"]).as_deref(),
            Some("sets is given twice: one --plugin sets carries all its options")
        );
        assert_eq!(built(&["risk"]), None);
        // A spec is returned as typed, so that the row finds its options at build time.
        assert_eq!(parse("risk"), Ok("risk".to_owned()));
    }

    #[test]
    fn stale_takes_its_age_and_refuses_anything_else_naming_it() {
        assert_eq!(parse("stale"), Ok("stale".to_owned()));
        assert_eq!(
            parse("stale:max_age_s=5"),
            Ok("stale:max_age_s=5".to_owned())
        );
        assert!(
            parse("stale:max_age_s=x")
                .unwrap_err()
                .contains("max_age_s")
        );
        assert!(parse("stale:age=5").unwrap_err().contains("age"));
        // The row builds with its options, and refuses what it cannot read.
        let given = |spec: &str| vec![spec.to_owned()];
        let built = plugins(&given("stale:max_age_s=5"), None).unwrap().unwrap();
        assert_eq!(built.hosted.len(), 1);
        assert!(!built.hosted[0].critical());
        let refused = plugins(&given("stale:max_age_s=x"), None).err().unwrap();
        assert!(refused.to_string().contains("max_age_s"), "{refused}");
    }

    #[test]
    fn drift_takes_its_three_options_and_refuses_anything_else_naming_the_option() {
        let given = |spec: &str| vec![spec.to_owned()];
        for ok in [
            "drift",
            "drift:blocks=2",
            "drift:raise_bps=100,clear_bps=50,blocks=5",
        ] {
            assert_eq!(parse(ok), Ok(ok.to_owned()));
            let built = plugins(&given(ok), None).unwrap().unwrap();
            assert!(!built.hosted[0].critical());
        }
        assert!(
            parse("drift:clear_bps=200")
                .unwrap_err()
                .contains("clear_bps")
        );
        assert!(parse("drift:blocks=0").unwrap_err().contains("blocks"));
        assert!(parse("drift:speed=1").unwrap_err().contains("speed"));
        let refused = plugins(&given("drift:blocks=0"), None).err().unwrap();
        assert!(refused.to_string().contains("blocks"), "{refused}");
    }

    #[test]
    fn delist_takes_its_batch_and_refuses_anything_else_naming_the_option() {
        let given = |spec: &str| vec![spec.to_owned()];
        for ok in ["delist", "delist:batch=1", "delist:batch=50"] {
            assert_eq!(parse(ok), Ok(ok.to_owned()));
            let built = plugins(&given(ok), None).unwrap().unwrap();
            assert!(!built.hosted[0].critical());
        }
        assert!(parse("delist:batch=0").unwrap_err().contains("batch"));
        assert!(parse("delist:size=3").unwrap_err().contains("size"));
        let refused = plugins(&given("delist:batch=0"), None).err().unwrap();
        assert!(refused.to_string().contains("batch"), "{refused}");
    }

    #[test]
    fn limits_takes_its_share_and_refuses_anything_else_naming_the_option() {
        let given = |spec: &str| vec![spec.to_owned()];
        for ok in ["limits", "limits:move_bps=1", "limits:move_bps=500"] {
            assert_eq!(parse(ok), Ok(ok.to_owned()));
            let built = plugins(&given(ok), None).unwrap().unwrap();
            assert!(!built.hosted[0].critical());
        }
        assert!(parse("limits:move_bps=0").unwrap_err().contains("move_bps"));
        assert!(parse("limits:move_bps=x").unwrap_err().contains("move_bps"));
        assert!(parse("limits:speed=3").unwrap_err().contains("speed"));
        let refused = plugins(&given("limits:move_bps=0"), None).err().unwrap();
        assert!(refused.to_string().contains("move_bps"), "{refused}");
        // After its option, in a list, a comma goes on with the option and then the next plugin starts.
        assert_eq!(
            super::parse_list("limits:move_bps=300,delist:batch=5,funding").unwrap(),
            ["limits:move_bps=300", "delist:batch=5", "funding"]
        );
    }

    #[test]
    fn airdrop_takes_a_token_and_refuses_anything_else_naming_the_option() {
        let given = |spec: &str| vec![spec.to_owned()];
        let ok = "airdrop:token=0xe436820ba0c69702c1d3e601d421c0ef38262739";
        assert_eq!(parse(ok), Ok(ok.to_owned()));
        let built = plugins(&given(ok), None).unwrap().unwrap();
        assert!(!built.hosted[0].critical());
        assert!(
            parse("airdrop:token=nothing")
                .unwrap_err()
                .contains("token")
        );
        assert!(parse("airdrop:speed=3").unwrap_err().contains("speed"));
        // Without its token it parses, and the build refuses it, naming the option.
        let refused = plugins(&given("airdrop"), None).err().unwrap();
        assert!(refused.to_string().contains("token"), "{refused}");
    }

    /// A live run refuses a replay-only plugin by name, however it is given; a replay takes it.
    #[test]
    fn a_live_run_refuses_a_replay_only_plugin_naming_it() {
        let spec = "airdrop:token=0xe436820ba0c69702c1d3e601d421c0ef38262739";
        for given in [spec, "airdrop", "airdrop:speed=3"] {
            let refused = super::parse_live(given).unwrap_err();
            assert!(
                refused.contains("airdrop") && refused.contains("replay-only"),
                "{refused}"
            );
        }
        let refused = parse_list(&format!("risk,{spec}")).unwrap_err();
        assert!(refused.contains("replay-only"), "{refused}");
        assert_eq!(super::parse_live("funding"), Ok("funding".to_owned()));
        assert_eq!(parse(spec), Ok(spec.to_owned()));
    }

    /// The names an unknown plugin's message offers are the ones its parser takes: a replay's include the replay-only
    /// rows, a live run's (`run`, and `serve` through its list) leave them out.
    #[test]
    fn an_unknown_plugin_is_refused_with_the_names_its_parser_takes() {
        let names = |live: bool| {
            let offered = TABLE.iter().filter(|entry| !(live && entry.replay_only));
            offered
                .map(|entry| entry.name)
                .collect::<Vec<_>>()
                .join(", ")
        };
        let replay = parse("nothing").unwrap_err();
        assert!(
            replay.ends_with(&format!("the plugins are {}", names(false))),
            "{replay}"
        );
        assert!(replay.contains("airdrop"), "{replay}");
        for live in [
            super::parse_live("nothing").unwrap_err(),
            parse_list("nothing").unwrap_err(),
        ] {
            assert!(
                live.ends_with(&format!("the plugins are {}", names(true))),
                "{live}"
            );
            assert!(!live.contains("airdrop"), "{live}");
        }
    }

    #[test]
    fn a_plugin_is_enabled_when_given() {
        assert!(enabled(&["risk".to_owned()], &RISK));
        assert!(!enabled(&[], &RISK));
        assert!(enabled(&["funding".to_owned()], &FUNDING));
    }

    #[test]
    fn the_plugins_given_are_built_in_the_tables_order_and_funding_needs_no_risk_settings() {
        let funding = ["funding".to_owned()];
        let alone = plugins(&funding, None).unwrap().unwrap();
        assert_eq!(alone.hosted.len(), 1);
        // Not critical: a dead funding worker is reported and the run goes on.
        assert!(!alone.hosted[0].critical());
        assert_eq!(alone.options.batch, 32);
        assert!(plugins(&[], None).unwrap().is_none());
        // Risk with no settings to build from is an error, not a silent omission.
        assert!(plugins(&["risk".to_owned()], None).is_err());
    }
}
