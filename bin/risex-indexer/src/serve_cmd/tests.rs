#![allow(clippy::unwrap_used)]

use clap::{CommandFactory, Parser};

use crate::{
    Cli, Command,
    run_cmd::tests::{mainnet, offline},
};

/// `serve`'s engine judges a state by the config it runs under (`Emitters::fits`), and not by the trait's default,
/// which accepts every state.
#[test]
fn the_engine_of_serve_refuses_a_state_that_is_not_the_configs() {
    use rise_engine::service::{Engine, Service};
    let Command::Serve(serve) = Cli::try_parse_from([
        "x",
        "serve",
        "--rpc-http-url=http://127.0.0.1:1",
        "--rpc-ws-url=ws://127.0.0.1:1",
    ])
    .unwrap()
    .command
    else {
        panic!("not `serve`")
    };
    let args = serve.run_args().unwrap();
    let (emitters, state) = mainnet();
    let engine = super::Real {
        ctx: offline(&args, emitters),
        args,
        service: std::sync::Arc::new(Service::new("test")),
    };
    let fits = engine.fits();
    assert_eq!(fits(&state), Ok(()));
    let (_, mut listed_since) = mainnet();
    let token = alloy::primitives::Address::repeat_byte(0x71);
    listed_since.set_token_decimals(token, 18);
    let error = fits(&listed_since).unwrap_err();
    assert!(error.contains(&token.to_string()), "{error}");
}

/// An address in use ends `serve`'s start at once, as it ends every command's `--metrics`: the error names the
/// setting and the address (`serve_metrics` owns the bind, the log line and the error for all of them).
#[tokio::test]
async fn a_metrics_address_in_use_ends_the_start_naming_it() {
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = taken.local_addr().unwrap();
    let data = tempfile::tempdir().unwrap();
    let words = [
        "x".to_owned(),
        "serve".to_owned(),
        "--rpc-http-url=http://127.0.0.1:1".to_owned(),
        "--rpc-ws-url=ws://127.0.0.1:1".to_owned(),
        format!("--listen-metrics={addr}"),
        format!("--data-dir={}", data.path().display()),
    ];
    let Command::Serve(args) = Cli::try_parse_from(words).unwrap().command else {
        panic!("not `serve`")
    };
    let error = super::serve(args).await.unwrap_err();
    let said = format!("{error:#}");
    assert!(
        said.starts_with(&format!("binding LISTEN__METRICS {addr}")),
        "{said}"
    );
}

/// What `serve` says to do for a start with no state is its own: `--snapshot` is a flag of `run`, and the state `serve`
/// starts from is the data directory's `state.snap`.
#[test]
fn the_engine_of_serve_says_its_own_way_to_a_state() {
    use rise_engine::service::{Engine, Service};
    let Command::Serve(serve) = Cli::try_parse_from([
        "x",
        "serve",
        "--rpc-http-url=http://127.0.0.1:1",
        "--rpc-ws-url=ws://127.0.0.1:1",
    ])
    .unwrap()
    .command
    else {
        panic!("not `serve`")
    };
    let args = serve.run_args().unwrap();
    let (emitters, _) = mainnet();
    let engine = super::Real {
        ctx: offline(&args, emitters),
        args,
        service: std::sync::Arc::new(Service::new("test")),
    };
    let remedy = engine.remedy();
    assert!(remedy.contains("state.snap"), "{remedy}");
    assert!(!remedy.contains("--snapshot"), "{remedy}");
}

/// `serve`'s and `run`'s arguments from these command lines: serve's are flags here, not variables, since
/// both go through the same argument and a test that set the environment would race the others.
fn both(serve: &[&str], run: &[&str]) -> (String, String) {
    let parsed = |args: &[&str]| Cli::try_parse_from(args).unwrap().command;
    let Command::Serve(serve) = parsed(&[&["x", "serve"], serve].concat()) else {
        panic!()
    };
    let Command::Run(run) = parsed(&[&["x", "run"], run].concat()) else {
        panic!()
    };
    (
        format!("{:?}", serve.run_args().unwrap()),
        format!("{run:?}"),
    )
}

const URLS: [&str; 4] = [
    "--rpc-http-url=http://node:8545",
    "--rpc-ws-url=ws://node:8546",
    "--rpc=http://node:8545",
    "--ws=ws://node:8546",
];

