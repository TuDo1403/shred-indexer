#![allow(clippy::unwrap_used)]

use std::path::Path;

use risex_config::Emitters;
use risex_state::{position::Position, state::State};

use super::*;
use crate::{
    bootstrap::{BootstrapCtx, import_state},
    ctx::{ACCOUNT_REGISTRY, PERPS_MARKET, TRADING_ACCOUNT, key},
};
use risex_import::import::{ImportCtx, MapStorage};
use risex_layout::layout::Layout;
use risex_layout::locate::{Step, locate};
use risex_layout::roots::Roots;

const MANIFEST: &str = env!("CARGO_MANIFEST_DIR");

/// The verifier's seeder and the bootstrap read a position through one decoder: the same two words
/// give the same position either way.
#[test]
#[expect(
    clippy::too_many_lines,
    reason = "long before the limit was set; splitting it is left for a later change (docs/audit/2026-11-refactor.md)"
)]
fn seeder_and_import_decode_a_position_identically() {
    let roots = Roots::load(Path::new(&format!("{MANIFEST}/../../audit/roots.toml"))).unwrap();
    let layout = Layout::load(Path::new(&format!(
        "{MANIFEST}/../../audit/layout/layout.json"
    )))
    .unwrap();
    let emitters =
        Emitters::load(Path::new(&format!("{MANIFEST}/../../config/mainnet.toml"))).unwrap();
    let tokens = HashMap::new();
    let ctx = VerifyCtx::new(&roots, &layout, &emitters, &tokens).unwrap();
    let c = ctx.contracts;
    let slot =
        |namespace: &str, path: &[Step<'_>]| locate(&roots, &layout, namespace, path).unwrap().slot;
    let position = |name| {
        [
            Step::Member("tradingAccountByMarketId"),
            key(1),
            key(1),
            Step::Member("position"),
            Step::Member(name),
        ]
    };
    // Every field non-zero, the signed ones negative.
    let first = (U256::from(400) << 128) | (U256::MAX >> 128);
    let second = (U256::from(12) << 144) | (U256::from(0x0107) << 128) | (U256::MAX >> 128);
    let words = [
        (
            c.perps_manager,
            slot(TRADING_ACCOUNT, &position("size")),
            first,
        ),
        (
            c.perps_manager,
            slot(TRADING_ACCOUNT, &position("leverage")),
            second,
        ),
    ];

    let pre = PreState {
        accounts: BTreeMap::from([(
            c.perps_manager,
            Account {
                storage: words.iter().map(|(_, slot, word)| (*slot, *word)).collect(),
            },
        )]),
    };
    let mut seeder = Seeder {
        ctx: &ctx,
        pre: &pre,
        checks: Vec::new(),
        missing: Vec::new(),
    };
    let seeded = seeder.position(1, 1, true);
    assert!(seeder.missing.is_empty(), "{:?}", seeder.missing);

    // The least an import needs around the position: one user, and the one market the perps manager counts, with a quote token.
    let mut map = MapStorage(words.into_iter().map(|(c, s, w)| ((c, s), w)).collect());
    let mut put = |contract, namespace: &str, path: &[Step<'_>], word: U256| {
        map.0.insert((contract, slot(namespace, path)), word);
    };
    put(
        c.account_registry,
        ACCOUNT_REGISTRY,
        &[Step::Member("s_currentUserId")],
        U256::from(1),
    );
    put(
        c.account_registry,
        ACCOUNT_REGISTRY,
        &[Step::Member("s_packedAddresses"), key(0)],
        U256::MAX,
    );
    put(
        c.oracle,
        "risex.storage.oracles.Perps",
        &[Step::Member("maxMarketId")],
        U256::from(1),
    );
    let quote = [
        Step::Member("marketById"),
        key(1),
        Step::Member("config"),
        Step::Member("quote"),
    ];
    put(c.perps_manager, PERPS_MARKET, &quote, U256::from(1));
    put(
        c.perps_manager,
        PERPS_MARKET,
        &[Step::Member("marketCount")],
        U256::from(1),
    );
    let (state, _) = import_state(
        &mut map,
        &BootstrapCtx {
            import: ImportCtx {
                roots: &roots,
                layout: &layout,
                orders_manager: c.orders_manager,
                perps_manager: c.perps_manager,
                account_registry: c.account_registry,
            },
            contracts: c,
            tokens: &[],
            balance_slots: &[],
            relayers: &[],
        },
    )
    .unwrap();

    assert_eq!(state.position(1, 1), seeded);
    assert_eq!(
        seeded,
        Position {
            size: -1,
            quote: 400,
            last_funding: -1,
            leverage: 7,
            margin_mode: MarginMode::Isolated,
            isolated_balance: 12,
        }
    );
}

/// The limits seeder fails the transaction when the state refuses the manager's balance of a token: a balance is
/// worth nothing without the token's decimals, and a mirror that took none would compare a TVL of zero.
#[test]
fn the_limits_seeder_fails_when_the_state_refuses_a_manager_balance() {
    let roots = Roots::load(Path::new(&format!("{MANIFEST}/../../audit/roots.toml"))).unwrap();
    let layout = Layout::load(Path::new(&format!(
        "{MANIFEST}/../../audit/layout/layout.json"
    )))
    .unwrap();
    let emitters =
        Emitters::load(Path::new(&format!("{MANIFEST}/../../config/mainnet.toml"))).unwrap();
    let tokens = emitters.token_decimals();
    let ctx = VerifyCtx::new(&roots, &layout, &emitters, &tokens).unwrap();
    let (token, mapping) = emitters.token_balance_slots()[0];
    let slot = risex_layout::locate::token_balance_slot(ctx.contracts.collateral_manager, mapping);
    let pre = PreState {
        accounts: BTreeMap::from([(
            token,
            Account {
                storage: [(slot, U256::from(5))].into_iter().collect(),
            },
        )]),
    };
    let limits = limits::Limits {
        tokens: BTreeSet::from([token]),
        ..limits::Limits::default()
    };
    let seed = |state: &mut State| {
        let mut seeder = Seeder {
            ctx: &ctx,
            pre: &pre,
            checks: Vec::new(),
            missing: Vec::new(),
        };
        limits::seed_limits(&mut seeder, &limits, state);
        seeder.missing
    };

    let mut state = State::new(ctx.contracts);
    state.set_token_decimals(token, 6);
    assert_eq!(seed(&mut state), Vec::<String>::new());

    // A state that never took the token's decimals refuses its balance.
    let missing = seed(&mut State::new(ctx.contracts));
    assert_eq!(missing.len(), 1, "{missing:?}");
    assert!(missing[0].contains("not taken"), "{missing:?}");
}
