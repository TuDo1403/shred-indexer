#![allow(clippy::unwrap_used)]
use alloy::primitives::{Address, B256};
use clap::Parser;
use risex_indexer::start::Unusable;
use risex_state::state::State;

use super::*;
use crate::{Cli, Command};

/// The shipped config and a state imported under it: its nine contracts and exactly its tokens.
pub(crate) fn mainnet() -> (Emitters, State) {
    let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let config = manifest.join("../../config/mainnet.toml");
    let emitters = Emitters::load(&config).unwrap();
    let mut state = State::new(emitters.contracts().unwrap());
    for (token, decimals) in emitters.token_decimals() {
        state.set_token_decimals(token, decimals);
    }
    (emitters, state)
}

/// A context over `emitters` whose node is never asked: nothing here reaches the network.
pub(crate) fn offline(args: &RunArgs, emitters: Emitters) -> Ctx {
    let provider = RootProvider::<alloy::network::Ethereum>::new_http(args.rpc.clone());
    Ctx::new(args.paths(), provider, emitters).unwrap()
}

/// `run`'s start reads the disk through `risex_indexer::start::locate`, which refuses a state that was not
/// imported under the run's config; `find_start` would take it.
#[tokio::test]
async fn run_starts_only_from_a_state_imported_under_its_config() {
    let dir = tempfile::tempdir().unwrap();
    let snapshot = dir.path().join("own.snap");
    let flag = |name: &str, path: &std::path::Path| format!("--{name}={}", path.display());
    let Command::Run(args) = Cli::try_parse_from([
        "x".to_owned(),
        "run".to_owned(),
        "--config=config/mainnet.toml".to_owned(),
        "--ws=ws://127.0.0.1:1".to_owned(),
        "--rpc=http://127.0.0.1:1".to_owned(),
        flag("snapshot", &snapshot),
        flag("out-snapshot", &dir.path().join("out.snap")),
        flag("out", &dir.path().join("out")),
    ])
    .unwrap()
    .command
    else {
        panic!("not `run`")
    };
    let write = |state: &State| {
        let chain = 4153;
        rise_store::write(
            &snapshot,
            &risex_state::reducer_version(),
            chain,
            100,
            B256::ZERO,
            0,
            state,
        )
        .unwrap();
    };
    let (emitters, mut state) = mainnet();
    let ctx = offline(&args, emitters);

    write(&state);
    assert_eq!(starting_state(&args, &ctx).await.unwrap().header.block, 100);

    let listed_since = Address::repeat_byte(0x71);
    state.set_token_decimals(listed_since, 18);
    write(&state);
    let error = starting_state(&args, &ctx).await.unwrap_err();
    assert!(
        matches!(
            error.downcast_ref::<Unusable>(),
            Some(Unusable::Config { block: 100, .. })
        ),
        "{error:#}"
    );
    assert!(
        format!("{error:#}").contains(&listed_since.to_string()),
        "{error:#}"
    );
}

/// A replay runs the monitor as a run with no flags does (`plugins::for_replay`): the shards and the wake filter
/// `run`'s flags default to are the figures the replay reads from their owners.
#[test]
fn run_defaults_the_shards_and_the_wake_filter_to_what_the_replay_reads() {
    use risex_indexer::monitor::{DEFAULT_SHARDS, DEFAULT_WAKE};
    let Command::Run(args) = Cli::try_parse_from(
        "x run --config c --ws ws://x --rpc http://x --snapshot s --out-snapshot s --out o"
            .split(' '),
    )
    .unwrap()
    .command
    else {
        panic!("not `run`")
    };
    assert_eq!(args.shards, DEFAULT_SHARDS as u64);
    assert_eq!(!args.monitor_no_wake, DEFAULT_WAKE);
}