/// What every `run` below shares: the layout of `/data`, the environment's files, `--import`.
const LAYOUT: [&str; 11] = [
    "--config=config/mainnet.toml",
    "--versions=config/versions.toml",
    "--snapshot=/data/state.snap",
    "--out-snapshot=/data/state.snap",
    "--out=/data/out",
    "--log=/data/log",
    "--layout=audit/layout/layout.json",
    "--roots=audit/roots.toml",
    "--import",
    "--metrics=0.0.0.0:9090",
    "--monitor-out=/data/out/verdicts.jsonl",
];

/// Each setting gives `run` exactly what the matching flag gives it, and the rest is `run`'s defaults.
#[test]
#[expect(clippy::too_many_lines, reason = "one row for each setting")]
fn every_setting_maps_onto_the_flag_run_would_get() {
    let serve_urls = &URLS[..2];
    let run_urls = &URLS[2..];
    let rows: [(&[&str], &[&str]); 14] = [
        // Not a setting (no variable): `continue` is for verifying a build against a chain whose state it cannot
        // yet carry. A cause is then recorded and gone past, and the state is condemned.
        (
            &["--on-error=continue"],
            &["--monitor", "--on-error", "continue"],
        ),
        (&[], &["--monitor"]),
        (&["--monitor-shards=4"], &["--monitor", "--shards=4"]),
        (&["--partition=1/2"], &["--monitor", "--partition=1/2"]),
        // PLUGINS__ENABLED is `--plugin`, once for each name in the comma-separated list.
        (&["--plugins-enabled=risk"], &["--monitor", "--plugin=risk"]),
        (
            &["--plugins-enabled=risk,risk"],
            &["--monitor", "--plugin=risk", "--plugin=risk"],
        ),
        (
            &["--plugins-enabled=risk,funding"],
            &["--monitor", "--plugin=risk", "--plugin=funding"],
        ),
        // Commas inside a plugin's options are the plugin's: a token that is `key=value` continues the one before
        // it.
        (
            &["--plugins-enabled=stale:max_age_s=5"],
            &["--monitor", "--plugin=stale:max_age_s=5"],
        ),
        (
            &["--plugins-enabled=stale:max_age_s=5,risk,funding"],
            &[
                "--monitor",
                "--plugin=stale:max_age_s=5",
                "--plugin=risk",
                "--plugin=funding",
            ],
        ),
        (
            &["--plugins-enabled=drift:raise_bps=100,clear_bps=50,blocks=5,stale"],
            &[
                "--monitor",
                "--plugin=drift:raise_bps=100,clear_bps=50,blocks=5",
                "--plugin=stale",
            ],
        ),
        (
            &["--feed-path=/feed/updates.ring", "--feed-size-mb=128"],
            &[
                "--monitor",
                "--feed=/feed/updates.ring",
                "--feed-size=134217728",
            ],
        ),
        (
            &["--listen-metrics=127.0.0.1:9184"],
            &["--monitor", "--metrics=127.0.0.1:9184"],
        ),
        (&["--data-dir=/srv"], &["--monitor"]),
        // Settings that `run` does not have change nothing of its arguments.
        (
            &[
                "--index-enabled=false",
                "--api-listen=0.0.0.0:8080",
                "--recovery-reimport=true",
                "--recovery-reimports-per-day=1",
            ],
            &["--monitor"],
        ),
    ];
    for (serve, run) in rows {
        let serve = [serve_urls, serve].concat();
        let mut run = [run_urls, &LAYOUT, run].concat();
        if serve.iter().any(|a| a.starts_with("--listen-metrics")) {
            run.retain(|a| *a != "--metrics=0.0.0.0:9090");
        }
        if serve.iter().any(|a| a.starts_with("--data-dir")) {
            let moved: Vec<String> = run.iter().map(|a| a.replace("/data/", "/srv/")).collect();
            let moved: Vec<&str> = moved.iter().map(String::as_str).collect();
            let (s, r) = both(&serve, &moved);
            assert_eq!(s, r, "{serve:?}");
            continue;
        }
        let (s, r) = both(&serve, &run);
        assert_eq!(s, r, "{serve:?}");
    }
    // Without the monitor there is no monitor output either.
    let serve = [serve_urls, &["--monitor-enabled=false"]].concat();
    let run: Vec<&str> = [run_urls, &LAYOUT]
        .concat()
        .into_iter()
        .filter(|a| !a.starts_with("--monitor-out"))
        .collect();
    let (s, r) = both(&serve, &run);
    assert_eq!(s, r);
    // Risk by name alone is the monitor, output included.
    let serve = [
        serve_urls,
        &["--monitor-enabled=false", "--plugins-enabled=risk"],
    ]
    .concat();
    let run = [run_urls, &LAYOUT, &["--plugin=risk"]].concat();
    let (s, r) = both(&serve, &run);
    assert_eq!(s, r);
    // And its feed too: the same flag whether risk is on by `--monitor` or by name.
    let serve = [
        serve_urls,
        &[
            "--monitor-enabled=false",
            "--plugins-enabled=risk",
            "--feed-path=/feed/updates.ring",
        ],
    ]
    .concat();
    let run = [
        run_urls,
        &LAYOUT,
        &["--plugin=risk", "--feed=/feed/updates.ring"],
    ]
    .concat();
    let (s, r) = both(&serve, &run);
    assert_eq!(s, r);
}

/// The files `serve` runs on are the data directory's: its run paths come from the arguments it builds for `run`,
/// and equal the layout it names for the service around the run.
#[test]
fn the_run_paths_are_the_data_directories() {
    let Command::Serve(serve) =
        Cli::try_parse_from(["x", "serve"].into_iter().chain(URLS[..2].iter().copied()))
            .unwrap()
            .command
    else {
        panic!("not a serve")
    };
    let (data, paths) = (serve.data(), serve.run_args().unwrap().paths());
    assert_eq!(paths.out_snapshot, data.snapshot());
    assert_eq!(paths.out, data.out());
    assert_eq!(paths.log, Some(data.log()));
}

/// The feed is risk's, whichever way risk is on, and nothing else's: `run` and `serve` ask the same question.
#[test]
fn a_feed_needs_risk_by_the_flag_or_by_name() {
    let run = |extra: &[&str]| {
        let args = [
            &[
                "x",
                "run",
                "--config=c",
                "--ws=ws://n",
                "--rpc=http://n",
                "--snapshot=s",
                "--out-snapshot=s",
                "--out=o",
                "--feed=f",
            ],
            extra,
        ]
        .concat();
        let Command::Run(run) = Cli::try_parse_from(args).unwrap().command else {
            panic!()
        };
        run.feed_without_risk()
    };
    assert!(run(&[]));
    assert!(!run(&["--monitor"]));
    assert!(!run(&["--plugin=risk"]));
}

/// `K/N` with N at least 1 and K below it: anything else is refused where the flag is read, naming the flag and
/// the value, for `run` and `serve` alike.
#[test]
fn a_partition_that_is_not_k_of_n_is_refused_naming_the_flag_and_the_value() {
    let run = [
        "x",
        "run",
        "--config=c",
        "--ws=ws://n",
        "--rpc=http://n",
        "--snapshot=s",
        "--out-snapshot=s",
        "--out=o",
    ];
    let serve = [
        "x",
        "serve",
        "--rpc-http-url=http://n",
        "--rpc-ws-url=ws://n",
    ];
    for command in [&run[..], &serve[..]] {
        for bad in ["2/2", "1/0", "-1/2", "1", "a/b", ""] {
            let flag = format!("--partition={bad}");
            let error = Cli::try_parse_from([command, &[flag.as_str()]].concat())
                .unwrap_err()
                .to_string();
            assert!(
                error.contains("--partition") && error.contains(&format!("{bad:?}")),
                "{error}"
            );
        }
    }
}

/// A plugin the binary does not have, and options given to one that takes none, are refused where the flag
/// is read, with what is known.
#[test]
fn a_plugin_that_is_unknown_or_given_options_is_refused_with_what_is_known() {
    let run = |plugin: &str| {
        let args = [
            "x",
            "run",
            "--config=c",
            "--ws=ws://n",
            "--rpc=http://n",
            "--snapshot=s",
            "--out-snapshot=s",
            "--out=o",
            "--plugin",
            plugin,
        ];
        Cli::try_parse_from(args).unwrap_err().to_string()
    };
    // Every live name of the table the parser reads, so a plugin dropped from the message, or a replay-only one
    // listed in it, fails here.
    let names: Vec<_> = risex_indexer::plugins::TABLE
        .iter()
        .filter(|entry| !entry.replay_only)
        .map(|entry| entry.name)
        .collect();
    // The line ends there: clap's own text follows on the next line, and a name past the list would not match.
    assert!(run("nothing").contains(&format!("the plugins are {}\n", names.join(", "))));
    assert!(run("risk:shards=2").contains("--shards"));
}

/// What a refusal of `risk:key=value` tells a command to set is a setting that command has: the flags `run` has and
/// the variables `serve` has. The texts are `plugins.rs`'s, typed there.
#[test]
fn risks_refusal_names_settings_its_command_has() {
    let cli = Cli::command();
    let named = |text: &str| -> Vec<String> {
        let words = text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_'));
        words
            .filter(|word| word.starts_with("--") || word.contains("__"))
            .map(str::to_owned)
            .collect()
    };
    let has = |command: &str, name: &str| {
        let command = cli.find_subcommand(command).unwrap();
        command.get_arguments().any(|arg| {
            name.strip_prefix("--")
                .is_some_and(|long| arg.get_long() == Some(long))
                || arg.get_env().is_some_and(|env| env == name)
        })
    };
    let run = named(&risex_indexer::plugins::parse_live("risk:shards=2").unwrap_err());
    let serve = named(&risex_indexer::plugins::parse_list("risk:shards=2").unwrap_err());
    let replay = named(&risex_indexer::plugins::parse("risk:shards=2").unwrap_err());
    // The words that name a setting are found (a text that lost them would pass an empty list), and each exists.
    assert_eq!(run.len(), 7, "{run:?}");
    assert!(
        run.iter()
            .all(|flag| flag.starts_with("--") && has("run", flag)),
        "{run:?}"
    );
    assert_eq!(serve.len(), 3, "{serve:?}");
    assert!(
        serve
            .iter()
            .all(|var| !var.starts_with("--") && has("serve", var)),
        "{serve:?}"
    );
    assert!(replay.is_empty(), "{replay:?}");
}

/// Every `serve` variable has the flag its name gives and the default this table lists. The table is typed here and
/// `docs/operations.md` section 2 copies it: this test does not read the document, whose rows are prose ("required",
/// "unset (no feed)", two variables in one row) that a parser would have to guess at.
#[test]
fn every_serve_variable_has_its_flag_and_default() {
    let table: [(&str, Option<&str>); 15] = [
        ("APP_ENV", Some("mainnet")),
        ("RPC__HTTP_URL", None),
        ("RPC__WS_URL", None),
        ("DATA__DIR", Some("/data")),
        ("LISTEN__METRICS", Some("0.0.0.0:9090")),
        ("MONITOR__ENABLED", Some("true")),
        ("MONITOR__SHARDS", Some("1")),
        ("PARTITION", Some("0/1")),
        ("PLUGINS__ENABLED", None),
        ("FEED__PATH", None),
        ("FEED__SIZE_MB", Some("64")),
        ("INDEX__ENABLED", Some("false")),
        ("API__LISTEN", None),
        ("RECOVERY__REIMPORT", Some("false")),
        ("RECOVERY__REIMPORTS_PER_DAY", Some("3")),
    ];
    let cli = Cli::command();
    let serve = cli.find_subcommand("serve").unwrap();
    let args: Vec<_> = serve
        .get_arguments()
        .filter(|a| a.get_env().is_some())
        .collect();
    assert_eq!(args.len(), table.len());
    for (name, default) in table {
        let arg = args
            .iter()
            .find(|a| a.get_env().unwrap() == name)
            .unwrap_or_else(|| panic!("{name}"));
        let flag = name.to_lowercase().replace("__", "-").replace('_', "-");
        assert_eq!(arg.get_long(), Some(flag.as_str()), "{name}");
        let got: Vec<_> = arg
            .get_default_values()
            .iter()
            .map(|v| v.to_str().unwrap())
            .collect();
        assert_eq!(got, default.into_iter().collect::<Vec<_>>(), "{name}");
    }
}
